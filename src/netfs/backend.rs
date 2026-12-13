use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use super::link::{Fail, Link, Wait};
use super::nfs::{self, Nfs, Set};
use super::ntlm::Login;
use super::rpc::Cred;
use super::smb::{self, Fid, Smb, Tree};
use crate::net::Ip;
use crate::timer;

const HANDLES: usize = 8;
const IDLE_US: u64 = 5_000_000;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Attr {
    pub dir: bool,
    pub link: bool,
    pub size: u64,
    pub mtime: u64,
    pub mtime_ns: u32,
    pub ctime: u64,
    pub atime: u64,
    pub mode: Option<u32>,
    pub uid: u32,
    pub gid: u32,
    pub nlink: u32,
    pub fileid: u64,
    pub read_only: bool,
}

pub trait Backend: Send {
    fn stat(&mut self, path: &str, w: Wait) -> Result<Attr, Fail>;
    fn list(&mut self, path: &str, w: Wait) -> Result<Vec<(String, Option<Attr>)>, Fail>;
    fn read(&mut self, path: &str, off: u64, len: usize, w: Wait) -> Result<Vec<u8>, Fail>;
    fn read_many(&mut self, path: &str, off: u64, len: usize, w: Wait) -> Result<Vec<u8>, Fail> {
        let mut data = Vec::new();
        data.try_reserve(len).map_err(|_| Fail::Proto("a reply is too big for memory"))?;
        while data.len() < len {
            let chunk = self.read(path, off + data.len() as u64, len - data.len(), w)?;
            if chunk.is_empty() {
                break;
            }
            data.extend_from_slice(&chunk);
        }
        Ok(data)
    }
    fn write(&mut self, path: &str, off: u64, data: &[u8], w: Wait) -> Result<usize, Fail>;
    fn truncate(&mut self, path: &str, size: u64, w: Wait) -> Result<(), Fail>;
    fn create(&mut self, path: &str, dir: bool, mode: u32, w: Wait) -> Result<Option<Attr>, Fail>;
    fn remove(&mut self, path: &str, dir: bool, w: Wait) -> Result<(), Fail>;
    fn rename(&mut self, from: &str, to: &str, w: Wait) -> Result<(), Fail>;
    fn set_mtime(&mut self, path: &str, secs: u64, w: Wait) -> Result<(), Fail>;
    fn set_mode(&mut self, _path: &str, _mode: u32, _w: Wait) -> Result<(), Fail> {
        Err(Fail::Unsupported)
    }
    fn set_owner(&mut self, _path: &str, _uid: u32, _gid: u32, _w: Wait) -> Result<(), Fail> {
        Err(Fail::Unsupported)
    }
    fn symlink(&mut self, _path: &str, _target: &str, _w: Wait) -> Result<(), Fail> {
        Err(Fail::Unsupported)
    }
    fn readlink(&mut self, _path: &str, _w: Wait) -> Result<String, Fail> {
        Err(Fail::Unsupported)
    }
    fn link(&mut self, _path: &str, _to: &str, _w: Wait) -> Result<(), Fail> {
        Err(Fail::Unsupported)
    }
    fn usage(&mut self, w: Wait) -> Result<(u64, u64), Fail>;
    fn flush(&mut self, w: Wait) -> Result<(), Fail>;
    fn idle(&mut self, _w: Wait) -> Result<(), Fail> {
        Ok(())
    }
    fn keepalive(&mut self, w: Wait) -> Result<(), Fail>;
    fn forget(&mut self, path: &str);
    fn moved(&mut self, from: &str, to: &str);
    fn drop_link(&mut self);
    fn linked(&self) -> bool;
    fn twin(&self) -> Option<Box<dyn Backend>> {
        None
    }
    fn endpoint(&self) -> (Ip, u16);
    fn reconnect(&mut self, link: Box<dyn Link>, w: Wait) -> Result<(), Fail>;
    fn close(&mut self, w: Wait);
    fn io_size(&self) -> usize;
    fn describe(&self) -> String;
}

pub fn join(dir: &str, name: &str) -> String {
    if dir.is_empty() { name.to_string() } else { alloc::format!("{dir}/{name}") }
}

pub fn parent(path: &str) -> (&str, &str) {
    match path.rfind('/') {
        Some(i) => (&path[..i], &path[i + 1..]),
        None => ("", path),
    }
}

