use alloc::collections::VecDeque;
use alloc::format;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::RefCell;

use super::commands::{Ctx, Out};
use crate::app::{PERM_DRIVES, PERM_HOME};
use crate::syscall::{self, EACCES, EBADF, EFAULT, EEXIST, EINVAL, EISDIR, ENOENT, ENOSYS, ENOTDIR, EPERM};
use crate::task::Task;
use crate::vfs::{self, Error, Kind, Node, ROOT};

pub const FD_MAX: u64 = 64;
const AT_FDCWD: i64 = -100;
const AT_REMOVEDIR: u64 = 0x200;
const AT_EMPTY_PATH: u64 = 0x1000;
const AT_SYMLINK_NOFOLLOW: u64 = 0x100;
const AT_SYMLINK_FOLLOW: u64 = 0x400;
const O_NOFOLLOW: u64 = 0o100000;
const O_ACCMODE: u64 = 3;
const O_CREAT: u64 = 0o100;
const O_TRUNC: u64 = 0o1000;
const O_APPEND: u64 = 0o2000;
const O_DIRECTORY: u64 = 0o40000;
pub const O_NONBLOCK: u64 = 0o4000;
pub const O_CLOEXEC: u64 = 0o2000000;
const SEEK_SET: u64 = 0;
const SEEK_CUR: u64 = 1;
const SEEK_END: u64 = 2;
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
pub const PIPE_SIZE: usize = 64 << 10;
const PIPE_BUF: usize = 4096;

static EVENTS: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

pub fn events() -> u64 {
    EVENTS.load(core::sync::atomic::Ordering::Relaxed).wrapping_add(crate::net::events())
}

pub fn wake() {
    EVENTS.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
}

pub struct Pipe {
    buf: VecDeque<u8>,
    readers: u32,
    writers: u32,
}

impl Pipe {
    pub fn shared() -> Rc<RefCell<Pipe>> {
        Rc::new(RefCell::new(Pipe { buf: VecDeque::new(), readers: 0, writers: 0 }))
    }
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

    pub fn new(pipe: &Rc<RefCell<Pipe>>, write: bool, nonblock: bool) -> Self {
        let mut p = pipe.borrow_mut();
        if write {
            p.writers += 1;
        } else {
            p.readers += 1;
        }
        Self { pipe: pipe.clone(), write, nonblock }
    }

    pub fn is_write(&self) -> bool {
        self.write
    }

    pub fn queued(&self) -> usize {
        if self.write { 0 } else { self.pipe.borrow().buf.len() }
    }

