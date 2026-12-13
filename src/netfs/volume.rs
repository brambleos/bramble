use alloc::boxed::Box;
use alloc::collections::{BTreeMap, VecDeque};
use alloc::string::{String, ToString};
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::Ordering;

use super::Shared;
use super::backend::{Attr, Backend, join, under};
use super::calls::{self, Key, Out};
use super::engine::{Engine, Flip, Op, Reply};
use super::link::Fail;
use crate::fs::{FileSystem, Ino, Meta, Posix, S_IFDIR, S_IFLNK, S_IFMT, S_IFREG};
use crate::vfs::Error;
use crate::{net, println, smp, timer};

const ROOT: Ino = 1;
const ATTR_TTL_US: u64 = 5_000_000;
const DIR_TTL_US: u64 = 5_000_000;
const USAGE_TTL_US: u64 = 30_000_000;
const BLOCKS: usize = 8;
const KEEPALIVE_US: u64 = 60_000_000;
const UPKEEP_US: u64 = 2_000_000;
const STUCK_US: u64 = 1_000_000;
const READ_JOB: usize = 4 << 20;

struct Block {
    ino: Ino,
    start: u64,
    data: Vec<u8>,
    stamp: (u64, u64, u32),
}

pub struct Volume {
    e: Engine,
    pub shared: Arc<Shared>,
    kind: &'static str,
    label: String,
    paths: BTreeMap<Ino, String>,
    inos: BTreeMap<String, Ino>,
    next: Ino,
    attrs: BTreeMap<Ino, (Attr, u64)>,
    dirs: BTreeMap<Ino, (Vec<(String, Ino)>, u64)>,
    blocks: VecDeque<Block>,
    usage: Option<((u64, u64), u64)>,
    upkeep: Option<u64>,
    last_io: u64,
    last_upkeep: u64,
    owner: (u32, u32),
    modes: (u32, u32),
    read_only: bool,
    stuck: bool,
}

pub fn error(e: &Fail) -> Error {
    match e {
        Fail::Status(s) => match *s {
            0xC000_0034 | 0xC000_003A | 0xC000_000F | 0xC000_0056 => Error::NotFound,
            0xC000_0035 => Error::Exists,
            0xC000_0022 | 0xC000_0061 => Error::Permission,
            0xC000_0101 => Error::NotEmpty,
            0xC000_0103 => Error::NotDirectory,
            0xC000_00BA => Error::IsDirectory,
            0xC000_007F => Error::NoSpace,
            0xC000_00A2 => Error::ReadOnly,
            0xC000_0043 => Error::Busy,
            0xC000_0033 | 0xC000_000D | 0xC000_0039 => Error::InvalidName,
            0xC000_00BB | 0xC000_0010 => Error::Unsupported,
            0xC000_00D4 => Error::CrossDevice,
            _ => Error::Io,
        },
        Fail::Nfs(s) => match *s {
            2 => Error::NotFound,
            1 | 13 => Error::Permission,
            17 => Error::Exists,
            18 => Error::CrossDevice,
            20 => Error::NotDirectory,
            21 => Error::IsDirectory,
            22 | 63 => Error::InvalidName,
            27 => Error::TooBig,
            28 | 69 => Error::NoSpace,
            30 => Error::ReadOnly,
            66 => Error::NotEmpty,
            10004 => Error::Unsupported,
            _ => Error::Io,
        },
        Fail::Unsupported => Error::Unsupported,
        _ => Error::Io,
    }
}


fn filled(op: Op, body: &[u8]) -> Op {
    match op {
        Op::Write(path, offset, mut data) if !body.is_empty() => {
            data.extend_from_slice(body);
            Op::Write(path, offset, data)
        }
        op => op,
    }
}

fn odd() -> Error {
    Error::Io
}

impl Volume {
    pub fn new(b: Box<dyn Backend>, shared: Arc<Shared>, kind: &'static str, label: &str, owner: (u32, u32), modes: (u32, u32), read_only: bool) -> Self {
        let now = timer::now();
        let mut v = Volume {
            e: Engine::new(b, &shared.url),
            shared,
            kind,
            label: label.to_string(),
            paths: BTreeMap::new(),
            inos: BTreeMap::new(),
            next: ROOT + 1,
            attrs: BTreeMap::new(),
            dirs: BTreeMap::new(),
            blocks: VecDeque::new(),
            usage: None,
            upkeep: None,
            last_io: now,
            last_upkeep: now,
            owner,
            modes,
            read_only,
            stuck: false,
        };
        v.paths.insert(ROOT, String::new());
        v.inos.insert(String::new(), ROOT);
        v.note();
        v
    }

