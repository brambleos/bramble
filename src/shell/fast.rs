use alloc::boxed::Box;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};

use super::files::{self, Mirror};
use super::seccomp::{self, Chain};
use crate::futex::{self, Key, Queued, Sleeper, ALL_BITS};
use crate::syscall::{self, EAGAIN, EINVAL};
use crate::task::Task;
use crate::{exception, mmu, timer};

const READ: u64 = 63;
const WRITE: u64 = 64;
const PPOLL: u64 = 73;
const PSELECT6: u64 = 72;
const SELECT_MAX: u64 = 1024;
const SELECT_WORDS: usize = (SELECT_MAX / 64) as usize;
const POLLIN: u16 = 1;
const POLLOUT: u16 = 4;
const POLLERR: u16 = 8;
const POLLHUP: u16 = 16;
const EPOLL_PWAIT: u64 = 22;
const EPOLL_EVENT: u64 = 16;
const LSEEK: u64 = 62;
const PREAD64: u64 = 67;
const PWRITE64: u64 = 68;
const FUTEX: u64 = 98;
const SENDTO: u64 = 206;
const MADVISE: u64 = 233;
const MMAP: u64 = 222;
const MUNMAP: u64 = 215;
const MPROTECT: u64 = 226;

static MM_CALLS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
static POLL_CORE0: [AtomicU64; 16] = [const { AtomicU64::new(0) }; 16];
static DECLINES: [AtomicU64; 24] = [const { AtomicU64::new(0) }; 24];

pub fn declines() -> [u64; 24] {
    DECLINES.each_ref().map(|c| c.load(Ordering::Relaxed))
}

fn declined(nr: u64, why: usize) -> Step {
    let k = match nr {
        CLOCK_GETTIME => 0,
        SENDMSG => 1,
        RECVMSG => 2,
        _ => return Step::Core0,
    };
    DECLINES[k * 8 + why.min(7)].fetch_add(1, Ordering::Relaxed);
    Step::Core0
}

pub fn poll_core0() -> [u64; 16] {
    POLL_CORE0.each_ref().map(|c| c.load(Ordering::Relaxed))
}

fn away(why: usize) -> Step {
    POLL_CORE0[why].fetch_add(1, Ordering::Relaxed);
    Step::Core0
}

fn gone(why: usize) -> Polled {
    POLL_CORE0[why].fetch_add(1, Ordering::Relaxed);
    Polled::Core0
}

pub fn mm_calls() -> [u64; 3] {
    MM_CALLS.each_ref().map(|c| c.load(Ordering::Relaxed))
}
const MADV_DONTNEED: u64 = 4;
const MADV_FREE: u64 = 8;
const RECVFROM: u64 = 207;
const SENDMSG: u64 = 211;
const RECVMSG: u64 = 212;
const NANOSLEEP: u64 = 101;
const CLOCK_GETTIME: u64 = 113;
const CLOCK_GETRES: u64 = 114;
const CLOCK_NANOSLEEP: u64 = 115;
const SCHED_YIELD: u64 = 124;
const GETCPU: u64 = 168;
const GETTIMEOFDAY: u64 = 169;
const GETPID: u64 = 172;
const PRCTL: u64 = 167;
const GETRANDOM: u64 = 278;
const PR_SET_VMA: u64 = 0x5356_4d41;
const RANDOM_MAX: usize = 256;
const GETUID: u64 = 174;
const GETEUID: u64 = 175;
const GETGID: u64 = 176;
const GETEGID: u64 = 177;
const GETTID: u64 = 178;
const FACCESSAT: u64 = 48;
const NEWFSTATAT: u64 = 79;
const FACCESSAT2: u64 = 439;
const STAT_SIZE: u64 = 128;
const PATH_MAX: usize = 4096;
const PAGE: u64 = 4096;