pub fn under(path: &str, top: &str) -> bool {
    top.is_empty() || path == top || (path.len() > top.len() && path.starts_with(top) && path.as_bytes()[top.len()] == b'/')
}

struct Handle {
    path: String,
    fid: Fid,
    write: bool,
    used: u64,
}

pub struct SmbBack {
    smb: Option<Smb>,
    tree: Tree,
    server: String,
    share: String,
    login: Login,
    max: u16,
    ip: Ip,
    port: u16,
    handles: Vec<Handle>,
}

fn smb_attr(i: &smb::Info) -> Attr {
    Attr {
        dir: i.dir,
        size: if i.dir { 0 } else { i.size },
        mtime: smb::filetime_to_unix(i.mtime),
        mtime_ns: ((i.mtime % 10_000_000) * 100) as u32,
        ctime: smb::filetime_to_unix(i.ctime),
        atime: smb::filetime_to_unix(i.mtime),
        nlink: 1,
        read_only: !i.dir && i.attrs & smb::ATTR_READONLY != 0,
        ..Attr::default()
    }
}

const READ_ATTR: u32 = smb::READ_ATTRIBUTES | smb::SYNCHRONIZE;

impl SmbBack {
    #[allow(clippy::too_many_arguments)]
    pub fn open(link: Box<dyn Link>, ip: Ip, port: u16, server: &str, share: &str, login: Login, max: u16, w: Wait) -> Result<Self, Fail> {
        let mut s = Smb::connect(link, server, &login, max, w)?;
        let tree = s.tree(share, w)?;
        if tree.kind != 1 {
            return Err(Fail::Status(0xC000_00CC));
        }
        Ok(SmbBack { smb: Some(s), tree, server: server.to_string(), share: share.to_string(), login, max, ip, port, handles: Vec::new() })
    }

    fn s(&mut self) -> Result<&mut Smb, Fail> {
        self.smb.as_mut().ok_or(Fail::Lost)
    }

    fn handle(&mut self, path: &str, write: bool, w: Wait) -> Result<Fid, Fail> {
        let now = timer::now();
        if let Some(h) = self.handles.iter_mut().find(|h| h.path == path && (h.write || !write)) {
            h.used = now;
            return Ok(h.fid);
        }
        if let Some(i) = self.handles.iter().position(|h| h.path == path) {
            let h = self.handles.remove(i);
            let t = self.tree;
            let _ = self.s()?.close(&t, &h.fid, w);
        }
        let access = smb::READ_DATA | READ_ATTR | if write { smb::WRITE_DATA | smb::APPEND_DATA | smb::WRITE_ATTRIBUTES } else { 0 };
        let t = self.tree;
        let (fid, _) = self.s()?.create(&t, path, access, 0, smb::SHARE_ALL, smb::OPEN, smb::NON_DIRECTORY_FILE, w)?;
        self.keep(path, fid, write, w);
        Ok(fid)
    }

    fn keep(&mut self, path: &str, fid: Fid, write: bool, w: Wait) {
        if self.handles.len() >= HANDLES
            && let Some(i) = self.handles.iter().enumerate().min_by_key(|(_, h)| h.used).map(|(i, _)| i)
        {
            let h = self.handles.remove(i);
            let t = self.tree;
            if let Ok(s) = self.s() {
                let _ = s.close(&t, &h.fid, w);
            }
        }
        self.handles.push(Handle { path: path.to_string(), fid, write, used: timer::now() });
    }

    fn release(&mut self, path: &str, w: Wait) {
        let t = self.tree;
        let mut i = 0;
        while i < self.handles.len() {
            if under(&self.handles[i].path, path) {
                let h = self.handles.remove(i);
                if let Some(s) = self.smb.as_mut() {
                    let _ = s.close(&t, &h.fid, w);
                }
            } else {
                i += 1;
            }
        }
    }

    fn once<R>(&mut self, path: &str, access: u32, options: u32, w: Wait, f: impl FnOnce(&mut Smb, &Tree, &Fid, Wait) -> Result<R, Fail>) -> Result<R, Fail> {
        let t = self.tree;
        let s = self.s()?;
        let (fid, _) = s.create(&t, path, access, 0, smb::SHARE_ALL, smb::OPEN, options, w)?;
        let r = f(s, &t, &fid, w);
        let c = s.close(&t, &fid, w);
        let r = r?;
        c?;
        Ok(r)
    }
}