    fn note(&self) {
        self.shared.online.store(self.e.up(), Ordering::Release);
        if let Some(d) = self.e.describe() {
            *self.shared.detail.lock() = d;
        }
    }

    fn path(&self, ino: Ino) -> Result<String, Error> {
        self.paths.get(&ino).cloned().ok_or(Error::NotFound)
    }

    fn ino_of(&mut self, path: &str) -> Ino {
        if let Some(&i) = self.inos.get(path) {
            return i;
        }
        let i = self.next;
        self.next += 1;
        self.inos.insert(path.to_string(), i);
        self.paths.insert(i, path.to_string());
        i
    }

    fn fresh(at: u64, ttl: u64) -> bool {
        timer::now().saturating_sub(at) < timer::us_to_ticks(ttl)
    }

    fn drop_blocks(&mut self, ino: Ino) {
        self.blocks.retain(|b| b.ino != ino);
    }

    fn forget_tree(&mut self, path: &str) {
        let gone: Vec<(String, Ino)> = self.inos.iter().filter(|(p, _)| under(p, path) && !p.is_empty()).map(|(p, i)| (p.clone(), *i)).collect();
        for (p, i) in gone {
            self.inos.remove(&p);
            self.paths.remove(&i);
            self.attrs.remove(&i);
            self.dirs.remove(&i);
            self.drop_blocks(i);
        }
    }

    fn moved(&mut self, from: &str, to: &str) {
        self.forget_tree(to);
        let list: Vec<(String, Ino)> = self.inos.iter().filter(|(p, _)| under(p, from)).map(|(p, i)| (p.clone(), *i)).collect();
        for (p, i) in list {
            let np = alloc::format!("{to}{}", &p[from.len()..]);
            self.inos.remove(&p);
            self.inos.insert(np.clone(), i);
            self.paths.insert(i, np);
        }
    }

    fn flipped(&mut self, flip: Flip) {
        match flip {
            Flip::Same => return,
            Flip::Down => {
                self.dirs.clear();
                self.blocks.clear();
            }
            Flip::Back => {
                self.attrs.clear();
                self.dirs.clear();
                self.blocks.clear();
                self.usage = None;
                self.last_io = timer::now();
                if let Some(d) = self.e.describe() {
                    println!("netfs: {}: reconnected ({d})", self.shared.url);
                }
            }
        }
        self.note();
        crate::vfs::changed();
    }

    fn pump(&mut self) {
        let gone = calls::dropped(self.shared.block);
        if !gone.is_empty() {
            self.e.forget(&gone);
        }
        while let Some((id, answer, flip)) = self.e.step() {
            if answer.is_ok() || flip != Flip::Same {
                self.stuck = false;
            }
            self.flipped(flip);
            if self.upkeep == Some(id) {
                self.upkeep = None;
            } else {
                self.last_io = timer::now();
                self.e.keep(id, answer);
            }
        }
    }

    fn net(&mut self, op: Op) -> Result<Reply, Error> {
        self.send(op, &[])
    }

    fn send(&mut self, op: Op, body: &[u8]) -> Result<Reply, Error> {
        self.pump();
        if self.e.waiting_on_link() {
            return Err(Error::Io);
        }
        let mount = self.shared.block;
        let Some(who) = calls::caller() else { return self.net_now(filled(op, body)) };
        if let Some(id) = calls::pending(who, mount, &op, body.len()) {
            if let Some(a) = self.e.take(id) {
                calls::got(who, id);
                return a;
            }
            if self.e.known(id) {
                calls::block();
                return Err(Error::Busy);
            }
            calls::got(who, id);
        }
        let id = self.e.submit(filled(op.clone(), body), false);
        self.pump();
        if let Some(a) = self.e.take(id) {
            return a;
        }
        calls::wait_for(who, mount, op, body.len(), id);
        calls::block();
        Err(Error::Busy)
    }

    fn net_now(&mut self, op: Op) -> Result<Reply, Error> {
        if smp::core_id() != 0 {
            let (answer, flip) = self.e.direct(&op).ok_or(Error::Busy)?;
            self.flipped(flip);
            return answer;
        }
        if self.stuck && self.e.busy() {
            return Err(Error::Io);
        }
        let id = self.e.submit(op, true);
        let limit = timer::us_to_ticks(STUCK_US);
        let (mut seen, mut since) = (net::events(), timer::now());
        loop {
            self.pump();
            if let Some(a) = self.e.take(id) {
                return a;
            }
            let now = timer::now();
            let ev = net::events();
            if ev != seen {
                (seen, since) = (ev, now);
            } else if now.saturating_sub(since) >= limit {
                self.stuck = true;
                self.e.forget(&[id]);
                return Err(Error::Io);
            }
            super::quiet(self.e.wake().min(since + limit));
        }
    }

