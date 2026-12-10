use alloc::boxed::Box;
use alloc::collections::{BTreeMap, VecDeque};
use alloc::string::{String, ToString};
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::Ordering;

use super::backend::{Attr, Backend, join, under};
use super::link::Fail;
use super::{Shared, TcpLink};
use crate::fs::{FileSystem, Ino, Meta, Posix, S_IFDIR, S_IFLNK, S_IFMT, S_IFREG};
use crate::vfs::Error;
use crate::{net, println, timer};

const ROOT: Ino = 1;
const ATTR_TTL_US: u64 = 3_000_000;
const DIR_TTL_US: u64 = 3_000_000;
const USAGE_TTL_US: u64 = 30_000_000;
const BLOCKS: usize = 4;
const KEEPALIVE_US: u64 = 60_000_000;
const RETRY_FIRST_US: u64 = 1_000_000;
const RETRY_MAX_US: u64 = 15_000_000;
const PENDING_US: u64 = 5_000_000;

struct Block {
    ino: Ino,
    start: u64,
    data: Vec<u8>,
    stamp: (u64, u64, u32),
}

enum Link {
    Up,
    Down { next: u64, gap: u64, pending: Option<(net::Tcp, u64)> },
}

pub struct Volume {
    b: Box<dyn Backend>,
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
    link: Link,
    last_io: u64,
    owner: (u32, u32),
    modes: (u32, u32),
    read_only: bool,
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

impl Volume {
    pub fn new(b: Box<dyn Backend>, shared: Arc<Shared>, kind: &'static str, label: &str, owner: (u32, u32), modes: (u32, u32), read_only: bool) -> Self {
        let mut v = Volume {
            b,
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
            link: Link::Up,
            last_io: timer::now(),
            owner,
            modes,
            read_only,
        };
        v.paths.insert(ROOT, String::new());
        v.inos.insert(String::new(), ROOT);
        v.note();
        v
    }