    pub fn poll(&self) -> (bool, bool, bool) {
        let p = self.pipe.borrow();
        if self.write { (false, p.readers > 0 && p.buf.len() < PIPE_SIZE, p.readers == 0) } else { (!p.buf.is_empty(), false, p.writers == 0) }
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

pub enum Desc {
    File(File),
    Pipe(PipeEnd),
    Socket(super::sock::Socket),
    Terminal,
}

#[derive(Clone)]
struct Slot {
    desc: Rc<RefCell<Desc>>,
    cloexec: bool,
}

pub struct Table {
    files: [Option<Slot>; FD_MAX as usize],
    pub tty: Rc<RefCell<super::tty::Tty>>,
    pub group: bool,
    pub retry_until: Option<u64>,
    pub cwd: String,
    pub permissions: u32,
    pub home: String,
    uid: u32,
    gid: u32,
}

impl Table {
    pub fn new(ctx: &Ctx, permissions: u32) -> Self {
        let mut files = [const { None }; FD_MAX as usize];
        for f in files.iter_mut().take(3) {
            *f = Some(Slot { desc: Rc::new(RefCell::new(Desc::Terminal)), cloexec: false });
        }
        Self {
            files,
            tty: Rc::new(RefCell::new(super::tty::Tty::new())),
            group: false,
            retry_until: None,
            cwd: ctx.cwd.clone(),
            permissions,
            home: String::from(ctx.user.home),
            uid: ctx.user.uid,
            gid: ctx.user.gid,
        }
    }

    pub fn fork(&self) -> Self {
        Self {
            files: self.files.clone(),
            tty: self.tty.clone(),
            group: false,
            retry_until: None,
            cwd: self.cwd.clone(),
            permissions: self.permissions,
            home: self.home.clone(),
            uid: self.uid,
            gid: self.gid,
        }
    }

    pub fn exec(&mut self, permissions: u32) {
        for f in self.files.iter_mut() {
            if f.as_ref().is_some_and(|s| s.cloexec) {
                *f = None;
            }
        }
        self.permissions &= permissions;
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

    pub fn is_open(&self, fd: u64) -> bool {
        self.files.get(fd as usize).is_some_and(|s| s.is_some())
    }

    pub fn is_terminal(&self, fd: u64) -> bool {
        self.files.get(fd as usize).and_then(|s| s.as_ref()).is_some_and(|s| matches!(*s.desc.borrow(), Desc::Terminal))
    }

    fn free_from(&self, low: u64) -> Option<u64> {
        (low..FD_MAX).find(|&i| self.files[i as usize].is_none())
    }

    pub fn install(&mut self, desc: Desc, cloexec: bool) -> Option<u64> {
        let at = self.free_from(0)?;
        self.files[at as usize] = Some(Slot { desc: Rc::new(RefCell::new(desc)), cloexec });
        Some(at)
    }

    pub fn clear(&mut self, fd: u64) -> bool {
        match self.files.get_mut(fd as usize) {
            Some(slot @ Some(_)) => {
                *slot = None;
                true
            }
            _ => false,
        }
    }

    pub fn dup(&mut self, fd: u64) -> i64 {
        self.dup_from(fd, 0, false)
    }

    pub fn dup_from(&mut self, fd: u64, low: u64, cloexec: bool) -> i64 {
        let Some(slot) = self.files.get(fd as usize).cloned().flatten() else { return EBADF };
        let Some(at) = self.free_from(low) else { return syscall::EMFILE };
        self.files[at as usize] = Some(Slot { desc: slot.desc, cloexec });
        at as i64
    }

    pub fn dup3(&mut self, old: u64, new: u64, cloexec: bool) -> i64 {
        if new >= FD_MAX {
            return EBADF;
        }
        let Some(slot) = self.files.get(old as usize).cloned().flatten() else { return EBADF };
        if old == new {
            return EINVAL;
        }
        self.files[new as usize] = Some(Slot { desc: slot.desc, cloexec });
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
                    *f = file;
                }
                true
            }
            Some(None) => {
                self.files[fd as usize] = Some(Slot { desc: Rc::new(RefCell::new(Desc::File(file))), cloexec: false });
                true
            }
            None => false,
        }
    }