const FUTEX_WAIT: u64 = 0;
const FUTEX_WAKE: u64 = 1;
const FUTEX_WAIT_BITSET: u64 = 9;
const FUTEX_WAKE_BITSET: u64 = 10;
const FUTEX_PRIVATE: u64 = 128;
const FUTEX_CLOCK_REALTIME: u64 = 256;
const TIMER_ABSTIME: u64 = 1;
const NEVER: u64 = u64::MAX;
const POLL_MAX: usize = 64;
const POLLFD: u64 = 8;
const MSG_DONTWAIT: u64 = 0x40;
const MSG_NOSIGNAL: u64 = 0x4000;
const MSG_CMSG_CLOEXEC: u64 = 0x4000_0000;
const IOV_SCAN: u64 = 8;
const IO_MAX: u64 = 64 << 10;

pub struct Fast {
    pub(super) pid: u32,
    pub(super) tgid: u32,
    pub(super) ids: [u32; 4],
    pub(super) sleep: bool,
    pub(super) strict: bool,
    pub(super) filters: Option<Chain>,
    pub(super) files: Option<Mirror>,
    pub(super) paths: Option<Arc<files::Paths>>,
    resume: AtomicU64,
    sleeper: Arc<Sleeper>,
}

pub enum Step {
    Answered,
    Core0,
    Yield,
    Futex(u64),
    Sleep(u64),
    Poll(u64, u64),
}

pub enum Polled {
    Ready,
    Waiting,
    Core0,
}

impl Fast {
    pub(super) fn new() -> Box<Fast> {
        Box::new(Fast { pid: 0, tgid: 0, ids: [0; 4], sleep: false, strict: false, filters: None, files: None, paths: None, resume: AtomicU64::new(0), sleeper: Sleeper::new() })
    }

    pub(super) fn resume_at(&self, until: u64) {
        self.resume.store(until, Ordering::Relaxed);
    }

    pub(super) fn take_resume(&self) -> Option<u64> {
        let until = self.resume.swap(0, Ordering::Relaxed);
        (until != 0).then_some(until)
    }

    fn resumed(&self) -> Option<u64> {
        let until = self.resume.load(Ordering::Relaxed);
        (until != 0).then_some(until)
    }

    fn settled(&self, step: Step) -> Step {
        if !matches!(step, Step::Core0) {
            self.resume.store(0, Ordering::Relaxed);
        }
        step
    }

    pub fn sleeper(&self) -> &Arc<Sleeper> {
        &self.sleeper
    }
}

impl Drop for Fast {
    fn drop(&mut self) {
        futex::finish(&self.sleeper);
    }
}

pub fn events() -> u64 {
    let n = files::events();
    core::sync::atomic::fence(core::sync::atomic::Ordering::Acquire);
    n
}

pub fn wake_count(value: u64) -> u32 {
    (value as u32 as i32).max(1) as u32
}

fn user(addr: u64, len: u64) -> bool {
    addr >= mmu::USER_BASE && addr.checked_add(len).is_some_and(|end| end <= mmu::USER_BASE + mmu::USER_SPAN)
}

fn load32(addr: u64) -> Option<u32> {
    if user(addr, 4) { exception::load_user32(addr) } else { None }
}

fn load64(addr: u64) -> Option<u64> {
    if user(addr, 8) { exception::load_user(addr) } else { None }
}

fn store32(addr: u64, value: u32) -> bool {
    user(addr, 4) && exception::store_user32(addr, value)
}

fn store64(addr: u64, value: u64) -> bool {
    user(addr, 8) && exception::store_user(addr, value)
}

fn timespec(addr: u64) -> Option<[u8; 16]> {
    let (secs, nanos) = (load64(addr)?, load64(addr.checked_add(8)?)?);
    let mut out = [0u8; 16];
    out[..8].copy_from_slice(&secs.to_le_bytes());
    out[8..].copy_from_slice(&nanos.to_le_bytes());
    Some(out)
}

fn put_timespec(addr: u64, ts: &[u8; 16]) -> bool {
    let word = |b: &[u8]| u64::from_le_bytes(b.try_into().unwrap_or([0; 8]));
    store64(addr, word(&ts[..8])) && store64(addr + 8, word(&ts[8..]))
}

