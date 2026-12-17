use alloc::format;
use alloc::rc::{Rc, Weak};
use alloc::string::String;
use alloc::sync::{Arc, Weak as Mark};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};

use super::files::{self, BLOCK, Desc, Table};
use crate::sync::SpinLock;
use crate::syscall::{self, EACCES, EBADF, EBUSY, EEXIST, EFAULT, EFBIG, EINVAL, ENOENT, ENOSPC, EPERM, ERANGE};
use crate::task::{self, MapError, Object, Task};
use crate::{clock, process, timer};

pub const DIR: &str = "/dev/shm";
const O_ACCMODE: u64 = 3;
const O_CREAT: u64 = 0o100;
const O_EXCL: u64 = 0o200;
const O_TRUNC: u64 = 0o1000;
const O_APPEND: u64 = 0o2000;
const NAME_MAX: usize = 255;
const MFD_CLOEXEC: u64 = 1;
const MFD_ALLOW_SEALING: u64 = 2;
const MFD_FLAGS: u64 = MFD_CLOEXEC | MFD_ALLOW_SEALING | 4 | 8;
const F_SEAL_SEAL: u32 = 1;
const F_SEAL_SHRINK: u32 = 2;
const F_SEAL_GROW: u32 = 4;
const F_SEAL_WRITE: u32 = 8;
const F_SEAL_FUTURE_WRITE: u32 = 0x10;
const SEALS: u32 = F_SEAL_SEAL | F_SEAL_SHRINK | F_SEAL_GROW | F_SEAL_WRITE | F_SEAL_FUTURE_WRITE;
const FALLOC_FL_KEEP_SIZE: u64 = 1;
const SEEK_SET: u64 = 0;
const SEEK_CUR: u64 = 1;
const SEEK_END: u64 = 2;
const SEEK_DATA: u64 = 3;
const SEEK_HOLE: u64 = 4;
const IO_MAX: u64 = 1 << 20;
const PROT_READ: u64 = 1;
const PROT_WRITE: u64 = 2;
const MAP_FIXED: u64 = 0x10;
const MAP_FIXED_NOREPLACE: u64 = 0x100000;

pub(super) const IPC_PRIVATE: u64 = 0;
pub(super) const IPC_CREAT: u64 = 0o1000;
pub(super) const IPC_EXCL: u64 = 0o2000;
const IPC_NOWAIT: u16 = 0o4000;
const SEM_UNDO: u16 = 0o10000;
pub(super) const IPC_RMID: u64 = 0;
pub(super) const IPC_SET: u64 = 1;
pub(super) const IPC_STAT: u64 = 2;
pub(super) const IPC_INFO: u64 = 3;
const SHM_RDONLY: u64 = 0o10000;
const SHM_RND: u64 = 0o20000;
const SHM_REMAP: u64 = 0o40000;
const SHM_EXEC: u64 = 0o100000;
const SHM_LOCK: u64 = 11;
const SHM_UNLOCK: u64 = 12;
const SHM_STAT: u64 = 13;
const SHM_INFO: u64 = 14;
const SHM_STAT_ANY: u64 = 15;
const GETPID: u64 = 11;
const GETVAL: u64 = 12;
const GETALL: u64 = 13;
const GETNCNT: u64 = 14;
const GETZCNT: u64 = 15;
const SETVAL: u64 = 16;
const SETALL: u64 = 17;
const SEM_STAT: u64 = 18;
const SEM_INFO: u64 = 19;
const SEM_STAT_ANY: u64 = 20;
const SHMMNI: usize = 4096;
const SEMMNI: usize = 32000;
const SEMMSL: u64 = 32000;
const SEMOPM: u64 = 500;
/// How many semaphores all processes together may owe something on with SEM_UNDO.
const SEMMNU: usize = 32000;
const SEMVMX: i32 = 32767;
const SEMBUF: u64 = 6;
pub(super) const PERM: usize = 48;
const SHMID_DS: usize = 112;
const SEMID_DS: usize = 88;
pub(super) const EIDRM: i64 = -43;
pub(super) const E2BIG: i64 = -7;
const ENXIO: i64 = -6;
const ENODEV: i64 = -19;

static INODES: AtomicU64 = AtomicU64::new(0x7ffd_0000);
static FUTEX_BUCKETS: [AtomicU64; 64] = [const { AtomicU64::new(0) }; 64];
static FUTEX_POSTS: AtomicU64 = AtomicU64::new(0);

fn bucket(key: u64) -> &'static AtomicU64 {
    &FUTEX_BUCKETS[((key >> 2) ^ (key >> 12)) as usize % FUTEX_BUCKETS.len()]
}

pub fn futex_seen(key: u64) -> u64 {
    bucket(key).load(Ordering::Acquire)
}

pub fn futex_moved(key: u64, seen: u64) -> bool {
    key & task::SHARED_KEY != 0 && futex_seen(key) != seen
}

pub fn futex_post(key: u64) {
    if key & task::SHARED_KEY == 0 {
        return;
    }
    crate::futex::wake(crate::futex::Key::shared(key), u32::MAX, crate::futex::ALL_BITS);
    futex_post_others(key);
}

