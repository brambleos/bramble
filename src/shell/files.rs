use alloc::collections::VecDeque;
use alloc::format;
use alloc::rc::Rc;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::cell::RefCell;

use super::commands::{Ctx, Out};
use super::dev;
use crate::app::{PERM_ACCOUNTS, PERM_DRIVES, PERM_HOME, PERM_SEALED, PERM_SHELL, PERM_SYSTEM};
use crate::syscall::{self, EACCES, EBADF, EFAULT, EEXIST, EINVAL, EISDIR, ENOENT, ENOTDIR, EPERM};
use crate::task::Task;
use crate::notify;
use crate::vfs::{self, Error, Kind, Node, ROOT};

pub const FD_MAX: u64 = 1024;
pub const FD_HARD: u64 = 65536;
const AT_FDCWD: i64 = -100;
const AT_REMOVEDIR: u64 = 0x200;
const AT_EMPTY_PATH: u64 = 0x1000;
const AT_SYMLINK_NOFOLLOW: u64 = 0x100;
const STATX: u64 = 256;
const STATX_BASIC: u32 = 0x7ff;
const FALLOC_FL_KEEP_SIZE: u64 = 1;
const SYNC_FILE_RANGE_WRITE: u64 = 2;
const SYNC_FILE_RANGE_WAIT_AFTER: u64 = 4;
const SYNC_FILE_RANGE_ALL: u64 = 7;
pub const CLOSE_RANGE_UNSHARE: u64 = 2;
const CLOSE_RANGE_CLOEXEC: u64 = 4;
const ENODEV: i64 = -19;
const AT_SYMLINK_FOLLOW: u64 = 0x400;
/// The two sentinel tv_nsec values utimensat(2) understands.
const UTIME_NOW: u64 = 0x3fff_ffff;
const UTIME_OMIT: u64 = 0x3fff_fffe;
const O_NOFOLLOW: u64 = 0o100000;
const O_ACCMODE: u64 = 3;
const O_CREAT: u64 = 0o100;
const O_TRUNC: u64 = 0o1000;
const O_APPEND: u64 = 0o2000;
const O_DIRECTORY: u64 = 0o40000;
pub const S_IFMT: u64 = 0o170000;
const S_IFREG: u64 = 0o100000;
const S_IFIFO: u64 = 0o010000;
const S_IFSOCK: u64 = 0o140000;
pub const O_NONBLOCK: u64 = 0o4000;
pub const O_CLOEXEC: u64 = 0o2000000;
const SEEK_SET: u64 = 0;
const SEEK_CUR: u64 = 1;
const SEEK_END: u64 = 2;
const DT_FIFO: u8 = 1;
const DT_CHR: u8 = 2;
const DT_SOCK: u8 = 12;
const DT_DIR: u8 = 4;
const DT_REG: u8 = 8;
const DT_LNK: u8 = 10;
const READ_MAX: u64 = 1 << 20;

#[derive(Clone, Copy)]
pub struct File {
    pub id: usize,
    pub offset: u64,
    pub append: bool,
    pub writable: bool,
}

pub const BLOCK: i64 = i64::MIN;
const ENXIO: i64 = -6;
const EBUSY: i64 = -16;
const ECONNREFUSED: i64 = -111;
const EADDRINUSE: i64 = -98;
const DEVICES: [&str; 11] = ["/dev/null", "/dev/zero", "/dev/random", "/dev/urandom", "/dev/full", "/dev/tty", "/dev/ptmx", "/proc/self/fd", "/dev/log", super::oss::DSP, super::oss::MIXER];
pub const PIPE_SIZE: usize = 64 << 10;
const PIPE_BUF: usize = 4096;

static EVENTS: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

pub fn events() -> u64 {
    EVENTS.load(core::sync::atomic::Ordering::Relaxed).wrapping_add(crate::net::events()).wrapping_add(crate::notify::events())
}

pub fn wake() {
    EVENTS.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
}

pub struct Pipe {
    buf: VecDeque<u8>,
    readers: u32,
    writers: u32,
    wrote: bool,
}

impl Pipe {
    pub fn shared() -> Rc<RefCell<Pipe>> {
        Rc::new(RefCell::new(Pipe { buf: VecDeque::new(), readers: 0, writers: 0, wrote: false }))
    }
}

struct Fifos(Vec<(usize, Rc<RefCell<Pipe>>)>);

unsafe impl Send for Fifos {}

static FIFOS: crate::sync::SpinLock<Fifos> = crate::sync::SpinLock::new(Fifos(Vec::new()));

pub fn open_fifo(id: usize, access: u64, nonblock: bool) -> Result<Desc, i64> {
    let mut list = FIFOS.lock();
    list.0.retain(|(_, p)| {
        let p = p.borrow();
        p.readers > 0 || p.writers > 0
    });
    let pipe = match list.0.iter().find(|(k, _)| *k == id) {
        Some((_, p)) => p.clone(),
        None => {
            let p = Pipe::shared();
            list.0.push((id, p.clone()));
            p
        }
    };
    drop(list);
    if access & O_ACCMODE != 1 {
        return Ok(Desc::Pipe(PipeEnd::new(&pipe, false, nonblock)));
    }
    if pipe.borrow().readers == 0 {
        return Err(if nonblock { ENXIO } else { BLOCK });
    }
    Ok(Desc::Pipe(PipeEnd::new(&pipe, true, nonblock)))
}

pub struct PipeEnd {
    pipe: Rc<RefCell<Pipe>>,
    write: bool,
    pub nonblock: bool,
}

impl PipeEnd {
    pub fn closed() -> Self {
        Self::new(&Pipe::shared(), true, false)
    }

    pub fn filled(data: Vec<u8>) -> Self {
        let pipe = Rc::new(RefCell::new(Pipe { buf: VecDeque::from(data), readers: 0, writers: 0, wrote: true }));
        Self::new(&pipe, false, false)
    }

    pub fn pair() -> (Self, Self) {
        let pipe = Pipe::shared();
        (Self::new(&pipe, false, false), Self::new(&pipe, true, false))
    }

    pub fn new(pipe: &Rc<RefCell<Pipe>>, write: bool, nonblock: bool) -> Self {
        let mut p = pipe.borrow_mut();
        if write {
            p.writers += 1;
            p.wrote = true;
        } else {
            p.readers += 1;
        }
        Self { pipe: pipe.clone(), write, nonblock }
    }

    pub fn is_write(&self) -> bool {
        self.write
    }

    pub fn writer(&self) -> PipeEnd {
        PipeEnd::new(&self.pipe, true, false)
    }

    pub fn offer(&self, data: &[u8]) -> bool {
        let mut p = self.pipe.borrow_mut();
        if p.readers == 0 || p.buf.len() + data.len() > PIPE_SIZE {
            return false;
        }
        p.buf.extend(data.iter().copied());
        drop(p);
        wake();
        true
    }

    pub fn queued(&self) -> usize {
        if self.write { 0 } else { self.pipe.borrow().buf.len() }
    }

    pub fn poll(&self) -> (bool, bool, bool) {
        let p = self.pipe.borrow();
        if self.write { (false, p.readers > 0 && p.buf.len() < PIPE_SIZE, p.readers == 0) } else { (!p.buf.is_empty(), false, p.writers == 0 && p.wrote) }
    }

    pub fn same(&self, other: &PipeEnd) -> bool {
        Rc::ptr_eq(&self.pipe, &other.pipe)
    }

    pub fn room(&self) -> usize {
        if self.write { PIPE_SIZE.saturating_sub(self.pipe.borrow().buf.len()) } else { 0 }
    }

    pub fn push(&self, data: &[u8], nonblock: bool) -> i64 {
        if !self.write {
            return EBADF;
        }
        let mut p = self.pipe.borrow_mut();
        if p.readers == 0 {
            return syscall::EPIPE;
        }
        let space = PIPE_SIZE - p.buf.len();
        if space == 0 || (data.len() <= PIPE_BUF && space < data.len()) {
            return if self.nonblock || nonblock { syscall::EAGAIN } else { BLOCK };
        }
        let n = data.len().min(space);
        p.buf.extend(&data[..n]);
        wake();
        n as i64
    }

    pub fn peek(&self, max: usize, nonblock: bool) -> Result<Vec<u8>, i64> {
        if self.write {
            return Err(EBADF);
        }
        let p = self.pipe.borrow();
        let nonblock = nonblock || self.nonblock;
        if p.buf.is_empty() {
            return if p.writers == 0 && (p.wrote || nonblock) {
                Ok(Vec::new())
            } else if nonblock {
                Err(syscall::EAGAIN)
            } else {
                Err(BLOCK)
            };
        }
        Ok(p.buf.iter().take(max).copied().collect())
    }

    pub fn drain(&self, n: usize) {
        let mut p = self.pipe.borrow_mut();
        let n = n.min(p.buf.len());
        p.buf.drain(..n);
        wake();
    }
}

impl Drop for PipeEnd {
    fn drop(&mut self) {
        let mut p = self.pipe.borrow_mut();
        if self.write {
            p.writers -= 1;
        } else {
            p.readers -= 1;
        }
        wake();
    }
}

pub fn shared(desc: Desc) -> Rc<RefCell<Desc>> {
    Rc::new(RefCell::new(desc))
}

pub type Stdio = Vec<Option<Rc<RefCell<Desc>>>>;

pub enum Desc {
    File(File),
    Pipe(PipeEnd),
    Socket(super::sock::Socket),
    Device(dev::Device),
    Pty(dev::PtyEnd),
    Terminal,
    Proc(super::procfs::Open),
    Event(super::event::Event),
    Shm(super::shm::Shm),
    Sound(super::oss::Sound),
}

impl Desc {
    pub fn file(f: File) -> Desc {
        vfs::hold(f.id);
        Desc::File(f)
    }
}

impl Drop for Desc {
    fn drop(&mut self) {
        let owner = OFD | self as *mut Desc as u64;
        if let Desc::File(f) = self {
            vfs::note(f.id, if f.writable { notify::IN_CLOSE_WRITE } else { notify::IN_CLOSE_NOWRITE });
            drop_locks(owner, None);
            vfs::release(f.id);
        }
        if let Desc::Device(dev::Device::Gpu(client)) = self {
            crate::v3d::close(*client);
        }
    }
}

#[derive(Clone)]
struct Slot {
    desc: Rc<RefCell<Desc>>,
    cloexec: bool,
}

pub struct Table {
    files: Vec<Option<Slot>>,
    pub nofile: [u64; 2],
    pub tty: Rc<RefCell<super::tty::Tty>>,
    pub group: bool,
    pub retry_until: Option<u64>,
    pub cwd: String,
    pub root: String,
    pub permissions: u32,
    pub home: String,
    uid: u32,
    gid: u32,
    pub ruid: u32,
    pub suid: u32,
    pub rgid: u32,
    pub sgid: u32,
    pub groups: Vec<u32>,
    pub ctty: Option<usize>,
    pub detached: bool,
    pub sound: crate::sound::Handles,
    pub exe: String,
}

impl Table {
    pub fn new(ctx: &Ctx, permissions: u32) -> Self {
        let files = (0..3).map(|_| Some(Slot { desc: Rc::new(RefCell::new(Desc::Terminal)), cloexec: false })).collect();
        Self {
            files,
            nofile: [FD_MAX, FD_HARD],
            tty: Rc::new(RefCell::new(super::tty::Tty::new())),
            group: false,
            retry_until: None,
            cwd: ctx.cwd.clone(),
            root: String::from("/"),
            permissions,
            home: String::from(ctx.user.home),
            uid: ctx.user.uid,
            gid: ctx.user.gid,
            ruid: ctx.user.uid,
            suid: ctx.user.uid,
            rgid: ctx.user.gid,
            sgid: ctx.user.gid,
            groups: alloc::vec![ctx.user.gid],
            ctty: None,
            detached: false,
            sound: crate::sound::Handles::default(),
            exe: String::new(),
        }
    }

    pub fn fork(&self) -> Self {
        Self {
            files: self.files.clone(),
            nofile: self.nofile,
            tty: self.tty.clone(),
            group: false,
            retry_until: None,
            cwd: self.cwd.clone(),
            root: self.root.clone(),
            permissions: self.permissions & !crate::app::PERM_SERVER,
            home: self.home.clone(),
            uid: self.uid,
            gid: self.gid,
            ruid: self.ruid,
            suid: self.suid,
            rgid: self.rgid,
            sgid: self.sgid,
            groups: self.groups.clone(),
            ctty: self.ctty,
            detached: self.detached,
            sound: crate::sound::Handles::default(),
            exe: self.exe.clone(),
        }
    }