fn user_path(at: u64) -> Option<String> {
    let mut raw = Vec::new();
    let mut at = at;
    let mut chunk = [0u8; 256];
    loop {
        let room = ((PAGE - at % PAGE) as usize).min(chunk.len());
        if !user(at, room as u64) || !exception::copy_from_user(at, &mut chunk[..room]) {
            return None;
        }
        if let Some(end) = chunk[..room].iter().position(|&b| b == 0) {
            raw.extend_from_slice(&chunk[..end]);
            break;
        }
        raw.extend_from_slice(&chunk[..room]);
        if raw.len() > PATH_MAX {
            return None;
        }
        at += room as u64;
    }
    String::from_utf8(raw).ok()
}

pub fn rewaits(nr: u64) -> bool {
    matches!(nr, PPOLL | EPOLL_PWAIT | PSELECT6)
}

pub fn local(task: &mut Task, fast: &Fast) -> bool {
    let [_, op, ..] = task.regs().x;
    let pure = match task.regs().x[8] {
        CLOCK_GETTIME | CLOCK_GETRES | GETTIMEOFDAY | GETCPU | GETPID | GETUID..=GETTID => true,
        READ | WRITE | PREAD64 | PWRITE64 | LSEEK | SENDTO | RECVFROM | SENDMSG | RECVMSG | NEWFSTATAT | FACCESSAT | FACCESSAT2 => true,
        FUTEX => matches!(op & 0x7f, FUTEX_WAKE | FUTEX_WAKE_BITSET),
        _ => false,
    };
    pure && matches!(call(task, fast, false), Step::Answered)
}

fn handled(nr: u64) -> bool {
    // The hat call is answered on the calling core where the hat exists;
    // on the Wyse the arm below is out, so it is not handled here.
    #[cfg(feature = "wyse")]
    { matches!(nr, READ | WRITE | LSEEK | PREAD64 | PWRITE64 | PPOLL | PSELECT6 | EPOLL_PWAIT | SENDTO | RECVFROM | SENDMSG | RECVMSG | MADVISE | MMAP | MUNMAP | MPROTECT | FUTEX | NANOSLEEP | CLOCK_GETTIME | CLOCK_GETRES | CLOCK_NANOSLEEP | SCHED_YIELD | GETCPU | GETTIMEOFDAY | GETPID | GETUID..=GETTID | FACCESSAT | NEWFSTATAT | FACCESSAT2 | PRCTL | GETRANDOM) }
    #[cfg(not(feature = "wyse"))]
    { nr == crate::hat::NR || matches!(nr, READ | WRITE | LSEEK | PREAD64 | PWRITE64 | PPOLL | PSELECT6 | EPOLL_PWAIT | SENDTO | RECVFROM | SENDMSG | RECVMSG | MADVISE | MMAP | MUNMAP | MPROTECT | FUTEX | NANOSLEEP | CLOCK_GETTIME | CLOCK_GETRES | CLOCK_NANOSLEEP | SCHED_YIELD | GETCPU | GETTIMEOFDAY | GETPID | GETUID..=GETTID | FACCESSAT | NEWFSTATAT | FACCESSAT2 | PRCTL | GETRANDOM) }
}

/// Store a syscall answer in the result register: x0 on arm64, RAX
/// (x[8]) on x86-64. The same split as `group::store_result`; the fast
/// path answers where the caller's ABI reads. (`answer` is taken as a local name
/// in the futex arm, hence the longer word.) Public for the parking loop in
/// `smp`, which answers timeouts for calls this module parked.
pub fn put_result(task: &mut Task, v: u64) {
    if cfg!(feature = "wyse") {
        task.regs().x[8] = v;
    } else {
        task.regs().x[0] = v;
    }
}