    fn api(&mut self, key: Key, live: impl FnOnce(&mut Self) -> Result<Out, Error>) -> Result<Out, Error> {
        let Some(who) = calls::caller() else { return live(self) };
        if calls::blocked() {
            return Err(Error::Busy);
        }
        let mount = self.shared.block;
        if let Some(r) = calls::replay(who, mount, &key) {
            return r;
        }
        let r = live(self);
        if !calls::blocked() {
            calls::record(who, mount, key, &r);
        }
        r
    }

    fn attr(&mut self, ino: Ino) -> Result<Attr, Error> {
        if let Some((a, at)) = self.attrs.get(&ino)
            && (Self::fresh(*at, ATTR_TTL_US) || !self.e.up())
        {
            return Ok(*a);
        }
        let path = self.path(ino)?;
        let a = match self.net(Op::Stat(path.clone())) {
            Ok(Reply::Attr(a)) => a,
            Ok(_) => return Err(odd()),
            Err(Error::NotFound) if ino != ROOT => {
                self.forget_tree(&path);
                return Err(Error::NotFound);
            }
            Err(e) => {
                return match self.attrs.get(&ino) {
                    Some((a, _)) if !self.e.up() => Ok(*a),
                    _ => Err(e),
                };
            }
        };
        self.attrs.insert(ino, (a, timer::now()));
        Ok(a)
    }

    fn set_attr(&mut self, ino: Ino, a: Attr) {
        self.attrs.insert(ino, (a, timer::now()));
    }

    fn mode_of(&self, a: &Attr) -> u32 {
        let kind = if a.dir {
            S_IFDIR
        } else if a.link {
            S_IFLNK
        } else {
            S_IFREG
        };
        let perm = a.mode.unwrap_or(if a.dir { self.modes.1 } else { self.modes.0 & if a.read_only { !0o222 } else { !0 } });
        kind | (perm & 0o7777)
    }

    fn fetch(&mut self, path: &str, start: u64, len: usize) -> Result<Vec<u8>, Error> {
        match self.net(Op::Read(path.to_string(), start, len))? {
            Reply::Data(d) => Ok(d),
            _ => Err(odd()),
        }
    }

    fn done(&mut self, op: Op) -> Result<(), Error> {
        self.net(op).map(|_| ())
    }

    fn meta_now(&mut self, ino: Ino) -> Result<Meta, Error> {
        let a = self.attr(ino)?;
        let ns = |s: u64| s.saturating_mul(1_000_000_000);
        let posix = Posix {
            mode: self.mode_of(&a),
            uid: if a.mode.is_some() { a.uid } else { self.owner.0 },
            gid: if a.mode.is_some() { a.gid } else { self.owner.1 },
            nlink: a.nlink.max(1),
            ino: if a.fileid != 0 { a.fileid } else { ino },
            atime_ns: ns(a.atime),
            mtime_ns: ns(a.mtime) + a.mtime_ns as u64,
            ctime_ns: ns(a.ctime),
            rdev: 0,
        };
        Ok(Meta { dir: a.dir, size: a.size, mtime: a.mtime, read_only: self.read_only || a.read_only, posix: Some(posix) })
    }

    fn list_now(&mut self, dir: Ino) -> Result<Vec<(String, Ino)>, Error> {
        if let Some((l, at)) = self.dirs.get(&dir)
            && Self::fresh(*at, DIR_TTL_US)
        {
            return Ok(l.clone());
        }
        let path = self.path(dir)?;
        let entries = match self.net(Op::List(path.clone()))? {
            Reply::List(l) => l,
            _ => return Err(odd()),
        };
        let now = timer::now();
        let mut out = Vec::with_capacity(entries.len());
        for (name, a) in entries {
            let ino = self.ino_of(&join(&path, &name));
            if let Some(a) = a {
                self.attrs.insert(ino, (a, now));
            }
            out.push((name, ino));
        }
        self.dirs.insert(dir, (out.clone(), now));
        Ok(out)
    }