pub fn futex_post_others(key: u64) {
    if key & task::SHARED_KEY == 0 {
        return;
    }
    bucket(key).fetch_add(1, Ordering::AcqRel);
    FUTEX_POSTS.fetch_add(1, Ordering::AcqRel);
}

pub fn futex_posts() -> u64 {
    FUTEX_POSTS.load(Ordering::Acquire).wrapping_add(crate::smp::notes())
}

pub struct Shm {
    pub object: Rc<Object>,
    pub offset: u64,
    pub readable: bool,
    pub writable: bool,
    pub append: bool,
    pub name: String,
    pub ino: u64,
    pub mode: u32,
    pub uid: u32,
    pub gid: u32,
    pub memfd: bool,
}

struct Entry {
    name: String,
    object: Rc<Object>,
    ino: u64,
    mode: u32,
    uid: u32,
    gid: u32,
}

struct Names(Vec<Entry>);

unsafe impl Send for Names {}

static NAMES: SpinLock<Names> = SpinLock::new(Names(Vec::new()));

fn inode() -> u64 {
    INODES.fetch_add(1, Ordering::Relaxed)
}

pub(super) fn allows(mode: u32, owner: (u32, u32), table: &Table, want: u32) -> bool {
    let uid = table.uid();
    if uid == 0 {
        return true;
    }
    let bits = if uid == owner.0 {
        mode >> 6
    } else if table.groups.contains(&owner.1) || table.gid() == owner.1 {
        mode >> 3
    } else {
        mode
    };
    bits & want == want
}

fn name_of(path: &str) -> Option<&str> {
    let name = path.strip_prefix(DIR)?.strip_prefix('/')?;
    (!name.is_empty() && name.len() <= NAME_MAX && !name.contains('/')).then_some(name)
}

pub fn names() -> Vec<(String, u64)> {
    NAMES.lock().0.iter().map(|e| (e.name.clone(), e.ino)).collect()
}

pub fn is_shm(path: &str) -> bool {
    path.strip_prefix(DIR).is_some_and(|rest| rest.starts_with('/') && rest.len() > 1)
}

pub fn open(table: &mut Table, path: &str, flags: u64, mode: u64) -> i64 {
    let Some(name) = name_of(path) else { return EINVAL };
    let access = flags & O_ACCMODE;
    let (readable, writable) = (access != 1, access == 1 || access == 2);
    let mut names = NAMES.lock();
    let entry = match names.0.iter().position(|e| e.name == name) {
        Some(i) => {
            if flags & O_CREAT != 0 && flags & O_EXCL != 0 {
                return EEXIST;
            }
            let e = &names.0[i];
            let want = if readable { 4 } else { 0 } | if writable { 2 } else { 0 };
            if !allows(e.mode, (e.uid, e.gid), table, want) {
                return EACCES;
            }
            if flags & O_TRUNC != 0 && writable {
                e.object.resize(0);
            }
            i
        }
        None if flags & O_CREAT != 0 => {
            if names.0.try_reserve(1).is_err() {
                return syscall::ENOMEM;
            }
            names.0.push(Entry { name: String::from(name), object: Object::new(0), ino: inode(), mode: (mode & 0o7777) as u32, uid: table.uid(), gid: table.gid() });
            names.0.len() - 1
        }
        None => return ENOENT,
    };
    let e = &names.0[entry];
    let shm = Shm {
        object: e.object.clone(),
        offset: 0,
        readable,
        writable,
        append: flags & O_APPEND != 0,
        name: format!("{DIR}/{name}"),
        ino: e.ino,
        mode: e.mode,
        uid: e.uid,
        gid: e.gid,
        memfd: false,
    };
    drop(names);
    table.install(Desc::Shm(shm), flags & files::O_CLOEXEC != 0).map_or(syscall::EMFILE, |fd| fd as i64)
}

pub fn unlink(table: &Table, path: &str) -> i64 {
    let Some(name) = name_of(path) else { return ENOENT };
    let mut names = NAMES.lock();
    let Some(i) = names.0.iter().position(|e| e.name == name) else { return ENOENT };
    let e = &names.0[i];
    if table.uid() != 0 && table.uid() != e.uid {
        return EPERM;
    }
    let gone = names.0.remove(i);
    drop(names);
    drop(gone);
    0
}

/// link(2) between two names here. `sem_open` makes a named semaphore this way:
/// a temporary file, then a link to the real name.
pub fn link(old: &str, new: &str) -> i64 {
    let (Some(old), Some(new)) = (name_of(old), name_of(new)) else { return syscall::EXDEV };
    let mut names = NAMES.lock();
    let Some(i) = names.0.iter().position(|e| e.name == old) else { return ENOENT };
    if names.0.iter().any(|e| e.name == new) {
        return EEXIST;
    }
    if names.0.try_reserve(1).is_err() {
        return syscall::ENOMEM;
    }
    let e = &names.0[i];
    let made = Entry { name: String::from(new), object: e.object.clone(), ino: e.ino, mode: e.mode, uid: e.uid, gid: e.gid };
    names.0.push(made);
    0
}