impl Backend for SmbBack {
    fn stat(&mut self, path: &str, w: Wait) -> Result<Attr, Fail> {
        let t = self.tree;
        let s = self.s()?;
        let (fid, info) = s.create(&t, path, READ_ATTR, 0, smb::SHARE_ALL, smb::OPEN, 0, w)?;
        s.close(&t, &fid, w)?;
        Ok(smb_attr(&info))
    }

    fn list(&mut self, path: &str, w: Wait) -> Result<Vec<(String, Option<Attr>)>, Fail> {
        let list = self.once(path, smb::READ_DATA | READ_ATTR, smb::DIRECTORY_FILE, w, |s, t, f, w| s.list(t, f, w))?;
        Ok(list.into_iter().map(|e| (e.name, Some(smb_attr(&e.info)))).collect())
    }

    fn read(&mut self, path: &str, off: u64, len: usize, w: Wait) -> Result<Vec<u8>, Fail> {
        let fid = self.handle(path, false, w)?;
        let t = self.tree;
        self.s()?.read(&t, &fid, off, len.min(u32::MAX as usize) as u32, w)
    }

    fn read_many(&mut self, path: &str, off: u64, len: usize, w: Wait) -> Result<Vec<u8>, Fail> {
        let fid = self.handle(path, false, w)?;
        let t = self.tree;
        self.s()?.read_many(&t, &fid, off, len, w)
    }

    fn write(&mut self, path: &str, off: u64, data: &[u8], w: Wait) -> Result<usize, Fail> {
        let fid = self.handle(path, true, w)?;
        let t = self.tree;
        Ok(self.s()?.write(&t, &fid, off, data, w)? as usize)
    }

    fn truncate(&mut self, path: &str, size: u64, w: Wait) -> Result<(), Fail> {
        let fid = self.handle(path, true, w)?;
        let t = self.tree;
        self.s()?.set_size(&t, &fid, size, w)
    }

    fn create(&mut self, path: &str, dir: bool, _mode: u32, w: Wait) -> Result<Option<Attr>, Fail> {
        let t = self.tree;
        if dir {
            let s = self.s()?;
            let (fid, info) = s.create(&t, path, READ_ATTR, smb::ATTR_DIRECTORY, smb::SHARE_ALL, smb::CREATE_NEW, smb::DIRECTORY_FILE, w)?;
            s.close(&t, &fid, w)?;
            return Ok(Some(smb_attr(&info)));
        }
        let access = smb::READ_DATA | smb::WRITE_DATA | smb::APPEND_DATA | READ_ATTR | smb::WRITE_ATTRIBUTES;
        let (fid, info) = self.s()?.create(&t, path, access, smb::ATTR_NORMAL, smb::SHARE_ALL, smb::CREATE_NEW, smb::NON_DIRECTORY_FILE, w)?;
        self.keep(path, fid, true, w);
        Ok(Some(smb_attr(&info)))
    }

    fn remove(&mut self, path: &str, dir: bool, w: Wait) -> Result<(), Fail> {
        self.release(path, w);
        let options = if dir { smb::DIRECTORY_FILE } else { smb::NON_DIRECTORY_FILE };
        self.once(path, smb::DELETE | READ_ATTR, options, w, |s, t, f, w| s.set(t, f, 13, &[1], w))
    }

    fn rename(&mut self, from: &str, to: &str, w: Wait) -> Result<(), Fail> {
        self.release(from, w);
        self.release(to, w);
        let to = to.to_string();
        self.once(from, smb::DELETE | READ_ATTR, 0, w, |s, t, f, w| s.rename(t, f, &to, true, w))
    }

    fn set_mtime(&mut self, path: &str, secs: u64, w: Wait) -> Result<(), Fail> {
        self.release(path, w);
        self.once(path, READ_ATTR | smb::WRITE_ATTRIBUTES, 0, w, |s, t, f, w| s.set_times(t, f, smb::unix_to_filetime(secs), w))
    }

    fn usage(&mut self, w: Wait) -> Result<(u64, u64), Fail> {
        self.once("", READ_ATTR, smb::DIRECTORY_FILE, w, |s, t, f, w| s.space(t, f, w))
    }

    fn flush(&mut self, w: Wait) -> Result<(), Fail> {
        self.release("", w);
        Ok(())
    }

    fn idle(&mut self, w: Wait) -> Result<(), Fail> {
        let now = timer::now();
        let gap = timer::us_to_ticks(IDLE_US);
        let t = self.tree;
        let mut i = 0;
        while i < self.handles.len() {
            if now.saturating_sub(self.handles[i].used) > gap {
                let h = self.handles.remove(i);
                self.s()?.close(&t, &h.fid, w)?;
            } else {
                i += 1;
            }
        }
        Ok(())
    }