pub fn call(task: &mut Task, fast: &Fast, demand: bool) -> Step {
    // The kernel's arm64 view on both machines: the number in x8, the
    // arguments in x0..x5. On x86-64 the SYSCALL entry
    // (`user::from_syscall`) has already rewritten RAX and the argument
    // registers into that view before any `Trap::Svc` reaches here, and the
    // program gets its own registers back on the way out. Translating again
    // would read an arm64 number as an x86-64 one: getitimer (102) was
    // answered as getuid, timer_create (107) as geteuid, unlinkat (35) as
    // nanosleep, and read (63) and write (64) never took this path at all.
    let nr = task.regs().x[8];
    if !handled(nr) {
        return Step::Core0;
    }
    if fast.strict {
        return declined(nr, 0);
    }
    if let Some(chain) = &fast.filters
        && !seccomp::allows(chain, task)
    {
        return declined(nr, 1);
    }
    let [a0, a1, a2, a3, a4, a5, ..] = task.regs().x;
    let value = match nr {
        GETPID => fast.tgid as i64,
        GETTID => fast.pid as i64,
        GETUID => fast.ids[0] as i64,
        GETEUID => fast.ids[1] as i64,
        GETGID => fast.ids[2] as i64,
        GETEGID => fast.ids[3] as i64,
        GETCPU => {
            if (a0 != 0 && !store32(a0, crate::smp::core_id() as u32)) || (a1 != 0 && !store32(a1, 0)) {
                return Step::Core0;
            }
            0
        }
        CLOCK_GETTIME => match syscall::clock(a0) {
            Some(ts) if put_timespec(a1, &ts) => 0,
            Some(_) => return declined(nr, 3),
            None => return declined(nr, 2),
        },
        CLOCK_GETRES => match syscall::resolution(a0) {
            Some(res) if a1 == 0 || put_timespec(a1, &res) => 0,
            _ => return Step::Core0,
        },
        GETTIMEOFDAY => {
            let Some(now) = syscall::clock(0) else { return Step::Core0 };
            let secs = u64::from_le_bytes(now[..8].try_into().unwrap_or([0; 8]));
            let micros = u64::from_le_bytes(now[8..].try_into().unwrap_or([0; 8])) / 1000;
            if (a0 != 0 && !(store64(a0, secs) && store64(a0 + 8, micros))) || (a1 != 0 && !store64(a1, 0)) {
                return Step::Core0;
            }
            0
        }
        // A name for a piece of memory, which Bramble does not keep. Allocators
        // ask for every piece they map, and Firefox does so all the time.
        PRCTL if a0 == PR_SET_VMA => syscall::EINVAL,
        // The length that getrandom(2) promises to fill in one go.
        GETRANDOM if a2 & !7 == 0 && a1 <= RANDOM_MAX as u64 && user(a0, a1) => {
            let mut out = [0u8; RANDOM_MAX];
            let out = &mut out[..a1 as usize];
            crate::random::fill(out);
            let done = exception::copy_to_user(a0, out);
            crate::random::wipe(out);
            if !done {
                return Step::Core0;
            }
            a1 as i64
        }
        PRCTL | GETRANDOM => return Step::Core0,
        SCHED_YIELD => {
            put_result(task, 0);
            return if demand { Step::Yield } else { Step::Answered };
        }
        FUTEX => return futex(task, fast, [a0, a1, a2, a3, a5]),
        #[cfg(not(feature = "wyse"))]
        crate::hat::NR => crate::hat::fast(fast.ids[1], [a0, a1, a2, a3]),
        READ | WRITE | PREAD64 | PWRITE64 | LSEEK => {
            let Some(q) = fast.files.as_ref().and_then(|m| m.lock().get(a0 as usize).cloned().flatten()) else { return Step::Core0 };
            if let files::Quick::File(f) = &q {
                let done = match nr {
                    LSEEK => files::quick_seek(f, a1 as i64, a2),
                    _ if !user(a1, a2) => None,
                    READ | WRITE => files::quick_file_io(f, nr == WRITE, a1, a2, None),
                    _ if (a3 as i64) < 0 => None,
                    _ => files::quick_file_io(f, nr == PWRITE64, a1, a2, Some(a3)),
                };
                let Some(n) = done else { return Step::Core0 };
                put_result(task, n as u64);
                return Step::Answered;
            }
            if !matches!(nr, READ | WRITE) || !user(a1, a2) {
                return Step::Core0;
            }
            let done = if nr == READ { q.read(a1, a2) } else { q.write(a1, a2) };
            let Some(n) = done else { return Step::Core0 };
            crate::smp::note();
            n
        }
        NEWFSTATAT | FACCESSAT | FACCESSAT2 => {
            let Some(paths) = &fast.paths else { return Step::Core0 };
            let Some(path) = user_path(a1) else { return Step::Core0 };
            let done = match nr {
                NEWFSTATAT if user(a2, STAT_SIZE) => files::quick_stat(paths, &path, a3, a2),
                NEWFSTATAT => None,
                _ => files::quick_access(paths, &path, a2),
            };
            let Some(n) = done else { return Step::Core0 };
            n
        }
        PPOLL => return fast.settled(ppoll(task, fast, [a2, a3])),
        PSELECT6 => return fast.settled(pselect(task, fast, [a4, a5])),
        EPOLL_PWAIT => return fast.settled(epoll(task, fast, [a2, a3, a4])),
        MADVISE if matches!(a2, MADV_DONTNEED | MADV_FREE) && !task.quick_discard(a0, a1) => return Step::Core0,
        MADVISE => 0,
        MMAP => match task.quick_mmap(a0, a1, a2, a3) {
            Some(at) => {
                MM_CALLS[0].fetch_add(1, Ordering::Relaxed);
                at as i64
            }
            None => return Step::Core0,
        },
        MUNMAP if task.quick_munmap(a0, a1) => {
            MM_CALLS[1].fetch_add(1, Ordering::Relaxed);
            0
        }
        MPROTECT if task.quick_mprotect(a0, a1, a2) => {
            MM_CALLS[2].fetch_add(1, Ordering::Relaxed);
            0
        }
        MUNMAP | MPROTECT => return Step::Core0,
        SENDTO | RECVFROM | SENDMSG | RECVMSG => {
            let Some(q) = fast.files.as_ref().and_then(|m| m.lock().get(a0 as usize).cloned().flatten()).filter(|q| q.socket()) else { return declined(nr, 4) };
            let done = match nr {
                SENDTO if a4_zero(task) && a3 & !(MSG_DONTWAIT | MSG_NOSIGNAL) == 0 && user(a1, a2) => q.write(a1, a2),
                RECVFROM if a4_zero(task) && a3 & !MSG_DONTWAIT == 0 && user(a1, a2) => q.read(a1, a2),
                SENDMSG if a2 & !(MSG_DONTWAIT | MSG_NOSIGNAL) == 0 => sendmsg(&q, a1),
                RECVMSG if a2 & !(MSG_DONTWAIT | MSG_CMSG_CLOEXEC) == 0 => recvmsg(&q, a1),
                SENDMSG | RECVMSG => return declined(nr, 5),
                _ => None,
            };
            let Some(n) = done else { return declined(nr, 6) };
            crate::smp::note();
            n
        }
        _ => return sleep(task, fast, nr, [a0, a1, a2]),
    };
    put_result(task, value as u64);
    Step::Answered
}