    pub fn pipe(&mut self, nonblock: bool, cloexec: bool) -> Result<(u64, u64), i64> {
        let pipe = Rc::new(RefCell::new(Pipe { buf: VecDeque::new(), readers: 0, writers: 0 }));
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

    pub fn uid(&self) -> u32 {
        self.uid
    }

    pub fn may(&self, path: &str, write: bool) -> bool {
        self.allowed(path, write)
    }

    fn allowed(&self, path: &str, write: bool) -> bool {
        let path = normalize(path);
        if path == "/dev/null" {
            return true;
        }
        if under(&path, &self.home) && self.permissions & PERM_HOME != 0 {
            return true;
        }
        if under(&path, vfs::VOLUMES) {
            return self.permissions & PERM_DRIVES != 0;
        }
        !write && (under(&path, "/Applications") || under(&path, vfs::PACKAGES) || under(&path, "/etc") || under(&path, "/System"))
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
        let base = if path.starts_with('/') {
            ROOT
        } else if dirfd == AT_FDCWD {
            vfs::with(|fs| fs.resolve(ROOT, &self.cwd)).unwrap_or(Err(Error::NotFound)).unwrap_or(ROOT)
        } else {
            self.get(dirfd as u64).ok_or(Error::NotFound)?.id
        };
        vfs::with(|fs| {
            let id = if follow { fs.resolve(base, path) } else { fs.resolve_link(base, path) }?;
            Ok((id, fs.path(id)))
        })
        .unwrap_or(Err(Error::NotFound))
    }

    fn node(&self, id: usize) -> Result<Node, Error> {
        vfs::with(|fs| fs.node(id)).flatten().ok_or(Error::NotFound)
    }

    fn check(&self, path: &str, write: bool) -> Result<(), Error> {
        if self.allowed(path, write) { Ok(()) } else { Err(Error::Permission) }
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
    let (at, real) = vfs::with(|fs| fs.resolve(ROOT, parent).map(|at| (at, fs.path(at)))).unwrap_or(Err(Error::NotFound))?;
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
        _ => syscall::EIO,
    }
}

pub fn open(table: &mut Table, dirfd: i64, path: &str, flags: u64, _mode: u64) -> i64 {
    let access = flags & O_ACCMODE;
    let writable = access == 1 || access == 2;
    let create = flags & O_CREAT != 0;
    let changes = writable || create || flags & O_TRUNC != 0;
    if let Err(e) = table.check(&full_path(table, dirfd, path), changes) {
        return code(e);
    }
    let found = if flags & O_NOFOLLOW != 0 { table.resolve_link(dirfd, path) } else { table.resolve(dirfd, path) };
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
            match vfs::with(|fs| fs.create(at, &name, false, table.uid, table.gid)).unwrap_or(Err(Error::NotFound)) {
                Ok(id) => id,
                Err(e) => return code(e),
            }
        }
        Err(e) => return code(e),
    };
    let Ok(node) = table.node(id) else { return ENOENT };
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
    if flags & O_TRUNC != 0 && !node.is_dir() {
        if !writable || !table.writable(&node) {
            return EACCES;
        }
        if let Err(e) = vfs::with(|fs| fs.truncate(id, 0)).unwrap_or(Err(Error::NotFound)) {
            return code(e);
        }
    }
    let file = File { id, offset: 0, append: flags & O_APPEND != 0, writable };
    match table.install(Desc::File(file), flags & O_CLOEXEC != 0) {
        Some(fd) => fd as i64,
        None => syscall::EMFILE,
    }
}

fn full_path(table: &Table, dirfd: i64, path: &str) -> String {
    if path.starts_with('/') {
        return String::from(path);
    }
    if dirfd == AT_FDCWD {
        return join(&table.cwd, path);
    }
    let dir = table.get(dirfd as u64).and_then(|f| vfs::with(|fs| fs.path(f.id))).unwrap_or_else(|| String::from("/"));
    join(&dir, path)
}