    fn lookup_now(&mut self, dir: Ino, name: &str) -> Result<Ino, Error> {
        if let Some((l, at)) = self.dirs.get(&dir)
            && Self::fresh(*at, DIR_TTL_US)
        {
            return l.iter().find(|(n, _)| n == name).map(|(_, i)| *i).ok_or(Error::NotFound);
        }
        let path = join(&self.path(dir)?, name);
        if let Some(&ino) = self.inos.get(&path)
            && self.attrs.get(&ino).is_some_and(|(_, at)| Self::fresh(*at, ATTR_TTL_US))
        {
            return Ok(ino);
        }
        let a = match self.net(Op::Stat(path.clone()))? {
            Reply::Attr(a) => a,
            _ => return Err(odd()),
        };
        let ino = self.ino_of(&path);
        self.set_attr(ino, a);
        Ok(ino)
    }

    fn read_now(&mut self, ino: Ino, offset: u64, len: usize) -> Result<Vec<u8>, Error> {
        let a = self.attr(ino)?;
        if a.dir {
            return Err(Error::IsDirectory);
        }
        let path = self.path(ino)?;
        let stamp = (a.size, a.mtime, a.mtime_ns);
        self.blocks.retain(|b| b.ino != ino || b.stamp == stamp);
        if offset >= a.size || len == 0 {
            return Ok(Vec::new());
        }
        let io = self.e.io_size().max(4096);
        if len >= io {
            let want = len.min((a.size - offset) as usize).min(READ_JOB);
            return self.fetch(&path, offset, want);
        }
        let start = offset - offset % io as u64;
        let hit = self.blocks.iter().position(|b| b.ino == ino && b.start == start);
        let i = match hit {
            Some(i) => i,
            None => {
                let data = self.fetch(&path, start, io)?;
                if self.blocks.len() >= BLOCKS {
                    self.blocks.pop_front();
                }
                self.blocks.push_back(Block { ino, start, data, stamp });
                self.blocks.len() - 1
            }
        };
        let b = &self.blocks[i];
        let from = (offset - start) as usize;
        if from >= b.data.len() {
            return Ok(Vec::new());
        }
        let n = len.min(b.data.len() - from);
        Ok(b.data[from..from + n].to_vec())
    }

    fn write_now(&mut self, ino: Ino, offset: u64, data: &[u8]) -> Result<usize, Error> {
        if self.read_only {
            return Err(Error::ReadOnly);
        }
        let path = self.path(ino)?;
        self.drop_blocks(ino);
        let done = match self.send(Op::Write(path, offset, Vec::new()), data)? {
            Reply::Size(n) => n,
            _ => return Err(odd()),
        };
        if done == 0 && !data.is_empty() {
            return Err(Error::NoSpace);
        }
        if let Some((a, at)) = self.attrs.get_mut(&ino) {
            a.size = a.size.max(offset + done as u64);
            a.mtime = super::sys::unix_time();
            *at = timer::now();
        }
        self.drop_blocks(ino);
        Ok(done)
    }

    fn truncate_now(&mut self, ino: Ino, size: u64) -> Result<(), Error> {
        if self.read_only {
            return Err(Error::ReadOnly);
        }
        let path = self.path(ino)?;
        self.drop_blocks(ino);
        self.done(Op::Truncate(path, size))?;
        if let Some((a, _)) = self.attrs.get_mut(&ino) {
            a.size = size;
        }
        Ok(())
    }

    fn create_now(&mut self, dir: Ino, name: &str, mode: u32) -> Result<Ino, Error> {
        if self.read_only {
            return Err(Error::ReadOnly);
        }
        let is_dir = match mode & S_IFMT {
            S_IFDIR => true,
            S_IFREG | 0 => false,
            _ => return Err(Error::Unsupported),
        };
        let path = join(&self.path(dir)?, name);
        let a = match self.net(Op::Create(path.clone(), is_dir, mode & 0o7777))? {
            Reply::Made(a) => a,
            _ => return Err(odd()),
        };
        self.dirs.remove(&dir);
        self.forget_tree(&path);
        let ino = self.ino_of(&path);
        match a {
            Some(a) => self.set_attr(ino, a),
            None => {
                self.attrs.remove(&ino);
            }
        }
        Ok(ino)
    }

    fn remove_now(&mut self, dir: Ino, name: &str) -> Result<(), Error> {
        if self.read_only {
            return Err(Error::ReadOnly);
        }
        let path = join(&self.path(dir)?, name);
        let ino = self.lookup_now(dir, name)?;
        let is_dir = self.attr(ino)?.dir;
        self.done(Op::Remove(path.clone(), is_dir))?;
        self.dirs.remove(&dir);
        self.forget_tree(&path);
        Ok(())
    }