fn futex(task: &mut Task, fast: &Fast, [at, op, value, timeout, extra]: [u64; 5]) -> Step {
    let cmd = op & 0x7f;
    if op & FUTEX_PRIVATE == 0 || !at.is_multiple_of(4) {
        return Step::Core0;
    }
    let key = Key::private(task.space_id(), at);
    let answer = match cmd {
        FUTEX_WAKE => futex::wake(key, wake_count(value), ALL_BITS) as i64,
        FUTEX_WAKE_BITSET if extra as u32 == 0 => EINVAL,
        FUTEX_WAKE_BITSET => futex::wake(key, wake_count(value), extra as u32) as i64,
        FUTEX_WAIT | FUTEX_WAIT_BITSET => {
            let bits = if cmd == FUTEX_WAIT_BITSET { extra as u32 } else { ALL_BITS };
            if bits == 0 {
                return Step::Core0;
            }
            let until = if timeout == 0 {
                NEVER
            } else {
                let Some(us) = timespec(timeout).as_ref().and_then(|ts| syscall::duration_us(ts)) else { return Step::Core0 };
                if cmd == FUTEX_WAIT_BITSET {
                    let clock = if op & FUTEX_CLOCK_REALTIME != 0 { 0 } else { 1 };
                    let now_us = syscall::clock(clock).and_then(|c| syscall::duration_us(&c)).unwrap_or(0);
                    timer::deadline_us(us.saturating_sub(now_us))
                } else {
                    timer::deadline_us(us)
                }
            };
            match futex::wait(&fast.sleeper, key, bits, value as u32, crate::smp::core_id(), || load32(at)) {
                Queued::Yes => {
                    put_result(task, 0);
                    return Step::Futex(until);
                }
                Queued::Changed => EAGAIN,
                Queued::Fault | Queued::NoMemory => return Step::Core0,
            }
        }
        _ => return Step::Core0,
    };
    put_result(task, answer as u64);
    Step::Answered
}