/// rename(2) between two names here. The folder is sticky, so only the owner of
/// a file, or root, takes it away or puts another in its place.
pub fn rename(table: &Table, old: &str, new: &str) -> i64 {
    let (Some(old), Some(new)) = (name_of(old), name_of(new)) else { return syscall::EXDEV };
    let mine = |e: &Entry| table.uid() == 0 || table.uid() == e.uid;
    let mut names = NAMES.lock();
    let Some(i) = names.0.iter().position(|e| e.name == old) else { return ENOENT };
    let there = names.0.iter().position(|e| e.name == new);
    if !mine(&names.0[i]) || there.is_some_and(|j| !mine(&names.0[j])) {
        return EPERM;
    }
    // Two names of one file: POSIX says to do nothing.
    if there.is_some_and(|j| names.0[j].ino == names.0[i].ino) {
        return 0;
    }
    names.0[i].name = String::from(new);
    let gone = there.map(|j| names.0.remove(j));
    drop(names);
    drop(gone);
    0
}

pub fn stat_bytes(ino: u64, mode: u32, uid: u32, gid: u32, size: u64) -> [u8; 128] {
    let mut out = super::dev::stat_bytes(ino, mode, uid, gid, 0);
    out[48..56].copy_from_slice(&size.to_le_bytes());
    out[56..60].copy_from_slice(&4096u32.to_le_bytes());
    out[64..72].copy_from_slice(&size.div_ceil(512).to_le_bytes());
    let now = clock::now().to_le_bytes();
    for at in [72, 88, 104] {
        out[at..at + 8].copy_from_slice(&now);
    }
    out
}

pub fn stat_path(path: &str) -> Result<[u8; 128], i64> {
    let Some(name) = name_of(path) else { return Err(ENOENT) };
    let names = NAMES.lock();
    let e = names.0.iter().find(|e| e.name == name).ok_or(ENOENT)?;
    Ok(stat_bytes(e.ino, 0o100000 | e.mode, e.uid, e.gid, e.object.size()))
}

pub fn memfd_create(task: &Task, table: &mut Table, at: u64, flags: u64) -> i64 {
    if flags & !MFD_FLAGS != 0 {
        return EINVAL;
    }
    let Some(name) = super::app::path_of(task, at) else { return EFAULT };
    if name.len() > 249 {
        return EINVAL;
    }
    let object = Object::new(0);
    if flags & MFD_ALLOW_SEALING == 0 {
        object.set_seals(F_SEAL_SEAL);
    }
    let shm = Shm {
        object,
        offset: 0,
        readable: true,
        writable: true,
        append: false,
        name: format!("/memfd:{name} (deleted)"),
        ino: inode(),
        mode: 0o777,
        uid: table.uid(),
        gid: table.gid(),
        memfd: true,
    };
    table.install(Desc::Shm(shm), flags & MFD_CLOEXEC != 0).map_or(syscall::EMFILE, |fd| fd as i64)
}

fn with<R>(table: &Table, fd: u64, f: impl FnOnce(&mut Shm) -> R) -> Option<R> {
    let desc = table.desc(fd)?;
    let mut d = desc.borrow_mut();
    match &mut *d {
        Desc::Shm(s) => Some(f(s)),
        _ => None,
    }
}

pub fn is_shm_fd(table: &Table, fd: u64) -> bool {
    with(table, fd, |_| ()).is_some()
}

fn written(object: &Object) -> bool {
    object.seals() & (F_SEAL_WRITE | F_SEAL_FUTURE_WRITE) != 0
}

fn fits(object: &Object, end: u64) -> Result<(), i64> {
    let seals = object.seals();
    if end > task::OBJECT_MAX {
        return Err(EFBIG);
    }
    if end > object.size() && seals & F_SEAL_GROW != 0 {
        return Err(EPERM);
    }
    Ok(())
}

pub fn read(task: &mut Task, s: &mut Shm, ptr: u64, len: u64, at: Option<u64>) -> i64 {
    if !s.readable {
        return EBADF;
    }
    let offset = at.unwrap_or(s.offset);
    let mut data = Vec::new();
    if data.try_reserve(len.min(IO_MAX) as usize).is_err() {
        return syscall::ENOMEM;
    }
    data.resize(len.min(IO_MAX) as usize, 0);
    let n = s.object.read(offset, &mut data);
    if !task.write(ptr, &data[..n]) {
        return EFAULT;
    }
    if at.is_none() {
        s.offset += n as u64;
    }
    n as i64
}

pub fn write(task: &Task, s: &mut Shm, ptr: u64, len: u64, at: Option<u64>) -> i64 {
    if !s.writable {
        return EBADF;
    }
    if written(&s.object) {
        return EPERM;
    }
    let len = len.min(IO_MAX);
    let Some(data) = task.read(ptr, len) else { return EFAULT };
    let offset = match at {
        Some(o) => o,
        None if s.append => s.object.size(),
        None => s.offset,
    };
    let Some(end) = offset.checked_add(len) else { return EINVAL };
    if let Err(e) = fits(&s.object, end) {
        return e;
    }
    if !s.object.write(offset, &data) {
        return ENOSPC;
    }
    if at.is_none() {
        s.offset = end;
    }
    len as i64
}