    fn keepalive(&mut self, w: Wait) -> Result<(), Fail> {
        self.s()?.echo(w)
    }

    fn forget(&mut self, path: &str) {
        self.handles.retain(|h| !under(&h.path, path));
    }

    fn moved(&mut self, from: &str, _to: &str) {
        self.forget(from);
    }

    fn drop_link(&mut self) {
        self.smb = None;
        self.handles.clear();
    }

    fn linked(&self) -> bool {
        self.smb.is_some()
    }

    fn twin(&self) -> Option<Box<dyn Backend>> {
        Some(Box::new(SmbBack {
            smb: None,
            tree: self.tree,
            server: self.server.clone(),
            share: self.share.clone(),
            login: self.login.clone(),
            max: self.max,
            ip: self.ip,
            port: self.port,
            handles: Vec::new(),
        }))
    }

    fn endpoint(&self) -> (Ip, u16) {
        (self.ip, self.port)
    }

    fn reconnect(&mut self, link: Box<dyn Link>, w: Wait) -> Result<(), Fail> {
        self.drop_link();
        let mut s = Smb::connect(link, &self.server, &self.login, self.max, w)?;
        self.tree = s.tree(&self.share, w)?;
        self.smb = Some(s);
        Ok(())
    }

    fn close(&mut self, w: Wait) {
        self.release("", w);
        let t = self.tree;
        if let Some(s) = self.smb.as_mut() {
            let _ = s.untree(&t, w);
            let _ = s.logoff(w);
        }
        self.smb = None;
    }

    fn io_size(&self) -> usize {
        self.smb.as_ref().map_or(65536, |s| s.max_read.min(s.max_write).min(smb::IO_MAX) as usize)
    }

    fn describe(&self) -> String {
        match &self.smb {
            Some(s) => alloc::format!(
                "SMB {}{}{}{}",
                s.dialect_name(),
                if s.guest { ", guest" } else { "" },
                if s.signing { ", signed" } else { "" },
                if s.encrypted() || self.tree.encrypt { ", encrypted" } else { "" }
            ),
            None => String::from("SMB, not connected"),
        }
    }
}

pub struct NfsBack {
    nfs: Option<Nfs>,
    export: String,
    root: Vec<u8>,
    fhs: BTreeMap<String, Vec<u8>>,
    cred: Cred,
    ip: Ip,
    port: u16,
    mount_port: u16,
    reserved: bool,
}

fn nfs_attr(a: &nfs::Attr) -> Attr {
    Attr {
        dir: a.dir(),
        link: a.link(),
        size: a.size,
        mtime: a.mtime,
        mtime_ns: a.mtime_ns,
        ctime: a.ctime,
        atime: a.atime,
        mode: Some(a.mode & 0o7777),
        uid: a.uid,
        gid: a.gid,
        nlink: a.nlink,
        fileid: a.fileid,
        read_only: false,
    }
}

fn stale(e: &Fail) -> bool {
    matches!(e, Fail::Nfs(nfs::STALE) | Fail::Nfs(nfs::BADHANDLE))
}

impl NfsBack {
    #[allow(clippy::too_many_arguments)]
    pub fn open(link: Box<dyn Link>, root: Vec<u8>, export: &str, cred: Cred, ip: Ip, port: u16, mount_port: u16, reserved: bool, w: Wait) -> Result<Self, Fail> {
        let mut n = Nfs::new(link, cred.clone());
        n.fsinfo(&root, w)?;
        Ok(NfsBack { nfs: Some(n), export: export.to_string(), root, fhs: BTreeMap::new(), cred, ip, port, mount_port, reserved })
    }

    fn n(&mut self) -> Result<&mut Nfs, Fail> {
        self.nfs.as_mut().ok_or(Fail::Lost)
    }

    fn fh(&mut self, path: &str, w: Wait) -> Result<Vec<u8>, Fail> {
        if path.is_empty() {
            return Ok(self.root.clone());
        }
        if let Some(f) = self.fhs.get(path) {
            return Ok(f.clone());
        }
        let (dir, name) = parent(path);
        let d = self.fh(dir, w)?;
        let (f, _) = self.n()?.lookup(&d, name, w)?;
        if self.fhs.len() > 4096 {
            self.fhs.clear();
        }
        self.fhs.insert(path.to_string(), f.clone());
        Ok(f)
    }

