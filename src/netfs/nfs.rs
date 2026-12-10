use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;

use super::link::{Fail, Link, Wait};
use super::rpc::{Cred, Dec, Rpc, Xdr};

pub const MOUNT_PROG: u32 = 100005;
pub const NFS_PROG: u32 = 100003;
pub const STALE: u32 = 70;
pub const BADHANDLE: u32 = 10001;
const NOTSUPP: u32 = 10004;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Attr {
    pub kind: u32,
    pub mode: u32,
    pub nlink: u32,
    pub uid: u32,
    pub gid: u32,
    pub size: u64,
    pub used: u64,
    pub fileid: u64,
    pub atime: u64,
    pub mtime: u64,
    pub ctime: u64,
    pub mtime_ns: u32,
}

impl Attr {
    pub fn dir(&self) -> bool {
        self.kind == 2
    }

    pub fn link(&self) -> bool {
        self.kind == 5
    }
}

#[derive(Clone, Default)]
pub struct Set {
    pub mode: Option<u32>,
    pub uid: Option<u32>,
    pub gid: Option<u32>,
    pub size: Option<u64>,
    pub mtime: Option<u64>,
}

impl Set {
    fn encode(&self, x: &mut Xdr) {
        for v in [self.mode, self.uid, self.gid] {
            match v {
                Some(v) => x.bool(true).u32(v),
                None => x.bool(false),
            };
        }
        match self.size {
            Some(s) => x.bool(true).u64(s),
            None => x.bool(false),
        };
        x.u32(0);
        match self.mtime {
            Some(t) => x.u32(2).u32(t as u32).u32(0),
            None => x.u32(0),
        };
    }
}

pub struct Entry {
    pub name: String,
    pub attr: Option<Attr>,
    pub fh: Option<Vec<u8>>,
}

fn attr(d: &mut Dec) -> Result<Attr, Fail> {
    let kind = d.u32()?;
    let mode = d.u32()?;
    let nlink = d.u32()?;
    let uid = d.u32()?;
    let gid = d.u32()?;
    let size = d.u64()?;
    let used = d.u64()?;
    d.skip(8)?;
    let _fsid = d.u64()?;
    let fileid = d.u64()?;
    let atime = d.u32()? as u64;
    d.u32()?;
    let mtime = d.u32()? as u64;
    let mtime_ns = d.u32()?;
    let ctime = d.u32()? as u64;
    d.u32()?;
    Ok(Attr { kind, mode, nlink, uid, gid, size, used, fileid, atime, mtime, ctime, mtime_ns })
}

fn post_attr(d: &mut Dec) -> Result<Option<Attr>, Fail> {
    if d.bool()? { Ok(Some(attr(d)?)) } else { Ok(None) }
}

fn wcc(d: &mut Dec) -> Result<Option<Attr>, Fail> {
    if d.bool()? {
        d.skip(24)?;
    }
    post_attr(d)
}

fn post_fh(d: &mut Dec) -> Result<Option<Vec<u8>>, Fail> {
    if d.bool()? { Ok(Some(d.opaque()?.to_vec())) } else { Ok(None) }
}

fn status(d: &mut Dec) -> Result<u32, Fail> {
    d.u32()
}

pub struct Mount {
    rpc: Rpc,
}

impl Mount {
    pub fn new(link: Box<dyn Link>, cred: Cred) -> Self {
        Mount { rpc: Rpc::new(link, MOUNT_PROG, 3, cred) }
    }

    pub fn mnt(&mut self, path: &str, w: Wait) -> Result<Vec<u8>, Fail> {
        let mut a = Xdr::new();
        a.string(path);
        let body = self.rpc.call(1, &a.0, w)?;
        let mut d = Dec::new(&body);
        match d.u32()? {
            0 => Ok(d.opaque()?.to_vec()),
            s => Err(Fail::Mount(s)),
        }
    }

    pub fn umnt(&mut self, path: &str, w: Wait) -> Result<(), Fail> {
        let mut a = Xdr::new();
        a.string(path);
        self.rpc.call(3, &a.0, w).map(|_| ())
    }

    pub fn exports(&mut self, w: Wait) -> Result<Vec<(String, Vec<String>)>, Fail> {
        let body = self.rpc.call(5, &[], w)?;
        let mut d = Dec::new(&body);
        let mut out = Vec::new();
        while d.bool()? {
            let dir = d.string()?;
            let mut groups = Vec::new();
            while d.bool()? {
                groups.push(d.string()?);
            }
            out.push((dir, groups));
            if out.len() > 4096 {
                break;
            }
        }
        Ok(out)
    }
}

pub struct Nfs {
    rpc: Rpc,
    pub rtmax: u32,
    pub wtmax: u32,
    pub dtpref: u32,
    plus: bool,
}

fn dirop(x: &mut Xdr, dir: &[u8], name: &str) {
    x.opaque(dir).string(name);
}