    fn rename_now(&mut self, dir: Ino, name: &str, to_dir: Ino, to_name: &str) -> Result<(), Error> {
        if self.read_only {
            return Err(Error::ReadOnly);
        }
        let from = join(&self.path(dir)?, name);
        let to = join(&self.path(to_dir)?, to_name);
        if from == to {
            return Ok(());
        }
        self.done(Op::Rename(from.clone(), to.clone()))?;
        self.moved(&from, &to);
        self.dirs.remove(&dir);
        self.dirs.remove(&to_dir);
        Ok(())
    }

    fn changed_attr(&mut self, ino: Ino, op: impl FnOnce(String) -> Op) -> Result<(), Error> {
        let path = self.path(ino)?;
        self.done(op(path))?;
        self.attrs.remove(&ino);
        Ok(())
    }

    fn usage_now(&mut self) -> Result<(u64, u64), Error> {
        if let Some((u, at)) = self.usage
            && (Self::fresh(at, USAGE_TTL_US) || !self.e.up())
        {
            return Ok((u.0, u.0.saturating_sub(u.1)));
        }
        if !self.e.up() {
            return Ok((0, 0));
        }
        let (total, free) = match self.net(Op::Usage)? {
            Reply::Usage(t, f) => (t, f),
            _ => return Err(odd()),
        };
        self.usage = Some(((total, free), timer::now()));
        Ok((total, total.saturating_sub(free)))
    }

    fn chore(&mut self, op: Op) {
        if self.upkeep.is_none() && self.e.idle() {
            self.upkeep = Some(self.e.submit(op, false));
            self.pump();
        }
    }
}

impl Drop for Volume {
    fn drop(&mut self) {
        self.e.shut();
        self.shared.online.store(false, Ordering::Release);
        super::forget(&self.shared);
        println!("netfs: {} disconnected", self.shared.url);
    }
}