    fn remount(&mut self, w: Wait) -> Result<(), Fail> {
        self.fhs.clear();
        let link = super::dial(self.ip, self.mount_port, self.reserved, w)?;
        let mut m = nfs::Mount::new(link, self.cred.clone());
        self.root = m.mnt(&self.export, w)?;
        Ok(())
    }

    fn retry<R>(&mut self, w: Wait, mut f: impl FnMut(&mut Self, Wait) -> Result<R, Fail>) -> Result<R, Fail> {
        match f(self, w) {
            Err(e) if stale(&e) => {
                self.fhs.clear();
                match f(self, w) {
                    Err(e) if stale(&e) => {
                        self.remount(w)?;
                        f(self, w)
                    }
                    r => r,
                }
            }
            r => r,
        }
    }
}

impl Backend for NfsBack {
    fn stat(&mut self, path: &str, w: Wait) -> Result<Attr, Fail> {
        self.retry(w, |b, w| {
            let f = b.fh(path, w)?;
            Ok(nfs_attr(&b.n()?.getattr(&f, w)?))
        })
    }

    fn list(&mut self, path: &str, w: Wait) -> Result<Vec<(String, Option<Attr>)>, Fail> {
        let entries = self.retry(w, |b, w| {
            let f = b.fh(path, w)?;
            b.n()?.list(&f, w)
        })?;
        let mut out = Vec::with_capacity(entries.len());
        for e in entries {
            let child = join(path, &e.name);
            if let Some(fh) = e.fh {
                self.fhs.insert(child, fh);
            }
            out.push((e.name, e.attr.as_ref().map(nfs_attr)));
        }
        Ok(out)
    }

    fn read(&mut self, path: &str, off: u64, len: usize, w: Wait) -> Result<Vec<u8>, Fail> {
        self.retry(w, |b, w| {
            let f = b.fh(path, w)?;
            Ok(b.n()?.read(&f, off, len.min(u32::MAX as usize) as u32, w)?.0)
        })
    }

    fn write(&mut self, path: &str, off: u64, data: &[u8], w: Wait) -> Result<usize, Fail> {
        self.retry(w, |b, w| {
            let f = b.fh(path, w)?;
            Ok(b.n()?.write(&f, off, data, w)?.0 as usize)
        })
    }

    fn truncate(&mut self, path: &str, size: u64, w: Wait) -> Result<(), Fail> {
        self.retry(w, |b, w| {
            let f = b.fh(path, w)?;
            b.n()?.setattr(&f, &Set { size: Some(size), ..Set::default() }, w).map(|_| ())
        })
    }

    fn create(&mut self, path: &str, dir: bool, mode: u32, w: Wait) -> Result<Option<Attr>, Fail> {
        let (d, name) = parent(path);
        let (fh, a) = self.retry(w, |b, w| {
            let df = b.fh(d, w)?;
            if dir { b.n()?.mkdir(&df, name, mode, w) } else { b.n()?.create(&df, name, mode, w) }
        })?;
        self.fhs.insert(path.to_string(), fh);
        Ok(a.as_ref().map(nfs_attr))
    }

    fn remove(&mut self, path: &str, dir: bool, w: Wait) -> Result<(), Fail> {
        let (d, name) = parent(path);
        self.retry(w, |b, w| {
            let df = b.fh(d, w)?;
            if dir { b.n()?.rmdir(&df, name, w) } else { b.n()?.remove(&df, name, w) }
        })?;
        self.forget(path);
        Ok(())
    }

    fn rename(&mut self, from: &str, to: &str, w: Wait) -> Result<(), Fail> {
        let (fd, fname) = parent(from);
        let (td, tname) = parent(to);
        self.retry(w, |b, w| {
            let a = b.fh(fd, w)?;
            let c = b.fh(td, w)?;
            b.n()?.rename(&a, fname, &c, tname, w)
        })?;
        self.moved(from, to);
        Ok(())
    }

    fn set_mtime(&mut self, path: &str, secs: u64, w: Wait) -> Result<(), Fail> {
        self.retry(w, |b, w| {
            let f = b.fh(path, w)?;
            b.n()?.setattr(&f, &Set { mtime: Some(secs), ..Set::default() }, w).map(|_| ())
        })
    }