impl Nfs {
    pub fn new(link: Box<dyn Link>, cred: Cred) -> Self {
        Nfs { rpc: Rpc::new(link, NFS_PROG, 3, cred), rtmax: 32768, wtmax: 32768, dtpref: 8192, plus: true }
    }

    fn call(&mut self, p: u32, x: &Xdr, w: Wait) -> Result<Vec<u8>, Fail> {
        self.rpc.call(p, &x.0, w)
    }

    pub fn null(&mut self, w: Wait) -> Result<(), Fail> {
        self.call(0, &Xdr::new(), w).map(|_| ())
    }

    pub fn fsinfo(&mut self, fh: &[u8], w: Wait) -> Result<(), Fail> {
        let mut x = Xdr::new();
        x.opaque(fh);
        let b = self.call(19, &x, w)?;
        let mut d = Dec::new(&b);
        let s = status(&mut d)?;
        post_attr(&mut d)?;
        if s != 0 {
            return Err(Fail::Nfs(s));
        }
        let rtmax = d.u32()?;
        d.u32()?;
        d.u32()?;
        let wtmax = d.u32()?;
        d.u32()?;
        d.u32()?;
        let dtpref = d.u32()?;
        let cap = super::smb::IO_MAX;
        self.rtmax = rtmax.clamp(4096, cap);
        self.wtmax = wtmax.clamp(4096, cap);
        self.dtpref = dtpref.clamp(1024, 65536);
        Ok(())
    }

    pub fn getattr(&mut self, fh: &[u8], w: Wait) -> Result<Attr, Fail> {
        let mut x = Xdr::new();
        x.opaque(fh);
        let b = self.call(1, &x, w)?;
        let mut d = Dec::new(&b);
        match status(&mut d)? {
            0 => attr(&mut d),
            s => Err(Fail::Nfs(s)),
        }
    }

    pub fn setattr(&mut self, fh: &[u8], set: &Set, w: Wait) -> Result<Option<Attr>, Fail> {
        let mut x = Xdr::new();
        x.opaque(fh);
        set.encode(&mut x);
        x.bool(false);
        let b = self.call(2, &x, w)?;
        let mut d = Dec::new(&b);
        let s = status(&mut d)?;
        let a = wcc(&mut d)?;
        if s != 0 { Err(Fail::Nfs(s)) } else { Ok(a) }
    }

    pub fn lookup(&mut self, dir: &[u8], name: &str, w: Wait) -> Result<(Vec<u8>, Option<Attr>), Fail> {
        let mut x = Xdr::new();
        dirop(&mut x, dir, name);
        let b = self.call(3, &x, w)?;
        let mut d = Dec::new(&b);
        match status(&mut d)? {
            0 => {
                let fh = d.opaque()?.to_vec();
                Ok((fh, post_attr(&mut d)?))
            }
            s => Err(Fail::Nfs(s)),
        }
    }

    pub fn readlink(&mut self, fh: &[u8], w: Wait) -> Result<String, Fail> {
        let mut x = Xdr::new();
        x.opaque(fh);
        let b = self.call(5, &x, w)?;
        let mut d = Dec::new(&b);
        let s = status(&mut d)?;
        post_attr(&mut d)?;
        if s != 0 {
            return Err(Fail::Nfs(s));
        }
        d.string()
    }

    pub fn read(&mut self, fh: &[u8], off: u64, count: u32, w: Wait) -> Result<(Vec<u8>, bool, Option<Attr>), Fail> {
        let mut x = Xdr::new();
        x.opaque(fh).u64(off).u32(count.min(self.rtmax));
        let b = self.call(6, &x, w)?;
        let mut d = Dec::new(&b);
        let s = status(&mut d)?;
        let a = post_attr(&mut d)?;
        if s != 0 {
            return Err(Fail::Nfs(s));
        }
        let _count = d.u32()?;
        let eof = d.bool()?;
        let data = d.opaque()?.to_vec();
        Ok((data, eof, a))
    }

    pub fn write(&mut self, fh: &[u8], off: u64, data: &[u8], w: Wait) -> Result<(u32, Option<Attr>), Fail> {
        let n = data.len().min(self.wtmax as usize);
        let mut x = Xdr::new();
        x.opaque(fh).u64(off).u32(n as u32).u32(2).opaque(&data[..n]);
        let b = self.call(7, &x, w)?;
        let mut d = Dec::new(&b);
        let s = status(&mut d)?;
        let a = wcc(&mut d)?;
        if s != 0 {
            return Err(Fail::Nfs(s));
        }
        Ok((d.u32()?, a))
    }

    fn made(&mut self, b: &[u8], dir: &[u8], name: &str, w: Wait) -> Result<(Vec<u8>, Option<Attr>), Fail> {
        let mut d = Dec::new(b);
        let s = status(&mut d)?;
        if s != 0 {
            return Err(Fail::Nfs(s));
        }
        let fh = post_fh(&mut d)?;
        let a = post_attr(&mut d)?;
        match fh {
            Some(fh) => Ok((fh, a)),
            None => self.lookup(dir, name, w),
        }
    }