    pub fn exec(&mut self, permissions: u32) {
        for f in self.files.iter_mut() {
            if f.as_ref().is_some_and(|s| s.cloexec) {
                *f = None;
            }
        }
        self.permissions &= permissions & !(PERM_SYSTEM | crate::app::PERM_SERVER);
    }

    pub fn desc(&self, fd: u64) -> Option<Rc<RefCell<Desc>>> {
        self.files.get(fd as usize)?.as_ref().map(|s| s.desc.clone())
    }

    pub fn get(&self, fd: u64) -> Option<File> {
        match &*self.files.get(fd as usize)?.as_ref()?.desc.borrow() {
            Desc::File(f) => Some(*f),
            _ => None,
        }
    }

    pub fn any_desc(&self, f: impl Fn(&Desc) -> bool) -> bool {
        self.files.iter().flatten().any(|s| s.desc.try_borrow().is_ok_and(|d| f(&d)))
    }

    pub fn is_open(&self, fd: u64) -> bool {
        self.files.get(fd as usize).is_some_and(|s| s.is_some())
    }

    pub fn is_terminal(&self, fd: u64) -> bool {
        self.files.get(fd as usize).and_then(|s| s.as_ref()).is_some_and(|s| matches!(*s.desc.borrow(), Desc::Terminal))
    }

    fn free_from(&self, low: u64) -> Option<u64> {
        (low..self.nofile[0]).find(|&i| self.files.get(i as usize).is_none_or(|s| s.is_none()))
    }

    fn place(&mut self, at: u64, slot: Option<Slot>) -> bool {
        let at = at as usize;
        if at >= self.files.len() {
            if slot.is_none() {
                return true;
            }
            if self.files.try_reserve(at + 1 - self.files.len()).is_err() {
                return false;
            }
            self.files.resize(at + 1, None);
        }
        self.files[at] = slot;
        while self.files.last().is_some_and(|s| s.is_none()) {
            self.files.pop();
        }
        true
    }

    pub fn put(&mut self, fd: u64, desc: Option<Rc<RefCell<Desc>>>) {
        if fd < self.nofile[0] {
            self.place(fd, desc.map(|desc| Slot { desc, cloexec: false }));
        }
    }

    pub fn attach_pty(&mut self, p: dev::PtyEnd) {
        self.ctty = Some(p.number());
        let desc = Rc::new(RefCell::new(Desc::Pty(p)));
        for fd in 0..3 {
            self.place(fd, Some(Slot { desc: desc.clone(), cloexec: false }));
        }
    }

    pub fn adopt(&mut self, desc: Rc<RefCell<Desc>>, cloexec: bool) -> Option<u64> {
        let at = self.free_from(0)?;
        self.place(at, Some(Slot { desc, cloexec })).then_some(at)
    }

    pub fn install(&mut self, desc: Desc, cloexec: bool) -> Option<u64> {
        let at = self.free_from(0)?;
        self.place(at, Some(Slot { desc: Rc::new(RefCell::new(desc)), cloexec })).then_some(at)
    }

    pub fn clear(&mut self, fd: u64) -> bool {
        if !self.is_open(fd) {
            return false;
        }
        self.place(fd, None)
    }

    pub fn dup(&mut self, fd: u64) -> i64 {
        self.dup_from(fd, 0, false)
    }

    pub fn dup_from(&mut self, fd: u64, low: u64, cloexec: bool) -> i64 {
        let Some(slot) = self.files.get(fd as usize).cloned().flatten() else { return EBADF };
        if low >= self.nofile[0] {
            return EINVAL;
        }
        let Some(at) = self.free_from(low) else { return syscall::EMFILE };
        if !self.place(at, Some(Slot { desc: slot.desc, cloexec })) {
            return syscall::EMFILE;
        }
        at as i64
    }

    pub fn dup3(&mut self, old: u64, new: u64, cloexec: bool) -> i64 {
        if new >= self.nofile[0] {
            return EBADF;
        }
        let Some(slot) = self.files.get(old as usize).cloned().flatten() else { return EBADF };
        if old == new {
            return EINVAL;
        }
        if !self.place(new, Some(Slot { desc: slot.desc, cloexec })) {
            return syscall::EMFILE;
        }
        new as i64
    }

    pub fn cloexec(&self, fd: u64) -> Option<bool> {
        self.files.get(fd as usize)?.as_ref().map(|s| s.cloexec)
    }

    pub fn set_cloexec(&mut self, fd: u64, on: bool) -> bool {
        match self.files.get_mut(fd as usize) {
            Some(Some(s)) => {
                s.cloexec = on;
                true
            }
            _ => false,
        }
    }

    pub fn set(&mut self, fd: u64, file: File) -> bool {
        match self.files.get(fd as usize) {
            Some(Some(s)) => {
                if let Desc::File(f) = &mut *s.desc.borrow_mut() {
                    if f.id != file.id {
                        vfs::hold(file.id);
                        vfs::release(f.id);
                    }
                    *f = file;
                }
                true
            }
            _ if fd < self.nofile[0] => self.place(fd, Some(Slot { desc: Rc::new(RefCell::new(Desc::file(file))), cloexec: false })),
            _ => false,
        }
    }

    pub fn pipe(&mut self, nonblock: bool, cloexec: bool) -> Result<(u64, u64), i64> {
        let pipe = Pipe::shared();
        let r = self.install(Desc::Pipe(PipeEnd::new(&pipe, false, nonblock)), cloexec).ok_or(syscall::EMFILE)?;
        match self.install(Desc::Pipe(PipeEnd::new(&pipe, true, nonblock)), cloexec) {
            Some(w) => Ok((r, w)),
            None => {
                self.clear(r);
                Err(syscall::EMFILE)
            }
        }
    }

    fn readable(&self, node: &Node) -> bool {
        node.allows(self.uid, self.gid, 4)
    }

    fn writable(&self, node: &Node) -> bool {
        node.allows(self.uid, self.gid, 2)
    }

    fn may_take(&self, parent: &Node, node: &Node) -> bool {
        parent.mode & 0o1000 == 0 || self.uid == 0 || node.uid == self.uid || parent.uid == self.uid
    }

    pub fn uid(&self) -> u32 {
        self.uid
    }

    pub fn gid(&self) -> u32 {
        self.gid
    }

    fn privileged(&self) -> bool {
        self.uid == 0
    }

    fn may_become(&self, id: u32, now: [u32; 3]) -> bool {
        now.contains(&id) || (self.privileged() && (self.permissions & PERM_ACCOUNTS != 0 || id == 0))
    }

    pub fn set_uids(&mut self, r: Option<u32>, e: Option<u32>, s: Option<u32>) -> i64 {
        let now = [self.ruid, self.uid, self.suid];
        if [r, e, s].iter().flatten().any(|&id| !self.may_become(id, now)) {
            return EPERM;
        }
        if let Some(r) = r {
            self.ruid = r;
        }
        if let Some(s) = s {
            self.suid = s;
        }
        if let Some(e) = e
            && e != self.uid
        {
            self.uid = e;
            if let Some(a) = crate::accounts::list().into_iter().find(|a| a.uid == e) {
                self.home = String::from(a.home);
            }
        }
        0
    }

    pub fn set_gids(&mut self, r: Option<u32>, e: Option<u32>, s: Option<u32>) -> i64 {
        let now = [self.rgid, self.gid, self.sgid];
        let ok = |id: u32| now.contains(&id) || (self.privileged() && (self.permissions & PERM_ACCOUNTS != 0 || id == 0));
        if [r, e, s].iter().flatten().any(|&id| !ok(id)) {
            return EPERM;
        }
        if let Some(r) = r {
            self.rgid = r;
        }
        if let Some(e) = e {
            self.gid = e;
        }
        if let Some(s) = s {
            self.sgid = s;
        }
        0
    }

    pub fn set_groups(&mut self, groups: Vec<u32>) -> i64 {
        if !self.privileged() {
            return EPERM;
        }
        if self.permissions & PERM_ACCOUNTS == 0 && groups.iter().any(|g| !self.groups.contains(g) && *g != self.gid) {
            return EPERM;
        }
        self.groups = groups;
        0
    }

    pub fn setuid(&mut self, id: u32) -> i64 {
        if self.privileged() { self.set_uids(Some(id), Some(id), Some(id)) } else { self.set_uids(None, Some(id), None) }
    }

    pub fn setgid(&mut self, id: u32) -> i64 {
        if self.privileged() { self.set_gids(Some(id), Some(id), Some(id)) } else { self.set_gids(None, Some(id), None) }
    }

    pub fn setreuid(&mut self, r: Option<u32>, e: Option<u32>) -> i64 {
        if !self.privileged() && r.is_some_and(|r| r != self.ruid && r != self.uid) {
            return EPERM;
        }
        let saved = (r.is_some() || e.is_some_and(|e| e != self.ruid)).then(|| e.unwrap_or(self.uid));
        self.set_uids(r, e, saved)
    }

    pub fn setregid(&mut self, r: Option<u32>, e: Option<u32>) -> i64 {
        if !self.privileged() && r.is_some_and(|r| r != self.rgid && r != self.gid) {
            return EPERM;
        }
        let saved = (r.is_some() || e.is_some_and(|e| e != self.rgid)).then(|| e.unwrap_or(self.gid));
        self.set_gids(r, e, saved)
    }

    pub fn pty(&self, fd: u64) -> Option<usize> {
        match &*self.desc(fd)?.borrow() {
            Desc::Pty(p) => Some(p.number()),
            _ => None,
        }
    }

    pub fn may(&self, path: &str, write: bool) -> bool {
        self.allowed(path, write)
    }

    fn allowed(&self, path: &str, write: bool) -> bool {
        if self.permissions & PERM_SEALED != 0 {
            return false;
        }
        if self.permissions & PERM_SYSTEM != 0 {
            return true;
        }
        let path = normalize(path);
        if DEVICES.contains(&path.as_str()) || dev::pts_number(&path).is_some() || path == "/dev/pts" || under(&path, super::shm::DIR) {
            return true;
        }
        if path == "/etc/shadow" && self.permissions & PERM_ACCOUNTS == 0 {
            return false;
        }
        if self.permissions & PERM_SHELL != 0 {
            return true;
        }
        if under(&path, &self.home) && self.permissions & PERM_HOME != 0 {
            return true;
        }
        if under(&path, vfs::VOLUMES) {
            return self.permissions & PERM_DRIVES != 0;
        }
        if under(&path, "/tmp") || under(&path, super::runtime::ROOT) {
            return true;
        }
        !write && (path == "/" || under(&path, "/usr") || under(&path, "/lib") || under(&path, "/cores") || under(&path, "/Applications") || under(&path, vfs::PACKAGES) || under(&path, "/etc") || under(&path, "/System") || under(&path, "/Library") || under(&path, "/var/log") || under(&path, "/var/run"))
    }

    fn resolve(&self, dirfd: i64, path: &str) -> Result<(usize, String), Error> {
        self.find(dirfd, path, true)
    }

    fn resolve_link(&self, dirfd: i64, path: &str) -> Result<(usize, String), Error> {
        self.find(dirfd, path, false)
    }

    fn find(&self, dirfd: i64, path: &str, follow: bool) -> Result<(usize, String), Error> {
        if path.is_empty() {
            if dirfd == AT_FDCWD {
                return Err(Error::NotFound);
            }
            let file = self.get(dirfd as u64).ok_or(Error::NotFound)?;
            return Ok((file.id, String::new()));
        }
        let top = self.top()?;
        let base = if path.starts_with('/') {
            top.unwrap_or(ROOT)
        } else if dirfd == AT_FDCWD {
            vfs::with(|fs| fs.resolve(ROOT, &self.cwd)).unwrap_or(Err(Error::NotFound)).unwrap_or(ROOT)
        } else {
            self.get(dirfd as u64).ok_or(Error::NotFound)?.id
        };
        vfs::with(|fs| {
            let id = match top {
                Some(t) => fs.resolve_under(t, base, path, follow),
                None if follow => fs.resolve(base, path),
                None => fs.resolve_link(base, path),
            }?;
            Ok((id, fs.path(id)))
        })
        .unwrap_or(Err(Error::NotFound))
    }

    fn top(&self) -> Result<Option<usize>, Error> {
        if self.root == "/" {
            return Ok(None);
        }
        vfs::with(|fs| fs.resolve(ROOT, &self.root)).unwrap_or(Err(Error::NotFound)).map(Some)
    }

    fn resolve_real(&self, real: &str) -> Result<(usize, String), Error> {
        let top = self.top()?;
        vfs::with(|fs| {
            let id = match top {
                Some(t) => fs.resolve_under(t, t, real.strip_prefix(self.root.as_str()).unwrap_or(real), true),
                None => fs.resolve(ROOT, real),
            }?;
            Ok((id, fs.path(id)))
        })
        .unwrap_or(Err(Error::NotFound))
    }