fn sleep(task: &mut Task, fast: &Fast, nr: u64, [a0, a1, a2]: [u64; 3]) -> Step {
    if !fast.sleep {
        return Step::Core0;
    }
    let (spec, absolute, clock) = if nr == NANOSLEEP { (a0, false, 1) } else { (a2, a1 & TIMER_ABSTIME != 0, a0) };
    if nr == CLOCK_NANOSLEEP && syscall::clock(clock).is_none() {
        return Step::Core0;
    }
    let Some(us) = timespec(spec).as_ref().and_then(|ts| syscall::duration_us(ts)) else { return Step::Core0 };
    let now_us = if absolute { syscall::clock(clock).and_then(|c| syscall::duration_us(&c)).unwrap_or(0) } else { 0 };
    put_result(task, 0);
    Step::Sleep(timer::deadline_us(us.saturating_sub(now_us)))
}

fn ppoll(task: &mut Task, fast: &Fast, [timeout, sigmask]: [u64; 2]) -> Step {
    if sigmask != 0 {
        return away(0);
    }
    let until = if let Some(until) = fast.resumed() {
        until
    } else if timeout == 0 {
        NEVER
    } else {
        let Some(us) = timespec(timeout).as_ref().and_then(|ts| syscall::duration_us(ts)) else { return away(1) };
        timer::deadline_us(us)
    };
    let seen = events();
    match poll_fds(task, fast) {
        Polled::Ready => Step::Answered,
        Polled::Core0 => Step::Core0,
        Polled::Waiting if timeout != 0 && timer::now() >= until => {
            put_result(task, 0);
            Step::Answered
        }
        Polled::Waiting if fast.sleep => Step::Poll(until, seen),
        Polled::Waiting => away(8),
    }
}

fn pselect(task: &mut Task, fast: &Fast, [timeout, sigs]: [u64; 2]) -> Step {
    if sigs != 0 && load64(sigs).is_none_or(|mask| mask != 0) {
        return away(15);
    }
    let until = if let Some(until) = fast.resumed() {
        until
    } else if timeout == 0 {
        NEVER
    } else {
        let Some(us) = timespec(timeout).as_ref().and_then(|ts| syscall::duration_us(ts)) else { return away(15) };
        timer::deadline_us(us)
    };
    let seen = events();
    match select_fds(task, fast) {
        Polled::Ready => Step::Answered,
        Polled::Core0 => Step::Core0,
        Polled::Waiting if timeout != 0 && timer::now() >= until => {
            if !expire(task) {
                return away(15);
            }
            put_result(task, 0);
            Step::Answered
        }
        Polled::Waiting if fast.sleep => Step::Poll(until, seen),
        Polled::Waiting => away(15),
    }
}