pub fn lseek(s: &mut Shm, offset: i64, whence: u64) -> i64 {
    let size = s.object.size();
    let base = match whence {
        SEEK_SET => 0,
        SEEK_CUR => s.offset,
        SEEK_END => size,
        SEEK_DATA | SEEK_HOLE => {
            let Some(at) = u64::try_from(offset).ok().filter(|&o| o < size) else { return ENXIO };
            s.offset = if whence == SEEK_DATA { at } else { size };
            return s.offset as i64;
        }
        _ => return EINVAL,
    };
    let Some(at) = base.checked_add_signed(offset).filter(|&v| v <= i64::MAX as u64) else { return EINVAL };
    s.offset = at;
    at as i64
}

pub fn fstat(s: &Shm) -> [u8; 128] {
    stat_bytes(s.ino, 0o100000 | s.mode, s.uid, s.gid, s.object.size())
}

pub fn truncate(s: &Shm, len: u64) -> i64 {
    if !s.writable {
        return EINVAL;
    }
    let seals = s.object.seals();
    if len > task::OBJECT_MAX {
        return EFBIG;
    }
    if (len < s.object.size() && seals & F_SEAL_SHRINK != 0) || (len > s.object.size() && seals & F_SEAL_GROW != 0) {
        return EPERM;
    }
    s.object.resize(len);
    0
}

pub fn fallocate(table: &Table, fd: u64, mode: u64, offset: u64, len: u64) -> i64 {
    with(table, fd, |s| {
        if !s.writable {
            return EBADF;
        }
        let Some(end) = offset.checked_add(len).filter(|_| len > 0) else { return EINVAL };
        if mode & !FALLOC_FL_KEEP_SIZE != 0 {
            return syscall::EOPNOTSUPP;
        }
        if let Err(e) = fits(&s.object, end) {
            return e;
        }
        if mode & FALLOC_FL_KEEP_SIZE == 0 && end > s.object.size() {
            s.object.resize(end);
        }
        0
    })
    .unwrap_or_else(|| if table.is_open(fd) { ENODEV } else { EBADF })
}

pub fn seals(table: &Table, fd: u64, add: Option<u32>) -> i64 {
    with(table, fd, |s| {
        if !s.memfd && add.is_some() {
            return EPERM;
        }
        let now = s.object.seals();
        let Some(more) = add else { return now as i64 };
        if more & !SEALS != 0 {
            return EINVAL;
        }
        if !s.writable {
            return EPERM;
        }
        if now & F_SEAL_SEAL != 0 {
            return EPERM;
        }
        if more & F_SEAL_WRITE != 0 && s.object.writers() > 0 {
            return EBUSY;
        }
        s.object.set_seals(now | more);
        0
    })
    .unwrap_or(EINVAL)
}

pub fn map(task: &mut Task, s: &Shm, [at, len, prot, flags, offset]: [u64; 5]) -> Result<u64, MapError> {
    if !s.readable {
        return Err(MapError::Access);
    }
    let shared = matches!(flags & 0xf, 1 | 3);
    if !shared {
        let base = task.mmap(at, len, PROT_READ | PROT_WRITE, (flags & !0xf) | 2 | 0x20)?;
        let mut buf = alloc::vec![0u8; len.min(IO_MAX) as usize];
        let mut done = 0;
        while done < len {
            let n = (len - done).min(IO_MAX) as usize;
            let got = s.object.read(offset + done, &mut buf[..n]);
            if got == 0 {
                break;
            }
            if !task.write(base + done, &buf[..got]) {
                let _ = task.munmap(base, len);
                return Err(MapError::Fault);
            }
            done += got as u64;
        }
        if prot != PROT_READ | PROT_WRITE
            && let Err(e) = task.mprotect(base, len, prot)
        {
            let _ = task.munmap(base, len);
            return Err(e);
        }
        return Ok(base);
    }
    if prot & PROT_WRITE != 0 && written(&s.object) {
        return Err(MapError::Access);
    }
    task.map_object(at, len, prot, flags, (s.object.clone(), offset, s.writable && !written(&s.object)))
}

pub(super) fn perm_bytes(key: i32, owner: [u32; 4], mode: u32, seq: u32) -> [u8; PERM] {
    let mut b = [0u8; PERM];
    b[0..4].copy_from_slice(&key.to_le_bytes());
    for (k, v) in owner.iter().enumerate() {
        b[4 + k * 4..8 + k * 4].copy_from_slice(&v.to_le_bytes());
    }
    b[20..24].copy_from_slice(&mode.to_le_bytes());
    b[24..28].copy_from_slice(&seq.to_le_bytes());
    b
}

enum Hold {
    Live(Rc<Object>),
    Gone(Weak<Object>),
}

struct Segment {
    id: i32,
    key: i32,
    hold: Hold,
    size: u64,
    mode: u32,
    owner: [u32; 4],
    cpid: u32,
    lpid: u32,
    times: [u64; 3],
}

impl Segment {
    fn attached(&self) -> u64 {
        match &self.hold {
            Hold::Live(o) => Rc::strong_count(o) as u64 - 1,
            Hold::Gone(w) => w.strong_count() as u64,
        }
    }

    fn holds(&self, object: &Rc<Object>) -> bool {
        match &self.hold {
            Hold::Live(o) => Rc::ptr_eq(o, object),
            Hold::Gone(w) => core::ptr::eq(w.as_ptr(), Rc::as_ptr(object)),
        }
    }
}