    pub fn chroot(&mut self, path: &str) -> i64 {
        if let Err(e) = self.check(&full_path(self, AT_FDCWD, path), false) {
            return code(e);
        }
        let Ok((id, real)) = self.resolve(AT_FDCWD, path) else { return ENOENT };
        let Ok(node) = self.node(id) else { return ENOENT };
        if !node.is_dir() {
            return ENOTDIR;
        }
        if !self.readable(&node) {
            return EACCES;
        }
        self.root = if real.is_empty() { String::from("/") } else { real };
        0
    }

    pub fn shown(&self, real: &str) -> String {
        if self.root == "/" {
            return String::from(real);
        }
        match real.strip_prefix(self.root.as_str()) {
            Some("") => String::from("/"),
            Some(rest) if rest.starts_with('/') => String::from(rest),
            _ => format!("(unreachable){real}"),
        }
    }

    fn node(&self, id: usize) -> Result<Node, Error> {
        vfs::with(|fs| fs.node(id)).flatten().ok_or(Error::NotFound)
    }

    fn check(&self, path: &str, write: bool) -> Result<(), Error> {
        if self.allowed(path, write) { Ok(()) } else { Err(Error::Permission) }
    }

    fn look(&self, path: &str) -> Result<(), Error> {
        let above_home = self.permissions & (PERM_HOME | PERM_SEALED) == PERM_HOME && under(&self.home, &normalize(path));
        if above_home || self.allowed(path, false) { Ok(()) } else { Err(Error::Permission) }
    }
}

fn split_real(table: &Table, dirfd: i64, path: &str) -> Result<(usize, String, String), Error> {
    let full = full_path(table, dirfd, path);
    let trimmed = full.trim_end_matches('/');
    let (parent, name) = match trimmed.rsplit_once('/') {
        Some((p, n)) => (if p.is_empty() { "/" } else { p }, n),
        None => ("/", trimmed),
    };
    if name.is_empty() {
        return Err(Error::NotFound);
    }
    let (at, real) = table.resolve_real(parent)?;
    Ok((at, String::from(name), join(&real, name)))
}

fn normalize(path: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            _ => parts.push(part),
        }
    }
    let mut out = String::new();
    for part in parts {
        out.push('/');
        out.push_str(part);
    }
    if out.is_empty() { String::from("/") } else { out }
}