    pub fn create(&mut self, dir: &[u8], name: &str, mode: u32, w: Wait) -> Result<(Vec<u8>, Option<Attr>), Fail> {
        let mut x = Xdr::new();
        dirop(&mut x, dir, name);
        x.u32(1);
        Set { mode: Some(mode), ..Set::default() }.encode(&mut x);
        let b = self.call(8, &x, w)?;
        self.made(&b, dir, name, w)
    }

    pub fn mkdir(&mut self, dir: &[u8], name: &str, mode: u32, w: Wait) -> Result<(Vec<u8>, Option<Attr>), Fail> {
        let mut x = Xdr::new();
        dirop(&mut x, dir, name);
        Set { mode: Some(mode), ..Set::default() }.encode(&mut x);
        let b = self.call(9, &x, w)?;
        self.made(&b, dir, name, w)
    }

    pub fn symlink(&mut self, dir: &[u8], name: &str, target: &str, w: Wait) -> Result<(Vec<u8>, Option<Attr>), Fail> {
        let mut x = Xdr::new();
        dirop(&mut x, dir, name);
        Set { mode: Some(0o777), ..Set::default() }.encode(&mut x);
        x.string(target);
        let b = self.call(10, &x, w)?;
        self.made(&b, dir, name, w)
    }

    fn simple(&mut self, p: u32, x: &Xdr, w: Wait) -> Result<(), Fail> {
        let b = self.call(p, x, w)?;
        match Dec::new(&b).u32()? {
            0 => Ok(()),
            s => Err(Fail::Nfs(s)),
        }
    }

    pub fn remove(&mut self, dir: &[u8], name: &str, w: Wait) -> Result<(), Fail> {
        let mut x = Xdr::new();
        dirop(&mut x, dir, name);
        self.simple(12, &x, w)
    }

    pub fn rmdir(&mut self, dir: &[u8], name: &str, w: Wait) -> Result<(), Fail> {
        let mut x = Xdr::new();
        dirop(&mut x, dir, name);
        self.simple(13, &x, w)
    }

    pub fn rename(&mut self, from: &[u8], name: &str, to: &[u8], to_name: &str, w: Wait) -> Result<(), Fail> {
        let mut x = Xdr::new();
        dirop(&mut x, from, name);
        dirop(&mut x, to, to_name);
        self.simple(14, &x, w)
    }

    pub fn link(&mut self, fh: &[u8], dir: &[u8], name: &str, w: Wait) -> Result<(), Fail> {
        let mut x = Xdr::new();
        x.opaque(fh);
        dirop(&mut x, dir, name);
        self.simple(15, &x, w)
    }

    pub fn list(&mut self, dir: &[u8], w: Wait) -> Result<Vec<Entry>, Fail> {
        let mut out = Vec::new();
        let mut cookie = 0u64;
        let mut verf = [0u8; 8];
        loop {
            let mut x = Xdr::new();
            x.opaque(dir).u64(cookie).fixed(&verf);
            let plus = self.plus;
            if plus {
                x.u32(self.dtpref).u32(self.dtpref.max(32768) * 2);
            } else {
                x.u32(self.dtpref.max(8192));
            }
            let b = self.call(if plus { 17 } else { 16 }, &x, w)?;
            let mut d = Dec::new(&b);
            let s = status(&mut d)?;
            post_attr(&mut d)?;
            if s == NOTSUPP && plus {
                self.plus = false;
                continue;
            }
            if s != 0 {
                return Err(Fail::Nfs(s));
            }
            verf.copy_from_slice(d.fixed(8)?);
            let mut any = false;
            while d.bool()? {
                any = true;
                d.u64()?;
                let name = d.string()?;
                cookie = d.u64()?;
                let (attr, fh) = if plus { (post_attr(&mut d)?, post_fh(&mut d)?) } else { (None, None) };
                if name != "." && name != ".." {
                    out.push(Entry { name, attr, fh });
                }
            }
            if d.bool()? || !any {
                return Ok(out);
            }
            if out.len() > 1 << 20 {
                return Err(Fail::Rpc("folder too large"));
            }
        }
    }

    pub fn fsstat(&mut self, fh: &[u8], w: Wait) -> Result<(u64, u64), Fail> {
        let mut x = Xdr::new();
        x.opaque(fh);
        let b = self.call(18, &x, w)?;
        let mut d = Dec::new(&b);
        let s = status(&mut d)?;
        post_attr(&mut d)?;
        if s != 0 {
            return Err(Fail::Nfs(s));
        }
        let total = d.u64()?;
        let _free = d.u64()?;
        let avail = d.u64()?;
        Ok((total, avail))
    }
}