struct SemSet {
    id: i32,
    key: i32,
    mode: u32,
    owner: [u32; 4],
    values: Vec<u16>,
    pids: Vec<u32>,
    times: [u64; 2],
    waiters: Vec<Waiter>,
}

/// A thread blocked in semop(2): the semaphore it waits on, and whether it waits for zero or for a
/// rise. The mark goes with the wait, however that ends.
struct Waiter {
    on: usize,
    zero: bool,
    mark: Mark<()>,
}

/// What a process has added to a semaphore with SEM_UNDO, to be taken back when it ends. A process
/// that gives back what it took owes nothing, and has no entry.
struct Debt {
    pid: u32,
    set: i32,
    on: usize,
    by: i32,
}

struct Ipc {
    segments: Vec<Segment>,
    sets: Vec<SemSet>,
    debts: Vec<Debt>,
    next: i32,
}

unsafe impl Send for Ipc {}

static IPC: SpinLock<Ipc> = SpinLock::new(Ipc { segments: Vec::new(), sets: Vec::new(), debts: Vec::new(), next: 1 });

impl Ipc {
    fn id(&mut self) -> i32 {
        let id = self.next;
        self.next = if self.next >= i32::MAX - 1 { 1 } else { self.next + 1 };
        id
    }

    fn tidy(&mut self) {
        self.segments.retain(|s| !matches!(&s.hold, Hold::Gone(w) if w.strong_count() == 0));
    }
}

/// Take back what a process that ended owed with SEM_UNDO, as far as the values allow, and wake
/// who waits for it: a lock whose owner was killed opens again.
pub fn undo(pid: u32) {
    let mut ipc = IPC.lock();
    if ipc.debts.iter().all(|d| d.pid != pid) {
        return;
    }
    let Ipc { sets, debts, .. } = &mut *ipc;
    let mut touched: Vec<i32> = Vec::new();
    debts.retain(|d| {
        if d.pid != pid {
            return true;
        }
        if let Some(set) = sets.iter_mut().find(|s| s.id == d.set) {
            set.values[d.on] = (set.values[d.on] as i32 - d.by).clamp(0, SEMVMX) as u16;
            set.pids[d.on] = pid;
            if !touched.contains(&d.set) {
                touched.push(d.set);
            }
        }
        false
    });
    drop(ipc);
    for id in touched {
        files::stir(sem_key(id as u64));
    }
}

pub(super) fn may_change(owner: [u32; 4], table: &Table) -> bool {
    table.uid() == 0 || table.uid() == owner[0] || table.uid() == owner[2]
}

pub(super) fn owner_of(table: &Table) -> [u32; 4] {
    [table.uid(), table.gid(), table.uid(), table.gid()]
}

pub fn shmget(table: &Table, key: u64, size: u64, flags: u64) -> i64 {
    let key = key as i32;
    let mut ipc = IPC.lock();
    ipc.tidy();
    if key as u64 != IPC_PRIVATE
        && let Some(s) = ipc.segments.iter().find(|s| s.key == key && matches!(s.hold, Hold::Live(_)))
    {
        if flags & IPC_CREAT != 0 && flags & IPC_EXCL != 0 {
            return EEXIST;
        }
        if size > s.size {
            return EINVAL;
        }
        let want = ((flags >> 6) & 7) as u32;
        if !allows(s.mode, (s.owner[0], s.owner[1]), table, want & 6) {
            return EACCES;
        }
        return s.id as i64;
    }
    if key as u64 != IPC_PRIVATE && flags & IPC_CREAT == 0 {
        return ENOENT;
    }
    if size == 0 || size > task::OBJECT_MAX {
        return EINVAL;
    }
    if ipc.segments.len() >= SHMMNI || ipc.segments.try_reserve(1).is_err() {
        return ENOSPC;
    }
    let id = ipc.id();
    let now = clock::now();
    let object = Object::new(size.next_multiple_of(task::PAGE));
    ipc.segments.push(Segment { id, key, hold: Hold::Live(object), size, mode: (flags & 0o777) as u32, owner: owner_of(table), cpid: process::current(), lpid: 0, times: [0, 0, now] });
    id as i64
}

pub fn shmat(task: &mut Task, table: &Table, id: u64, at: u64, flags: u64) -> i64 {
    let mut ipc = IPC.lock();
    let Some(s) = ipc.segments.iter_mut().find(|s| s.id == id as i32) else { return EINVAL };
    let Hold::Live(object) = &s.hold else { return EIDRM };
    let readonly = flags & SHM_RDONLY != 0;
    if flags & SHM_EXEC != 0 {
        return EACCES;
    }
    if !allows(s.mode, (s.owner[0], s.owner[1]), table, if readonly { 4 } else { 6 }) {
        return EACCES;
    }
    let at = if flags & SHM_RND != 0 { at & !(task::PAGE - 1) } else { at };
    if !at.is_multiple_of(task::PAGE) {
        return EINVAL;
    }
    let fixed = match (at, flags & SHM_REMAP != 0) {
        (0, _) => 0,
        (_, true) => MAP_FIXED,
        (_, false) => MAP_FIXED_NOREPLACE,
    };
    let prot = if readonly { PROT_READ } else { PROT_READ | PROT_WRITE };
    let backing = (object.clone(), 0, !readonly);
    let size = s.size;
    match task.map_object(at, size, prot, fixed, backing) {
        Ok(base) => {
            s.lpid = process::current();
            s.times[0] = clock::now();
            base as i64
        }
        Err(MapError::Exists) => EINVAL,
        Err(MapError::NoMemory) => syscall::ENOMEM,
        Err(MapError::Access) => EACCES,
        Err(_) => EINVAL,
    }
}