fn under(path: &str, dir: &str) -> bool {
    let dir = dir.trim_end_matches('/');
    path.strip_prefix(dir).is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

fn join(dir: &str, path: &str) -> String {
    if dir == "/" {
        format!("/{path}")
    } else {
        format!("{dir}/{path}")
    }
}

pub fn code(e: Error) -> i64 {
    match e {
        Error::NotFound => ENOENT,
        Error::NotDirectory => ENOTDIR,
        Error::IsDirectory => EISDIR,
        Error::Exists => EEXIST,
        Error::Permission => EACCES,
        Error::ReadOnly => EACCES,
        Error::NoSpace => syscall::ENOSPC,
        Error::InvalidName => EINVAL,
        Error::NotEmpty => syscall::ENOTEMPTY,
        Error::CrossDevice => syscall::EXDEV,
        Error::TooBig => syscall::EFBIG,
        Error::Loop => syscall::ELOOP,
        Error::Unsupported => EPERM,
        Error::Busy => EBUSY,
        _ => syscall::EIO,
    }
}

fn open_device(table: &mut Table, path: &str, flags: u64) -> Option<i64> {
    let nonblock = flags & O_NONBLOCK != 0;
    let desc = if let Some(d) = dev::Device::by_path(path) {
        Desc::Device(d)
    } else if path == "/dev/dri/card0" {
        match crate::v3d::open() {
            Some(client) => Desc::Device(dev::Device::Gpu(client)),
            None => return Some(syscall::ENOENT),
        }
    } else if let Some(s) = super::oss::open(path, flags, table.permissions & PERM_SEALED != 0) {
        match s {
            Ok(s) => Desc::Sound(s),
            Err(e) => return Some(e),
        }
    } else if path == "/dev/ptmx" {
        match dev::open_master(nonblock) {
            Some(p) => {
                dev::set_owner(p.number(), Some(table.uid), Some(table.gid));
                Desc::Pty(p)
            }
            None => return Some(syscall::ENOSPC),
        }
    } else if let Some(n) = dev::pts_number(path) {
        match dev::open_slave(n, nonblock) {
            Ok(p) => Desc::Pty(p),
            Err(e) => return Some(e),
        }
    } else if path == "/dev/tty" {
        match table.ctty {
            Some(n) => match dev::open_slave(n, nonblock) {
                Ok(p) => Desc::Pty(p),
                Err(_) => return Some(ENXIO),
            },
            None if table.detached => return Some(ENXIO),
            None => Desc::Terminal,
        }
    } else {
        return None;
    };
    Some(table.install(desc, flags & O_CLOEXEC != 0).map_or(syscall::EMFILE, |fd| fd as i64))
}

fn open_proc(table: &mut Table, path: &str, flags: u64) -> i64 {
    let Some(o) = super::procfs::open(path).or_else(|| super::procfs::sys(path)) else { return ENOENT };
    if flags & O_ACCMODE != 0 || flags & O_CREAT != 0 || flags & O_TRUNC != 0 {
        return EACCES;
    }
    if flags & O_DIRECTORY != 0 && o.dir.is_none() {
        return ENOTDIR;
    }
    table.install(Desc::Proc(o), flags & O_CLOEXEC != 0).map_or(syscall::EMFILE, |fd| fd as i64)
}

fn proc_stat(dir: bool) -> [u8; 128] {
    dev::stat_bytes(0x7fff_1000, if dir { 0o040555 } else { 0o100444 }, 0, 0, 0)
}

pub fn proc_read(path: &str) -> Option<Result<Vec<u8>, Error>> {
    if !super::procfs::is_proc(path) {
        return None;
    }
    Some(match super::procfs::open(path) {
        Some(o) if o.dir.is_some() => Err(Error::IsDirectory),
        Some(o) => Ok(o.data),
        None => Err(Error::NotFound),
    })
}

pub fn open(table: &mut Table, dirfd: i64, path: &str, flags: u64, mode: u64) -> i64 {
    let device = own(normalize(&full_path(table, dirfd, path)));
    if super::procfs::sys(&device).is_some() {
        return open_proc(table, &device, flags);
    }
    if super::shm::is_shm(&device) {
        return super::shm::open(table, &device, flags, mode);
    }
    if device.starts_with("/dev/")
        && let Some(r) = open_device(table, &device, flags)
    {
        return r;
    }
    if super::procfs::is_proc(&device) {
        return open_proc(table, &device, flags);
    }
    let access = flags & O_ACCMODE;
    let writable = access == 1 || access == 2;
    let create = flags & O_CREAT != 0;
    let changes = writable || create || flags & O_TRUNC != 0;
    if let Err(e) = table.check(&full_path(table, dirfd, path), changes) {
        return code(e);
    }
    let found = if flags & O_NOFOLLOW != 0 { table.resolve_link(dirfd, path) } else { table.resolve(dirfd, path) };
    let mut created = false;
    let id = match found {
        Ok((id, real)) => {
            if let Err(e) = table.check(&real, changes) {
                return code(e);
            }
            if flags & O_NOFOLLOW != 0 && table.node(id).is_ok_and(|n| n.kind == Kind::Link) {
                return syscall::ELOOP;
            }
            id
        }
        Err(Error::NotFound) if create => {
            let (at, name, real) = match split_real(table, dirfd, path) {
                Ok(v) => v,
                Err(e) => return code(e),
            };
            if let Err(e) = table.check(&real, true) {
                return code(e);
            }
            match vfs::with(|fs| fs.create(at, &name, false, table.uid, table.gid).and_then(|id| fs.set_mode(id, (mode & 0o7777) as u16).map(|()| id))).unwrap_or(Err(Error::NotFound)) {
                Ok(id) => {
                    created = true;
                    id
                }
                Err(e) => return code(e),
            }
        }
        Err(e) => return code(e),
    };
    let Ok(node) = table.node(id) else { return ENOENT };
    if matches!(node.kind, Kind::Fifo | Kind::Socket) {
        if flags & O_DIRECTORY != 0 {
            return ENOTDIR;
        }
        if (access != 1 && !table.readable(&node)) || (access != 0 && !table.writable(&node)) {
            return EACCES;
        }
        if node.kind == Kind::Socket {
            return ENXIO;
        }
        return match open_fifo(id, access, flags & O_NONBLOCK != 0) {
            Ok(d) => table.install(d, flags & O_CLOEXEC != 0).map_or(syscall::EMFILE, |fd| fd as i64),
            Err(e) => e,
        };
    }
    if node.is_dir() {
        if flags & O_ACCMODE != 0 || flags & O_CREAT != 0 {
            return EISDIR;
        }
        if flags & O_DIRECTORY == 0 && access != 0 {
            return EISDIR;
        }
    } else if flags & O_DIRECTORY != 0 {
        return ENOTDIR;
    }
    if writable && !table.writable(&node) {
        return EACCES;
    }
    if access == 0 && !table.readable(&node) {
        return EACCES;
    }
    let id = if writable && !node.is_dir() {
        match vfs::with(|fs| fs.raise(id, flags & O_TRUNC == 0)).unwrap_or(Err(Error::NotFound)) {
            Ok(id) => id,
            Err(e) => return code(e),
        }
    } else {
        id
    };
    if flags & O_TRUNC != 0 && !node.is_dir() && !created {
        if !writable || !table.writable(&node) {
            return EACCES;
        }
        if let Err(e) = vfs::with(|fs| fs.truncate(id, 0)).unwrap_or(Err(Error::NotFound)) {
            return code(e);
        }
    }
    let file = File { id, offset: 0, append: flags & O_APPEND != 0, writable };
    match table.install(Desc::file(file), flags & O_CLOEXEC != 0) {
        Some(fd) => {
            vfs::note(id, notify::IN_OPEN);
            fd as i64
        }
        None => syscall::EMFILE,
    }
}

pub fn real_path(table: &Table, path: &str) -> String {
    full_path(table, AT_FDCWD, path)
}

fn full_path(table: &Table, dirfd: i64, path: &str) -> String {
    if table.root != "/" {
        return confined(table, dirfd, path);
    }
    if path.starts_with('/') {
        return String::from(path);
    }
    if dirfd == AT_FDCWD {
        return join(&table.cwd, path);
    }
    let proc_dir = table.desc(dirfd as u64).and_then(|d| match &*d.borrow() {
        Desc::Proc(o) if o.dir.is_some() => Some(o.path.clone()),
        _ => None,
    });
    let dir = proc_dir.or_else(|| table.get(dirfd as u64).and_then(|f| vfs::with(|fs| fs.path(f.id)))).unwrap_or_else(|| String::from("/"));
    join(&dir, path)
}

fn confined(table: &Table, dirfd: i64, path: &str) -> String {
    let root = table.root.as_str();
    if path.starts_with('/') {
        if under(path, "/dev") || under(path, "/proc") {
            return String::from(path);
        }
        return join_root(root, &normalize(path));
    }
    let base = if dirfd == AT_FDCWD { Some(table.cwd.clone()) } else { table.get(dirfd as u64).and_then(|f| vfs::with(|fs| fs.path(f.id))) };
    let Some(base) = base else { return join(root, path) };
    match base.strip_prefix(root) {
        Some(rest) if rest.is_empty() || rest.starts_with('/') => join_root(root, &normalize(&join(if rest.is_empty() { "/" } else { rest }, path))),
        _ => join(&base, path),
    }
}

fn join_root(root: &str, inside: &str) -> String {
    if inside == "/" { String::from(root) } else { format!("{}{inside}", root.trim_end_matches('/')) }
}

pub(super) fn pipe_read(task: &mut Task, end: &PipeEnd, ptr: u64, len: u64) -> i64 {
    if end.write {
        return EBADF;
    }
    let mut p = end.pipe.borrow_mut();
    if p.buf.is_empty() {
        return if p.writers == 0 && (p.wrote || end.nonblock) {
            0
        } else if end.nonblock {
            syscall::EAGAIN
        } else {
            BLOCK
        };
    }
    let n = (len as usize).min(p.buf.len());
    let data: Vec<u8> = p.buf.iter().take(n).copied().collect();
    if !task.write(ptr, &data) {
        return EFAULT;
    }
    p.buf.drain(..n);
    wake();
    n as i64
}

pub(super) fn pipe_write(task: &Task, end: &PipeEnd, ptr: u64, len: u64) -> i64 {
    if !end.write {
        return EBADF;
    }
    let mut p = end.pipe.borrow_mut();
    if p.readers == 0 {
        return syscall::EPIPE;
    }
    let space = PIPE_SIZE - p.buf.len();
    let len = len as usize;
    if space == 0 || (len <= PIPE_BUF && space < len) {
        return if end.nonblock { syscall::EAGAIN } else { BLOCK };
    }
    let n = len.min(space);
    let Some(data) = task.read(ptr, n as u64) else { return EFAULT };
    p.buf.extend(data);
    wake();
    n as i64
}

pub enum Got {
    Data(Vec<u8>),
    Empty,
    End,
}

pub fn take_input(desc: &Rc<RefCell<Desc>>, max: usize) -> Got {
    let mut d = desc.borrow_mut();
    match &mut *d {
        Desc::Pty(p) => match p.read(max) {
            Ok(data) if data.is_empty() => Got::End,
            Ok(data) => {
                wake();
                Got::Data(data)
            }
            Err(e) if e == syscall::EAGAIN => Got::Empty,
            Err(_) => Got::End,
        },
        Desc::Pipe(end) if !end.write => {
            let mut p = end.pipe.borrow_mut();
            if p.buf.is_empty() {
                return if p.writers == 0 && p.wrote { Got::End } else { Got::Empty };
            }
            let n = max.min(p.buf.len());
            let data = p.buf.drain(..n).collect();
            wake();
            Got::Data(data)
        }
        Desc::File(f) => {
            let mut data = alloc::vec![0u8; max];
            match vfs::with(|fs| fs.read_at(f.id, f.offset, &mut data)).unwrap_or(Err(Error::NotFound)) {
                Ok(0) | Err(_) => Got::End,
                Ok(n) => {
                    f.offset += n as u64;
                    data.truncate(n);
                    Got::Data(data)
                }
            }
        }
        Desc::Device(dv) => Got::Data(dv.read(max)),
        Desc::Proc(o) => match super::procfs::read(o, max) {
            d if d.is_empty() => Got::End,
            d => Got::Data(d),
        },
        Desc::Shm(m) => {
            let mut data = alloc::vec![0u8; max];
            let n = m.object.read(m.offset, &mut data);
            if n == 0 {
                return Got::End;
            }
            m.offset += n as u64;
            data.truncate(n);
            Got::Data(data)
        }
        Desc::Pipe(_) | Desc::Socket(_) | Desc::Event(_) | Desc::Sound(_) => Got::End,
        Desc::Terminal => Got::Empty,
    }
}

pub fn put_output(desc: &Rc<RefCell<Desc>>, data: &[u8]) -> Option<usize> {
    let mut d = desc.borrow_mut();
    match &mut *d {
        Desc::Pty(p) => match p.write(data) {
            Ok(n) => Some(n),
            Err(e) if e == syscall::EAGAIN => Some(0),
            Err(_) => None,
        },
        Desc::Pipe(end) if end.write => {
            let mut p = end.pipe.borrow_mut();
            if p.readers == 0 {
                return None;
            }
            let n = data.len().min(PIPE_SIZE - p.buf.len());
            p.buf.extend(&data[..n]);
            wake();
            Some(n)
        }
        Desc::File(f) if f.writable => {
            let at = if f.append { vfs::with(|fs| fs.node(f.id).map(|n| n.len)).flatten().unwrap_or(f.offset) } else { f.offset };
            match vfs::with(|fs| fs.write_at(f.id, at, data)).unwrap_or(Err(Error::NotFound)) {
                Ok(()) => {
                    f.offset = at + data.len() as u64;
                    Some(data.len())
                }
                Err(_) => None,
            }
        }
        Desc::Device(_) => Some(data.len()),
        Desc::Terminal => {
            crate::print!("{}", String::from_utf8_lossy(data));
            Some(data.len())
        }
        _ => None,
    }
}

pub(super) fn pty_read(task: &mut Task, p: &dev::PtyEnd, ptr: u64, len: u64) -> i64 {
    match p.read(len as usize) {
        Ok(data) => {
            if !data.is_empty() {
                wake();
            }
            if task.write(ptr, &data) { data.len() as i64 } else { EFAULT }
        }
        Err(e) if e == syscall::EAGAIN && !p.nonblock => BLOCK,
        Err(e) => e,
    }
}

pub(super) fn pty_write(task: &Task, p: &dev::PtyEnd, ptr: u64, len: u64) -> i64 {
    let Some(data) = task.read(ptr, len) else { return EFAULT };
    match p.write(&data) {
        Ok(n) => n as i64,
        Err(e) if e == syscall::EAGAIN && !p.nonblock => BLOCK,
        Err(e) => e,
    }
}

pub fn read(ctx: &mut Ctx, task: &mut Task, table: &mut Table, fd: u64, ptr: u64, len: u64) -> i64 {
    let Some(desc) = table.desc(fd) else { return EBADF };
    if matches!(&*desc.borrow(), Desc::Socket(_)) {
        let mut retry = table.retry_until.take();
        let n = super::sock::read(task, table, fd, ptr, len, &mut retry);
        table.retry_until = if n == BLOCK { retry } else { None };
        return n;
    }
    if let Desc::Proc(o) = &mut *desc.borrow_mut() {
        if o.dir.is_some() {
            return EISDIR;
        }
        let data = super::procfs::read(o, len.min(READ_MAX) as usize);
        return if task.write(ptr, &data) { data.len() as i64 } else { EFAULT };
    }
    if let Desc::Event(e) = &mut *desc.borrow_mut() {
        return super::event::read(task, e, ptr, len);
    }
    if let Desc::Shm(m) = &mut *desc.borrow_mut() {
        return super::shm::read(task, m, ptr, len, None);
    }
    match &*desc.borrow() {
        Desc::Terminal => return terminal_read(ctx, task, table, ptr, len),
        Desc::Pipe(end) => return if len == 0 { 0 } else { pipe_read(task, end, ptr, len.min(READ_MAX)) },
        Desc::Device(d) => {
            let data = d.read(len.min(READ_MAX) as usize);
            return if task.write(ptr, &data) { data.len() as i64 } else { EFAULT };
        }
        Desc::Pty(p) => return if len == 0 { 0 } else { pty_read(task, p, ptr, len.min(READ_MAX)) },
        Desc::Sound(_) => return EINVAL,
        Desc::File(_) | Desc::Socket(_) | Desc::Proc(_) | Desc::Event(_) | Desc::Shm(_) => {}
    }
    let Some(mut file) = table.get(fd) else { return EBADF };
    if len == 0 {
        return 0;
    }
    let Ok(node) = table.node(file.id) else { return ENOENT };
    if node.is_dir() {
        return EISDIR;
    }
    let len = len.min(READ_MAX);
    let mut data = Vec::new();
    if data.try_reserve(len as usize).is_err() {
        return syscall::ENOMEM;
    }
    data.resize(len as usize, 0);
    let got = vfs::with(|fs| fs.read_at(file.id, file.offset, &mut data)).unwrap_or(Err(Error::NotFound));
    match got {
        Ok(n) => {
            file.offset += n as u64;
            table.set(fd, file);
            if n > 0 {
                vfs::note(file.id, notify::IN_ACCESS);
            }
            if task.write(ptr, &data[..n]) { n as i64 } else { EFAULT }
        }
        Err(e) => code(e),
    }
}

fn terminal_read(ctx: &mut Ctx, task: &mut Task, table: &mut Table, ptr: u64, len: u64) -> i64 {
    if table.group {
        match table.tty.borrow_mut().readable(ctx) {
            Some(false) => return BLOCK,
            None => return syscall::EINTR,
            Some(true) => {}
        }
    }
    let got = table.tty.borrow_mut().read(ctx, len.min(READ_MAX) as usize);
    match got {
        super::tty::Read::Interrupted => syscall::EINTR,
        super::tty::Read::Data(data) => {
            if task.write(ptr, &data) {
                data.len() as i64
            } else {
                EFAULT
            }
        }
    }
}

pub fn write(ctx: &mut Ctx, task: &Task, out: &mut Out, table: &mut Table, fd: u64, ptr: u64, len: u64) -> i64 {
    let Some(desc) = table.desc(fd) else { return EBADF };
    if matches!(&*desc.borrow(), Desc::Socket(_)) {
        let mut retry = table.retry_until.take();
        let n = super::sock::write(task, table, fd, ptr, len, &mut retry);
        table.retry_until = if n == BLOCK { retry } else { None };
        return n;
    }
    if let Desc::Event(e) = &mut *desc.borrow_mut() {
        return super::event::write(task, e, ptr, len);
    }
    if let Desc::Shm(m) = &mut *desc.borrow_mut() {
        return super::shm::write(task, m, ptr, len, None);
    }
    if let Desc::Sound(s) = &mut *desc.borrow_mut() {
        return super::oss::write(task, s, ptr, len);
    }
    match &*desc.borrow() {
        Desc::Terminal => {
            let len = len.min(READ_MAX);
            let Some(data) = task.read(ptr, len) else { return EFAULT };
            return if ctx.emit(out, &data) { len as i64 } else { syscall::EPIPE };
        }
        Desc::Pipe(end) => return if len == 0 { 0 } else { pipe_write(task, end, ptr, len.min(READ_MAX)) },
        Desc::Device(d) => return d.write(len as usize),
        Desc::Proc(_) | Desc::Event(_) => return EBADF,
        Desc::Pty(p) => return if len == 0 { 0 } else { pty_write(task, p, ptr, len.min(READ_MAX)) },
        Desc::File(_) | Desc::Socket(_) | Desc::Shm(_) | Desc::Sound(_) => {}
    }
    let Some(mut file) = table.get(fd) else { return EBADF };
    if !file.writable {
        return EBADF;
    }
    let Ok(node) = table.node(file.id) else { return ENOENT };
    if node.is_dir() {
        return EISDIR;
    }
    let len = len.min(READ_MAX);
    let Some(data) = task.read(ptr, len) else { return EFAULT };
    let at = if file.append { node.len } else { file.offset };
    match vfs::with(|fs| fs.write_at(file.id, at, &data)).unwrap_or(Err(Error::NotFound)) {
        Ok(()) => {
            file.offset = at + len;
            table.set(fd, file);
            len as i64
        }
        Err(e) => code(e),
    }
}

pub fn pread(task: &mut Task, table: &Table, fd: u64, ptr: u64, len: u64, offset: u64) -> i64 {
    if let Some(desc) = table.desc(fd)
        && let Desc::Shm(m) = &mut *desc.borrow_mut()
    {
        return super::shm::read(task, m, ptr, len, Some(offset));
    }
    let Some(file) = table.get(fd) else { return EBADF };
    let len = len.min(READ_MAX);
    let mut data = Vec::new();
    if data.try_reserve(len as usize).is_err() {
        return syscall::ENOMEM;
    }
    data.resize(len as usize, 0);
    match vfs::with(|fs| fs.read_at(file.id, offset, &mut data)).unwrap_or(Err(Error::NotFound)) {
        Ok(n) => {
            if n > 0 {
                vfs::note(file.id, notify::IN_ACCESS);
            }
            if task.write(ptr, &data[..n]) { n as i64 } else { EFAULT }
        }
        Err(e) => code(e),
    }
}

pub fn pwrite(task: &Task, table: &Table, fd: u64, ptr: u64, len: u64, offset: u64) -> i64 {
    if let Some(desc) = table.desc(fd)
        && let Desc::Shm(m) = &mut *desc.borrow_mut()
    {
        return super::shm::write(task, m, ptr, len, Some(offset));
    }
    let Some(file) = table.get(fd) else { return EBADF };
    if !file.writable {
        return EBADF;
    }
    let len = len.min(READ_MAX);
    let Some(data) = task.read(ptr, len) else { return EFAULT };
    match vfs::with(|fs| fs.write_at(file.id, offset, &data)).unwrap_or(Err(Error::NotFound)) {
        Ok(()) => len as i64,
        Err(e) => code(e),
    }
}

pub fn lseek(table: &mut Table, fd: u64, offset: i64, whence: u64) -> i64 {
    if !table.is_open(fd) {
        return EBADF;
    }
    if let Some(desc) = table.desc(fd)
        && let Desc::Proc(o) = &mut *desc.borrow_mut()
    {
        let base = match whence {
            SEEK_SET => 0,
            SEEK_CUR => o.offset as i64,
            SEEK_END => o.data.len() as i64,
            _ => return EINVAL,
        };
        let Some(at) = base.checked_add(offset).filter(|v| *v >= 0) else { return EINVAL };
        o.offset = at as usize;
        return at;
    }
    if let Some(desc) = table.desc(fd)
        && let Desc::Shm(m) = &mut *desc.borrow_mut()
    {
        return super::shm::lseek(m, offset, whence);
    }
    let Some(mut file) = table.get(fd) else { return syscall::ESPIPE };
    let Ok(node) = table.node(file.id) else { return ENOENT };
    let base = match whence {
        SEEK_SET => 0,
        SEEK_CUR => file.offset,
        SEEK_END => node.len,
        _ => return EINVAL,
    };
    let at = match base.checked_add_signed(offset) {
        Some(v) => v,
        None => return EINVAL,
    };
    file.offset = at;
    table.set(fd, file);
    at as i64
}

pub fn stat(table: &Table, task: &mut Task, fd: u64, ptr: u64) -> i64 {
    let Some(desc) = table.desc(fd) else { return EBADF };
    if let Desc::Pty(p) = &*desc.borrow() {
        return if task.write(ptr, &p.stat()) { 0 } else { EFAULT };
    }
    if let Desc::Device(d) = &*desc.borrow() {
        return if task.write(ptr, &dev::stat_bytes(d.ino(), 0o020666, 0, 0, d.rdev())) { 0 } else { EFAULT };
    }
    if let Desc::Proc(o) = &*desc.borrow() {
        return if task.write(ptr, &proc_stat(o.dir.is_some())) { 0 } else { EFAULT };
    }
    if let Desc::Shm(m) = &*desc.borrow() {
        return if task.write(ptr, &super::shm::fstat(m)) { 0 } else { EFAULT };
    }
    if let Desc::Sound(s) = &*desc.borrow() {
        return if task.write(ptr, &s.stat()) { 0 } else { EFAULT };
    }
    if !matches!(*desc.borrow(), Desc::File(_)) {
        let mut out = [0u8; 128];
        let mode: u32 = match *desc.borrow() {
            Desc::Terminal => 0o020620,
            Desc::Socket(_) => 0o140777,
            _ => 0o010600,
        };
        out[16..20].copy_from_slice(&mode.to_le_bytes());
        out[20..24].copy_from_slice(&1u32.to_le_bytes());
        out[24..28].copy_from_slice(&table.uid.to_le_bytes());
        out[28..32].copy_from_slice(&table.gid.to_le_bytes());
        out[56..60].copy_from_slice(&4096u32.to_le_bytes());
        return if task.write(ptr, &out) { 0 } else { EFAULT };
    }
    let Some(file) = table.get(fd) else { return EBADF };
    let Ok(node) = table.node(file.id) else { return ENOENT };
    if task.write(ptr, &stat_bytes(&node, vfs::inode(file.id) as u64)) { 0 } else { EFAULT }
}

pub fn stat_path(table: &Table, task: &mut Task, dirfd: i64, path: &str, flags: u64, ptr: u64) -> i64 {
    let full = own(normalize(&full_path(table, dirfd, path)));
    if own_rest(&full) == Some("exe") && flags & AT_SYMLINK_NOFOLLOW == 0 {
        return stat_path(table, task, AT_FDCWD, &task.exe(), flags, ptr);
    }
    if let Some(o) = super::procfs::sys(&full) {
        return if task.write(ptr, &proc_stat(o.dir.is_some())) { 0 } else { EFAULT };
    }
    if super::shm::is_shm(&full) {
        return match super::shm::stat_path(&full) {
            Ok(st) => if task.write(ptr, &st) { 0 } else { EFAULT },
            Err(e) => e,
        };
    }
    if super::procfs::is_proc(&full) {
        return match super::procfs::open(&full) {
            Some(o) => if task.write(ptr, &proc_stat(o.dir.is_some())) { 0 } else { EFAULT },
            None => ENOENT,
        };
    }
    if let Some(n) = dev::pts_number(&normalize(&full_path(table, dirfd, path))) {
        return match dev::slave_stat(n) {
            Some(st) => if task.write(ptr, &st) { 0 } else { EFAULT },
            None => ENOENT,
        };
    }
    if flags & AT_EMPTY_PATH != 0 && path.is_empty() {
        if table.get(dirfd as u64).is_none() {
            return stat(table, task, dirfd as u64, ptr);
        }
        let Some(file) = table.get(dirfd as u64) else { return ENOENT };
        let Ok(node) = table.node(file.id) else { return ENOENT };
        return if task.write(ptr, &stat_bytes(&node, vfs::inode(file.id) as u64)) { 0 } else { EFAULT };
    }
    let found = if flags & AT_SYMLINK_NOFOLLOW != 0 { table.resolve_link(dirfd, path) } else { table.resolve(dirfd, path) };
    let (id, real) = match found {
        Ok(v) => v,
        Err(e) => return code(e),
    };
    if let Err(e) = table.look(&real) {
        return code(e);
    }
    let Ok(node) = table.node(id) else { return ENOENT };
    if task.write(ptr, &stat_bytes(&node, vfs::inode(id) as u64)) { 0 } else { EFAULT }
}

fn stat_bytes(node: &Node, ino: u64) -> [u8; 128] {
    let mut out = [0u8; 128];
    let kind = match node.kind {
        Kind::Dir => 0o040000u32,
        Kind::Link => 0o120000,
        Kind::Null => 0o020000,
        Kind::File => 0o100000,
        Kind::Fifo => 0o010000,
        Kind::Socket => 0o140000,
    };
    out[..8].copy_from_slice(&1u64.to_le_bytes());
    out[8..16].copy_from_slice(&ino.to_le_bytes());
    out[16..20].copy_from_slice(&(kind | node.mode as u32).to_le_bytes());
    out[20..24].copy_from_slice(&node.nlink.to_le_bytes());
    out[24..28].copy_from_slice(&node.uid.to_le_bytes());
    out[28..32].copy_from_slice(&node.gid.to_le_bytes());
    out[48..56].copy_from_slice(&node.len.to_le_bytes());
    out[56..60].copy_from_slice(&4096u32.to_le_bytes());
    out[64..72].copy_from_slice(&node.len.div_ceil(512).to_le_bytes());
    let seconds = (node.mtime / 1_000_000) as i64;
    let nanos = (node.mtime % 1_000_000) as i64 * 1000;
    for at in [72, 88, 104] {
        out[at..at + 8].copy_from_slice(&seconds.to_le_bytes());
        out[at + 8..at + 16].copy_from_slice(&nanos.to_le_bytes());
    }
    out
}

fn proc_dents(task: &mut Task, o: &mut super::procfs::Open, ptr: u64, len: u64) -> i64 {
    let Some(kids) = &o.dir else { return ENOTDIR };
    let mut out = Vec::new();
    while o.offset < kids.len() {
        let (name, dir) = &kids[o.offset];
        let name = name.as_bytes();
        let size = (19 + name.len() + 1 + 7) & !7;
        if out.len() + size > len as usize {
            break;
        }
        let mut row = [0u8; 19];
        row[..8].copy_from_slice(&(0x7fff_2000 + o.offset as u64).to_le_bytes());
        row[8..16].copy_from_slice(&(o.offset as u64 + 1).to_le_bytes());
        row[16..18].copy_from_slice(&(size as u16).to_le_bytes());
        row[18] = if *dir { DT_DIR } else { DT_REG };
        out.extend_from_slice(&row);
        out.extend_from_slice(name);
        out.resize(out.len() + size - 19 - name.len(), 0);
        o.offset += 1;
    }
    if out.is_empty() || task.write(ptr, &out) { out.len() as i64 } else { EFAULT }
}

pub fn getdents(task: &mut Task, table: &mut Table, fd: u64, ptr: u64, len: u64) -> i64 {
    if let Some(desc) = table.desc(fd)
        && let Desc::Proc(o) = &mut *desc.borrow_mut()
    {
        return proc_dents(task, o, ptr, len);
    }
    let Some(mut file) = table.get(fd) else { return EBADF };
    let Ok(node) = table.node(file.id) else { return ENOENT };
    if !node.is_dir() {
        return ENOTDIR;
    }
    let kids = vfs::with(|fs| fs.children(file.id)).unwrap_or(Err(Error::NotFound));
    let kids = match kids {
        Ok(k) => k,
        Err(e) => return code(e),
    };
    let shm = if vfs::with(|fs| fs.path(file.id)).is_some_and(|p| p == super::shm::DIR) { super::shm::names() } else { Vec::new() };
    let mut out = Vec::new();
    let mut index = file.offset as usize;
    while index < kids.len() + shm.len() {
        let (ino, kind, name) = match kids.get(index) {
            Some(&id) => {
                let Ok(child) = table.node(id) else { break };
                let kind = match child.kind {
                    Kind::Dir => DT_DIR,
                    Kind::Link => DT_LNK,
                    Kind::Fifo => DT_FIFO,
                    Kind::Socket => DT_SOCK,
                    Kind::Null => DT_CHR,
                    Kind::File => DT_REG,
                };
                (id as u64 + 1, kind, child.name)
            }
            None => {
                let (name, ino) = &shm[index - kids.len()];
                (*ino, DT_REG, name.clone())
            }
        };
        let name = name.as_bytes();
        let size = (19 + name.len() + 1 + 7) & !7;
        if out.len() + size > len as usize {
            break;
        }
        let mut row = [0u8; 24];
        row[..8].copy_from_slice(&ino.to_le_bytes());
        row[8..16].copy_from_slice(&0u64.to_le_bytes());
        row[16..18].copy_from_slice(&(size as u16).to_le_bytes());
        row[18] = kind;
        out.extend_from_slice(&row[..19]);
        out.extend_from_slice(name);
        out.resize(out.len() + size - 19 - name.len(), 0);
        index += 1;
    }
    file.offset = index as u64;
    table.set(fd, file);
    
    if out.is_empty() {
        return 0;
    }
    vfs::note(file.id, notify::IN_ACCESS);
    if task.write(ptr, &out) { out.len() as i64 } else { EFAULT }
}

pub fn mkdir(table: &Table, dirfd: i64, path: &str, mode: u64) -> i64 {
    let full = full_path(table, dirfd, path);
    if table.look(&full).is_ok() && table.resolve_link(dirfd, path).is_ok() {
        return EEXIST;
    }
    if let Err(e) = table.check(&full, true) {
        return code(e);
    }
    let (parent, name, real) = match split_real(table, dirfd, path) {
        Ok(v) => v,
        Err(e) => return code(e),
    };
    if let Err(e) = table.check(&real, true) {
        return code(e);
    }
    let Ok(parent_node) = table.node(parent) else { return ENOENT };
    if !parent_node.is_dir() {
        return ENOTDIR;
    }
    if !table.writable(&parent_node) {
        return EACCES;
    }
    match vfs::with(|fs| fs.create(parent, &name, true, table.uid, table.gid).and_then(|id| fs.set_mode(id, (mode & 0o7777) as u16))).unwrap_or(Err(Error::NotFound)) {
        Ok(()) => 0,
        Err(e) => code(e),
    }
}

pub fn mknod(table: &Table, dirfd: i64, path: &str, mode: u64) -> i64 {
    let kind = match mode & S_IFMT {
        0 | S_IFREG => Kind::File,
        S_IFIFO => Kind::Fifo,
        S_IFSOCK => Kind::Socket,
        _ => return EPERM,
    };
    if let Err(e) = table.check(&full_path(table, dirfd, path), true) {
        return code(e);
    }
    if table.resolve_link(dirfd, path).is_ok() {
        return EEXIST;
    }
    let (parent, name, real) = match split_real(table, dirfd, path) {
        Ok(v) => v,
        Err(e) => return code(e),
    };
    if let Err(e) = table.check(&real, true) {
        return code(e);
    }
    let Ok(parent_node) = table.node(parent) else { return ENOENT };
    if !parent_node.is_dir() {
        return ENOTDIR;
    }
    if !table.writable(&parent_node) {
        return EACCES;
    }
    let perm = (mode & 0o7777) as u16;
    let made = vfs::with(|fs| match kind {
        Kind::File => fs.create(parent, &name, false, table.uid, table.gid).and_then(|id| fs.set_mode(id, perm)),
        k => fs.mknod(parent, &name, k, perm, table.uid, table.gid).map(|_| ()),
    });
    match made.unwrap_or(Err(Error::NotFound)) {
        Ok(()) => 0,
        Err(e) => code(e),
    }
}

pub fn socket_at(table: &Table, path: &str) -> Result<usize, i64> {
    let (id, real) = table.resolve(AT_FDCWD, path).map_err(code)?;
    table.check(&real, false).map_err(code)?;
    let node = table.node(id).map_err(code)?;
    if node.kind != Kind::Socket {
        return Err(ECONNREFUSED);
    }
    if !table.writable(&node) {
        return Err(EACCES);
    }
    Ok(vfs::inode(id))
}

pub fn bind_socket(table: &Table, path: &str, mode: u64) -> Result<usize, i64> {
    match mknod(table, AT_FDCWD, path, S_IFSOCK | mode) {
        0 => {}
        e if e == EEXIST => return Err(EADDRINUSE),
        e => return Err(e),
    }
    let (id, _) = table.resolve_link(AT_FDCWD, path).map_err(code)?;
    Ok(vfs::inode(id))
}

#[allow(clippy::too_many_arguments)]
pub fn copy_range(task: &mut Task, table: &mut Table, fd_in: u64, off_in: u64, fd_out: u64, off_out: u64, len: u64, flags: u64) -> i64 {
    if flags != 0 {
        return EINVAL;
    }
    if !table.is_open(fd_in) || !table.is_open(fd_out) {
        return EBADF;
    }
    let (Some(src), Some(dst)) = (table.get(fd_in), table.get(fd_out)) else {
        return if table.get(fd_out).is_some_and(|d| !d.writable || d.append) { EBADF } else { EINVAL };
    };
    if !dst.writable || dst.append {
        return EBADF;
    }
    let (Ok(a), Ok(b)) = (table.node(src.id), table.node(dst.id)) else { return ENOENT };
    if a.is_dir() || b.is_dir() {
        return EISDIR;
    }
    if a.kind != Kind::File || b.kind != Kind::File {
        return EINVAL;
    }
    let offset = |ptr: u64, own: u64| -> Option<u64> {
        if ptr == 0 {
            return Some(own);
        }
        task.read(ptr, 8).map(|b| u64::from_le_bytes(b[..8].try_into().unwrap()))
    };
    let (Some(from), Some(to)) = (offset(off_in, src.offset), offset(off_out, dst.offset)) else { return EFAULT };
    if (from as i64) < 0 || (to as i64) < 0 {
        return EINVAL;
    }
    let len = len.min(READ_MAX).min(a.len.saturating_sub(from));
    if vfs::inode(src.id) == vfs::inode(dst.id) && to < from + len && from < to + len {
        return EINVAL;
    }
    let mut data = Vec::new();
    if data.try_reserve(len as usize).is_err() {
        return syscall::ENOMEM;
    }
    data.resize(len as usize, 0);
    let n = match vfs::with(|fs| fs.read_at(src.id, from, &mut data)).unwrap_or(Err(Error::NotFound)) {
        Ok(n) => n,
        Err(e) => return code(e),
    };
    if n > 0
        && let Err(e) = vfs::with(|fs| fs.write_at(dst.id, to, &data[..n])).unwrap_or(Err(Error::NotFound))
    {
        return code(e);
    }
    let moved = n as u64;
    for (ptr, fd, base) in [(off_in, fd_in, from), (off_out, fd_out, to)] {
        if ptr != 0 {
            if !task.write(ptr, &(base + moved).to_le_bytes()) {
                return EFAULT;
            }
        } else if let Some(mut f) = table.get(fd) {
            f.offset = base + moved;
            table.set(fd, f);
        }
    }
    n as i64
}

pub fn unlink(table: &Table, dirfd: i64, path: &str, flags: u64) -> i64 {
    let full = full_path(table, dirfd, path);
    if super::shm::is_shm(&normalize(&full)) {
        return super::shm::unlink(table, &normalize(&full));
    }
    if let Err(e) = table.check(&full, true) {
        return code(e);
    }
    let (id, real) = match table.resolve_link(dirfd, path) {
        Ok(v) => v,
        Err(e) => return code(e),
    };
    if let Err(e) = table.check(&real, true) {
        return code(e);
    }
    let Ok(node) = table.node(id) else { return ENOENT };
    let recursive = flags & AT_REMOVEDIR != 0;
    if recursive && !node.is_dir() {
        return ENOTDIR;
    }
    if !recursive && node.is_dir() {
        return EISDIR;
    }
    let Ok(parent) = table.node(node.parent) else { return ENOENT };
    if !table.writable(&parent) {
        return EACCES;
    }
    if !table.may_take(&parent, &node) {
        return EPERM;
    }
    match vfs::with(|fs| fs.remove(id, recursive)).unwrap_or(Err(Error::NotFound)) {
        Ok(()) => 0,
        Err(e) => code(e),
    }
}

pub fn rename(table: &Table, olddir: i64, old: &str, newdir: i64, new: &str, flags: u64) -> i64 {
    if flags != 0 {
        return EINVAL;
    }
    let from = full_path(table, olddir, old);
    let to = full_path(table, newdir, new);
    if let Err(e) = table.check(&from, true) {
        return code(e);
    }
    if let Err(e) = table.check(&to, true) {
        return code(e);
    }
    let (id, real_from) = match table.resolve_link(olddir, old) {
        Ok(v) => v,
        Err(e) => return code(e),
    };
    let (parent, name, real_to) = match split_real(table, newdir, new) {
        Ok(v) => v,
        Err(e) => return code(e),
    };
    if let Err(e) = table.check(&real_from, true).and_then(|()| table.check(&real_to, true)) {
        return code(e);
    }
    let Ok(parent_node) = table.node(parent) else { return ENOENT };
    if !table.writable(&parent_node) {
        return EACCES;
    }
    let Ok(node) = table.node(id) else { return ENOENT };
    let Ok(from_parent) = table.node(node.parent) else { return ENOENT };
    if !table.writable(&from_parent) {
        return EACCES;
    }
    let target = vfs::with(|fs| fs.lookup(parent, &name).ok()).flatten().and_then(|t| table.node(t).ok());
    if !table.may_take(&from_parent, &node) || target.is_some_and(|t| !table.may_take(&parent_node, &t)) {
        return EPERM;
    }
    match vfs::with(|fs| fs.rename(id, parent, &name)).unwrap_or(Err(Error::NotFound)) {
        Ok(()) => 0,
        Err(e) => code(e),
    }
}

fn fd_name(table: &Table, fd: u64) -> Option<String> {
    let desc = table.desc(fd)?;
    let d = desc.borrow();
    Some(match &*d {
        Desc::File(f) => vfs::with(|fs| fs.path(f.id)).unwrap_or_else(|| String::from("/")),
        Desc::Pipe(_) => alloc::format!("pipe:[{}]", Rc::as_ptr(&desc) as usize & 0xffff_ffff),
        Desc::Socket(_) => alloc::format!("socket:[{}]", Rc::as_ptr(&desc) as usize & 0xffff_ffff),
        Desc::Device(dv) => String::from(match dv {
            dev::Device::Zero => "/dev/zero",
            dev::Device::Random => "/dev/urandom",
            dev::Device::Full => "/dev/full",
            dev::Device::Gpu(_) => "/dev/dri/card0",
        }),
        Desc::Pty(p) => p.path(),
        Desc::Proc(o) => o.path.clone(),
        Desc::Event(e) => e.name(),
        Desc::Shm(m) => m.name.clone(),
        Desc::Sound(s) => String::from(s.path()),
        Desc::Terminal => String::from("/dev/tty1"),
    })
}

pub fn readlink(table: &Table, task: &mut Task, dirfd: i64, path: &str, ptr: u64, len: u64) -> i64 {
    if len == 0 || len > i32::MAX as u64 {
        return EINVAL;
    }
    let full = normalize(&full_path(table, dirfd, path));
    let own_link = match own_rest(&full) {
        Some("exe") => Some(if table.exe.is_empty() { task.exe() } else { table.exe.clone() }),
        Some(rest) => match rest.strip_prefix("fd/").and_then(|n| n.parse::<u64>().ok()) {
            Some(fd) => match fd_name(table, fd) {
                Some(name) => Some(name),
                None => return syscall::EBADF,
            },
            None => None,
        },
        None if full == "/proc/self" || full == "/proc/thread-self" => Some(crate::process::current().to_string()),
        None => None,
    };
    if let Some(name) = own_link {
        let n = name.len().min(len as usize);
        return if task.write(ptr, &name.as_bytes()[..n]) { n as i64 } else { EFAULT };
    }
    let (id, real) = match table.resolve_link(dirfd, path) {
        Ok(v) => v,
        Err(e) => return code(e),
    };
    if let Err(e) = table.look(&real) {
        return code(e);
    }
    let target = match vfs::with(|fs| fs.readlink(id)).unwrap_or(Err(Error::NotFound)) {
        Ok(t) => t,
        Err(_) => return EINVAL,
    };
    let n = target.len().min(len as usize);
    if task.write(ptr, &target.as_bytes()[..n]) { n as i64 } else { EFAULT }
}

pub fn symlink(table: &Table, target: &str, dirfd: i64, path: &str) -> i64 {
    if target.is_empty() {
        return ENOENT;
    }
    if let Err(e) = table.check(&full_path(table, dirfd, path), true) {
        return code(e);
    }
    let (parent, name, real) = match split_real(table, dirfd, path) {
        Ok(v) => v,
        Err(e) => return code(e),
    };
    if let Err(e) = table.check(&real, true) {
        return code(e);
    }
    let Ok(parent_node) = table.node(parent) else { return ENOENT };
    if !table.writable(&parent_node) {
        return EACCES;
    }
    match vfs::with(|fs| fs.symlink(parent, &name, target, table.uid, table.gid)).unwrap_or(Err(Error::NotFound)) {
        Ok(_) => 0,
        Err(e) => code(e),
    }
}

pub fn link(table: &Table, olddir: i64, old: &str, newdir: i64, new: &str, flags: u64) -> i64 {
    if flags & !(AT_SYMLINK_FOLLOW | AT_EMPTY_PATH) != 0 {
        return EINVAL;
    }
    if let Err(e) = table.check(&full_path(table, newdir, new), true) {
        return code(e);
    }
    let found = if flags & AT_SYMLINK_FOLLOW != 0 { table.resolve(olddir, old) } else { table.resolve_link(olddir, old) };
    let (id, real_from) = match found {
        Ok(v) => v,
        Err(e) => return code(e),
    };
    let (parent, name, real_to) = match split_real(table, newdir, new) {
        Ok(v) => v,
        Err(e) => return code(e),
    };
    if let Err(e) = table.check(&real_from, true).and_then(|()| table.check(&real_to, true)) {
        return code(e);
    }
    let Ok(parent_node) = table.node(parent) else { return ENOENT };
    if !table.writable(&parent_node) {
        return EACCES;
    }
    match vfs::with(|fs| fs.link(id, parent, &name)).unwrap_or(Err(Error::NotFound)) {
        Ok(_) => 0,
        Err(Error::Permission) => EPERM,
        Err(e) => code(e),
    }
}

pub fn getcwd(table: &Table, task: &mut Task, ptr: u64, len: u64) -> i64 {
    let shown = table.shown(&table.cwd);
    let cwd = shown.as_bytes();
    if cwd.len() + 1 > len as usize {
        return syscall::ERANGE;
    }
    let mut out = Vec::new();
    out.extend_from_slice(cwd);
    out.push(0);
    if task.write(ptr, &out) { out.len() as i64 } else { EFAULT }
}

pub fn chdir(table: &mut Table, path: &str) -> i64 {
    if let Err(e) = table.look(&full_path(table, AT_FDCWD, path)) {
        return code(e);
    }
    let (id, full) = match table.resolve(AT_FDCWD, path) {
        Ok(v) => v,
        Err(e) => return code(e),
    };
    if let Err(e) = table.look(&full) {
        return code(e);
    }
    let Ok(node) = table.node(id) else { return ENOENT };
    if !node.is_dir() {
        return ENOTDIR;
    }
    if !node.allows(table.uid, table.gid, 1) {
        return EACCES;
    }
    table.cwd = full;
    0
}

pub fn fchdir(table: &mut Table, fd: u64) -> i64 {
    let Some(file) = table.get(fd) else { return EBADF };
    let Ok(node) = table.node(file.id) else { return ENOENT };
    if !node.is_dir() {
        return ENOTDIR;
    }
    if !node.allows(table.uid, table.gid, 1) {
        return EACCES;
    }
    table.cwd = vfs::with(|fs| fs.path(file.id)).unwrap_or_else(|| String::from("/"));
    0
}

pub fn access(table: &Table, dirfd: i64, path: &str, mode: u64) -> i64 {
    let full = full_path(table, dirfd, path);
    if super::procfs::is_proc(&normalize(&full)) {
        return match super::procfs::open(&normalize(&full)) {
            Some(_) if mode & 2 != 0 => EACCES,
            Some(_) => 0,
            None => ENOENT,
        };
    }
    if let Some(n) = dev::pts_number(&normalize(&full)) {
        return if dev::info(n).is_some() { 0 } else { ENOENT };
    }
    let write = mode & 2 != 0;
    let sandbox = |p: &str| if mode & 6 == 0 { table.look(p) } else { table.check(p, write) };
    if let Err(e) = sandbox(&full) {
        return code(e);
    }
    let (id, real) = match table.resolve(dirfd, path) {
        Ok(v) => v,
        Err(e) => return code(e),
    };
    if let Err(e) = sandbox(&real) {
        return code(e);
    }
    let Ok(node) = table.node(id) else { return ENOENT };
    if mode & 4 != 0 && !table.readable(&node) {
        return EACCES;
    }
    if write && !table.writable(&node) {
        return EACCES;
    }
    if mode & 1 != 0 && !node.allows(table.uid, table.gid, 1) {
        return EACCES;
    }
    0
}

fn set_mode(table: &Table, id: usize, mode: u64) -> i64 {
    let Ok(node) = table.node(id) else { return ENOENT };
    if table.uid != 0 && table.uid != node.uid {
        return EPERM;
    }
    match vfs::with(|fs| fs.set_mode(id, (mode & 0o7777) as u16)).unwrap_or(Err(Error::NotFound)) {
        Ok(()) => 0,
        Err(e) => code(e),
    }
}

fn set_owner(table: &Table, id: usize, uid: u64, gid: u64) -> i64 {
    let Ok(node) = table.node(id) else { return ENOENT };
    let keep = |v: u64, old: u32| if v as u32 == u32::MAX { old } else { v as u32 };
    let (u, g) = (keep(uid, node.uid), keep(gid, node.gid));
    if table.uid != 0 && (table.uid != node.uid || u != node.uid || (g != node.gid && g != table.gid)) {
        return EPERM;
    }
    if (u, g) == (node.uid, node.gid) {
        return 0;
    }
    match vfs::with(|fs| fs.set_owner(id, u, g)).unwrap_or(Err(Error::NotFound)) {
        Ok(()) => 0,
        Err(e) => code(e),
    }
}

/// utimensat(2): put a modification time back the way an archive said it was. A null timespec means
/// "now", and UTIME_OMIT in one half means leave that half alone. Access times are not kept here at
/// all, so an access-time-only call succeeds having done nothing, which is the same white lie the
/// shell's own `touch` tells.
pub fn utimensat(table: &Table, task: &mut Task, dirfd: i64, path: Option<&str>, times: u64, flags: u64) -> i64 {
    let id = match path {
        // futimens(3) reaches the kernel as utimensat(fd, NULL, times, 0): the descriptor is in
        // dirfd and there is no path at all. GNU gzip and libarchive restore times that way, which
        // is how the case was found — treating the null pointer as a bad address made `gzip` fail to
        // finish a file it had already written, and made bsdtar report a delayed error after
        // extracting everything correctly.
        None => {
            if table.pty(dirfd as u64).is_some() {
                return 0;
            }
            match table.get(dirfd as u64) {
                Some(file) if dirfd >= 0 => file.id,
                _ => return EFAULT,
            }
        }
        Some(path) => {
            if dev::pts_number(&normalize(&full_path(table, dirfd, path))).is_some() {
                return 0; // a pty has no times to restore
            }
            match target(table, dirfd, path, flags) {
                Ok(id) => id,
                Err(e) => return e,
            }
        }
    };
    let (sec, nsec) = if times == 0 {
        (0, UTIME_NOW)
    } else {
        let Some(raw) = task.read(times, 32) else { return EFAULT };
        let word = |i: usize| u64::from_le_bytes(raw[i * 8..i * 8 + 8].try_into().unwrap());
        (word(2), word(3))
    };
    if nsec == UTIME_OMIT {
        return 0;
    }
    let when = if nsec == UTIME_NOW { crate::clock::now() } else { sec };
    set_mtime(table, id, when)
}

/// fchmod()-shaped ownership check around vfs::set_mtime, so a user cannot rewrite the clock on a
/// file that is not theirs.
fn set_mtime(table: &Table, id: usize, when: u64) -> i64 {
    let Ok(node) = table.node(id) else { return ENOENT };
    if table.uid != 0 && table.uid != node.uid {
        return EPERM;
    }
    match vfs::with(|fs| fs.set_mtime(id, when)).unwrap_or(Err(Error::NotFound)) {
        Ok(()) => 0,
        Err(e) => code(e),
    }
}

/// The 120 bytes statfs(2) writes. Bramble has no block devices under the VFS, so the geometry is
/// derived from bytes: 4096-byte "blocks" of the volume's total and free space, as reported by the
/// RAM quota or the card driver. The magic number is tmpfs, which is what the root really is, and
/// the one thing a caller can be relied on to look at is whether the magic means a network filesystem
/// - libarchive uses it that way to decide whether to trust what it is about to read.
fn statfs_bytes(total: u64, free: u64) -> [u8; 120] {
    const TMPFS_MAGIC: u64 = 0x0102_1994;
    const BLOCK: u64 = 4096;
    let mut out = [0u8; 120];
    for (at, v) in [
        (0, TMPFS_MAGIC),
        (8, BLOCK),
        (16, total / BLOCK),
        (24, free / BLOCK),
        (32, free / BLOCK),
        (64, 255),
    ] {
        out[at..at + 8].copy_from_slice(&v.to_le_bytes());
    }
    out
}

/// statfs(2) by path, which is how `df` and the like ask about a mounted card.
pub fn statfs_path(table: &Table, task: &mut Task, path: &str, ptr: u64) -> i64 {
    if let Err(e) = table.look(&full_path(table, AT_FDCWD, path)) {
        return code(e);
    }
    let (id, real) = match table.resolve(AT_FDCWD, path) {
        Ok(v) => v,
        Err(e) => return code(e),
    };
    if let Err(e) = table.look(&real) {
        return code(e);
    }
    write_statfs(table, task, id, ptr)
}

/// fstatfs(2), the one bsdtar reaches for before it starts writing.
pub fn statfs_fd(table: &Table, task: &mut Task, fd: u64, ptr: u64) -> i64 {
    let Some(file) = table.get(fd) else { return EBADF };
    write_statfs(table, task, file.id, ptr)
}

fn write_statfs(_table: &Table, task: &mut Task, id: usize, ptr: u64) -> i64 {
    let (total, free) = vfs::with(|fs| fs.space(id)).unwrap_or((0, 0));
    if task.write(ptr, &statfs_bytes(total, free)) {
        0
    } else {
        EFAULT
    }
}

fn target(table: &Table, dirfd: i64, path: &str, flags: u64) -> Result<usize, i64> {
    if flags & AT_EMPTY_PATH != 0 && path.is_empty() {
        let file = table.get(dirfd as u64).ok_or(EBADF)?;
        return Ok(file.id);
    }
    let full = full_path(table, dirfd, path);
    table.check(&full, true).map_err(code)?;
    let found = if flags & AT_SYMLINK_NOFOLLOW != 0 { table.resolve_link(dirfd, path) } else { table.resolve(dirfd, path) };
    let (id, real) = found.map_err(code)?;
    table.check(&real, true).map_err(code)?;
    Ok(id)
}

fn pty_owner(table: &Table, n: usize, uid: Option<u32>, gid: Option<u32>, mode: Option<u16>) -> i64 {
    let Some(info) = dev::info(n) else { return ENOENT };
    if table.uid != 0 && (table.uid != info.uid || uid.is_some_and(|u| u != info.uid)) {
        return EPERM;
    }
    if let Some(m) = mode {
        dev::set_mode(n, m);
    }
    dev::set_owner(n, uid, gid);
    0
}

fn keep(v: u64) -> Option<u32> {
    (v as u32 != u32::MAX).then_some(v as u32)
}

pub fn chmod(table: &Table, dirfd: i64, path: &str, mode: u64) -> i64 {
    if let Some(n) = dev::pts_number(&normalize(&full_path(table, dirfd, path))) {
        return pty_owner(table, n, None, None, Some(mode as u16));
    }
    match target(table, dirfd, path, 0) {
        Ok(id) => set_mode(table, id, mode),
        Err(e) => e,
    }
}

pub fn fchmod(table: &Table, fd: u64, mode: u64) -> i64 {
    if let Some(n) = table.pty(fd) {
        return pty_owner(table, n, None, None, Some(mode as u16));
    }
    match table.get(fd) {
        Some(file) => set_mode(table, file.id, mode),
        None => EBADF,
    }
}

pub fn chown(table: &Table, dirfd: i64, path: &str, uid: u64, gid: u64, flags: u64) -> i64 {
    if let Some(n) = dev::pts_number(&normalize(&full_path(table, dirfd, path))) {
        return pty_owner(table, n, keep(uid), keep(gid), None);
    }
    match target(table, dirfd, path, flags) {
        Ok(id) => set_owner(table, id, uid, gid),
        Err(e) => e,
    }
}

pub fn fchown(table: &Table, fd: u64, uid: u64, gid: u64) -> i64 {
    if let Some(n) = table.pty(fd) {
        return pty_owner(table, n, keep(uid), keep(gid), None);
    }
    match table.get(fd) {
        Some(file) => set_owner(table, file.id, uid, gid),
        None => EBADF,
    }
}

pub fn truncate(table: &Table, fd: u64, len: u64) -> i64 {
    if let Some(desc) = table.desc(fd)
        && let Desc::Shm(m) = &*desc.borrow()
    {
        return super::shm::truncate(m, len);
    }
    let Some(file) = table.get(fd) else { return if table.is_open(fd) { EINVAL } else { EBADF } };
    if !file.writable {
        return if (len as i64) < 0 { EINVAL } else { EBADF };
    }
    if (len as i64) < 0 {
        return EINVAL;
    }
    match vfs::with(|fs| fs.truncate(file.id, len)).unwrap_or(Err(Error::NotFound)) {
        Ok(()) => 0,
        Err(Error::IsDirectory) => EINVAL,
        Err(e) => code(e),
    }
}

pub fn sync_range(table: &Table, fd: u64, offset: i64, len: i64, flags: u64) -> i64 {
    if flags & !SYNC_FILE_RANGE_ALL != 0 || offset < 0 || len < 0 || offset.checked_add(len).is_none() {
        return EINVAL;
    }
    let Some(desc) = table.desc(fd) else { return EBADF };
    let file = matches!(&*desc.borrow(), Desc::File(_));
    if !file {
        return if matches!(&*desc.borrow(), Desc::Shm(_)) { 0 } else { syscall::ESPIPE };
    }
    let Some(id) = table.get(fd).map(|f| vfs::inode(f.id)) else { return EBADF };
    let end = if len == 0 { u64::MAX } else { (offset + len) as u64 };
    if flags & SYNC_FILE_RANGE_WRITE != 0
        && let Some(o) = crate::task::cached(id)
        && !o.writeback(offset as u64, end)
    {
        return syscall::EIO;
    }
    if flags & SYNC_FILE_RANGE_WAIT_AFTER != 0 { fsync(table, fd) } else { 0 }
}

pub fn close_range(table: &mut Table, first: u64, last: u64, flags: u64, mut gone: impl FnMut(usize)) -> i64 {
    if flags & !(CLOSE_RANGE_UNSHARE | CLOSE_RANGE_CLOEXEC) != 0 || first > last {
        return EINVAL;
    }
    let end = last.saturating_add(1).min(table.files.len() as u64);
    for fd in first..end {
        if !table.is_open(fd) {
            continue;
        }
        if flags & CLOSE_RANGE_CLOEXEC != 0 {
            table.set_cloexec(fd, true);
            continue;
        }
        if let Some(f) = table.get(fd) {
            gone(f.id);
        }
        close(table, fd);
    }
    0
}

pub fn truncate_path(table: &Table, path: &str, len: u64) -> i64 {
    if (len as i64) < 0 {
        return EINVAL;
    }
    if path.is_empty() {
        return ENOENT;
    }
    let id = match target(table, AT_FDCWD, path, 0) {
        Ok(id) => id,
        Err(e) => return e,
    };
    let Ok(node) = table.node(id) else { return ENOENT };
    if node.is_dir() {
        return EISDIR;
    }
    if node.kind != Kind::File {
        return EINVAL;
    }
    if !table.writable(&node) {
        return EACCES;
    }
    match vfs::with(|fs| fs.truncate(id, len)).unwrap_or(Err(Error::NotFound)) {
        Ok(()) => 0,
        Err(e) => code(e),
    }
}

const FALLOC_FL_PUNCH_HOLE: u64 = 2;
const FALLOC_FL_ZERO_RANGE: u64 = 0x10;
const ZERO_CHUNK: u64 = 64 << 10;

pub fn fallocate(table: &Table, fd: u64, mode: u64, offset: u64, len: u64) -> i64 {
    if super::shm::is_shm_fd(table, fd) {
        return super::shm::fallocate(table, fd, mode, offset, len);
    }
    let Some(desc) = table.desc(fd) else { return EBADF };
    if (offset as i64) < 0 || (len as i64) <= 0 {
        return EINVAL;
    }
    if mode & FALLOC_FL_PUNCH_HOLE != 0 && mode & (FALLOC_FL_KEEP_SIZE | FALLOC_FL_ZERO_RANGE) != FALLOC_FL_KEEP_SIZE {
        return syscall::EOPNOTSUPP;
    }
    let file = match &*desc.borrow() {
        Desc::File(f) => *f,
        Desc::Pipe(end) => return if end.is_write() { syscall::ESPIPE } else { EBADF },
        _ => return ENODEV,
    };
    if !file.writable {
        return EBADF;
    }
    let Ok(node) = table.node(file.id) else { return ENOENT };
    if node.is_dir() {
        return EISDIR;
    }
    if node.kind != Kind::File {
        return ENODEV;
    }
    let Some(end) = offset.checked_add(len).filter(|e| *e <= i64::MAX as u64) else { return syscall::EFBIG };
    let ram = vfs::with(|fs| fs.volume_of(file.id).is_none()).unwrap_or(false);
    let keep = mode & FALLOC_FL_KEEP_SIZE != 0;
    let r = match mode & !FALLOC_FL_KEEP_SIZE {
        0 if end <= node.len => Ok(()),
        0 if keep => {
            let (_, free) = vfs::with(|fs| fs.space(file.id)).unwrap_or((0, 0));
            if end - node.len > free { Err(Error::NoSpace) } else { Ok(()) }
        }
        0 => vfs::with(|fs| fs.truncate(file.id, end)).unwrap_or(Err(Error::NotFound)),
        FALLOC_FL_PUNCH_HOLE if ram => zero(file.id, offset, end.min(node.len)),
        FALLOC_FL_ZERO_RANGE if ram => zero(file.id, offset, if keep { end.min(node.len) } else { end }),
        _ => return syscall::EOPNOTSUPP,
    };
    match r {
        Ok(()) => 0,
        Err(e) => code(e),
    }
}

fn zero(id: usize, from: u64, to: u64) -> Result<(), Error> {
    let block = alloc::vec![0u8; (to.saturating_sub(from)).min(ZERO_CHUNK) as usize];
    let mut at = from;
    while at < to {
        let n = (to - at).min(ZERO_CHUNK) as usize;
        vfs::with(|fs| fs.write_at(id, at, &block[..n])).unwrap_or(Err(Error::NotFound))?;
        at += n as u64;
    }
    Ok(())
}

pub fn watch_target(table: &Table, path: &str, follow: bool) -> Result<(usize, bool), i64> {
    if path.is_empty() {
        return Err(ENOENT);
    }
    table.check(&full_path(table, AT_FDCWD, path), false).map_err(code)?;
    let (id, real) = table.find(AT_FDCWD, path, follow).map_err(code)?;
    table.check(&real, false).map_err(code)?;
    let node = table.node(id).map_err(code)?;
    if !table.readable(&node) {
        return Err(EACCES);
    }
    Ok((vfs::inode(id), node.is_dir()))
}

pub fn fsync(table: &Table, fd: u64) -> i64 {
    let Some(file) = table.get(fd) else { return EBADF };
    if !crate::task::sync_file(vfs::inode(file.id)) {
        return syscall::EIO;
    }
    match vfs::with(|fs| fs.flush(file.id)).unwrap_or(Err(Error::NotFound)) {
        Ok(()) => 0,
        Err(e) => code(e),
    }
}

#[derive(Clone, Copy)]
struct Lock {
    file: usize,
    owner: u64,
    pid: u32,
    start: u64,
    end: u64,
    write: bool,
}

static LOCKS: crate::sync::SpinLock<Vec<Lock>> = crate::sync::SpinLock::new(Vec::new());

const F_RDLCK: u16 = 0;
const F_WRLCK: u16 = 1;
const F_UNLCK: u16 = 2;
const FLOCK_SIZE: u64 = 32;
const OFD: u64 = 1 << 63;

pub fn ofd_owner(desc: &Rc<RefCell<Desc>>) -> u64 {
    OFD | desc.as_ptr() as u64
}

#[derive(Clone, Copy, PartialEq)]
pub enum LockOp {
    Get,
    Set,
    Wait,
}

pub fn record_lock(table: &Table, task: &mut Task, fd: u64, owner: u64, pid: u32, op: LockOp, ptr: u64) -> i64 {
    let Some(file) = table.get(fd) else { return if table.is_open(fd) { EINVAL } else { EBADF } };
    let Some(mut raw) = task.read(ptr, FLOCK_SIZE) else { return EFAULT };
    let ofd = owner & OFD != 0;
    if ofd && raw[24..28] != [0; 4] {
        return EINVAL;
    }
    let pid = if ofd { u32::MAX } else { pid };
    let kind = u16::from_le_bytes([raw[0], raw[1]]);
    let start = i64::from_le_bytes(raw[8..16].try_into().unwrap());
    let len = i64::from_le_bytes(raw[16..24].try_into().unwrap());
    let base = match u16::from_le_bytes([raw[2], raw[3]]) {
        0 => 0,
        1 => file.offset as i64,
        2 => table.node(file.id).map_or(0, |n| n.len as i64),
        _ => return EINVAL,
    };
    let Some(from) = base.checked_add(start) else { return EINVAL };
    let (lo, hi) = match len {
        0 => (from, i64::MAX),
        l if l > 0 => (from, from.saturating_add(l - 1)),
        l => (from.saturating_add(l), from - 1),
    };
    if lo < 0 || kind > F_UNLCK {
        return EINVAL;
    }
    if op != LockOp::Get && kind == F_WRLCK && !file.writable {
        return EBADF;
    }
    let (lo, hi) = (lo as u64, if hi == i64::MAX { u64::MAX } else { hi as u64 });
    let id = vfs::inode(file.id);
    let locks = LOCKS.lock();
    let conflict = locks.iter().find(|l| l.file == id && l.owner != owner && l.start <= hi && lo <= l.end && (l.write || kind == F_WRLCK)).copied();
    if op == LockOp::Get {
        drop(locks);
        match conflict.filter(|_| kind != F_UNLCK) {
            None => raw[0..2].copy_from_slice(&F_UNLCK.to_le_bytes()),
            Some(l) => {
                raw[0..2].copy_from_slice(&(if l.write { F_WRLCK } else { F_RDLCK }).to_le_bytes());
                raw[2..4].copy_from_slice(&0u16.to_le_bytes());
                raw[8..16].copy_from_slice(&(l.start as i64).to_le_bytes());
                let span = if l.end == u64::MAX { 0 } else { (l.end - l.start + 1) as i64 };
                raw[16..24].copy_from_slice(&span.to_le_bytes());
                raw[24..28].copy_from_slice(&l.pid.to_le_bytes());
            }
        }
        return if task.write(ptr, &raw) { 0 } else { EFAULT };
    }
    drop(locks);
    place(id, owner, pid, (lo, hi), kind, op == LockOp::Wait)
}

fn place(id: usize, owner: u64, pid: u32, (lo, hi): (u64, u64), kind: u16, wait: bool) -> i64 {
    let mut locks = LOCKS.lock();
    let conflict = locks.iter().any(|l| l.file == id && l.owner != owner && l.start <= hi && lo <= l.end && (l.write || kind == F_WRLCK));
    if kind != F_UNLCK && conflict {
        return if wait { BLOCK } else { syscall::EAGAIN };
    }
    let mut kept = Vec::with_capacity(locks.len() + 2);
    for l in locks.drain(..) {
        if l.file != id || l.owner != owner || l.end < lo || hi < l.start {
            kept.push(l);
            continue;
        }
        if l.start < lo {
            kept.push(Lock { end: lo - 1, ..l });
        }
        if l.end > hi {
            kept.push(Lock { start: hi + 1, ..l });
        }
    }
    if kind != F_UNLCK {
        kept.push(Lock { file: id, owner, pid, start: lo, end: hi, write: kind == F_WRLCK });
    }
    *locks = kept;
    drop(locks);
    wake();
    0
}

const WHOLE: usize = 1 << (usize::BITS - 1);

pub fn flock(table: &Table, fd: u64, pid: u32, op: u64) -> i64 {
    let Some(desc) = table.desc(fd) else { return EBADF };
    let Some(file) = table.get(fd) else {
        return if matches!(&*desc.borrow(), Desc::Pipe(_) | Desc::Socket(_)) { EINVAL } else { 0 };
    };
    let kind = match op & !4 {
        1 => F_RDLCK,
        2 => F_WRLCK,
        8 => F_UNLCK,
        _ => return EINVAL,
    };
    place(vfs::inode(file.id) | WHOLE, pid as u64, pid, (0, u64::MAX), kind, op & 4 == 0)
}

pub fn drop_locks(owner: u64, file: Option<usize>) {
    let file = file.map(vfs::inode);
    let mut locks = LOCKS.lock();
    let before = locks.len();
    locks.retain(|l| l.owner != owner || file.is_some_and(|f| f != l.file & !WHOLE));
    let changed = locks.len() != before;
    drop(locks);
    if changed {
        wake();
    }
}

pub fn close(table: &mut Table, fd: u64) -> i64 {
    if !table.is_open(fd) {
        return EBADF;
    }
    let Some(file) = table.get(fd) else {
        table.clear(fd);
        return 0;
    };
    if vfs::with(|fs| fs.flush(file.id)).unwrap_or(Err(Error::NotFound)).is_err() {
        table.clear(fd);
        return syscall::EIO;
    }
    table.clear(fd);
    0
}

pub fn statx(task: &mut Task, table: &Table, dirfd: i64, path: &str, flags: u64, buf: u64) -> i64 {
    if task.read(buf, STATX).is_none() {
        return EFAULT;
    }
    let r = stat_path(table, task, dirfd, path, flags, buf);
    if r != 0 {
        return r;
    }
    let Some(st) = task.read(buf, 128) else { return EFAULT };
    let word = |at: usize| u32::from_le_bytes(st[at..at + 4].try_into().unwrap());
    let long = |at: usize| u64::from_le_bytes(st[at..at + 8].try_into().unwrap());
    let device = |v: u64| [((v >> 8) & 0xfff) as u32, ((v & 0xff) | ((v >> 12) & 0xfff00)) as u32];
    let mut out = [0u8; STATX as usize];
    out[0..4].copy_from_slice(&STATX_BASIC.to_le_bytes());
    out[4..8].copy_from_slice(&word(56).to_le_bytes());
    out[16..20].copy_from_slice(&word(20).to_le_bytes());
    out[20..24].copy_from_slice(&word(24).to_le_bytes());
    out[24..28].copy_from_slice(&word(28).to_le_bytes());
    out[28..30].copy_from_slice(&(word(16) as u16).to_le_bytes());
    out[32..40].copy_from_slice(&long(8).to_le_bytes());
    out[40..48].copy_from_slice(&long(48).to_le_bytes());
    out[48..56].copy_from_slice(&long(64).to_le_bytes());
    for (to, from) in [(64, 72), (96, 104), (112, 88)] {
        out[to..to + 8].copy_from_slice(&long(from).to_le_bytes());
        out[to + 8..to + 12].copy_from_slice(&(long(from + 8) as u32).to_le_bytes());
    }
    for (at, v) in [(128, long(32)), (136, long(0))] {
        let [major, minor] = device(v);
        out[at..at + 4].copy_from_slice(&major.to_le_bytes());
        out[at + 4..at + 8].copy_from_slice(&minor.to_le_bytes());
    }
    if task.write(buf, &out) { 0 } else { EFAULT }
}

fn own_rest(path: &str) -> Option<&str> {
    let me = format!("/proc/{}", crate::process::current());
    ["/proc/self", "/proc/thread-self", me.as_str()].iter().find_map(|p| path.strip_prefix(p)?.strip_prefix('/'))
}

fn own(path: String) -> String {
    let pid = crate::process::current();
    if pid == 0 {
        return path;
    }
    if path == "/proc/self" || path == "/proc/thread-self" {
        return format!("/proc/{pid}");
    }
    match own_rest(&path) {
        Some(rest) => format!("/proc/{pid}/{rest}"),
        None => path,
    }
}

pub fn open_own(task: &Task, table: &mut Table, dirfd: i64, path: &str, flags: u64) -> Option<i64> {
    let full = normalize(&full_path(table, dirfd, path));
    match own_rest(&full)? {
        "maps" => {
            if flags & (O_ACCMODE | O_CREAT | O_TRUNC) != 0 {
                return Some(EACCES);
            }
            let o = super::procfs::text(&own(full.clone()), task.maps().into_bytes());
            Some(table.install(Desc::Proc(o), flags & O_CLOEXEC != 0).map_or(syscall::EMFILE, |fd| fd as i64))
        }
        "exe" => Some(open(table, AT_FDCWD, &task.exe(), flags, 0)),
        _ => None,
    }
}
