use alloc::collections::VecDeque;
use alloc::format;
use alloc::rc::Rc;
use alloc::sync::{Arc, Weak};
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::cell::RefCell;
use core::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

use super::commands::{Ctx, Out};
use super::dev;
use crate::app::{PERM_ACCOUNTS, PERM_DRIVES, PERM_HOME, PERM_NETWORK, PERM_SEALED, PERM_SHELL, PERM_SYSTEM};
use crate::syscall::{self, EACCES, EBADF, EFAULT, EEXIST, EINVAL, EISDIR, ENOENT, ENOTDIR, EPERM};
use crate::sync::SpinLock;
use crate::task::{Pages, Task};
use crate::{exception, notify};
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
const O_EXCL: u64 = 0o200;
const O_TRUNC: u64 = 0o1000;
const O_APPEND: u64 = 0o2000;
const O_DIRECTORY: u64 = 0o40000;
const O_DSYNC: u64 = 0o10000;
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

#[derive(Clone)]
pub struct File {
    pub id: usize,
    pub append: bool,
    /// Opened for reading: false only for O_WRONLY.
    pub readable: bool,
    pub writable: bool,
    pub sync: bool,
    /// Kept for F_GETFL only: a file never makes anybody wait.
    pub nonblock: bool,
    pub pos: Arc<Pos>,
}

impl File {
    pub fn new(id: usize, append: bool, writable: bool) -> File {
        File { id, append, readable: true, writable, sync: false, nonblock: false, pos: Arc::new(Pos { at: AtomicU64::new(0), pages: SpinLock::new(Weak::new()) }) }
    }

    fn relink(&self) {
        if let Some(p) = crate::task::file_pages(self.id) {
            *self.pos.pages.lock() = Arc::downgrade(&p);
        }
    }
}

pub struct Pos {
    at: AtomicU64,
    pages: SpinLock<Weak<Pages>>,
}

const POS_BUSY: u64 = 1 << 63;

pub struct Claim<'a> {
    pos: &'a Pos,
    at: u64,
}

impl Pos {
    pub fn get(&self) -> u64 {
        self.at.load(Ordering::Acquire) & !POS_BUSY
    }

    fn pages(&self) -> Option<Arc<Pages>> {
        self.pages.lock().upgrade()
    }

    pub fn claim(&self) -> Claim<'_> {
        loop {
            if let Some(c) = self.try_claim() {
                return c;
            }
            core::hint::spin_loop();
        }
    }

    pub fn try_claim(&self) -> Option<Claim<'_>> {
        let at = self.at.load(Ordering::Relaxed);
        if at & POS_BUSY != 0 {
            return None;
        }
        self.at.compare_exchange(at, at | POS_BUSY, Ordering::Acquire, Ordering::Relaxed).ok()?;
        Some(Claim { pos: self, at })
    }

    pub fn put(&self, at: u64) {
        self.claim().set(at);
    }
}

impl Claim<'_> {
    pub fn at(&self) -> u64 {
        self.at
    }

    pub fn set(&mut self, at: u64) {
        self.at = at & !POS_BUSY;
    }
}

impl Drop for Claim<'_> {
    fn drop(&mut self) {
        self.pos.at.store(self.at, Ordering::Release);
    }
}

pub const BLOCK: i64 = i64::MIN;
pub const TUN_INO: u64 = 0x7fff_00c8;
const ENXIO: i64 = -6;
const EBUSY: i64 = -16;
const ECONNREFUSED: i64 = -111;
const EADDRINUSE: i64 = -98;
const DEVICES: [&str; 12] = ["/dev/null", "/dev/zero", "/dev/random", "/dev/urandom", "/dev/full", "/dev/tty", "/dev/ptmx", "/proc/self/fd", "/dev/log", super::oss::DSP, super::oss::MIXER, "/dev/net/tun"];
pub const PIPE_SIZE: usize = 64 << 10;
const PIPE_BUF: usize = 4096;

static EVENTS: AtomicU64 = AtomicU64::new(0);
pub const STIRS: usize = 1024;
static STIR_KEYS: [AtomicUsize; STIRS] = [const { AtomicUsize::new(0) }; STIRS];
static STIR_SEQS: [AtomicU64; STIRS] = [const { AtomicU64::new(0) }; STIRS];
static KEYED: AtomicU64 = AtomicU64::new(0);
static DROPS: AtomicU64 = AtomicU64::new(0);

pub fn drops() -> u64 {
    DROPS.load(Ordering::Acquire)
}
static WHY: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];

pub fn why(i: usize) {
    WHY[i].fetch_add(1, Ordering::Relaxed);
}

pub fn whys() -> [u64; 6] {
    WHY.each_ref().map(|c| c.load(Ordering::Relaxed))
}
const GENS: usize = 1024;
static KEY_GENS: [AtomicU64; GENS] = [const { AtomicU64::new(0) }; GENS];

fn key_gen(key: usize) -> &'static AtomicU64 {
    &KEY_GENS[((key >> 3) ^ (key >> 13)) % GENS]
}

pub fn events() -> u64 {
    EVENTS.load(Ordering::Relaxed).wrapping_add(crate::net::events()).wrapping_add(crate::notify::events())
}

pub fn wake() {
    stir(0);
}

pub fn stir(key: usize) {
    let n = EVENTS.fetch_add(1, Ordering::AcqRel);
    let i = n as usize % STIRS;
    STIR_KEYS[i].store(key, Ordering::Release);
    STIR_SEQS[i].store(n + 1, Ordering::Release);
    if key != 0 {
        KEYED.fetch_add(1, Ordering::Relaxed);
        key_gen(key).fetch_add(1, Ordering::AcqRel);
    }
    crate::smp::signal();
}

pub fn stir_at(n: u64) -> Option<usize> {
    let i = n as usize % STIRS;
    let seq = STIR_SEQS[i].load(Ordering::Acquire);
    let key = STIR_KEYS[i].load(Ordering::Acquire);
    (seq == n + 1 && STIR_SEQS[i].load(Ordering::Acquire) == seq).then_some(key)
}

pub fn stamp(desc: &Desc) -> u64 {
    let keys = match desc {
        Desc::Pipe(end) => [end.key(), 0],
        Desc::Socket(sk) => sk.stir_keys(),
        // A timer that runs out stirs nothing, so its key says nothing about how often it did.
        Desc::Event(super::event::Event { kind: super::event::Kind::Timer { .. }, .. }) => [0, 0],
        Desc::Event(e) => e.stir_key().map_or([0, 0], |(k, _)| [k, 0]),
        _ => [0, 0],
    };
    stamp_of(keys)
}

fn stamp_of(keys: [usize; 2]) -> u64 {
    if keys == [0, 0] {
        return events();
    }
    keys.iter().filter(|&&k| k != 0).fold(other_events(), |a, &k| a.wrapping_add(key_gen(k).load(Ordering::Acquire)))
}

pub fn stir_counts() -> (u64, u64) {
    (EVENTS.load(Ordering::Relaxed), KEYED.load(Ordering::Relaxed))
}