pub fn shmdt(task: &mut Task, at: u64) -> i64 {
    let Some((object, span)) = task.object_at(at) else { return EINVAL };
    let mut ipc = IPC.lock();
    let Some(s) = ipc.segments.iter_mut().find(|s| s.holds(&object)) else { return EINVAL };
    s.lpid = process::current();
    s.times[1] = clock::now();
    drop(ipc);
    drop(object);
    let _ = task.munmap(at, span);
    IPC.lock().tidy();
    0
}

pub fn shmctl(task: &mut Task, table: &Table, id: u64, cmd: u64, buf: u64) -> i64 {
    let cmd = cmd & 0xff;
    let mut ipc = IPC.lock();
    ipc.tidy();
    if matches!(cmd, IPC_INFO | SHM_INFO) {
        let mut b = [0u8; 72];
        for (k, v) in [task::OBJECT_MAX, 1, SHMMNI as u64, SHMMNI as u64, task::OBJECT_MAX / task::PAGE].iter().enumerate() {
            b[k * 8..k * 8 + 8].copy_from_slice(&v.to_le_bytes());
        }
        let last = ipc.segments.len().saturating_sub(1) as i64;
        drop(ipc);
        return if task.write(buf, &b) { last } else { EFAULT };
    }
    let found = if matches!(cmd, SHM_STAT | SHM_STAT_ANY) { ipc.segments.get(id as usize).map(|_| id as usize) } else { ipc.segments.iter().position(|s| s.id == id as i32) };
    let Some(i) = found else { return EINVAL };
    let s = &mut ipc.segments[i];
    match cmd {
        IPC_STAT | SHM_STAT | SHM_STAT_ANY => {
            if cmd != SHM_STAT_ANY && !allows(s.mode, (s.owner[0], s.owner[1]), table, 4) {
                return EACCES;
            }
            let mut b = [0u8; SHMID_DS];
            let key = if matches!(s.hold, Hold::Live(_)) { s.key } else { 0 };
            let gone = if matches!(s.hold, Hold::Gone(_)) { 0o1000 } else { 0 };
            b[..PERM].copy_from_slice(&perm_bytes(key, s.owner, s.mode | gone, 0));
            b[48..56].copy_from_slice(&s.size.to_le_bytes());
            for (k, t) in s.times.iter().enumerate() {
                b[56 + k * 8..64 + k * 8].copy_from_slice(&t.to_le_bytes());
            }
            b[80..84].copy_from_slice(&s.cpid.to_le_bytes());
            b[84..88].copy_from_slice(&s.lpid.to_le_bytes());
            b[88..96].copy_from_slice(&s.attached().to_le_bytes());
            let id = s.id as i64;
            drop(ipc);
            if !task.write(buf, &b) {
                return EFAULT;
            }
            if cmd == IPC_STAT { 0 } else { id }
        }
        IPC_SET => {
            if !may_change(s.owner, table) {
                return EPERM;
            }
            let Some(raw) = task.read(buf, PERM as u64) else { return EFAULT };
            s.owner[0] = u32::from_le_bytes(raw[4..8].try_into().unwrap());
            s.owner[1] = u32::from_le_bytes(raw[8..12].try_into().unwrap());
            s.mode = u32::from_le_bytes(raw[20..24].try_into().unwrap()) & 0o777;
            s.times[2] = clock::now();
            0
        }
        IPC_RMID => {
            if !may_change(s.owner, table) {
                return EPERM;
            }
            if let Hold::Live(o) = &s.hold {
                s.hold = Hold::Gone(Rc::downgrade(o));
            }
            ipc.tidy();
            0
        }
        SHM_LOCK | SHM_UNLOCK => {
            if let Hold::Live(o) = &s.hold {
                o.pin(cmd == SHM_LOCK);
            }
            0
        }
        _ => EINVAL,
    }
}

/// What a thread waits on when a set is not as it needs it. No address looks
/// like this, which is what the other keys are.
fn sem_key(id: u64) -> usize {
    1 << 61 | id as u32 as usize
}

fn find_set(ipc: &mut Ipc, id: u64) -> Option<&mut SemSet> {
    ipc.sets.iter_mut().find(|s| s.id == id as i32)
}