impl FileSystem for Volume {
    fn kind(&self) -> &'static str {
        self.kind
    }

    fn label(&self) -> String {
        self.label.clone()
    }

    fn root(&self) -> Ino {
        ROOT
    }

    fn read_only(&self) -> bool {
        self.read_only
    }

    fn meta(&mut self, ino: Ino) -> Result<Meta, Error> {
        match self.api(Key::Meta(ino), |v| v.meta_now(ino).map(Out::Meta))? {
            Out::Meta(m) => Ok(m),
            _ => Err(odd()),
        }
    }

    fn list(&mut self, dir: Ino) -> Result<Vec<(String, Ino)>, Error> {
        match self.api(Key::List(dir), |v| v.list_now(dir).map(Out::List))? {
            Out::List(l) => Ok(l),
            _ => Err(odd()),
        }
    }

    fn lookup(&mut self, dir: Ino, name: &str) -> Result<Ino, Error> {
        match self.api(Key::Lookup(dir, name.to_string()), |v| v.lookup_now(dir, name).map(Out::Ino))? {
            Out::Ino(i) => Ok(i),
            _ => Err(odd()),
        }
    }

    fn read(&mut self, ino: Ino, offset: u64, buf: &mut [u8]) -> Result<usize, Error> {
        let len = buf.len();
        match self.api(Key::Read(ino, offset, len), |v| v.read_now(ino, offset, len).map(Out::Data))? {
            Out::Data(d) => {
                let n = d.len().min(len);
                buf[..n].copy_from_slice(&d[..n]);
                Ok(n)
            }
            _ => Err(odd()),
        }
    }

    fn write(&mut self, ino: Ino, offset: u64, data: &[u8]) -> Result<usize, Error> {
        match self.api(Key::Write(ino, offset, data.len()), |v| v.write_now(ino, offset, data).map(Out::Size))? {
            Out::Size(n) => Ok(n),
            _ => Err(odd()),
        }
    }

    fn truncate(&mut self, ino: Ino, size: u64) -> Result<(), Error> {
        self.api(Key::Truncate(ino, size), |v| v.truncate_now(ino, size).map(|_| Out::Unit)).map(|_| ())
    }

    fn create(&mut self, dir: Ino, name: &str, is_dir: bool) -> Result<Ino, Error> {
        self.create_node(dir, name, if is_dir { S_IFDIR | 0o755 } else { S_IFREG | 0o644 }, self.owner.0, self.owner.1)
    }

    fn create_node(&mut self, dir: Ino, name: &str, mode: u32, _uid: u32, _gid: u32) -> Result<Ino, Error> {
        match self.api(Key::Create(dir, name.to_string(), mode), |v| v.create_now(dir, name, mode).map(Out::Ino))? {
            Out::Ino(i) => Ok(i),
            _ => Err(odd()),
        }
    }

    fn remove(&mut self, dir: Ino, name: &str) -> Result<(), Error> {
        self.api(Key::Remove(dir, name.to_string()), |v| v.remove_now(dir, name).map(|_| Out::Unit)).map(|_| ())
    }

    fn rename(&mut self, dir: Ino, name: &str, to_dir: Ino, to_name: &str) -> Result<(), Error> {
        self.api(Key::Rename(dir, name.to_string(), to_dir, to_name.to_string()), |v| v.rename_now(dir, name, to_dir, to_name).map(|_| Out::Unit)).map(|_| ())
    }

    fn set_mtime(&mut self, ino: Ino, secs: u64) -> Result<(), Error> {
        self.api(Key::SetMtime(ino, secs), |v| v.changed_attr(ino, |p| Op::SetMtime(p, secs)).map(|_| Out::Unit)).map(|_| ())
    }

    fn set_mode(&mut self, ino: Ino, mode: u32) -> Result<(), Error> {
        self.api(Key::SetMode(ino, mode), |v| v.changed_attr(ino, |p| Op::SetMode(p, mode)).map(|_| Out::Unit)).map(|_| ())
    }

    fn set_owner(&mut self, ino: Ino, uid: u32, gid: u32) -> Result<(), Error> {
        self.api(Key::SetOwner(ino, uid, gid), |v| v.changed_attr(ino, |p| Op::SetOwner(p, uid, gid)).map(|_| Out::Unit)).map(|_| ())
    }

    fn symlink(&mut self, dir: Ino, name: &str, target: &str, _uid: u32, _gid: u32) -> Result<Ino, Error> {
        let key = Key::Symlink(dir, name.to_string(), target.to_string());
        let made = self.api(key, |v| {
            let path = join(&v.path(dir)?, name);
            v.done(Op::Symlink(path.clone(), target.to_string()))?;
            v.dirs.remove(&dir);
            Ok(Out::Ino(v.ino_of(&path)))
        })?;
        match made {
            Out::Ino(i) => Ok(i),
            _ => Err(odd()),
        }
    }

    fn readlink(&mut self, ino: Ino) -> Result<String, Error> {
        let got = self.api(Key::Readlink(ino), |v| {
            let path = v.path(ino)?;
            match v.net(Op::Readlink(path))? {
                Reply::Text(t) => Ok(Out::Text(t)),
                _ => Err(odd()),
            }
        })?;
        match got {
            Out::Text(t) => Ok(t),
            _ => Err(odd()),
        }
    }

    fn link(&mut self, ino: Ino, dir: Ino, name: &str) -> Result<(), Error> {
        self.api(Key::Link(ino, dir, name.to_string()), |v| {
            let path = v.path(ino)?;
            let to = join(&v.path(dir)?, name);
            v.done(Op::Link(path, to))?;
            v.dirs.remove(&dir);
            Ok(Out::Unit)
        })
        .map(|_| ())
    }

    fn usage(&mut self) -> Result<(u64, u64), Error> {
        match self.api(Key::Usage, |v| v.usage_now().map(|(a, b)| Out::Usage(a, b)))? {
            Out::Usage(a, b) => Ok((a, b)),
            _ => Err(odd()),
        }
    }

    fn sync(&mut self) -> Result<(), Error> {
        if self.e.up() && self.e.find(&Op::Flush).is_none() {
            self.e.submit(Op::Flush, false);
            self.pump();
        }
        Ok(())
    }

    fn background(&mut self, _budget_us: u64) -> bool {
        self.pump();
        let now = timer::now();
        if now.saturating_sub(self.last_upkeep) < timer::us_to_ticks(UPKEEP_US) {
            return false;
        }
        self.last_upkeep = now;
        if self.e.up() {
            let keep = now.saturating_sub(self.last_io) > timer::us_to_ticks(KEEPALIVE_US);
            if keep {
                self.last_io = now;
            }
            self.chore(Op::Idle(keep));
        } else if !self.e.waiting_on_link() {
            self.chore(Op::Reconnect);
        }
        false
    }

    fn health(&self) -> Option<String> {
        if self.e.up() { None } else { Some(String::from("Server connection interrupted; reconnecting")) }
    }
}