pub(super) fn pipe_read(task: &mut Task, end: &PipeEnd, ptr: u64, len: u64) -> i64 {
    if end.write {
        return EBADF;
    }
    let mut p = end.pipe.borrow_mut();
    if p.buf.is_empty() {
        return if p.writers == 0 {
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

pub fn read(ctx: &mut Ctx, task: &mut Task, table: &mut Table, fd: u64, ptr: u64, len: u64) -> i64 {
    let Some(desc) = table.desc(fd) else { return EBADF };
    if matches!(&*desc.borrow(), Desc::Socket(_)) {
        let mut retry = table.retry_until.take();
        let n = super::sock::read(task, table, fd, ptr, len, &mut retry);
        table.retry_until = if n == BLOCK { retry } else { None };
        return n;
    }
    match &*desc.borrow() {
        Desc::Terminal => return terminal_read(ctx, task, table, ptr, len),
        Desc::Pipe(end) => return if len == 0 { 0 } else { pipe_read(task, end, ptr, len.min(READ_MAX)) },
        Desc::File(_) | Desc::Socket(_) => {}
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
    match &*desc.borrow() {
        Desc::Terminal => {
            let len = len.min(READ_MAX);
            let Some(data) = task.read(ptr, len) else { return EFAULT };
            return if ctx.emit(out, &data) { len as i64 } else { syscall::EPIPE };
        }
        Desc::Pipe(end) => return if len == 0 { 0 } else { pipe_write(task, end, ptr, len.min(READ_MAX)) },
        Desc::File(_) | Desc::Socket(_) => {}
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
    let Some(file) = table.get(fd) else { return EBADF };
    let len = len.min(READ_MAX);
    let mut data = Vec::new();
    if data.try_reserve(len as usize).is_err() {
        return syscall::ENOMEM;
    }
    data.resize(len as usize, 0);
    match vfs::with(|fs| fs.read_at(file.id, offset, &mut data)).unwrap_or(Err(Error::NotFound)) {
        Ok(n) => if task.write(ptr, &data[..n]) { n as i64 } else { EFAULT },
        Err(e) => code(e),
    }
}

pub fn pwrite(task: &Task, table: &Table, fd: u64, ptr: u64, len: u64, offset: u64) -> i64 {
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
    if task.write(ptr, &stat_bytes(&node, file.id as u64)) { 0 } else { EFAULT }
}

pub fn stat_path(table: &Table, task: &mut Task, dirfd: i64, path: &str, flags: u64, ptr: u64) -> i64 {
    if flags & AT_EMPTY_PATH != 0 && path.is_empty() {
        let Some(file) = table.get(dirfd as u64) else { return ENOENT };
        let Ok(node) = table.node(file.id) else { return ENOENT };
        return if task.write(ptr, &stat_bytes(&node, file.id as u64)) { 0 } else { EFAULT };
    }
    let found = if flags & AT_SYMLINK_NOFOLLOW != 0 { table.resolve_link(dirfd, path) } else { table.resolve(dirfd, path) };
    let (id, real) = match found {
        Ok(v) => v,
        Err(e) => return code(e),
    };
    if let Err(e) = table.check(&real, false) {
        return code(e);
    }
    let Ok(node) = table.node(id) else { return ENOENT };
    if task.write(ptr, &stat_bytes(&node, id as u64)) { 0 } else { EFAULT }
}

fn stat_bytes(node: &Node, ino: u64) -> [u8; 128] {
    let mut out = [0u8; 128];
    let kind = match node.kind {
        Kind::Dir => 0o040000u32,
        Kind::Link => 0o120000,
        Kind::Null => 0o020000,
        Kind::File => 0o100000,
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

pub fn getdents(task: &mut Task, table: &mut Table, fd: u64, ptr: u64, len: u64) -> i64 {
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
    let mut out = Vec::new();
    let mut index = file.offset as usize;
    while index < kids.len() {
        let Ok(child) = table.node(kids[index]) else { break };
        let name = child.name.as_bytes();
        let size = (19 + name.len() + 1 + 7) & !7;
        if out.len() + size > len as usize {
            break;
        }
        let mut row = [0u8; 24];
        let kind = match child.kind {
            Kind::Dir => DT_DIR,
            Kind::Link => DT_LNK,
            _ => DT_REG,
        };
        row[..8].copy_from_slice(&((kids[index] as u64) + 1).to_le_bytes());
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
    if task.write(ptr, &out) { out.len() as i64 } else { EFAULT }
}

pub fn mkdir(table: &Table, dirfd: i64, path: &str, _mode: u64) -> i64 {
    let full = full_path(table, dirfd, path);
    if let Err(e) = table.check(&full, true) {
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
    match vfs::with(|fs| fs.create(parent, &name, true, table.uid, table.gid)).unwrap_or(Err(Error::NotFound)) {
        Ok(_) => 0,
        Err(e) => code(e),
    }
}

pub fn unlink(table: &Table, dirfd: i64, path: &str, flags: u64) -> i64 {
    let full = full_path(table, dirfd, path);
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
    match vfs::with(|fs| fs.rename(id, parent, &name)).unwrap_or(Err(Error::NotFound)) {
        Ok(()) => 0,
        Err(e) => code(e),
    }
}

pub fn readlink(table: &Table, task: &mut Task, dirfd: i64, path: &str, ptr: u64, len: u64) -> i64 {
    if len == 0 || len > i32::MAX as u64 {
        return EINVAL;
    }
    let (id, real) = match table.resolve_link(dirfd, path) {
        Ok(v) => v,
        Err(e) => return code(e),
    };
    if let Err(e) = table.check(&real, false) {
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
    let cwd = table.cwd.as_bytes();
    if cwd.len() + 1 > len as usize {
        return syscall::ERANGE;
    }
    let mut out = Vec::new();
    out.extend_from_slice(cwd);
    out.push(0);
    if task.write(ptr, &out) { out.len() as i64 } else { EFAULT }
}

pub fn chdir(table: &mut Table, path: &str) -> i64 {
    if let Err(e) = table.check(path, false) {
        return code(e);
    }
    let Ok((id, full)) = table.resolve(AT_FDCWD, path) else { return ENOENT };
    let Ok(node) = table.node(id) else { return ENOENT };
    if !node.is_dir() {
        return ENOTDIR;
    }
    if !table.readable(&node) {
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
    table.cwd = vfs::with(|fs| fs.path(file.id)).unwrap_or_else(|| String::from("/"));
    0
}

pub fn access(table: &Table, dirfd: i64, path: &str, mode: u64) -> i64 {
    let full = full_path(table, dirfd, path);
    let write = mode & 2 != 0;
    if let Err(e) = table.check(&full, write) {
        return code(e);
    }
    let (id, real) = match table.resolve(dirfd, path) {
        Ok(v) => v,
        Err(e) => return code(e),
    };
    if let Err(e) = table.check(&real, write) {
        return code(e);
    }
    let Ok(node) = table.node(id) else { return ENOENT };
    if mode & 4 != 0 && !table.readable(&node) {
        return EACCES;
    }
    if write && !table.writable(&node) {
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

pub fn chmod(table: &Table, dirfd: i64, path: &str, mode: u64) -> i64 {
    match target(table, dirfd, path, 0) {
        Ok(id) => set_mode(table, id, mode),
        Err(e) => e,
    }
}

pub fn fchmod(table: &Table, fd: u64, mode: u64) -> i64 {
    match table.get(fd) {
        Some(file) => set_mode(table, file.id, mode),
        None => EBADF,
    }
}

pub fn chown(table: &Table, dirfd: i64, path: &str, uid: u64, gid: u64, flags: u64) -> i64 {
    match target(table, dirfd, path, flags) {
        Ok(id) => set_owner(table, id, uid, gid),
        Err(e) => e,
    }
}

pub fn fchown(table: &Table, fd: u64, uid: u64, gid: u64) -> i64 {
    match table.get(fd) {
        Some(file) => set_owner(table, file.id, uid, gid),
        None => EBADF,
    }
}

pub fn truncate(table: &Table, fd: u64, len: u64) -> i64 {
    let Some(file) = table.get(fd) else { return EBADF };
    if !file.writable {
        return EBADF;
    }
    match vfs::with(|fs| fs.truncate(file.id, len)).unwrap_or(Err(Error::NotFound)) {
        Ok(()) => 0,
        Err(e) => code(e),
    }
}

pub fn fsync(table: &Table, fd: u64) -> i64 {
    let Some(file) = table.get(fd) else { return EBADF };
    match vfs::with(|fs| fs.flush(file.id)).unwrap_or(Err(Error::NotFound)) {
        Ok(()) => 0,
        Err(e) => code(e),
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

pub fn statx() -> i64 {
    ENOSYS
}