pub fn semget(table: &Table, key: u64, count: u64, flags: u64) -> i64 {
    let key = key as i32;
    let mut ipc = IPC.lock();
    if key as u64 != IPC_PRIVATE
        && let Some(s) = ipc.sets.iter().find(|s| s.key == key)
    {
        if flags & IPC_CREAT != 0 && flags & IPC_EXCL != 0 {
            return EEXIST;
        }
        if count > s.values.len() as u64 {
            return EINVAL;
        }
        let want = ((flags >> 6) & 7) as u32;
        if !allows(s.mode, (s.owner[0], s.owner[1]), table, want & 6) {
            return EACCES;
        }
        return s.id as i64;
    }
    if key as u64 != IPC_PRIVATE && flags & IPC_CREAT == 0 {
        return ENOENT;
    }
    if count == 0 || count > SEMMSL {
        return EINVAL;
    }
    if ipc.sets.len() >= SEMMNI || ipc.sets.try_reserve(1).is_err() {
        return ENOSPC;
    }
    let id = ipc.id();
    let n = count as usize;
    ipc.sets.push(SemSet { id, key, mode: (flags & 0o777) as u32, owner: owner_of(table), values: alloc::vec![0; n], pids: alloc::vec![0; n], times: [0, clock::now()], waiters: Vec::new() });
    id as i64
}

pub fn semop(task: &Task, table: &mut Table, id: u64, ops: u64, count: u64, timeout: Option<u64>) -> i64 {
    if count == 0 {
        return EINVAL;
    }
    if count > SEMOPM {
        return E2BIG;
    }
    let Some(raw) = task.read(ops, count * SEMBUF) else { return EFAULT };
    let ops: Vec<(usize, i32, u16)> = raw
        .chunks(SEMBUF as usize)
        .map(|c| (u16::from_le_bytes([c[0], c[1]]) as usize, i16::from_le_bytes([c[2], c[3]]) as i32, u16::from_le_bytes([c[4], c[5]])))
        .collect();
    let before = table.retry_until.take();
    let again = before.is_some();
    let until = match before {
        Some(t) => Some(t),
        None => match timeout {
            Some(at) if at != 0 => {
                let Some(spec) = task.read(at, syscall::TIMESPEC) else { return EFAULT };
                let Some(us) = syscall::duration_us(&spec) else { return EINVAL };
                Some(timer::deadline_us(us))
            }
            _ => None,
        },
    };
    let mut stirs = Some(files::Stirs::start());
    let mut ipc = IPC.lock();
    let Some(set) = find_set(&mut ipc, id) else { return if again { EIDRM } else { EINVAL } };
    let alters = ops.iter().any(|o| o.1 != 0);
    if !allows(set.mode, (set.owner[0], set.owner[1]), table, if alters { 2 } else { 4 }) {
        return EACCES;
    }
    if ops.iter().any(|o| o.0 >= set.values.len()) {
        return EFBIG;
    }
    let mut values = set.values.clone();
    let mut blocked = None;
    for &(n, op, flags) in &ops {
        let v = values[n] as i32;
        if op > 0 {
            if v + op > SEMVMX {
                return ERANGE;
            }
            values[n] = (v + op) as u16;
        } else if (op == 0 && v != 0) || (op < 0 && v < -op) {
            blocked = Some((n, op == 0, flags));
            break;
        } else {
            values[n] = (v + op) as u16;
        }
    }
    if let Some((on, zero, flags)) = blocked {
        if flags & IPC_NOWAIT != 0 {
            return syscall::EAGAIN;
        }
        if until.is_some_and(|t| timer::now() >= t) {
            return syscall::EAGAIN;
        }
        table.retry_until = until.or(Some(u64::MAX));
        files::Stirs::add_key(&mut stirs, sem_key(id));
        let mark = Arc::new(());
        set.waiters.retain(|w| w.mark.strong_count() > 0);
        set.waiters.push(Waiter { on, zero, mark: Arc::downgrade(&mark) });
        if let Some(s) = &mut stirs {
            s.mark = Some(mark);
        }
        table.stirs = stirs;
        return BLOCK;
    }
    let pid = process::current();
    let Ipc { sets, debts, .. } = &mut *ipc;
    let set = sets.iter_mut().find(|s| s.id == id as i32).unwrap();
    if ops.iter().any(|o| o.2 & SEM_UNDO != 0)
        && let Err(e) = owe(debts, pid, set.id, &ops)
    {
        return e;
    }
    for &(n, _, _) in &ops {
        set.pids[n] = pid;
    }
    set.values = values;
    set.times[0] = clock::now();
    drop(ipc);
    files::stir(sem_key(id));
    0
}

/// Note what the operations with SEM_UNDO add, or none of it when one of them cannot be noted.
fn owe(debts: &mut Vec<Debt>, pid: u32, set: i32, ops: &[(usize, i32, u16)]) -> Result<(), i64> {
    let mut sums: Vec<(usize, i32)> = Vec::new();
    for &(on, by, _) in ops.iter().filter(|o| o.2 & SEM_UNDO != 0) {
        match sums.iter_mut().find(|s| s.0 == on) {
            Some(s) => s.1 += by,
            None => sums.push((on, by)),
        }
    }
    let at = |debts: &[Debt], on: usize| debts.iter().position(|d| d.pid == pid && d.set == set && d.on == on);
    if sums.iter().any(|&(on, by)| (at(debts, on).map_or(0, |k| debts[k].by) + by).abs() > SEMVMX) {
        return Err(ERANGE);
    }
    if debts.len() + sums.len() > SEMMNU || debts.try_reserve(sums.len()).is_err() {
        return Err(ENOSPC);
    }
    for (on, by) in sums {
        match at(debts, on) {
            Some(k) if debts[k].by + by == 0 => {
                debts.swap_remove(k);
            }
            Some(k) => debts[k].by += by,
            None if by != 0 => debts.push(Debt { pid, set, on, by }),
            None => {}
        }
    }
    Ok(())
}