    fn set_mode(&mut self, path: &str, mode: u32, w: Wait) -> Result<(), Fail> {
        self.retry(w, |b, w| {
            let f = b.fh(path, w)?;
            b.n()?.setattr(&f, &Set { mode: Some(mode & 0o7777), ..Set::default() }, w).map(|_| ())
        })
    }

    fn set_owner(&mut self, path: &str, uid: u32, gid: u32, w: Wait) -> Result<(), Fail> {
        self.retry(w, |b, w| {
            let f = b.fh(path, w)?;
            b.n()?.setattr(&f, &Set { uid: Some(uid), gid: Some(gid), ..Set::default() }, w).map(|_| ())
        })
    }

    fn symlink(&mut self, path: &str, target: &str, w: Wait) -> Result<(), Fail> {
        let (d, name) = parent(path);
        let (fh, _) = self.retry(w, |b, w| {
            let df = b.fh(d, w)?;
            b.n()?.symlink(&df, name, target, w)
        })?;
        self.fhs.insert(path.to_string(), fh);
        Ok(())
    }

    fn readlink(&mut self, path: &str, w: Wait) -> Result<String, Fail> {
        self.retry(w, |b, w| {
            let f = b.fh(path, w)?;
            b.n()?.readlink(&f, w)
        })
    }

    fn link(&mut self, path: &str, to: &str, w: Wait) -> Result<(), Fail> {
        let (d, name) = parent(to);
        self.retry(w, |b, w| {
            let f = b.fh(path, w)?;
            let df = b.fh(d, w)?;
            b.n()?.link(&f, &df, name, w)
        })
    }

    fn usage(&mut self, w: Wait) -> Result<(u64, u64), Fail> {
        self.retry(w, |b, w| {
            let r = b.root.clone();
            b.n()?.fsstat(&r, w)
        })
    }

    fn flush(&mut self, _w: Wait) -> Result<(), Fail> {
        Ok(())
    }

    fn keepalive(&mut self, w: Wait) -> Result<(), Fail> {
        self.n()?.null(w)
    }

    fn forget(&mut self, path: &str) {
        self.fhs.retain(|p, _| !under(p, path));
    }

    fn moved(&mut self, from: &str, to: &str) {
        let moved: Vec<(String, Vec<u8>)> = self.fhs.iter().filter(|(p, _)| under(p, from)).map(|(p, f)| (alloc::format!("{to}{}", &p[from.len()..]), f.clone())).collect();
        self.forget(from);
        self.forget(to);
        self.fhs.extend(moved);
    }

    fn drop_link(&mut self) {
        self.nfs = None;
    }

    fn linked(&self) -> bool {
        self.nfs.is_some()
    }

    fn twin(&self) -> Option<Box<dyn Backend>> {
        Some(Box::new(NfsBack {
            nfs: None,
            export: self.export.clone(),
            root: self.root.clone(),
            fhs: BTreeMap::new(),
            cred: self.cred.clone(),
            ip: self.ip,
            port: self.port,
            mount_port: self.mount_port,
            reserved: self.reserved,
        }))
    }

    fn endpoint(&self) -> (Ip, u16) {
        (self.ip, self.port)
    }

    fn reconnect(&mut self, link: Box<dyn Link>, w: Wait) -> Result<(), Fail> {
        self.nfs = None;
        let root = self.root.clone();
        let mut n = Nfs::new(link, self.cred.clone());
        match n.fsinfo(&root, w) {
            Err(e) if stale(&e) => {
                self.nfs = Some(n);
                self.remount(w)?;
                let r = self.root.clone();
                self.n()?.fsinfo(&r, w)
            }
            Err(e) => Err(e),
            Ok(()) => {
                self.nfs = Some(n);
                Ok(())
            }
        }
    }

    fn close(&mut self, w: Wait) {
        if self.nfs.take().is_some()
            && let Ok(link) = super::dial(self.ip, self.mount_port, self.reserved, w)
        {
            let _ = nfs::Mount::new(link, self.cred.clone()).umnt(&self.export, w);
        }
    }

    fn io_size(&self) -> usize {
        self.nfs.as_ref().map_or(32768, |n| n.rtmax.min(n.wtmax) as usize)
    }

    fn describe(&self) -> String {
        match &self.cred {
            Cred::Sys { uid, gid, .. } => alloc::format!("NFS 3 over TCP, AUTH_SYS uid {uid} gid {gid}"),
            Cred::None => String::from("NFS 3 over TCP"),
        }
    }
}