pub fn expire(task: &mut Task) -> bool {
    let [nfds, r, w, e, ..] = task.regs().x;
    if task.regs().x[8] != PSELECT6 {
        return true;
    }
    let words = nfds.min(SELECT_MAX).div_ceil(64);
    [r, w, e].into_iter().filter(|&at| at != 0).all(|at| (0..words).all(|j| store64(at + j * 8, 0)))
}

fn select_fds(task: &mut Task, fast: &Fast) -> Polled {
    let Some(mirror) = &fast.files else { return gone(15) };
    let [nfds, r, w, e, ..] = task.regs().x;
    if nfds > SELECT_MAX {
        return gone(15);
    }
    let words = nfds.div_ceil(64) as usize;
    let mut sets = [[0u64; SELECT_WORDS]; 3];
    for (set, at) in sets.iter_mut().zip([r, w, e]) {
        if at == 0 {
            continue;
        }
        for (j, word) in set[..words].iter_mut().enumerate() {
            let Some(v) = load64(at + j as u64 * 8) else { return gone(15) };
            *word = v;
        }
    }
    let mut out = [[0u64; SELECT_WORDS]; 3];
    let (mut ready, mut watched) = (0u64, 0usize);
    {
        let m = mirror.lock();
        for fd in 0..nfds as usize {
            let (j, bit) = (fd / 64, 1u64 << (fd % 64));
            let (wr, ww, we) = (sets[0][j] & bit != 0, sets[1][j] & bit != 0, sets[2][j] & bit != 0);
            if !(wr || ww || we) {
                continue;
            }
            watched += 1;
            if watched > POLL_MAX {
                return gone(15);
            }
            let Some(Some(q)) = m.get(fd) else { return gone(15) };
            let Some(got) = q.poll(POLLIN | POLLOUT) else { return gone(15) };
            if wr && got & (POLLIN | POLLHUP | POLLERR) != 0 {
                out[0][j] |= bit;
                ready += 1;
            }
            if ww && got & (POLLOUT | POLLERR) != 0 {
                out[1][j] |= bit;
                ready += 1;
            }
        }
    }
    if ready == 0 {
        return Polled::Waiting;
    }
    for (set, at) in out.iter().zip([r, w, e]) {
        if at != 0 && !set[..words].iter().enumerate().all(|(j, &v)| store64(at + j as u64 * 8, v)) {
            return gone(15);
        }
    }
    put_result(task, ready);
    Polled::Ready
}

fn epoll(task: &mut Task, fast: &Fast, [max, timeout, sigmask]: [u64; 3]) -> Step {
    let timeout = timeout as i32;
    if sigmask != 0 || max as i32 <= 0 {
        return away(9);
    }
    let until = match fast.resumed() {
        Some(until) => until,
        None if timeout < 0 => NEVER,
        None => timer::deadline_us(timeout as u64 * 1000),
    };
    let seen = events();
    match epoll_fds(task, fast) {
        Polled::Ready => Step::Answered,
        Polled::Core0 => Step::Core0,
        Polled::Waiting if timeout == 0 || timer::now() >= until => {
            put_result(task, 0);
            Step::Answered
        }
        Polled::Waiting if fast.sleep => Step::Poll(until, seen),
        Polled::Waiting => away(14),
    }
}

fn epoll_fds(task: &mut Task, fast: &Fast) -> Polled {
    let Some(mirror) = &fast.files else { return gone(10) };
    let [epfd, at, max, ..] = task.regs().x;
    let max = max.min(64);
    if !user(at, max * EPOLL_EVENT) {
        return gone(11);
    }
    let set = match mirror.lock().get(epfd as usize) {
        Some(Some(files::Quick::Epoll(set))) => set.clone(),
        _ => return gone(12),
    };
    match super::event::quick_wait(&set, at, max as usize) {
        None => gone(13),
        Some(0) => Polled::Waiting,
        Some(n) => {
            put_result(task, n as u64);
            Polled::Ready
        }
    }
}