    fn note(&self) {
        let up = matches!(self.link, Link::Up);
        self.shared.online.store(up, Ordering::Release);
        *self.shared.detail.lock() = self.b.describe();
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

    fn go_down(&mut self, why: &Fail) {
        if matches!(self.link, Link::Up) {
            println!("netfs: {}: server connection interrupted ({}); retrying", self.shared.url, why.text());
            self.b.drop_link();
            self.link = Link::Down { next: timer::now() + timer::us_to_ticks(RETRY_FIRST_US), gap: RETRY_FIRST_US, pending: None };
            self.dirs.clear();
            self.blocks.clear();
            self.note();
            crate::vfs::changed();
        }
    }

    fn came_back(&mut self) {
        self.link = Link::Up;
        self.attrs.clear();
        self.dirs.clear();
        self.blocks.clear();
        self.usage = None;
        self.last_io = timer::now();
        println!("netfs: {}: reconnected ({})", self.shared.url, self.b.describe());
        self.note();
        crate::vfs::changed();
    }

    fn redial(&mut self) -> bool {
        let (ip, port) = self.b.endpoint();
        let mut w = super::quiet_until(timer::deadline_us(super::CONNECT_US));
        let ok = match super::dial(ip, port, false, &mut w) {
            Ok(link) => self.b.reconnect(link, &mut w).is_ok(),
            Err(_) => false,
        };
        if ok {
            self.came_back();
        }
        ok
    }

    fn run<R>(&mut self, mut f: impl FnMut(&mut dyn Backend, super::link::Wait) -> Result<R, Fail>) -> Result<R, Error> {
        if let Link::Down { next, .. } = &self.link
            && (timer::now() < *next || !self.redial())
        {
            self.backoff();
            return Err(Error::Io);
        }
        let mut w = super::quiet;
        let r = f(&mut *self.b, &mut w);
        self.last_io = timer::now();
        match r {
            Ok(v) => Ok(v),
            Err(e) if e.dropped() => {
                self.b.drop_link();
                println!("netfs: {}: {}; reconnecting", self.shared.url, e.text());
                if self.redial() {
                    let mut w = super::quiet;
                    match f(&mut *self.b, &mut w) {
                        Ok(v) => return Ok(v),
                        Err(e) if !e.dropped() => return Err(error(&e)),
                        Err(e) => self.go_down(&e),
                    }
                } else {
                    self.go_down(&e);
                }
                Err(Error::Io)
            }
            Err(e) => Err(error(&e)),
        }
    }

    fn later(&mut self, now: u64) {
        if let Link::Down { next, gap, .. } = &mut self.link {
            *gap = (*gap * 2).min(RETRY_MAX_US);
            *next = now + timer::us_to_ticks(*gap);
        }
    }

    fn backoff(&mut self) {
        if let Link::Down { next, gap, .. } = &mut self.link
            && timer::now() >= *next
        {
            *gap = (*gap * 2).min(RETRY_MAX_US);
            *next = timer::now() + timer::us_to_ticks(*gap);
        }
    }

    fn attr(&mut self, ino: Ino) -> Result<Attr, Error> {
        if let Some((a, at)) = self.attrs.get(&ino)
            && (Self::fresh(*at, ATTR_TTL_US) || !matches!(self.link, Link::Up))
        {
            return Ok(*a);
        }
        let path = self.path(ino)?;
        let a = match self.run(|b, w| b.stat(&path, w)) {
            Ok(a) => a,
            Err(Error::NotFound) if ino != ROOT => {
                self.forget_tree(&path);
                return Err(Error::NotFound);
            }
            Err(e) => return Err(e),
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

    fn read_block(&mut self, path: &str, start: u64, len: usize) -> Result<Vec<u8>, Error> {
        let mut data = Vec::new();
        while data.len() < len {
            let off = start + data.len() as u64;
            let want = len - data.len();
            let chunk = self.run(|b, w| b.read(path, off, want, w))?;
            if chunk.is_empty() {
                break;
            }
            data.extend_from_slice(&chunk);
        }
        Ok(data)
    }
}

impl Drop for Volume {
    fn drop(&mut self) {
        if matches!(self.link, Link::Up) {
            let mut w = super::quiet_until(timer::deadline_us(1_500_000));
            self.b.close(&mut w);
        }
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

    fn list(&mut self, dir: Ino) -> Result<Vec<(String, Ino)>, Error> {
        if let Some((l, at)) = self.dirs.get(&dir)
            && Self::fresh(*at, DIR_TTL_US)
        {
            return Ok(l.clone());
        }
        let path = self.path(dir)?;
        let entries = self.run(|b, w| b.list(&path, w))?;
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

    fn lookup(&mut self, dir: Ino, name: &str) -> Result<Ino, Error> {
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
        let a = self.run(|b, w| b.stat(&path, w))?;
        let ino = self.ino_of(&path);
        self.set_attr(ino, a);
        Ok(ino)
    }

    fn read(&mut self, ino: Ino, offset: u64, buf: &mut [u8]) -> Result<usize, Error> {
        let a = self.attr(ino)?;
        if a.dir {
            return Err(Error::IsDirectory);
        }
        let path = self.path(ino)?;
        let stamp = (a.size, a.mtime, a.mtime_ns);
        self.blocks.retain(|b| b.ino != ino || b.stamp == stamp);
        if offset >= a.size || buf.is_empty() {
            return Ok(0);
        }
        let io = self.b.io_size().max(4096);
        if buf.len() >= io {
            let want = buf.len().min((a.size - offset) as usize);
            let data = self.read_block(&path, offset, want)?;
            buf[..data.len()].copy_from_slice(&data);
            return Ok(data.len());
        }
        let start = offset - offset % io as u64;
        let hit = self.blocks.iter().position(|b| b.ino == ino && b.start == start);
        let i = match hit {
            Some(i) => i,
            None => {
                let data = self.read_block(&path, start, io)?;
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
            return Ok(0);
        }
        let n = buf.len().min(b.data.len() - from);
        buf[..n].copy_from_slice(&b.data[from..from + n]);
        Ok(n)
    }

    fn write(&mut self, ino: Ino, offset: u64, data: &[u8]) -> Result<usize, Error> {
        if self.read_only {
            return Err(Error::ReadOnly);
        }
        let path = self.path(ino)?;
        self.drop_blocks(ino);
        let mut done = 0;
        while done < data.len() {
            let off = offset + done as u64;
            let n = self.run(|b, w| b.write(&path, off, &data[done..], w))?;
            if n == 0 {
                return Err(Error::NoSpace);
            }
            done += n;
        }
        if let Some((a, at)) = self.attrs.get_mut(&ino) {
            a.size = a.size.max(offset + done as u64);
            a.mtime = super::sys::unix_time();
            *at = timer::now();
        }
        self.drop_blocks(ino);
        Ok(done)
    }

    fn truncate(&mut self, ino: Ino, size: u64) -> Result<(), Error> {
        if self.read_only {
            return Err(Error::ReadOnly);
        }
        let path = self.path(ino)?;
        self.drop_blocks(ino);
        self.run(|b, w| b.truncate(&path, size, w))?;
        if let Some((a, _)) = self.attrs.get_mut(&ino) {
            a.size = size;
        }
        Ok(())
    }

    fn create(&mut self, dir: Ino, name: &str, is_dir: bool) -> Result<Ino, Error> {
        self.create_node(dir, name, if is_dir { S_IFDIR | 0o755 } else { S_IFREG | 0o644 }, self.owner.0, self.owner.1)
    }

    fn create_node(&mut self, dir: Ino, name: &str, mode: u32, _uid: u32, _gid: u32) -> Result<Ino, Error> {
        if self.read_only {
            return Err(Error::ReadOnly);
        }
        let is_dir = match mode & S_IFMT {
            S_IFDIR => true,
            S_IFREG | 0 => false,
            _ => return Err(Error::Unsupported),
        };
        let dpath = self.path(dir)?;
        let path = join(&dpath, name);
        let a = self.run(|b, w| b.create(&path, is_dir, mode & 0o7777, w))?;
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

    fn remove(&mut self, dir: Ino, name: &str) -> Result<(), Error> {
        if self.read_only {
            return Err(Error::ReadOnly);
        }
        let path = join(&self.path(dir)?, name);
        let ino = self.lookup(dir, name)?;
        let is_dir = self.attr(ino)?.dir;
        self.b.forget(&path);
        self.run(|b, w| b.remove(&path, is_dir, w))?;
        self.dirs.remove(&dir);
        self.forget_tree(&path);
        Ok(())
    }

    fn rename(&mut self, dir: Ino, name: &str, to_dir: Ino, to_name: &str) -> Result<(), Error> {
        if self.read_only {
            return Err(Error::ReadOnly);
        }
        let from = join(&self.path(dir)?, name);
        let to = join(&self.path(to_dir)?, to_name);
        if from == to {
            return Ok(());
        }
        self.run(|b, w| b.rename(&from, &to, w))?;
        self.b.moved(&from, &to);
        self.moved(&from, &to);
        self.dirs.remove(&dir);
        self.dirs.remove(&to_dir);
        Ok(())
    }

    fn set_mtime(&mut self, ino: Ino, secs: u64) -> Result<(), Error> {
        let path = self.path(ino)?;
        self.run(|b, w| b.set_mtime(&path, secs, w))?;
        self.attrs.remove(&ino);
        Ok(())
    }

    fn set_mode(&mut self, ino: Ino, mode: u32) -> Result<(), Error> {
        let path = self.path(ino)?;
        self.run(|b, w| b.set_mode(&path, mode, w))?;
        self.attrs.remove(&ino);
        Ok(())
    }

    fn set_owner(&mut self, ino: Ino, uid: u32, gid: u32) -> Result<(), Error> {
        let path = self.path(ino)?;
        self.run(|b, w| b.set_owner(&path, uid, gid, w))?;
        self.attrs.remove(&ino);
        Ok(())
    }

    fn symlink(&mut self, dir: Ino, name: &str, target: &str, _uid: u32, _gid: u32) -> Result<Ino, Error> {
        let path = join(&self.path(dir)?, name);
        self.run(|b, w| b.symlink(&path, target, w))?;
        self.dirs.remove(&dir);
        Ok(self.ino_of(&path))
    }

    fn readlink(&mut self, ino: Ino) -> Result<String, Error> {
        let path = self.path(ino)?;
        self.run(|b, w| b.readlink(&path, w))
    }

    fn link(&mut self, ino: Ino, dir: Ino, name: &str) -> Result<(), Error> {
        let path = self.path(ino)?;
        let to = join(&self.path(dir)?, name);
        self.run(|b, w| b.link(&path, &to, w))?;
        self.dirs.remove(&dir);
        Ok(())
    }

    fn usage(&mut self) -> Result<(u64, u64), Error> {
        if let Some((u, at)) = self.usage
            && (Self::fresh(at, USAGE_TTL_US) || !matches!(self.link, Link::Up))
        {
            return Ok((u.0, u.0.saturating_sub(u.1)));
        }
        if !matches!(self.link, Link::Up) {
            return Ok((0, 0));
        }
        let (total, free) = self.run(|b, w| b.usage(w))?;
        self.usage = Some(((total, free), timer::now()));
        Ok((total, total.saturating_sub(free)))
    }

    fn sync(&mut self) -> Result<(), Error> {
        if !matches!(self.link, Link::Up) {
            return Ok(());
        }
        let mut w = super::quiet;
        match self.b.flush(&mut w) {
            Err(e) if e.dropped() => {
                self.go_down(&e);
                Ok(())
            }
            r => r.map_err(|e| error(&e)),
        }
    }

    fn background(&mut self, _budget_us: u64) -> bool {
        let now = timer::now();
        if matches!(self.link, Link::Up) {
            let mut w = super::quiet;
            let mut r = self.b.idle(&mut w);
            if r.is_ok() && now.saturating_sub(self.last_io) > timer::us_to_ticks(KEEPALIVE_US) {
                self.last_io = now;
                r = self.b.keepalive(&mut w);
            }
            if let Err(e) = r
                && e.dropped()
            {
                self.go_down(&e);
            }
            return false;
        }
        let state = match &self.link {
            Link::Down { pending: Some((tcp, started)), .. } => Some((tcp.state(), *started)),
            _ => None,
        };
        match state {
            Some((Ok(net::TcpState::Established), _)) => {
                let tcp = match &mut self.link {
                    Link::Down { pending, .. } => pending.take().map(|p| p.0),
                    Link::Up => None,
                };
                let Some(tcp) = tcp else { return false };
                let mut w = super::quiet_until(timer::deadline_us(super::CONNECT_US));
                match self.b.reconnect(Box::new(TcpLink::new(tcp)), &mut w) {
                    Ok(()) => self.came_back(),
                    Err(_) => {
                        self.b.drop_link();
                        self.later(now);
                    }
                }
                false
            }
            Some((Ok(net::TcpState::SynSent), started)) if now.saturating_sub(started) < timer::us_to_ticks(PENDING_US) => true,
            Some(_) => {
                if let Link::Down { pending, .. } = &mut self.link {
                    *pending = None;
                }
                self.later(now);
                false
            }
            None => {
                let due = matches!(self.link, Link::Down { next, .. } if now >= next);
                if !due {
                    return false;
                }
                let (ip, port) = self.b.endpoint();
                match net::Tcp::start(ip, port) {
                    Ok(t) => {
                        if let Link::Down { pending, .. } = &mut self.link {
                            *pending = Some((t, now));
                        }
                        true
                    }
                    Err(_) => {
                        self.later(now);
                        false
                    }
                }
            }
        }
    }

    fn health(&self) -> Option<String> {
        match self.link {
            Link::Up => None,
            Link::Down { .. } => Some(String::from("Server connection interrupted; reconnecting")),
        }
    }

}