fn other_events() -> u64 {
    crate::net::events().wrapping_add(crate::notify::events())
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Wakes {
    Keyed,
    Keyless,
    Notify,
    Any,
}

pub struct Stirs {
    keys: Vec<usize>,
    seen: u64,
    net: u64,
    notes: u64,
    wakes: Wakes,
    pub until: u64,
    /// Lives as long as the wait does, for who counts the waiters (semctl(2)).
    pub mark: Option<alloc::sync::Arc<()>>,
}

impl Stirs {
    pub fn start() -> Self {
        Self::since(EVENTS.load(Ordering::Acquire))
    }

    pub fn since(seen: u64) -> Self {
        Self { keys: Vec::new(), seen, net: crate::net::events(), notes: crate::notify::events(), wakes: Wakes::Keyed, until: u64::MAX, mark: None }
    }

    pub fn after(seen: u64) -> Self {
        let net = crate::net::events();
        let notes = crate::notify::events();
        let ring = EVENTS.load(Ordering::Acquire);
        let at = seen.checked_sub(net).and_then(|v| v.checked_sub(notes)).filter(|&at| at <= ring).unwrap_or(ring.wrapping_sub(STIRS as u64 + 1));
        let mut s = Self::since(at);
        s.net = seen.checked_sub(ring).and_then(|v| v.checked_sub(notes)).unwrap_or(net.wrapping_sub(1));
        s.notes = seen.checked_sub(ring).and_then(|v| v.checked_sub(net)).unwrap_or(notes.wrapping_sub(1));
        s
    }

    pub fn seen(&self) -> u64 {
        self.seen
    }

    pub fn keys(&self) -> &[usize] {
        &self.keys
    }

    pub fn wakes(&self) -> Wakes {
        self.wakes
    }

    pub fn loose(&self) -> bool {
        self.wakes == Wakes::Any
    }

    pub fn add(this: &mut Option<Self>, desc: &Desc) {
        let (keys, until, wakes) = match desc {
            Desc::Pipe(end) => ([end.key(), 0], u64::MAX, Wakes::Keyed),
            Desc::Socket(sk) if sk.keyed() => (sk.stir_keys(), u64::MAX, Wakes::Keyed),
            Desc::Socket(sk) => (sk.stir_keys(), u64::MAX, if sk.local() { Wakes::Keyless } else { Wakes::Any }),
            Desc::Event(e) => match e.stir_key() {
                Some((key, until)) => ([key, 0], until, e.wakes()),
                None => {
                    *this = None;
                    return;
                }
            },
            Desc::Pidfd(h) => ([super::pidfd::key(h), 0], u64::MAX, Wakes::Keyed),
            Desc::File(_) | Desc::Device(_) | Desc::Proc(_) | Desc::Shm(_) => ([0, 0], u64::MAX, Wakes::Keyed),
            Desc::Pty(end) => ([end.key(), 0], u64::MAX, Wakes::Keyless),
            Desc::Tun(t) => ([crate::net::tun::key(t.token), 0], u64::MAX, Wakes::Keyless),
            Desc::Terminal | Desc::Sound(_) => {
                *this = None;
                return;
            }
        };
        if let Some(s) = this {
            s.keys.extend(keys.into_iter().filter(|&k| k != 0));
            s.until = s.until.min(until);
            s.wakes = s.wakes.max(wakes);
        }
    }

    pub fn add_key(this: &mut Option<Self>, key: usize) {
        if let Some(s) = this {
            s.keys.push(key);
        }
    }

    /// Whether anything happened since the last look, which `stirred` then tells apart.
    pub fn moved(&self) -> bool {
        EVENTS.load(Ordering::Acquire) != self.seen || (self.wakes == Wakes::Any && crate::net::events() != self.net) || (self.wakes >= Wakes::Notify && crate::notify::events() != self.notes)
    }

    pub fn stirred(&mut self) -> bool {
        if (self.wakes == Wakes::Any && crate::net::events() != self.net) || (self.wakes >= Wakes::Notify && crate::notify::events() != self.notes) {
            why(0);
            return true;
        }
        let now = EVENTS.load(Ordering::Acquire);
        if now.wrapping_sub(self.seen) > STIRS as u64 {
            why(1);
            return true;
        }
        for n in self.seen..now {
            let i = n as usize % STIRS;
            let seq = STIR_SEQS[i].load(Ordering::Acquire);
            let key = STIR_KEYS[i].load(Ordering::Acquire);
            if seq != n + 1 || STIR_SEQS[i].load(Ordering::Acquire) != seq || (key == 0 && self.wakes != Wakes::Keyed) || self.keys.contains(&key) {
                why(if key == 0 { 2 } else if self.keys.contains(&key) { 3 } else { 4 });
                return true;
            }
        }
        self.seen = now;
        false
    }
}

pub struct Pipe {
    buf: VecDeque<u8>,
    readers: u32,
    writers: u32,
    wrote: bool,
    taken: u64,
    pushed: u64,
    marks: u32,
    peeked: bool,
}

pub type PipeRef = Arc<SpinLock<Pipe>>;

impl Pipe {
    pub fn shared() -> PipeRef {
        Arc::new(SpinLock::new(Pipe { buf: VecDeque::new(), readers: 0, writers: 0, wrote: false, taken: 0, pushed: 0, marks: 0, peeked: false }))
    }

    fn consume(&mut self, n: usize) {
        let n = n.min(self.buf.len());
        self.buf.drain(..n);
        self.taken += n as u64;
    }

    fn append(&mut self, data: &[u8]) {
        self.buf.extend(data.iter().copied());
        self.pushed += data.len() as u64;
    }

    fn quick(&self) -> bool {
        !self.peeked && self.marks == 0
    }

    fn state(&self, write: bool) -> (bool, bool, bool) {
        if write { (false, self.readers > 0 && self.buf.len() < PIPE_SIZE, self.readers == 0) } else { (!self.buf.is_empty(), false, self.writers == 0 && self.wrote) }
    }
}

struct Fifos(Vec<(usize, PipeRef)>);

static FIFOS: crate::sync::SpinLock<Fifos> = crate::sync::SpinLock::new(Fifos(Vec::new()));

pub fn open_fifo(id: usize, access: u64, nonblock: bool) -> Result<Desc, i64> {
    let mut list = FIFOS.lock();
    list.0.retain(|(_, p)| {
        let p = p.lock();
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
    if pipe.lock().readers == 0 {
        return Err(if nonblock { ENXIO } else { BLOCK });
    }
    Ok(Desc::Pipe(PipeEnd::new(&pipe, true, nonblock)))
}

pub struct PipeEnd {
    pipe: PipeRef,
    write: bool,
    pub nonblock: bool,
}

impl PipeEnd {
    pub fn closed() -> Self {
        Self::new(&Pipe::shared(), true, false)
    }

    pub fn filled(data: Vec<u8>) -> Self {
        let pipe = Arc::new(SpinLock::new(Pipe { buf: VecDeque::from(data), readers: 0, writers: 0, wrote: true, taken: 0, pushed: 0, marks: 0, peeked: false }));
        Self::new(&pipe, false, false)
    }

    pub fn pair() -> (Self, Self) {
        let pipe = Pipe::shared();
        (Self::new(&pipe, false, false), Self::new(&pipe, true, false))
    }

    pub fn new(pipe: &PipeRef, write: bool, nonblock: bool) -> Self {
        let mut p = pipe.lock();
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

    pub fn key(&self) -> usize {
        Arc::as_ptr(&self.pipe) as usize
    }

    pub fn quick(&self) -> Quick {
        Quick::Pipe(self.pipe.clone(), self.write)
    }

    pub fn quick_pair(read: &PipeEnd, write: &PipeEnd) -> Quick {
        Quick::Pair(read.pipe.clone(), write.pipe.clone())
    }

    pub fn taken(&self) -> u64 {
        self.pipe.lock().taken
    }

    pub fn mark(&self) -> u64 {
        let mut p = self.pipe.lock();
        p.marks += 1;
        p.pushed
    }

    pub fn unmark(&self) {
        let mut p = self.pipe.lock();
        p.marks = p.marks.saturating_sub(1);
    }

    pub fn keep_on_core0(&self) {
        self.pipe.lock().peeked = true;
    }

    pub fn take(&self, max: usize, nonblock: bool) -> Result<Vec<u8>, i64> {
        if self.write {
            return Err(EBADF);
        }
        let mut p = self.pipe.lock();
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
        let n = max.min(p.buf.len());
        let data = p.buf.iter().take(n).copied().collect();
        p.consume(n);
        drop(p);
        stir(self.key());
        Ok(data)
    }

    pub fn writer(&self) -> PipeEnd {
        PipeEnd::new(&self.pipe, true, false)
    }

    pub fn offer(&self, data: &[u8]) -> bool {
        let mut p = self.pipe.lock();
        if p.readers == 0 || p.buf.len() + data.len() > PIPE_SIZE {
            return false;
        }
        p.append(data);
        drop(p);
        stir(self.key());
        true
    }

    pub fn queued(&self) -> usize {
        if self.write { 0 } else { self.pipe.lock().buf.len() }
    }

    pub fn poll(&self) -> (bool, bool, bool) {
        self.pipe.lock().state(self.write)
    }

    pub fn same(&self, other: &PipeEnd) -> bool {
        Arc::ptr_eq(&self.pipe, &other.pipe)
    }

    pub fn room(&self) -> usize {
        if self.write { PIPE_SIZE.saturating_sub(self.pipe.lock().buf.len()) } else { 0 }
    }

    pub fn push(&self, data: &[u8], nonblock: bool) -> i64 {
        if !self.write {
            return EBADF;
        }
        let mut p = self.pipe.lock();
        if p.readers == 0 {
            return syscall::EPIPE;
        }
        let space = PIPE_SIZE - p.buf.len();
        if space == 0 || (data.len() <= PIPE_BUF && space < data.len()) {
            return if self.nonblock || nonblock { syscall::EAGAIN } else { BLOCK };
        }
        let n = data.len().min(space);
        p.append(&data[..n]);
        drop(p);
        stir(self.key());
        n as i64
    }

    pub fn peek(&self, max: usize, nonblock: bool) -> Result<Vec<u8>, i64> {
        self.pipe.lock().peeked = true;
        self.look(max, nonblock)
    }

    pub fn look(&self, max: usize, nonblock: bool) -> Result<Vec<u8>, i64> {
        if self.write {
            return Err(EBADF);
        }
        let p = self.pipe.lock();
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
        let mut p = self.pipe.lock();
        p.consume(n);
        drop(p);
        stir(self.key());
    }
}

impl Drop for PipeEnd {
    fn drop(&mut self) {
        let mut p = self.pipe.lock();
        if self.write {
            p.writers -= 1;
        } else {
            p.readers -= 1;
        }
        drop(p);
        stir(self.key());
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
    /// A process, named by a descriptor instead of by its number: see
    /// `pidfd.rs`. Readable once the process has ended, writable never.
    Pidfd(super::pidfd::PidFd),
    /// One open `/dev/net/tun`. The interface itself belongs to the network stack and
    /// is named by `TUNSETIFF`; this row is only the handle on it, and the interface
    /// dies with the last handle.
    Tun(TunEnd),
}

/// One descriptor on a tunnel: the stack's token for the interface it attached (0
/// before `TUNSETIFF`), the name the caller asked for, and the mode bits the fd owns.
pub struct TunEnd {
    pub token: u64,
    pub name: Option<alloc::string::String>,
    pub nonblock: bool,
}

impl Desc {
    pub fn file(f: File) -> Desc {
        vfs::hold(f.id);
        Desc::File(f)
    }
}

impl Drop for Desc {
    fn drop(&mut self) {
        if !matches!(self, Desc::File(_) | Desc::Proc(_)) {
            DROPS.fetch_add(1, Ordering::AcqRel);
        }
        let owner = OFD | self as *mut Desc as u64;
        if let Desc::File(f) = self {
            vfs::note(f.id, if f.writable { notify::IN_CLOSE_WRITE } else { notify::IN_CLOSE_NOWRITE });
            drop_locks(owner, None);
            vfs::release(f.id);
        }
        // The GPU descriptor only exists where the 3D GPU does.
        #[cfg(not(feature = "wyse"))]
        if let Desc::Device(dev::Device::Gpu(client)) = self {
            crate::v3d::close(*client);
        }
        // The tunnel goes with its last descriptor, which is the one promise of
        // `/dev/net/tun` a program can be blamed for relying on.
        if let Desc::Tun(t) = self
            && t.token != 0
        {
            crate::net::tun::close(t.token);
        }
    }
}

#[derive(Clone)]
struct Slot {
    desc: Rc<RefCell<Desc>>,
    cloexec: bool,
}

#[derive(Clone)]
pub enum Quick {
    Pipe(PipeRef, bool),
    Pair(PipeRef, PipeRef),
    Counter(Arc<super::event::Counter>),
    File(File),
    Epoll(Arc<super::event::Set>),
    Ready,
    Tcp(crate::net::TcpRef),
    Listen(crate::net::ListenRef),
    Backlog(Arc<AtomicUsize>),
    Udp(crate::net::UdpRef),
    Packet(Arc<super::sock::PacketView>),
    Notify(crate::notify::HandleRef),
    /// A process, by descriptor: readable once it has ended, writable never. Its
    /// own variant rather than `Counter`, because a process descriptor has no
    /// second side to it and `poll` must not answer POLLOUT for one.
    Pidfd(Arc<super::event::Counter>),
}

pub type Mirror = Arc<SpinLock<Vec<Option<Quick>>>>;

fn quick(slot: &Slot) -> Option<Quick> {
    quick_desc(&*slot.desc.try_borrow().ok()?)
}

impl Desc {
    pub fn kind_of(&self) -> usize {
        match self {
            _ if quick_desc(self).is_some() => 2,
            Desc::Pty(_) | Desc::Tun(_) => 3,
            Desc::Terminal => 4,
            Desc::Socket(s) => s.poll_class(),
            Desc::Event(e) => e.poll_class(),
            _ => 13,
        }
    }
}

pub fn quick_desc(desc: &Desc) -> Option<Quick> {
    match desc {
        Desc::Pidfd(h) => Some(Quick::Pidfd(h.counter())),
        Desc::Pipe(end) => Some(end.quick()),
        Desc::Event(e) => e.quick(),
        Desc::Socket(s) => s.quick(),
        Desc::File(f) => Some(Quick::File(f.clone())),
        Desc::Device(_) | Desc::Proc(_) | Desc::Shm(_) => Some(Quick::Ready),
        _ => None,
    }
}

const POLLIN: u16 = 1;
const POLLOUT: u16 = 4;
const POLLERR: u16 = 8;
const POLLHUP: u16 = 16;

impl Quick {
    pub fn socket(&self) -> bool {
        matches!(self, Quick::Pair(..) | Quick::Tcp(_))
    }

    fn waiting(&self) -> Option<(bool, bool, bool)> {
        let kind = match self {
            Quick::Udp(_) => 2,
            Quick::Packet(_) => 3,
            Quick::Notify(_) => 4,
            _ => 1,
        };
        QUICK_NET[kind].fetch_add(1, Ordering::Relaxed);
        Some(match self {
            Quick::Tcp(t) => t.poll()?,
            Quick::Listen(l) => (l.pending()?, false, false),
            Quick::Backlog(n) => (n.load(Ordering::Acquire) > 0, false, false),
            Quick::Udp(u) => u.poll()?,
            Quick::Packet(p) => p.state()?,
            Quick::Notify(h) => (h.ready()?, false, false),
            Quick::Pidfd(c) => {
                let (readable, _, _) = c.state();
                (readable, false, false)
            }
            _ => return None,
        })
    }

    pub fn state(&self) -> Option<(bool, bool, bool, bool)> {
        Some(match self {
            Quick::Pipe(p, write) => {
                let (r, w, closed) = p.lock().state(*write);
                if *write { (false, w, false, closed) } else { (r || closed, false, closed, false) }
            }
            Quick::Pair(read, write) => {
                let (r, _, hup) = Some(read.lock()).filter(|p| p.readers > 0)?.state(false);
                let (_, w, _) = Some(write.lock()).filter(|p| p.writers > 0)?.state(true);
                (r || hup, w, hup, false)
            }
            Quick::Counter(c) => {
                let (r, w, _) = c.state();
                (r, w, false, false)
            }
            Quick::Pidfd(c) => {
                let (r, _, _) = c.state();
                (r, false, false, false)
            }
            Quick::File(_) | Quick::Ready => (true, true, false, false),
            Quick::Epoll(_) => return None,
            Quick::Tcp(_) | Quick::Listen(_) | Quick::Backlog(_) | Quick::Udp(_) | Quick::Packet(_) | Quick::Notify(_) => {
                let (r, w, hup) = self.waiting()?;
                (r || hup, w, hup, false)
            }
        })
    }

    pub fn stamp(&self) -> u64 {
        let keys = match self {
            Quick::Pipe(p, _) => [Arc::as_ptr(p) as usize, 0],
            Quick::Pair(r, w) => [Arc::as_ptr(r) as usize, Arc::as_ptr(w) as usize],
            Quick::Counter(c) => [c.key(), 0],
            Quick::Packet(p) => p.keys(),
            _ => [0, 0],
        };
        stamp_of(keys)
    }

    pub fn read(&self, ptr: u64, len: u64) -> Option<i64> {
        match self {
            Quick::Pipe(p, false) | Quick::Pair(p, _) => quick_read(p, ptr, len),
            Quick::Counter(c) => c.quick_read(ptr, len),
            Quick::Tcp(t) if len > 0 => {
                let n = t.recv_with(len.min(FILE_IO_MAX) as usize, |a, b| exception::copy_to_user(ptr, a) && exception::copy_to_user(ptr + a.len() as u64, b))?;
                QUICK_NET[0].fetch_add(1, Ordering::Relaxed);
                Some(n as i64)
            }
            _ => None,
        }
    }

    pub fn write(&self, ptr: u64, len: u64) -> Option<i64> {
        match self {
            Quick::Pipe(p, true) | Quick::Pair(_, p) => quick_write(p, ptr, len),
            Quick::Counter(c) => c.quick_write(ptr, len),
            _ => None,
        }
    }

    pub fn poll(&self, events: u16) -> Option<u16> {
        let ((readable, writable, hup), closed) = match self {
            Quick::Pipe(p, write) => {
                let (r, w, closed) = p.lock().state(*write);
                ((r, w, false), closed.then_some(if *write { POLLERR } else { POLLHUP }))
            }
            Quick::Pair(read, write) => {
                let (r, _, hup) = {
                    let p = read.lock();
                    if p.readers == 0 {
                        return None;
                    }
                    p.state(false)
                };
                let (_, w, _) = {
                    let p = write.lock();
                    if p.writers == 0 {
                        return None;
                    }
                    p.state(true)
                };
                ((r || hup, w, hup), None)
            }
            Quick::Counter(c) => (c.state(), None),
            Quick::Pidfd(c) => {
                let (readable, _, _) = c.state();
                ((readable, false, false), None)
            }
            Quick::File(_) | Quick::Ready => return Some(events & (POLLIN | POLLOUT)),
            Quick::Epoll(_) => return None,
            Quick::Tcp(_) | Quick::Listen(_) | Quick::Backlog(_) | Quick::Udp(_) | Quick::Packet(_) | Quick::Notify(_) => (self.waiting()?, None),
        };
        Some((if readable { events & POLLIN } else { 0 }) | (if writable { events & POLLOUT } else { 0 }) | if hup { POLLHUP } else { 0 } | closed.unwrap_or(0))
    }
}

const FILE_IO_MAX: u64 = 64 << 10;
const BIG_WRITE_MOST: u64 = 1 << 20;
const NOTES_MAX: usize = 256;

static NOTES: SpinLock<Vec<(usize, u32)>> = SpinLock::new(Vec::new());
static NOTES_WAITING: AtomicBool = AtomicBool::new(false);
static QUICK_FILE: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
static QUICK_NET: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];

pub fn quick_net_counts() -> [u64; 5] {
    QUICK_NET.each_ref().map(|c| c.load(Ordering::Relaxed))
}

static BIG: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

pub fn big_writes() -> [u64; 4] {
    BIG.each_ref().map(|c| c.load(Ordering::Relaxed))
}

pub fn quick_file_counts() -> (u64, u64) {
    (QUICK_FILE[0].load(Ordering::Relaxed), QUICK_FILE[1].load(Ordering::Relaxed))
}

fn cache_read(f: &File, offset: u64, len: usize, copy: &mut dyn FnMut(&[u8]) -> bool) -> Option<usize> {
    f.pos.pages()?.quick_read(offset, len, copy)
}

fn cache_write(f: &File, offset: u64, data: &[u8]) -> Option<usize> {
    let Some(p) = f.pos.pages() else {
        why_not(6);
        return None;
    };
    p.quick_write_why(offset, data).map_err(|w| why_not(7 + w)).ok()
}

static WHY_NOT: [AtomicU64; 19] = [const { AtomicU64::new(0) }; 19];

fn why_not(i: usize) {
    WHY_NOT[i].fetch_add(1, Ordering::Relaxed);
}

pub fn quick_write_whys() -> [u64; 19] {
    WHY_NOT.each_ref().map(|c| c.load(Ordering::Relaxed))
}

static ENTRY: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];

fn entry(t0: u64, t1: u64, t2: u64, d: u64, bytes: usize) {
    let now = crate::timer::now();
    ENTRY[0].fetch_add(1, Ordering::Relaxed);
    ENTRY[1].fetch_add(t1.saturating_sub(t0), Ordering::Relaxed);
    ENTRY[2].fetch_add(t2.saturating_sub(t1), Ordering::Relaxed);
    ENTRY[3].fetch_add(now.saturating_sub(t2), Ordering::Relaxed);
    ENTRY[4].fetch_add(crate::block::device_ticks().saturating_sub(d), Ordering::Relaxed);
    ENTRY[5].fetch_add(bytes as u64, Ordering::Relaxed);
}

pub fn write_entry() -> [u64; 6] {
    core::array::from_fn(|i| if (1..5).contains(&i) { crate::timer::ticks_to_us(ENTRY[i].load(Ordering::Relaxed)) } else { ENTRY[i].load(Ordering::Relaxed) })
}

fn note_room() -> bool {
    !notify::active() || NOTES.lock().len() < NOTES_MAX
}

fn queue_note(id: usize, mask: u32) {
    if !notify::active() {
        return;
    }
    let mut q = NOTES.lock();
    if q.try_reserve(1).is_ok() {
        q.push((id, mask));
        NOTES_WAITING.store(true, Ordering::Release);
    }
    drop(q);
    crate::smp::note();
}

pub fn drain_notes() {
    if !NOTES_WAITING.load(Ordering::Acquire) || !NOTES_WAITING.swap(false, Ordering::AcqRel) {
        return;
    }
    let list = core::mem::take(&mut *NOTES.lock());
    for (id, mask) in list {
        vfs::note(id, mask);
    }
}

pub fn quick_file_io(f: &File, write: bool, ptr: u64, len: u64, at: Option<u64>) -> Option<i64> {
    if !write && !f.readable {
        return None;
    }
    if write && len == 0 && f.writable {
        QUICK_FILE[1].fetch_add(1, Ordering::Relaxed);
        return Some(0);
    }
    if write {
        let why = if len > BIG_WRITE_MOST {
            Some(0)
        } else if len == 0 {
            Some(17)
        } else if !f.writable {
            Some(18)
        } else if f.append {
            Some(1)
        } else if f.sync {
            Some(2)
        } else if !note_room() {
            Some(3)
        } else {
            None
        };
        if let Some(w) = why {
            why_not(w);
            return None;
        }
    }
    if len == 0 || (!write && len > FILE_IO_MAX) || (write && (len > BIG_WRITE_MOST || !f.writable || f.append || f.sync)) || !note_room() {
        return None;
    }
    if write && len > FILE_IO_MAX {
        return big_write(f, ptr, len, at);
    }
    let data = if write {
        let mut data = Vec::new();
        if data.try_reserve_exact(len as usize).is_err() {
            why_not(4);
            return None;
        }
        data.resize(len as usize, 0);
        if !exception::copy_from_user(ptr, &mut data) {
            why_not(4);
            return None;
        }
        data
    } else {
        Vec::new()
    };
    let mut claim = match at {
        Some(_) => None,
        None => match f.pos.try_claim() {
            Some(c) => Some(c),
            None => {
                if write {
                    why_not(5);
                }
                return None;
            }
        },
    };
    let offset = at.or(claim.as_ref().map(Claim::at))?;
    if offset.checked_add(len).is_none_or(|end| end > i64::MAX as u64) {
        return None;
    }
    let n = if write {
        cache_write(f, offset, &data)?
    } else {
        let mut done = 0u64;
        cache_read(f, offset, len as usize, &mut |piece| {
            let ok = exception::copy_to_user(ptr + done, piece);
            done += piece.len() as u64;
            ok
        })?
    };
    if let Some(c) = claim.as_mut() {
        c.set(offset + n as u64);
    }
    drop(claim);
    if n > 0 {
        queue_note(f.id, if write { notify::IN_MODIFY } else { notify::IN_ACCESS });
    }
    QUICK_FILE[write as usize].fetch_add(1, Ordering::Relaxed);
    Some(n as i64)
}

fn big_write(f: &File, ptr: u64, len: u64, at: Option<u64>) -> Option<i64> {
    let Some(p) = f.pos.pages() else {
        why_not(6);
        return None;
    };
    let mut data = Vec::new();
    if data.try_reserve_exact(len as usize).is_err() {
        why_not(4);
        return None;
    }
    data.resize(len as usize, 0);
    if !exception::copy_from_user(ptr, &mut data) {
        why_not(4);
        return None;
    }
    let mut claim = match at {
        Some(_) => None,
        None => match f.pos.try_claim() {
            Some(c) => Some(c),
            None => {
                why_not(5);
                return None;
            }
        },
    };
    let offset = at.or(claim.as_ref().map(Claim::at))?;
    if offset.checked_add(len).is_none_or(|end| end > i64::MAX as u64) {
        return None;
    }
    let mut left = match p.reserve(offset, len) {
        Ok(r) => r,
        Err(w) => {
            BIG[3].fetch_add(1, Ordering::Relaxed);
            why_not(7 + w);
            return None;
        }
    };
    let mut done = 0;
    while done < data.len() {
        let at = offset + done as u64;
        let step = (((at / crate::task::PAGE + 16) * crate::task::PAGE - at) as usize).min(data.len() - done);
        if p.write_reserved(at, &data[done..done + step], &mut left, done > 0).is_err() {
            break;
        }
        done += step;
    }
    p.unreserve(left);
    if done == 0 {
        BIG[3].fetch_add(1, Ordering::Relaxed);
        return None;
    }
    BIG[0].fetch_add(1, Ordering::Relaxed);
    BIG[1].fetch_add(done as u64, Ordering::Relaxed);
    if done < data.len() {
        BIG[2].fetch_add(1, Ordering::Relaxed);
    }
    if let Some(c) = claim.as_mut() {
        c.set(offset + done as u64);
    }
    drop(claim);
    queue_note(f.id, notify::IN_MODIFY);
    QUICK_FILE[1].fetch_add(1, Ordering::Relaxed);
    Some(done as i64)
}

pub fn quick_seek(f: &File, offset: i64, whence: u64) -> Option<i64> {
    let mut claim = f.pos.try_claim()?;
    let base = match whence {
        SEEK_SET => 0,
        SEEK_CUR => claim.at(),
        _ => return None,
    };
    let at = base.checked_add_signed(offset).filter(|&v| v <= i64::MAX as u64)?;
    claim.set(at);
    Some(at as i64)
}

fn quick_read(pipe: &PipeRef, ptr: u64, len: u64) -> Option<i64> {
    if len == 0 {
        return None;
    }
    let mut p = pipe.lock();
    if !p.quick() || p.readers == 0 || p.buf.is_empty() {
        return None;
    }
    let n = (len.min(READ_MAX) as usize).min(p.buf.len());
    let (a, b) = p.buf.as_slices();
    let first = n.min(a.len());
    if !exception::copy_to_user(ptr, &a[..first]) || !exception::copy_to_user(ptr + first as u64, &b[..n - first]) {
        return None;
    }
    p.consume(n);
    drop(p);
    stir(Arc::as_ptr(pipe) as usize);
    Some(n as i64)
}

fn quick_write(pipe: &PipeRef, ptr: u64, len: u64) -> Option<i64> {
    if len == 0 {
        return None;
    }
    let len = len.min(READ_MAX) as usize;
    let n = {
        let p = pipe.lock();
        let space = PIPE_SIZE - p.buf.len();
        if !p.quick() || p.readers == 0 || p.writers == 0 || space == 0 || (len <= PIPE_BUF && space < len) {
            return None;
        }
        len.min(space)
    };
    let mut data = Vec::new();
    data.try_reserve_exact(n).ok()?;
    data.resize(n, 0);
    if !exception::copy_from_user(ptr, &mut data) {
        return None;
    }
    let mut p = pipe.lock();
    if !p.quick() || p.readers == 0 || p.writers == 0 || PIPE_SIZE - p.buf.len() < n || p.buf.try_reserve(n).is_err() {
        return None;
    }
    p.append(&data);
    drop(p);
    stir(Arc::as_ptr(pipe) as usize);
    Some(n as i64)
}

pub const RLIMIT_DATA: usize = 2;
pub const RLIMIT_NPROC: usize = 6;
pub const RLIMIT_AS: usize = 9;

pub struct Table {
    files: Vec<Option<Slot>>,
    mirror: Mirror,
    pub nofile: [u64; 2],
    /// The other limits of setrlimit(2), soft and hard, by resource number.
    pub limits: [[u64; 2]; 16],
    pub tty: Rc<RefCell<super::tty::Tty>>,
    pub group: bool,
    pub retry_until: Option<u64>,
    pub stirs: Option<Stirs>,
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
    paths: RefCell<Option<Arc<Paths>>>,
}

impl Table {
    pub fn new(ctx: &Ctx, permissions: u32) -> Self {
        let files = (0..3).map(|_| Some(Slot { desc: Rc::new(RefCell::new(Desc::Terminal)), cloexec: false })).collect();
        Self {
            files,
            mirror: Arc::new(SpinLock::new(Vec::new())),
            nofile: [FD_MAX, FD_HARD],
            limits: [[u64::MAX; 2]; 16],
            tty: Rc::new(RefCell::new(super::tty::Tty::new())),
            group: false,
            retry_until: None,
            stirs: None,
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
            paths: RefCell::new(None),
        }
    }

    pub fn fork(&self) -> Self {
        let table = Self {
            files: self.files.clone(),
            mirror: Arc::new(SpinLock::new(Vec::new())),
            nofile: self.nofile,
            limits: self.limits,
            tty: self.tty.clone(),
            group: false,
            retry_until: None,
            stirs: None,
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
            paths: RefCell::new(None),
        };
        table.mirror_all();
        table
    }

    pub fn exec(&mut self, permissions: u32) {
        for f in self.files.iter_mut() {
            if f.as_ref().is_some_and(|s| s.cloexec) {
                *f = None;
            }
        }
        self.mirror_all();
        self.permissions &= permissions & !(PERM_SYSTEM | crate::app::PERM_SERVER);
    }

    /// Puts the limits on memory where the memory calls look.
    pub fn limit(&self, task: &crate::task::Task) {
        task.set_limits(self.limits[RLIMIT_DATA][0], self.limits[RLIMIT_AS][0]);
    }

    /// Whether RLIMIT_NPROC lets this user have one more process or thread.
    /// Root is exempt, as the getrlimit manual page says.
    pub fn may_fork(&self) -> bool {
        let most = self.limits[RLIMIT_NPROC][0];
        self.ruid == 0 || most == u64::MAX || (super::threads::count(&crate::process::of_user(self.ruid)) as u64) < most
    }

    pub fn mirror(&self) -> Mirror {
        self.mirror.clone()
    }

    pub fn remirror_all(&self) {
        self.mirror_all();
    }

    pub fn remirror(&self, fd: u64) {
        let entry = self.files.get(fd as usize).and_then(|s| s.as_ref()).and_then(quick);
        self.mirror_at(fd as usize, entry);
    }

    fn mirror_all(&self) {
        let mut fresh = Vec::new();
        if fresh.try_reserve_exact(self.files.len()).is_ok() {
            fresh.extend(self.files.iter().map(|s| s.as_ref().and_then(quick)));
        }
        let old = core::mem::replace(&mut *self.mirror.lock(), fresh);
        drop(old);
    }

    fn mirror_at(&self, at: usize, entry: Option<Quick>) {
        let len = self.files.len();
        let mut m = self.mirror.lock();
        let short = len.saturating_sub(m.len());
        if short > 0 && m.try_reserve(short).is_err() {
            m.clear();
            return;
        }
        m.resize(len, None);
        if let Some(e) = m.get_mut(at) {
            *e = entry;
        }
    }

    pub fn desc(&self, fd: u64) -> Option<Rc<RefCell<Desc>>> {
        self.files.get(fd as usize)?.as_ref().map(|s| s.desc.clone())
    }

    pub fn get(&self, fd: u64) -> Option<File> {
        match &*self.files.get(fd as usize)?.as_ref()?.desc.borrow() {
            Desc::File(f) => Some(f.clone()),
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
        let entry = slot.as_ref().and_then(quick);
        self.files[at] = slot;
        while self.files.last().is_some_and(|s| s.is_none()) {
            self.files.pop();
        }
        self.mirror_at(at, entry);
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

    pub fn open_fds(&self) -> Vec<u64> {
        self.files.iter().enumerate().filter(|(_, s)| s.is_some()).map(|(i, _)| i as u64).collect()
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
        node.allows_in(self.uid, self.gid, &self.groups, 4)
    }

    fn writable(&self, node: &Node) -> bool {
        node.allows_in(self.uid, self.gid, &self.groups, 2)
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
            crate::process::set_uid(crate::process::current(), e);
            if let Some(a) = crate::accounts::list().into_iter().find(|a| a.uid == e) {
                self.home = String::from(a.home);
            }
            self.moved();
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
            self.moved();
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
        // /var/run/wireguard is where a tunnel's status socket lives. Only a
        // root program that was given the network may put one there; the rest
        // of /var/run stays closed to apps whatever user they run as, because
        // the desktop itself may be root and apps inherit nothing from it.
        if write
            && self.uid == 0
            && self.permissions & PERM_NETWORK != 0
            && under(&normalize(path), "/var/run/wireguard")
        {
            // And not one link inside that directory may smuggle the write
            // somewhere else: the path is asked where it really goes, and a
            // name that lands outside the socket directory is refused.
            let probe = |p: &str| self.resolve_real(p).ok().map(|(_, real)| under(&normalize(&real), "/var/run/wireguard"));
            let up_to = path.rfind('/').map(|i| if i == 0 { String::from("/") } else { path[..i].to_string() }).unwrap_or_default();
            if probe(path).or_else(|| probe(&up_to)).unwrap_or(false) {
                return true;
            }
            return false;
        }
        allowed(self.permissions, &self.home, path, write)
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
            let id = fs.resolve_as((self.uid, self.gid, &self.groups), top, base, path, follow)?;
            Ok((id, fs.path(id)))
        })
        .unwrap_or(Err(Error::NotFound))
    }

    pub fn may_exec(&self, path: &str) -> Result<(), Error> {
        let (id, _) = self.resolve(AT_FDCWD, path)?;
        let node = self.node(id)?;
        if node.is_dir() || !node.allows_in(self.uid, self.gid, &self.groups, 1) {
            return Err(Error::Permission);
        }
        Ok(())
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
                Some(t) => fs.resolve_as((self.uid, self.gid, &self.groups), top, t, real.strip_prefix(self.root.as_str()).unwrap_or(real), true),
                None => fs.resolve_as((self.uid, self.gid, &self.groups), None, ROOT, real, true),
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
        self.moved();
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

    fn attrs(&self, id: usize) -> Result<vfs::Attrs, Error> {
        vfs::with(|fs| fs.attrs(id)).flatten().ok_or(Error::NotFound)
    }

    fn check(&self, path: &str, write: bool) -> Result<(), Error> {
        if self.allowed(path, write) { Ok(()) } else { Err(Error::Permission) }
    }

    fn look(&self, path: &str) -> Result<(), Error> {
        if looks(self.permissions, &self.home, path) { Ok(()) } else { Err(Error::Permission) }
    }

    pub fn paths(&self) -> Option<Arc<Paths>> {
        if self.root != "/" {
            return None;
        }
        let mut cached = self.paths.borrow_mut();
        if let Some(p) = cached.as_ref().filter(|p| p.live.load(Ordering::Relaxed) && p.permissions == self.permissions && p.uid == self.uid && p.gid == self.gid && p.groups == self.groups && p.home == self.home) {
            return Some(p.clone());
        }
        let p = Arc::new(Paths { permissions: self.permissions, home: self.home.clone(), uid: self.uid, gid: self.gid, groups: self.groups.clone(), live: AtomicBool::new(true) });
        if let Some(old) = cached.replace(p.clone()) {
            old.live.store(false, Ordering::Release);
        }
        Some(p)
    }

    fn moved(&self) {
        if let Some(p) = self.paths.borrow_mut().take() {
            p.live.store(false, Ordering::Release);
        }
    }
}

pub struct Paths {
    permissions: u32,
    home: String,
    uid: u32,
    gid: u32,
    groups: Vec<u32>,
    live: AtomicBool,
}

enum Looked {
    Found(vfs::Attrs, bool),
    Missing,
}

const PATH_COUNTS: usize = 11;
const ON_CORES_STAT: usize = 0;
const ON_CORES_ACCESS: usize = 1;
const RELATIVE: usize = 2;
const SPECIAL: usize = 3;
const MISS: usize = 4;
const LINK: usize = 5;
const CROSSES: usize = 6;
const LINKED: usize = 7;
const STALE: usize = 8;
const UNCOPIED: usize = 9;
const MISS_DIR: usize = 10;

static WALKS: [AtomicU64; PATH_COUNTS] = [const { AtomicU64::new(0) }; PATH_COUNTS];

pub fn walks() -> [u64; PATH_COUNTS] {
    WALKS.each_ref().map(|c| c.load(Ordering::Relaxed))
}

fn walked(i: usize) {
    WALKS[i].fetch_add(1, Ordering::Relaxed);
}

fn plain(path: &str) -> Result<(), usize> {
    if !path.starts_with('/') {
        return Err(RELATIVE);
    }
    let mut parts = path.split('/').filter(|p| !p.is_empty());
    if parts.clone().next().is_none_or(|p| matches!(p, "proc" | "sys" | "dev")) || parts.any(|p| matches!(p, "." | "..") || p.starts_with(".bramble")) {
        return Err(SPECIAL);
    }
    Ok(())
}

fn walk(path: &str, follow: bool, (uid, gid, groups): (u32, u32, &[u32])) -> Result<Looked, usize> {
    plain(path)?;
    let mut at = ROOT;
    let mut dir = true;
    let mut crossed = false;
    let mut last = None;
    let mut parts = path.split('/').filter(|p| !p.is_empty()).peekable();
    while let Some(part) = parts.next() {
        if !dir {
            return Err(SPECIAL);
        }
        if uid != 0 && !last.or_else(|| vfs::names::attrs(at)).ok_or(MISS_DIR)?.allows_in(uid, gid, groups, 1) {
            return Err(SPECIAL);
        }
        let end = parts.peek().is_none();
        match vfs::names::lookup(at, part) {
            None => return Err(if end { MISS } else { MISS_DIR }),
            Some(vfs::Entry::Missing) => return Ok(Looked::Missing),
            Some(vfs::Entry::Found(a)) => {
                if a.kind == Kind::Link && (follow || !end) {
                    return Err(LINK);
                }
                if a.kind != Kind::Dir && a.nlink > 1 {
                    return Err(LINKED);
                }
                crossed |= a.crosses;
                dir = a.kind == Kind::Dir;
                at = a.id;
                last = Some(a);
            }
        }
    }
    match last {
        Some(a) if dir || !path.ends_with('/') => Ok(Looked::Found(a, crossed)),
        _ => Err(SPECIAL),
    }
}

impl Paths {
    fn stat(&self, path: &str, flags: u64) -> Result<Result<vfs::Attrs, i64>, usize> {
        let follow = flags & AT_SYMLINK_NOFOLLOW == 0 || path.ends_with('/');
        Ok(match walk(path, follow, (self.uid, self.gid, &self.groups))? {
            Looked::Missing => Err(ENOENT),
            Looked::Found(_, true) => return Err(CROSSES),
            Looked::Found(_, _) if !looks(self.permissions, &self.home, path) => Err(EACCES),
            Looked::Found(a, _) => Ok(a),
        })
    }

    fn access(&self, path: &str, mode: u64) -> Result<i64, usize> {
        plain(path)?;
        let write = mode & 2 != 0;
        let sandbox = |p: &str| if mode & 6 == 0 { looks(self.permissions, &self.home, p) } else { allowed(self.permissions, &self.home, p, write) };
        if !sandbox(path) {
            return Ok(EACCES);
        }
        Ok(match walk(path, true, (self.uid, self.gid, &self.groups))? {
            Looked::Missing => ENOENT,
            Looked::Found(_, true) => return Err(CROSSES),
            Looked::Found(a, _) => {
                let (uid, gid, groups) = (self.uid, self.gid, &self.groups);
                if (mode & 4 != 0 && !a.allows_in(uid, gid, groups, 4)) || (write && !a.allows_in(uid, gid, groups, 2)) || (mode & 1 != 0 && !a.allows_in(uid, gid, groups, 1)) { EACCES } else { 0 }
            }
        })
    }
}

pub fn quick_stat(paths: &Paths, path: &str, flags: u64, ptr: u64) -> Option<i64> {
    if !paths.live.load(Ordering::Acquire) {
        walked(STALE);
        return None;
    }
    let found = paths.stat(path, flags).map_err(walked).ok()?;
    let answer = match found {
        Err(e) => e,
        Ok(a) if exception::copy_to_user(ptr, &stat_bytes(&a, a.id as u64)) => 0,
        Ok(_) => {
            walked(UNCOPIED);
            return None;
        }
    };
    walked(ON_CORES_STAT);
    Some(answer)
}

pub fn quick_access(paths: &Paths, path: &str, mode: u64) -> Option<i64> {
    if !paths.live.load(Ordering::Acquire) {
        walked(STALE);
        return None;
    }
    let answer = paths.access(path, mode).map_err(walked).ok()?;
    walked(ON_CORES_ACCESS);
    Some(answer)
}

fn looks(permissions: u32, home: &str, path: &str) -> bool {
    let above_home = permissions & (PERM_HOME | PERM_SEALED) == PERM_HOME && under(home, &normalize(path));
    above_home || allowed(permissions, home, path, false)
}

fn allowed(permissions: u32, home: &str, path: &str, write: bool) -> bool {
    if permissions & PERM_SEALED != 0 {
        return false;
    }
    if permissions & PERM_SYSTEM != 0 {
        return true;
    }
    let path = normalize(path);
    // A packaged configuration in /usr/etc reaches /etc through a symbolic
    // link, and the edited copy of it lives under /private/etc. That is the
    // same file as the path it wears, so the check answers for the mask.
    let path = match path.strip_prefix("/private/etc") {
        Some(rest) => format!("/etc{rest}"),
        None => path,
    };
    if DEVICES.contains(&path.as_str()) || dev::pts_number(&path).is_some() || path == "/dev/pts" || under(&path, super::shm::DIR) {
        return true;
    }
    if path == "/etc/shadow" && permissions & PERM_ACCOUNTS == 0 {
        return false;
    }
    if permissions & PERM_SHELL != 0 {
        return true;
    }
    if under(&path, home) && permissions & PERM_HOME != 0 {
        return true;
    }
    if under(&path, vfs::VOLUMES) {
        return permissions & PERM_DRIVES != 0;
    }
    if under(&path, "/tmp") || under(&path, super::runtime::ROOT) {
        return true;
    }
    // The names in /dev only: what a device lets a program do is asked when it is opened.
    // Firefox on the Pi lists the folder for its sandbox, to look for video decoders.
    !write && (path == "/" || path == "/dev" || under(&path, "/usr") || under(&path, "/lib") || under(&path, "/cores") || under(&path, "/Applications") || under(&path, vfs::PACKAGES) || under(&path, "/etc") || under(&path, "/System") || under(&path, "/Library") || under(&path, "/var/log") || under(&path, "/var/run"))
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
    if table.attrs(at).is_ok_and(|a| a.kind == Kind::Dir && !a.allows_in(table.uid, table.gid, &table.groups, 1)) {
        return Err(Error::Permission);
    }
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

// The 3D GPU is the only device path outside the shared list that exists on
// some boards only; it lives in the Pi's GPU driver, so the Wyse answers ENOENT
// for it. The two sound nodes are open on every board: where the machine has no
// output the mixer still runs and drops what it renders.
#[cfg(not(feature = "wyse"))]
fn special(table: &Table, path: &str, flags: u64) -> Option<Result<Desc, i64>> {
    if path == "/dev/dri/card0" {
        return match crate::v3d::open() {
            Some(client) => Some(Ok(Desc::Device(dev::Device::Gpu(client)))),
            None => Some(Err(syscall::ENOENT)),
        };
    }
    super::oss::open(path, flags, table.permissions & PERM_SEALED != 0).map(|s| match s {
        Ok(s) => Ok(Desc::Sound(s)),
        Err(e) => Err(e),
    })
}
// Same file, with the GPU path answered before the sound paths are tried.
#[cfg(feature = "wyse")]
fn special(table: &Table, path: &str, flags: u64) -> Option<Result<Desc, i64>> {
    if path == "/dev/dri/card0" {
        return Some(Err(syscall::ENOENT));
    }
    super::oss::open(path, flags, table.permissions & PERM_SEALED != 0).map(|s| match s {
        Ok(s) => Ok(Desc::Sound(s)),
        Err(e) => Err(e),
    })
}

fn open_device(table: &mut Table, path: &str, flags: u64) -> Option<i64> {
    let nonblock = flags & O_NONBLOCK != 0;
    if path == "/dev/net/tun" {
        // A tunnel can carry the whole machine's traffic, so it takes both
        // rights: to be root, and to have been given the network.
        if table.uid != 0 || table.permissions & PERM_NETWORK == 0 {
            return Some(EACCES);
        }
        return Some(
            table
                .install(Desc::Tun(TunEnd { token: 0, name: None, nonblock }), flags & O_CLOEXEC != 0)
                .map_or(syscall::EMFILE, |fd| fd as i64),
        );
    }
    let desc = if let Some(d) = dev::Device::by_path(path) {
        Desc::Device(d)
    } else if let Some(r) = special(table, path, flags) {
        match r {
            Ok(d) => d,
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
    if super::procfs::sys_missing(&device) {
        return ENOENT;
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
    let excl = create && flags & O_EXCL != 0;
    let found = if flags & O_NOFOLLOW != 0 || excl { table.resolve_link(dirfd, path) } else { table.resolve(dirfd, path) };
    let mut created = false;
    let id = match found {
        Ok(_) if excl => return EEXIST,
        Ok((id, real)) => {
            if let Err(e) = table.check(&real, changes) {
                return code(e);
            }
            if flags & O_NOFOLLOW != 0 && table.attrs(id).is_ok_and(|a| a.kind == Kind::Link) {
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
            match table.node(at) {
                Ok(p) if !p.is_dir() => return ENOTDIR,
                Ok(p) if !table.writable(&p) => return EACCES,
                Ok(_) => {}
                Err(e) => return code(e),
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
    let Ok(node) = table.attrs(id) else { return ENOENT };
    let dir = node.kind == Kind::Dir;
    if matches!(node.kind, Kind::Fifo | Kind::Socket) {
        if flags & O_DIRECTORY != 0 {
            return ENOTDIR;
        }
        if (access != 1 && !node.allows_in(table.uid, table.gid, &table.groups, 4)) || (access != 0 && !node.allows_in(table.uid, table.gid, &table.groups, 2)) {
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
    if dir {
        if flags & O_ACCMODE != 0 || flags & O_CREAT != 0 {
            return EISDIR;
        }
        if flags & O_DIRECTORY == 0 && access != 0 {
            return EISDIR;
        }
    } else if flags & O_DIRECTORY != 0 {
        return ENOTDIR;
    }
    // The mode given to open is for the next one: whoever makes a file with it
    // may read and write through this descriptor all the same.
    if !created && ((writable && !node.allows_in(table.uid, table.gid, &table.groups, 2)) || (access != 1 && !node.allows_in(table.uid, table.gid, &table.groups, 4))) {
        return EACCES;
    }
    let id = if writable && !dir {
        match vfs::with(|fs| fs.raise(id, flags & O_TRUNC == 0)).unwrap_or(Err(Error::NotFound)) {
            Ok(id) => id,
            Err(e) => return code(e),
        }
    } else {
        id
    };
    if flags & O_TRUNC != 0 && !dir && !created {
        if !writable || !node.allows_in(table.uid, table.gid, &table.groups, 2) {
            return EACCES;
        }
        if let Err(e) = vfs::with(|fs| fs.truncate(id, 0)).unwrap_or(Err(Error::NotFound)) {
            return code(e);
        }
    }
    let mut file = File::new(id, flags & O_APPEND != 0, writable);
    file.sync = flags & O_DSYNC != 0;
    file.nonblock = flags & O_NONBLOCK != 0;
    file.readable = access != 1;
    if writable && !dir {
        vfs::with(|fs| fs.ready_writes(id));
        file.relink();
    }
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
    loop {
        let (data, taken) = {
            let p = end.pipe.lock();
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
            (p.buf.iter().take(n).copied().collect::<Vec<u8>>(), p.taken)
        };
        if !task.write(ptr, &data) {
            return EFAULT;
        }
        let mut p = end.pipe.lock();
        if p.taken == taken && p.buf.len() >= data.len() {
            p.consume(data.len());
            drop(p);
            stir(end.key());
            return data.len() as i64;
        }
    }
}

pub(super) fn pipe_write(task: &Task, end: &PipeEnd, ptr: u64, len: u64) -> i64 {
    if !end.write {
        return EBADF;
    }
    let len = len as usize;
    loop {
        let n = {
            let p = end.pipe.lock();
            if p.readers == 0 {
                return syscall::EPIPE;
            }
            let space = PIPE_SIZE - p.buf.len();
            if space == 0 || (len <= PIPE_BUF && space < len) {
                return if end.nonblock { syscall::EAGAIN } else { BLOCK };
            }
            len.min(space)
        };
        let Some(data) = task.read(ptr, n as u64) else { return EFAULT };
        let mut p = end.pipe.lock();
        if p.readers == 0 {
            return syscall::EPIPE;
        }
        if PIPE_SIZE - p.buf.len() >= n {
            p.append(&data);
            drop(p);
            stir(end.key());
            return n as i64;
        }
    }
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
            let mut p = end.pipe.lock();
            if p.buf.is_empty() {
                return if p.writers == 0 && p.wrote { Got::End } else { Got::Empty };
            }
            let n = max.min(p.buf.len());
            let data = p.buf.iter().take(n).copied().collect();
            p.consume(n);
            drop(p);
            stir(end.key());
            Got::Data(data)
        }
        Desc::File(f) => {
            let mut data = alloc::vec![0u8; max];
            let mut pos = f.pos.claim();
            match vfs::with(|fs| fs.read_at(f.id, pos.at(), &mut data)) {
                None => Got::Empty,
                Some(Ok(0) | Err(_)) => Got::End,
                Some(Ok(n)) => {
                    pos.set(pos.at() + n as u64);
                    data.truncate(n);
                    Got::Data(data)
                }
            }
        }
        Desc::Device(dv) => Got::Data(dv.read(max)),
        Desc::Tun(t) => match crate::net::tun::read(t.token, max) {
            Some(packet) => {
                wake();
                Got::Data(packet)
            }
            None if t.token != 0 && crate::net::tun::poll_state(t.token).2 => Got::End,
            None => Got::Empty,
        },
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
        Desc::Socket(sk) => super::sock::take_stdio(sk, max),
        // A process descriptor holds no bytes and reading one is refused outright,
        // so there is nothing here for a stdio copy to take.
        Desc::Pipe(_) | Desc::Event(_) | Desc::Sound(_) | Desc::Pidfd(_) => Got::End,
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
            let mut p = end.pipe.lock();
            if p.readers == 0 {
                return None;
            }
            let n = data.len().min(PIPE_SIZE - p.buf.len());
            p.append(&data[..n]);
            drop(p);
            stir(end.key());
            Some(n)
        }
        Desc::File(f) if f.writable => {
            let mut pos = f.pos.claim();
            let at = if f.append {
                match vfs::with(|fs| fs.node(f.id).map(|n| n.len)) {
                    None => return Some(0),
                    Some(len) => len.unwrap_or(pos.at()),
                }
            } else {
                pos.at()
            };
            match vfs::with(|fs| fs.write_at(f.id, at, data)) {
                None => Some(0),
                Some(Ok(())) => {
                    pos.set(at + data.len() as u64);
                    Some(data.len())
                }
                Some(Err(_)) => None,
            }
        }
        Desc::Device(_) => Some(data.len()),
        Desc::Tun(t) => crate::net::tun::write(t.token, data).ok(),
        Desc::Terminal => {
            let _session = crate::console::session_output();
            crate::console::print_bytes(data);
            Some(data.len())
        }
        Desc::Socket(sk) => super::sock::put_stdio(sk, data),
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

/// One packet off the tunnel's queue, or the wait for the next one. A tunnel that
/// is not attached yet answers `ENODEV`, and one whose interface is gone reads as
/// an I/O error rather than sleeping through its own funeral.
pub(super) fn tun_read(task: &mut Task, t: &TunEnd, ptr: u64, len: u64) -> i64 {
    if t.token == 0 {
        return syscall::ENODEV;
    }
    if let Some(packet) = crate::net::tun::read(t.token, len as usize) {
        return if task.write(ptr, &packet) { packet.len() as i64 } else { EFAULT };
    }
    let (readable, _, err) = crate::net::tun::poll_state(t.token);
    if err {
        return syscall::EIO;
    }
    if readable || t.nonblock {
        return syscall::EAGAIN;
    }
    BLOCK
}

fn tun_write(task: &Task, t: &TunEnd, ptr: u64, len: u64) -> i64 {
    if t.token == 0 {
        return syscall::ENODEV;
    }
    let Some(data) = task.read(ptr, len) else { return EFAULT };
    crate::net::tun::write(t.token, &data).map_or_else(|e| i64::from(e), |n| n as i64)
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
        Desc::Tun(t) => return if len == 0 { 0 } else { tun_read(task, t, ptr, len.min(READ_MAX)) },
        Desc::Sound(_) => return EINVAL,
        Desc::Pidfd(_) => return EINVAL,
        Desc::File(_) | Desc::Socket(_) | Desc::Proc(_) | Desc::Event(_) | Desc::Shm(_) => {}
    }
    let Some(file) = table.get(fd) else { return EBADF };
    if !file.readable {
        return EBADF;
    }
    if len == 0 {
        return 0;
    }
    let node = match vfs::with(|fs| fs.node(file.id)) {
        None => return BLOCK,
        Some(None) => return ENOENT,
        Some(Some(n)) => n,
    };
    if node.is_dir() {
        return EISDIR;
    }
    let len = len.min(READ_MAX);
    let mut data = Vec::new();
    if data.try_reserve(len as usize).is_err() {
        return syscall::ENOMEM;
    }
    data.resize(len as usize, 0);
    let mut pos = file.pos.claim();
    let Some(Some(got)) = card_wait(task, || vfs::with(|fs| fs.read_at(file.id, pos.at(), &mut data))) else { return BLOCK };
    file.relink();
    match got {
        Ok(n) => {
            pos.set(pos.at() + n as u64);
            drop(pos);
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

static WRITES: [AtomicU64; 14] = [const { AtomicU64::new(0) }; 14];

pub fn write_kinds() -> [u64; 14] {
    core::array::from_fn(|i| if i % 2 == 0 { WRITES[i].load(Ordering::Relaxed) } else { crate::timer::ticks_to_us(WRITES[i].load(Ordering::Relaxed)) })
}

pub fn write(ctx: &mut Ctx, task: &mut Task, out: &mut Out, table: &mut Table, fd: u64, ptr: u64, len: u64) -> i64 {
    let kind = table.desc(fd).map_or(6, |d| match &*d.borrow() {
        Desc::Socket(_) => 0,
        Desc::Event(_) => 1,
        Desc::Pipe(_) => 2,
        Desc::Terminal => 3,
        Desc::File(_) => 4,
        Desc::Pty(_) => 5,
        _ => 6,
    });
    let t = crate::timer::now();
    let r = write_any(ctx, task, out, table, fd, ptr, len);
    WRITES[2 * kind].fetch_add(1, Ordering::Relaxed);
    WRITES[2 * kind + 1].fetch_add(crate::timer::now().saturating_sub(t), Ordering::Relaxed);
    r
}

fn write_any(ctx: &mut Ctx, task: &mut Task, out: &mut Out, table: &mut Table, fd: u64, ptr: u64, len: u64) -> i64 {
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
        Desc::Proc(o) => return task.read(ptr, len.min(PIPE_BUF as u64)).map_or(EFAULT, |d| super::ownproc::write(o, &d).unwrap_or(EBADF)),
        Desc::Event(_) | Desc::Pidfd(_) => return EBADF,
        Desc::Pty(p) => return if len == 0 { 0 } else { pty_write(task, p, ptr, len.min(READ_MAX)) },
        Desc::Tun(t) => return if len == 0 { 0 } else { tun_write(task, t, ptr, len.min(crate::net::tun::PACKET_MAX as u64)) },
        Desc::File(_) | Desc::Socket(_) | Desc::Shm(_) | Desc::Sound(_) => {}
    }
    let Some(file) = table.get(fd) else { return EBADF };
    if !file.writable {
        return EBADF;
    }
    let t0 = crate::timer::now();
    let end = if file.append {
        let node = match vfs::with(|fs| fs.node(file.id)) {
            None => return BLOCK,
            Some(None) => return ENOENT,
            Some(Some(n)) => n,
        };
        if node.is_dir() {
            return EISDIR;
        }
        Some(node.len)
    } else {
        None
    };
    let len = len.min(READ_MAX);
    let t1 = crate::timer::now();
    let Some(data) = task.read(ptr, len) else { return EFAULT };
    let mut pos = file.pos.claim();
    let at = end.unwrap_or_else(|| pos.at());
    let (t2, d) = (crate::timer::now(), crate::block::device_ticks());
    let Some(Some(wrote)) = card_wait(task, || vfs::with(|fs| fs.write_at(file.id, at, &data))) else { return BLOCK };
    entry(t0, t1, t2, d, data.len());
    match wrote {
        Ok(()) => {
            pos.set(at + len);
            file.relink();
            len as i64
        }
        Err(e) => code(e),
    }
}

pub(super) fn card_wait<T>(task: &mut Task, read: impl FnOnce() -> T) -> Option<T> {
    crate::task::pagein::allow(true);
    let got = read();
    let wait = crate::task::pagein::take_wait();
    crate::task::pagein::allow(false);
    match wait {
        Some(w) => {
            task.defer(w);
            None
        }
        None => Some(got),
    }
}

pub fn pread(task: &mut Task, table: &Table, fd: u64, ptr: u64, len: u64, offset: u64) -> i64 {
    if let Some(desc) = table.desc(fd)
        && let Desc::Shm(m) = &mut *desc.borrow_mut()
    {
        return super::shm::read(task, m, ptr, len, Some(offset));
    }
    if let Some(desc) = table.desc(fd)
        && let Desc::Proc(o) = &*desc.borrow()
    {
        if o.dir.is_some() {
            return EISDIR;
        }
        let data = super::procfs::read_at(o, offset as usize, len.min(READ_MAX) as usize);
        return if task.write(ptr, data) { data.len() as i64 } else { EFAULT };
    }
    let Some(file) = table.get(fd) else { return if table.is_open(fd) { syscall::ESPIPE } else { EBADF } };
    if !file.readable {
        return EBADF;
    }
    let len = len.min(READ_MAX);
    let mut data = Vec::new();
    if data.try_reserve(len as usize).is_err() {
        return syscall::ENOMEM;
    }
    data.resize(len as usize, 0);
    let Some(Some(got)) = card_wait(task, || vfs::with(|fs| fs.read_at(file.id, offset, &mut data))) else { return BLOCK };
    file.relink();
    match got {
        Ok(n) => {
            if n > 0 {
                vfs::note(file.id, notify::IN_ACCESS);
            }
            if task.write(ptr, &data[..n]) { n as i64 } else { EFAULT }
        }
        Err(e) => code(e),
    }
}

pub fn pwrite(task: &mut Task, table: &Table, fd: u64, ptr: u64, len: u64, offset: u64) -> i64 {
    if let Some(desc) = table.desc(fd)
        && let Desc::Shm(m) = &mut *desc.borrow_mut()
    {
        return super::shm::write(task, m, ptr, len, Some(offset));
    }
    let Some(file) = table.get(fd) else { return if table.is_open(fd) { syscall::ESPIPE } else { EBADF } };
    if !file.writable {
        return EBADF;
    }
    let len = len.min(READ_MAX);
    let t1 = crate::timer::now();
    let Some(data) = task.read(ptr, len) else { return EFAULT };
    let (t2, d) = (crate::timer::now(), crate::block::device_ticks());
    let Some(Some(wrote)) = card_wait(task, || vfs::with(|fs| fs.write_at(file.id, offset, &data))) else { return BLOCK };
    entry(t1, t1, t2, d, data.len());
    match wrote {
        Ok(()) => {
            file.relink();
            len as i64
        }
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
    let Some(file) = table.get(fd) else { return syscall::ESPIPE };
    let Ok(node) = table.node(file.id) else { return ENOENT };
    let mut pos = file.pos.claim();
    let base = match whence {
        SEEK_SET => 0,
        SEEK_CUR => pos.at(),
        SEEK_END => node.len,
        _ => return EINVAL,
    };
    let Some(at) = base.checked_add_signed(offset).filter(|&v| v <= i64::MAX as u64) else { return EINVAL };
    pos.set(at);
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
    if matches!(*desc.borrow(), Desc::Tun(_)) {
        return if task.write(ptr, &dev::stat_bytes(TUN_INO, 0o020600, 0, 0, (10 << 8) | 200)) { 0 } else { EFAULT };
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
    let Ok(a) = table.attrs(file.id) else { return ENOENT };
    if task.write(ptr, &stat_bytes(&a, vfs::inode(file.id) as u64)) { 0 } else { EFAULT }
}

pub fn stat_path(table: &Table, task: &mut Task, dirfd: i64, path: &str, flags: u64, ptr: u64) -> i64 {
    let full = own(normalize(&full_path(table, dirfd, path)));
    if own_rest(&full) == Some("exe") && flags & AT_SYMLINK_NOFOLLOW == 0 {
        return stat_path(table, task, AT_FDCWD, &task.exe(), flags, ptr);
    }
    if let Some(o) = super::procfs::sys(&full) {
        return if task.write(ptr, &proc_stat(o.dir.is_some())) { 0 } else { EFAULT };
    }
    if super::procfs::sys_missing(&full) {
        return ENOENT;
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
    if let Some(n) = dev::pts_number(&full) {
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
        let Ok(a) = table.attrs(file.id) else { return ENOENT };
        return if task.write(ptr, &stat_bytes(&a, vfs::inode(file.id) as u64)) { 0 } else { EFAULT };
    }
    let found = if flags & AT_SYMLINK_NOFOLLOW != 0 { table.resolve_link(dirfd, path) } else { table.resolve(dirfd, path) };
    let (id, real) = match found {
        Ok(v) => v,
        Err(e) => return code(e),
    };
    if let Err(e) = table.look(&real) {
        return code(e);
    }
    let Ok(a) = table.attrs(id) else { return ENOENT };
    if task.write(ptr, &stat_bytes(&a, vfs::inode(id) as u64)) { 0 } else { EFAULT }
}

fn stat_bytes(node: &vfs::Attrs, ino: u64) -> [u8; 128] {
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
    out[48..56].copy_from_slice(&node.size.to_le_bytes());
    out[56..60].copy_from_slice(&4096u32.to_le_bytes());
    out[64..72].copy_from_slice(&node.size.div_ceil(512).to_le_bytes());
    let seconds = |when: u64| (when as i64).to_le_bytes();
    for (at, when) in [(72, node.atime), (88, node.mtime), (104, node.ctime)] {
        out[at..at + 8].copy_from_slice(&seconds(when));
        out[at + 8..at + 16].copy_from_slice(&0i64.to_le_bytes());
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
    let Some(file) = table.get(fd) else { return EBADF };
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
    let mut pos = file.pos.claim();
    let mut index = pos.at() as usize;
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
        row[8..16].copy_from_slice(&(index as u64 + 1).to_le_bytes());
        row[16..18].copy_from_slice(&(size as u16).to_le_bytes());
        row[18] = kind;
        out.extend_from_slice(&row[..19]);
        out.extend_from_slice(name);
        out.resize(out.len() + size - 19 - name.len(), 0);
        index += 1;
    }
    pos.set(index as u64);
    drop(pos);
    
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
    if !src.readable || !dst.writable || dst.append {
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
    let (Some(from), Some(to)) = (offset(off_in, src.pos.get()), offset(off_out, dst.pos.get())) else { return EFAULT };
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
        } else if let Some(f) = table.get(fd) {
            f.pos.put(base + moved);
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
    if super::shm::is_shm(&normalize(&from)) || super::shm::is_shm(&normalize(&to)) {
        return super::shm::rename(table, &normalize(&from), &normalize(&to));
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
        Desc::Tun(_) => String::from("/dev/net/tun"),
        Desc::Proc(o) => o.path.clone(),
        Desc::Event(e) => e.name(),
        Desc::Shm(m) => m.name.clone(),
        Desc::Sound(s) => String::from(s.path()),
        Desc::Pidfd(h) => super::pidfd::path(h),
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
    let to = full_path(table, newdir, new);
    if let Err(e) = table.check(&to, true) {
        return code(e);
    }
    let from = normalize(&full_path(table, olddir, old));
    if super::shm::is_shm(&from) || super::shm::is_shm(&normalize(&to)) {
        return super::shm::link(&from, &normalize(&to));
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
    if !node.allows_in(table.uid, table.gid, &table.groups, 1) {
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
    if !node.allows_in(table.uid, table.gid, &table.groups, 1) {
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
    let Ok(a) = table.attrs(id) else { return ENOENT };
    if mode & 4 != 0 && !a.allows_in(table.uid, table.gid, &table.groups, 4) {
        return EACCES;
    }
    if write && !a.allows_in(table.uid, table.gid, &table.groups, 2) {
        return EACCES;
    }
    if mode & 1 != 0 && !a.allows_in(table.uid, table.gid, &table.groups, 1) {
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

/// utimensat(2): put the access and modification times back the way an
/// archive said they were. A null timespec means "now", and UTIME_OMIT in a
/// half means leave that time alone. The RAM file system keeps both times;
/// reads do not move the access time (see ramfs::Node), so an access time
/// only moves when this call or a create says so.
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
            // utimensat(2): no path is a bad address only for the working directory.
            match table.get(dirfd as u64) {
                _ if dirfd == AT_FDCWD => return EFAULT,
                Some(file) if dirfd >= 0 => file.id,
                _ => return EBADF,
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
    let (asec, ansec, msec, mnsec) = if times == 0 {
        (0, UTIME_NOW, 0, UTIME_NOW)
    } else {
        let Some(raw) = task.read(times, 32) else { return EFAULT };
        let word = |i: usize| u64::from_le_bytes(raw[i * 8..i * 8 + 8].try_into().unwrap());
        (word(0), word(1), word(2), word(3))
    };
    // Each half is UTIME_OMIT (leave that time alone), UTIME_NOW, or a moment of its own. Times
    // are kept from 1970 on, so an archive's older one becomes that.
    let pick = |sec: u64, nsec: u64| -> Result<Option<u64>, i64> {
        if nsec == UTIME_OMIT {
            Ok(None)
        } else if nsec == UTIME_NOW {
            Ok(Some(crate::clock::now()))
        } else if nsec >= 1_000_000_000 {
            Err(EINVAL)
        } else {
            Ok(Some((sec as i64).max(0) as u64))
        }
    };
    let (atime, mtime) = match (pick(asec, ansec), pick(msec, mnsec)) {
        (Ok(a), Ok(m)) => (a, m),
        _ => return EINVAL,
    };
    if atime.is_none() && mtime.is_none() {
        return 0;
    }
    set_times(table, id, atime, mtime)
}

/// fchmod()-shaped ownership check around vfs::set_times, so a user cannot rewrite the clock on a
/// file that is not theirs. `None` leaves that time alone, the UTIME_OMIT of utimensat(2).
fn set_times(table: &Table, id: usize, atime: Option<u64>, mtime: Option<u64>) -> i64 {
    let Ok(node) = table.node(id) else { return ENOENT };
    if table.uid != 0 && table.uid != node.uid {
        return EPERM;
    }
    match vfs::with(|fs| fs.set_times(id, atime, mtime)).unwrap_or(Err(Error::NotFound)) {
        Ok(()) => 0,
        Err(e) => code(e),
    }
}

/// The 120 bytes statfs(2) writes. Bramble has no block devices under the VFS, so the geometry is
/// derived from bytes: 4096-byte "blocks" of the volume's total and free space, as reported by the
/// RAM quota or the card driver. The magic number is tmpfs, which is what the root really is, and
/// the one thing a caller can be relied on to look at is whether the magic means a network filesystem
/// - libarchive uses it that way to decide whether to trust what it is about to read.
fn statfs_bytes((total, free): (u64, u64), (nodes, spare): (u64, u64)) -> [u8; 120] {
    const TMPFS_MAGIC: u64 = 0x0102_1994;
    const BLOCK: u64 = 4096;
    let mut out = [0u8; 120];
    for (at, v) in [
        (0, TMPFS_MAGIC),
        (8, BLOCK),
        (16, total / BLOCK),
        (24, free / BLOCK),
        (32, free / BLOCK),
        (40, nodes),
        (48, spare),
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
    let (space, nodes) = vfs::with(|fs| (fs.space(id), fs.nodes(id))).unwrap_or_default();
    if task.write(ptr, &statfs_bytes(space, nodes)) {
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
    if let Err(e) = table.check(&full, true) {
        // A path through something that is not a folder says so first.
        let over = normalize(&full).rsplit_once('/').map(|(up, _)| table.resolve(AT_FDCWD, up).and_then(|(id, _)| table.node(id)));
        return Err(if matches!(over, Some(Ok(n)) if !n.is_dir()) { ENOTDIR } else { code(e) });
    }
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

pub fn chmod_at(table: &Table, dirfd: i64, path: &str, mode: u64, flags: u64) -> i64 {
    if flags & !(AT_SYMLINK_NOFOLLOW | AT_EMPTY_PATH) != 0 {
        return EINVAL;
    }
    match target(table, dirfd, path, flags) {
        Ok(id) if flags & AT_SYMLINK_NOFOLLOW != 0 && vfs::with(|fs| fs.is_link(id)).unwrap_or(false) => syscall::EOPNOTSUPP,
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

pub fn sync_range(task: &mut Task, table: &Table, fd: u64, offset: i64, len: i64, flags: u64) -> i64 {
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
    if flags & SYNC_FILE_RANGE_WAIT_AFTER != 0 { fsync_wait(task, table, fd) } else { 0 }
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
        Desc::File(f) => f.clone(),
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

pub fn fsync_wait(task: &mut Task, table: &Table, fd: u64) -> i64 {
    let ticket = task.resume_sync().map_or(0, |h| h.1);
    let Some(file) = table.get(fd) else { return EBADF };
    let seen = crate::block::completions();
    match vfs::with(|fs| fs.fsync(file.id, ticket)) {
        Some(vfs::Synced::Done(Ok(()))) => 0,
        Some(vfs::Synced::Done(Err(e))) => code(e),
        Some(vfs::Synced::Wait(until)) => {
            task.defer((until, seen));
            BLOCK
        }
        Some(vfs::Synced::Ticket(until, k)) => {
            task.hold_sync(0, false, k);
            task.defer((until, seen));
            BLOCK
        }
        None => {
            task.hold_sync(0, false, ticket);
            BLOCK
        }
    }
}

pub fn resume_sync(task: &mut Task, table: &Table, fd: u64) -> Option<i64> {
    let (n, k) = task.resume_sync()?;
    Some(data_sync(task, table, fd, n, k))
}

pub fn after_write(task: &mut Task, table: &Table, fd: u64, n: i64, force: bool) -> i64 {
    if n > 0 && (force || table.get(fd).is_some_and(|f| f.sync)) { data_sync(task, table, fd, n, 0) } else { n }
}

fn data_sync(task: &mut Task, table: &Table, fd: u64, n: i64, ticket: u64) -> i64 {
    let Some(file) = table.get(fd) else { return n };
    let seen = crate::block::completions();
    match vfs::with(|fs| fs.fsync(file.id, ticket)) {
        Some(vfs::Synced::Done(Ok(()))) => n,
        Some(vfs::Synced::Done(Err(e))) => code(e),
        Some(vfs::Synced::Wait(until)) => {
            task.hold_sync(n, true, ticket);
            task.defer((until, seen));
            BLOCK
        }
        Some(vfs::Synced::Ticket(until, k)) => {
            task.hold_sync(n, true, k);
            task.defer((until, seen));
            BLOCK
        }
        None => {
            task.hold_sync(n, true, ticket);
            BLOCK
        }
    }
}

pub fn sync_parked(task: &mut Task) -> i64 {
    let now = crate::timer::now();
    let since = task.resume_sync().map_or(now, |t| t.0 as u64);
    let late = crate::timer::ticks_to_us(now.saturating_sub(since)) > vfs::SYNC_PATIENCE_US;
    let seen = crate::block::completions();
    match vfs::with(|fs| if late { vfs::Synced::Done(fs.sync_everything()) } else { fs.sync_parked() }) {
        Some(vfs::Synced::Done(Ok(()))) => 0,
        Some(vfs::Synced::Done(Err(e))) => code(e),
        Some(vfs::Synced::Wait(until) | vfs::Synced::Ticket(until, _)) => {
            task.hold_sync(since as i64, false, 0);
            task.defer((until, seen));
            BLOCK
        }
        None => {
            task.hold_sync(since as i64, false, 0);
            BLOCK
        }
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
        1 => file.pos.get() as i64,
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

/// close(2). The last descriptor of a connection with SO_LINGER and a time waits until the peer
/// has taken what was sent; when the time is up the connection goes on closing by itself.
pub fn close_wait(table: &mut Table, fd: u64, retry: &mut Option<u64>) -> i64 {
    if let Some(desc) = table.desc(fd)
        && Rc::strong_count(&desc) == 2
        && let Desc::Socket(s) = &*desc.borrow()
        && let Some(secs) = s.lingers()
    {
        let until = *retry.get_or_insert_with(|| crate::timer::deadline_us(secs * 1_000_000));
        if !s.hang_up() && crate::timer::now() < until {
            return BLOCK;
        }
    }
    close(table, fd)
}

pub fn close(table: &mut Table, fd: u64) -> i64 {
    if !table.is_open(fd) {
        return EBADF;
    }
    let Some(file) = table.get(fd) else {
        table.clear(fd);
        return 0;
    };
    if vfs::with(|fs| fs.closed(file.id)).unwrap_or(Err(Error::NotFound)).is_err() {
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
    if !path.starts_with("/proc/") {
        return None;
    }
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
            // Each line carries the inode stat(2) would report for that path,
            // not a zero. libffi's static trampoline reads this file to find
            // the mapping that holds its code table, then refuses to use the
            // path it found unless fstat agrees with the line's inode; with
            // zero inodes every line is unusable and the table can only be
            // carried by the slower fallbacks. A name that no longer resolves
            // is a zero, as on a real kernel.
            let data = task
                .maps(|name| {
                    table
                        .resolve(AT_FDCWD, name)
                        .ok()
                        .map(|(id, _)| vfs::inode(id) as u64)
                        .unwrap_or(0)
                })
                .into_bytes();
            let o = super::procfs::text(&own(full.clone()), data);
            Some(table.install(Desc::Proc(o), flags & O_CLOEXEC != 0).map_or(syscall::EMFILE, |fd| fd as i64))
        }
        "exe" => Some(open(table, AT_FDCWD, &task.exe(), flags, 0)),
        rest => super::ownproc::open(task, table, &own(full.clone()), rest, flags),
    }
}