pub fn repoll(task: &mut Task, fast: &Fast) -> Polled {
    match task.regs().x[8] {
        EPOLL_PWAIT => epoll_fds(task, fast),
        PSELECT6 => select_fds(task, fast),
        _ => poll_fds(task, fast),
    }
}

pub fn poll_fds(task: &mut Task, fast: &Fast) -> Polled {
    let Some(mirror) = &fast.files else { return gone(2) };
    let [fds, count, ..] = task.regs().x;
    if count == 0 || count > POLL_MAX as u64 || !user(fds, count * POLLFD) {
        return gone(3);
    }
    let count = count as usize;
    let mut entries = [0u64; POLL_MAX];
    for (i, e) in entries[..count].iter_mut().enumerate() {
        let Some(v) = exception::load_user(fds + i as u64 * POLLFD) else { return gone(4) };
        *e = v;
    }
    let mut revents = [0u16; POLL_MAX];
    let mut ready = 0;
    {
        let m = mirror.lock();
        for (e, r) in entries[..count].iter().zip(revents.iter_mut()) {
            let fd = *e as u32 as i32;
            if fd < 0 {
                continue;
            }
            let Some(Some(q)) = m.get(fd as usize) else { return gone(5) };
            let Some(got) = q.poll((*e >> 32) as u16) else { return gone(6) };
            *r = got;
            if *r != 0 {
                ready += 1;
            }
        }
    }
    if ready == 0 {
        return Polled::Waiting;
    }
    for (i, (e, r)) in entries[..count].iter().zip(revents.iter()).enumerate() {
        if !exception::store_user(fds + i as u64 * POLLFD, (*e & 0x0000_ffff_ffff_ffff) | (*r as u64) << 48) {
            return gone(7);
        }
    }
    put_result(task, ready);
    Polled::Ready
}

fn a4_zero(task: &mut Task) -> bool {
    task.regs().x[4] == 0
}

fn field(at: u64, off: u64) -> Option<u64> {
    load64(at.checked_add(off)?)
}

fn iovec(iov_at: u64, i: u64) -> Option<(u64, u64)> {
    let at = iov_at.checked_add(i * 16)?;
    Some((field(at, 0)?, field(at, 8)?))
}

fn first_iov(at: u64) -> Option<(u64, u64)> {
    let (iov_at, iov_len) = (field(at, 16)?, field(at, 24)?);
    if iov_len > IOV_SCAN {
        return None;
    }
    (0..iov_len).map(|i| iovec(iov_at, i)).find(|e| e.is_none_or(|(_, len)| len > 0))?
}

fn sendmsg(q: &files::Quick, at: u64) -> Option<i64> {
    if field(at, 0)? != 0 || (field(at, 32)? != 0 && field(at, 40)? >= 16) {
        return None;
    }
    let (iov_at, iov_len) = (field(at, 16)?, field(at, 24)?);
    if iov_len == 0 || iov_len > IOV_SCAN {
        return None;
    }
    let mut n = 0u64;
    for i in 0..iov_len {
        let (base, len) = iovec(iov_at, i)?;
        if len == 0 {
            continue;
        }
        let room = len.min(IO_MAX - n);
        if room == 0 || !user(base, room) {
            break;
        }
        let put = match q.write(base, room) {
            Some(put) if put > 0 => put as u64,
            _ if n == 0 => return None,
            _ => break,
        };
        n += put;
        if put < len {
            break;
        }
    }
    (n > 0).then_some(n as i64)
}

fn recvmsg(q: &files::Quick, at: u64) -> Option<i64> {
    let (len_at, flags_at) = (at.checked_add(40)?, at.checked_add(48)?);
    let (control_len, flags) = (load64(len_at)?, load32(flags_at)?);
    if !store64(len_at, control_len) || !store32(flags_at, flags) {
        return None;
    }
    let (base, len) = first_iov(at)?;
    if !user(base, len) {
        return None;
    }
    let n = q.read(base, len.min(IO_MAX))?;
    Some(if store64(len_at, 0) && store32(flags_at, 0) { n } else { syscall::EFAULT })
}