pub fn semctl(task: &mut Task, table: &Table, id: u64, num: u64, cmd: u64, arg: u64) -> i64 {
    let cmd = cmd & 0xff;
    let mut ipc = IPC.lock();
    if matches!(cmd, IPC_INFO | SEM_INFO) {
        let mut b = [0u8; 40];
        for (k, v) in [SEMMNI as i32, SEMMNI as i32, SEMMNI as i32 * 250, SEMMNI as i32, SEMMSL as i32, SEMOPM as i32, SEMOPM as i32, 20, SEMVMX, SEMVMX].iter().enumerate() {
            b[k * 4..k * 4 + 4].copy_from_slice(&v.to_le_bytes());
        }
        let last = ipc.sets.len().saturating_sub(1) as i64;
        drop(ipc);
        return if task.write(arg, &b) { last } else { EFAULT };
    }
    let found = if matches!(cmd, SEM_STAT | SEM_STAT_ANY) { ipc.sets.get(id as usize).map(|_| id as usize) } else { ipc.sets.iter().position(|s| s.id == id as i32) };
    let Some(i) = found else { return EINVAL };
    let set = &mut ipc.sets[i];
    let readable = allows(set.mode, (set.owner[0], set.owner[1]), table, 4);
    let writable = allows(set.mode, (set.owner[0], set.owner[1]), table, 2);
    let index = num as usize;
    match cmd {
        IPC_RMID => {
            if !may_change(set.owner, table) {
                return EPERM;
            }
            let gone = ipc.sets.remove(i).id;
            ipc.debts.retain(|d| d.set != gone);
            drop(ipc);
            files::stir(sem_key(id));
            0
        }
        IPC_SET => {
            if !may_change(set.owner, table) {
                return EPERM;
            }
            let Some(raw) = task.read(arg, PERM as u64) else { return EFAULT };
            set.owner[0] = u32::from_le_bytes(raw[4..8].try_into().unwrap());
            set.owner[1] = u32::from_le_bytes(raw[8..12].try_into().unwrap());
            set.mode = u32::from_le_bytes(raw[20..24].try_into().unwrap()) & 0o777;
            set.times[1] = clock::now();
            0
        }
        IPC_STAT | SEM_STAT | SEM_STAT_ANY => {
            if cmd != SEM_STAT_ANY && !readable {
                return EACCES;
            }
            let mut b = [0u8; SEMID_DS];
            b[..PERM].copy_from_slice(&perm_bytes(set.key, set.owner, set.mode, 0));
            b[48..56].copy_from_slice(&set.times[0].to_le_bytes());
            b[56..64].copy_from_slice(&set.times[1].to_le_bytes());
            b[64..72].copy_from_slice(&(set.values.len() as u64).to_le_bytes());
            let id = set.id as i64;
            drop(ipc);
            if !task.write(arg, &b) {
                return EFAULT;
            }
            if cmd == IPC_STAT { 0 } else { id }
        }
        GETVAL | GETPID | GETNCNT | GETZCNT => {
            if !readable {
                return EACCES;
            }
            if index >= set.values.len() {
                return EINVAL;
            }
            match cmd {
                GETVAL => set.values[index] as i64,
                GETPID => set.pids[index] as i64,
                _ => set.waiters.iter().filter(|w| w.on == index && w.zero == (cmd == GETZCNT) && w.mark.strong_count() > 0).count() as i64,
            }
        }
        GETALL => {
            if !readable {
                return EACCES;
            }
            let b: Vec<u8> = set.values.iter().flat_map(|v| v.to_le_bytes()).collect();
            drop(ipc);
            if task.write(arg, &b) { 0 } else { EFAULT }
        }
        SETVAL => {
            if !writable {
                return EACCES;
            }
            if index >= set.values.len() {
                return EINVAL;
            }
            let v = arg as i32;
            if !(0..=SEMVMX).contains(&v) {
                return ERANGE;
            }
            set.values[index] = v as u16;
            set.pids[index] = process::current();
            set.times[1] = clock::now();
            // A value set outright ends what was owed on the old one.
            ipc.debts.retain(|d| (d.set, d.on) != (id as i32, index));
            drop(ipc);
            files::stir(sem_key(id));
            0
        }
        SETALL => {
            if !writable {
                return EACCES;
            }
            let n = set.values.len() as u64;
            drop(ipc);
            let Some(raw) = task.read(arg, n * 2) else { return EFAULT };
            let values: Vec<u16> = raw.chunks(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
            if values.iter().any(|&v| v as i32 > SEMVMX) {
                return ERANGE;
            }
            let mut ipc = IPC.lock();
            let Some(set) = find_set(&mut ipc, id) else { return EIDRM };
            let pid = process::current();
            set.values = values;
            set.pids.fill(pid);
            set.times[1] = clock::now();
            ipc.debts.retain(|d| d.set != id as i32);
            drop(ipc);
            files::stir(sem_key(id));
            0
        }
        _ => EINVAL,
    }
}
