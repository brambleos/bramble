//! The x86_64 system-call adapter: a pre-rewrite at trap entry and a
//! post-fixup after the shared arm64 dispatcher answers.
//!
//! The kernel runs x86_64 Linux user processes on top of its native arm64
//! syscall table (docs/x86_64-linux-abi.md). Instead of per-call kernel
//! helpers, the adapter rewrites the trap frame before the dispatcher
//! reads it: `nr` becomes the arm64 number and the arguments become the
//! arm64 ones. The 320 plain calls then run through the shared handlers
//! unchanged, and a small set of calls adds a post-fixup that converts
//! the result back to the x86_64 layout. Calls that need native kernel
//! state (arch_prctl, signals, the dup2 fd check) are handed off with a
//! sentinel; calls with no arm64 equivalent answer -ENOSYS.
//!
//! Pure by construction: `pre` and `post` work on a small [`Frame`] and a
//! [`UserMem`] trait, so the host tests in `tools/x86abi-host` run them
//! against a fake user memory. No crate:: paths: the translation helpers
//! are reached through `super`, which resolves both in the kernel (the
//! module sits next to linux_abi in arch/x86_64) and in the host crate
//! (both modules are siblings under its root).
//!
//! The hook points, the per-thread scratch layout and the cost model:
//! docs/x86-syscall-adapter.md.

use super::linux_abi as abi;

/// Linux error codes, negative as they are returned to user space.
pub const EFAULT: i64 = -14;
pub const EINVAL: i64 = -22;
pub const ENOSYS: i64 = -39;

/// Sentinel for [`Pre::Done`]: the call needs a native kernel helper
/// (arch_prctl, rt_sigreturn, rt_sigaction, dup2 with oldfd == newfd).
/// The adapter leaves the frame untouched, so the dispatcher re-derives
/// the `Special` from the still-x86_64 number and runs the helper. Never
/// returned to user space.
pub const ADAPTER_NATIVE: i64 = -(1 << 62);

/// Per-thread scratch area, in bytes. Regions (offset, size):
///
/// | offset | size | use                                        |
/// |--------|------|--------------------------------------------|
/// | 0x0000 | 16   | one timespec (poll, pselect, time)         |
/// | 0x0010 | 32   | timespec pair (utime, utimes, futimesat)   |
/// | 0x0030 | 32   | itimerval set + old (alarm)                |
/// | 0x0050 | 72   | arm64 semid_ds (semctl)                    |
/// | 0x00A0 | 8192 | 512 arm64 epoll_event (epoll family)       |
/// | 0x20A0 | 4096 | dirent64 staging (getdents)                |
///
/// so the whole area fits in 16 KiB.
pub const SCRATCH_SIZE: u64 = 16 * 1024;
const TS: u64 = 0x0000;
const TS_PAIR: u64 = 0x0010;
const ITIM: u64 = 0x0030;
const SEM: u64 = 0x0050;
const EPOLL: u64 = 0x00A0;
const EPOLL_MAX: u64 = 512;
const DIRENT: u64 = 0x20A0;
const DIRENT_MAX: u64 = 4096;

/// The "leave this half alone" sentinel this kernel's utimensat handler
/// accepts in tv_nsec (the same value the arm64 handler uses in
/// `shell/files.rs`; that handler's "now" sentinel is 0x3fff_ffff).
const UTIME_OMIT: u64 = 0x3fff_fffe;

// arm64 targets the pre-rewrite points at (musl aarch64 bits/syscall.h).
const A_CLOCK_GETTIME: u64 = 113;
const A_EPOLL_CTL: u64 = 21;
const A_EPOLL_PWAIT: u64 = 22;
const A_EPOLL_PWAIT2: u64 = 441;
const A_EPOLL_WAIT: u64 = 23;
const A_FCNTL: u64 = 25;
const A_FSTAT: u64 = 80;
const A_GETDENTS64: u64 = 61;
const A_OPENAT2: u64 = 437;
const A_NEWFSTATAT: u64 = 291;
const A_PSELECT6: u64 = 72;
const A_PPOLL: u64 = 73;
const A_SEMCTL: u64 = 191;
const A_SETITIMER: u64 = 103;
const A_UTIMENSAT: u64 = 88;

/// The part of the trap frame the adapter reads and writes: the call
/// number (x[8]), the six argument registers (x[0..6]) and the base of
/// this thread's scratch area in the user window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Frame {
    pub nr: u64,
    pub a: [u64; 6],
    pub scratch: u64,
}

/// The user memory of the calling thread. The kernel implements it over
/// the task's address space; the host tests over a fake page table.
pub trait UserMem {
    /// Copy `out.len()` bytes from user memory at `addr` into `out`.
    /// False on a fault.
    fn load(&mut self, addr: u64, out: &mut [u8]) -> bool;
    /// Copy `in_` into user memory at `addr`. False on a fault.
    fn store(&mut self, addr: u64, in_: &[u8]) -> bool;
    /// Copy `n` bytes from user address `src` to user address `dst`.
    /// False on a fault.
    fn copy(&mut self, dst: u64, src: u64, n: u64) -> bool;
}

/// What the dispatcher does once `pre` has run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pre {
    /// The frame was rewritten for the arm64 dispatcher: run it, then
    /// apply the post-fixup if one was registered.
    Run { post: Option<Post> },
    /// Answered here: store `ret` as the call's result.
    Done(i64),
    /// No arm64 equivalent: the dispatcher answers -ENOSYS as it does for
    /// any unknown number.
    NoSys,
}

/// The post-fixups, one per call whose answer must come back in the
/// x86_64 layout. Each carries the pointers it needs; the scratch base is
/// repeated because `post` runs after the frame has been consumed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Post {
    /// fstat / stat / newfstatat: the 128-byte arm64 stat the handler
    /// wrote into the 144-byte user buffer becomes the x86_64 one.
    Stat { buf: u64 },
    /// fcntl F_GETFL: the arm64 flag word through oflags_to_x86.
    Getfl,
    /// time: the clock_gettime timespec in the scratch becomes the
    /// 8-byte time_t at `tloc`, or the return value when `tloc` is 0.
    Time { tloc: u64, scratch: u64 },
    /// alarm: the setitimer old itimerval in the scratch is the answer.
    Alarm { scratch: u64 },
    /// semctl IPC_STAT: the 72-byte arm64 semid_ds in the scratch becomes
    /// the 96-byte x86_64 one at `buf`.
    Semctl { buf: u64, cmd: u64, scratch: u64 },
    /// epoll_wait / pwait / pwait2: the 16-byte events in the scratch are
    /// packed to the 12-byte ones at the user array `events`.
    Epoll { events: u64, scratch: u64 },
    /// getdents: the dirent64 records in the scratch become linux_dirent
    /// records at `buf`, stopping at `count` user bytes.
    Getdents { buf: u64, scratch: u64, count: u64 },
}

/// Rewrite the frame at trap entry, before the dispatcher reads it. Only
/// the calls that build a scratch structure touch user memory, and only
/// before the handler runs.
pub fn pre(frame: &mut Frame, mem: &mut impl UserMem) -> Pre {
    match abi::translate(frame.nr, frame.a) {
        Call::Arm(n, a) => {
            frame.nr = n;
            frame.a = a;
            Pre::Run { post: None }
        }
        Call::NoSys => Pre::NoSys,
        Call::Special(s) => special(s, frame, mem),
    }
}
use abi::{Call, Special};

/// The 24 Special calls, classified in docs/x86-syscall-adapter.md.
fn special(s: Special, frame: &mut Frame, mem: &mut impl UserMem) -> Pre {
    match s {
        // (d): native kernel helpers; the frame keeps the x86_64 number
        // and its arguments so the dispatcher can re-derive the variant.
        Special::ArchPrctl(..) | Special::RtSigaction(..) | Special::RtSigreturn(..)
        | Special::Dup2(..) => Pre::Done(ADAPTER_NATIVE),
        Special::Iopl(_) | Special::Ioperm(..) | Special::ModifyLdt(..) => Pre::Done(ENOSYS),
        // (b): the native fcntl answers with arm64 flags; the post
        // converts them back.
        Special::FcntlGetfl(fd) => {
            frame.nr = A_FCNTL;
            frame.a = [fd, abi::F_GETFL, 0, 0, 0, 0];
            Pre::Run { post: Some(Post::Getfl) }
        }
        // (a): the int millisecond timeout becomes a ppoll timespec in
        // the scratch. A negative timeout arrives as the plain Arm form
        // (NULL timespec), so it never reaches here.
        Special::Poll(fds, nfds, ms) => {
            let ms = ms as i64;
            if ms < 0 {
                frame.nr = A_PPOLL;
                frame.a = [fds, nfds, 0, 0, 0, 0];
                Pre::Run { post: None }
            } else {
                if !mem.store(frame.scratch + TS, &abi::ms_to_timespec(ms)) {
                    return Pre::Done(EFAULT);
                }
                frame.nr = A_PPOLL;
                frame.a = [fds, nfds, frame.scratch + TS, 0, 0, 0];
                Pre::Run { post: None }
            }
        }
        // (a): the timeval timeout becomes a pselect6 timespec; the
        // mask is absent from the x86_64 call, so it stays NULL.
        Special::Select(n, in_, out, err, tv) => {
            if tv == 0 {
                frame.nr = A_PSELECT6;
                frame.a = [n, in_, out, err, 0, 0];
                Pre::Run { post: None }
            } else {
                let Some(ts) = timeval_at(tv, mem) else {
                    return Pre::Done(EINVAL);
                };
                if !mem.store(frame.scratch + TS, &ts) {
                    return Pre::Done(EFAULT);
                }
                frame.nr = A_PSELECT6;
                frame.a = [n, in_, out, err, frame.scratch + TS, 0];
                Pre::Run { post: None }
            }
        }
        // (b): the native handler writes a 128-byte arm64 stat into the
        // head of the 144-byte x86_64 buffer; the post converts in place.
        Special::Newfstatat(dfd, path, buf, at) => {
            frame.nr = A_NEWFSTATAT;
            frame.a = [dfd, path, buf, at, 0, 0];
            Pre::Run { post: Some(Post::Stat { buf }) }
        }
        Special::Fstat(fd, buf) => {
            frame.nr = A_FSTAT;
            frame.a = [fd, buf, 0, 0, 0, 0];
            Pre::Run { post: Some(Post::Stat { buf }) }
        }
        // (a): open_how is the same 12-byte struct on both arches; only
        // the four arch-differing O_ bits in its flags word move, and
        // they are patched in place in the user struct.
        // (a): the open_how.flags word is patched in place so the native
        // handler sees arm64 oflags; the answer (an fd or an error) is
        // identical on both arches, so no post.
        Special::Openat2(_dfd, how, size) => {
            if size != 12 {
                return Pre::Done(EINVAL);
            }
            let mut h = [0u8; 12];
            if !mem.load(how, &mut h) {
                return Pre::Done(EFAULT);
            }
            let flags = u32::from_le_bytes(h[0..4].try_into().unwrap()) as u64;
            h[0..4].copy_from_slice(&(abi::oflags_to_arm(flags) as u32).to_le_bytes());
            if !mem.store(how, &h) {
                return Pre::Done(EFAULT);
            }
            frame.nr = A_OPENAT2;
            Pre::Run { post: None }
        }
        // (c): IPC_SET bounces the 96-byte x86_64 semid_ds through the
        // scratch to the 72-byte arm64 one; IPC_STAT comes back the
        // other way in the post; IPC_RMID needs no structure.
        Special::Semctl(semid, cmd, semnum, u) => match cmd {
            0 => {
                frame.nr = A_SEMCTL;
                frame.a = [semid, cmd, semnum, frame.scratch + SEM, 0, 0];
                Pre::Run {
                    post: Some(Post::Semctl { buf: u, cmd, scratch: frame.scratch }),
                }
            }
            1 => {
                let mut x = [0u8; abi::X86_SEMID_DS_SIZE];
                if !mem.load(u, &mut x) {
                    return Pre::Done(EFAULT);
                }
                if !mem.store(frame.scratch + SEM, &abi::semid_ds_x86_to_arm(&x)) {
                    return Pre::Done(EFAULT);
                }
                frame.nr = A_SEMCTL;
                frame.a = [semid, cmd, semnum, frame.scratch + SEM, 0, 0];
                Pre::Run { post: None }
            }
            2 => {
                frame.nr = A_SEMCTL;
                frame.a = [semid, cmd, semnum, 0, 0, 0];
                Pre::Run { post: None }
            }
            _ => Pre::Done(ENOSYS),
        },
        // (c): the 12-byte x86_64 epoll_event is unpacked to the
        // 16-byte arm64 one in the scratch before ADD/MOD read it.
        Special::EpollCtl(_epfd, op, _fd, event) => {
            if op <= 1 {
                let mut e = [0u8; abi::X86_EPOLL_EVENT_SIZE];
                if !mem.load(event, &mut e) {
                    return Pre::Done(EFAULT);
                }
                if !mem.store(frame.scratch + EPOLL, &abi::epoll_event_x86_to_arm(&e)) {
                    return Pre::Done(EFAULT);
                }
                frame.a[3] = frame.scratch + EPOLL;
            }
            frame.nr = A_EPOLL_CTL;
            Pre::Run { post: None }
        }
        // (c): the handler writes 16-byte events into the scratch; the
        // post packs them to the 12-byte ones at the user array.
        Special::EpollWait(epfd, events, max, ms) => {
            frame.nr = A_EPOLL_WAIT;
            frame.a = [epfd, frame.scratch + EPOLL, max.min(EPOLL_MAX), ms, 0, 0];
            Pre::Run { post: Some(Post::Epoll { events, scratch: frame.scratch }) }
        }
        Special::EpollPwait(epfd, events, max, ms, mask, set) => {
            frame.nr = A_EPOLL_PWAIT;
            frame.a = [epfd, frame.scratch + EPOLL, max.min(EPOLL_MAX), ms, mask, set];
            Pre::Run { post: Some(Post::Epoll { events, scratch: frame.scratch }) }
        }
        Special::EpollPwait2(epfd, events, max, ms, mask, set) => {
            frame.nr = A_EPOLL_PWAIT2;
            frame.a = [epfd, frame.scratch + EPOLL, max.min(EPOLL_MAX), ms, mask, set];
            Pre::Run { post: Some(Post::Epoll { events, scratch: frame.scratch }) }
        }
        // (b): no arm64 time call; clock_gettime writes a timespec into
        // the scratch and the post stores the 8-byte seconds.
        Special::Time(tloc) => {
            frame.nr = A_CLOCK_GETTIME;
            frame.a = [0, frame.scratch + TS, 0, 0, 0, 0];
            Pre::Run { post: Some(Post::Time { tloc, scratch: frame.scratch }) }
        }
        // (b): alarm becomes setitimer with both itimerals in the
        // scratch; the post reads the old one back as the answer.
        Special::Alarm(sec) => {
            let mut it = [0u8; 32];
            it[0..8].copy_from_slice(&sec.to_le_bytes());
            if !mem.store(frame.scratch + ITIM, &it) {
                return Pre::Done(EFAULT);
            }
            frame.nr = A_SETITIMER;
            frame.a = [0, frame.scratch + ITIM, frame.scratch + ITIM + 16, 0, 0, 0];
            Pre::Run { post: Some(Post::Alarm { scratch: frame.scratch }) }
        }
        // (a): the timevals become utimensat timespecs in the scratch.
        // A NULL buffer is EINVAL on x86_64, answered here.
        // (a): the x86_64 timeval/utimbuf pair becomes the inline
        // two-timespec array this kernel's utimensat handler reads (32
        // bytes, mtime in the second half). A NULL whole array is the
        // handler's "now"; a NULL mtime field is UTIME_OMIT (leave it).
        // The atime half is carried for shape but the handler keeps no
        // access times.
        Special::Utime(path, buf) => {
            if buf == 0 {
                frame.nr = A_UTIMENSAT;
                frame.a = [abi::AT_FDCWD, path, 0, 0, 0, 0];
                Pre::Run { post: None }
            } else {
                let mut u = [0u8; 16];
                if !mem.load(buf, &mut u) {
                    return Pre::Done(EFAULT);
                }
                let a = u64::from_le_bytes(u[0..8].try_into().unwrap());
                let b = u64::from_le_bytes(u[8..16].try_into().unwrap());
                let mut p = [0u8; 32];
                p[..8].copy_from_slice(&a.to_le_bytes());
                p[16..24].copy_from_slice(&b.to_le_bytes());
                if b == 0 {
                    p[24..32].copy_from_slice(&UTIME_OMIT.to_le_bytes());
                }
                if !mem.store(frame.scratch + TS_PAIR, &p) {
                    return Pre::Done(EFAULT);
                }
                frame.nr = A_UTIMENSAT;
                frame.a = [abi::AT_FDCWD, path, frame.scratch + TS_PAIR, 0, 0, 0];
                Pre::Run { post: None }
            }
        }
        Special::Utimes(path, buf) => {
            if buf == 0 {
                frame.nr = A_UTIMENSAT;
                frame.a = [abi::AT_FDCWD, path, 0, 0, 0, 0];
                Pre::Run { post: None }
            } else {
                let Some(ts) = timeval_pair(buf, mem) else {
                    return Pre::Done(EINVAL);
                };
                if !mem.store(frame.scratch + TS_PAIR, &ts) {
                    return Pre::Done(EFAULT);
                }
                frame.nr = A_UTIMENSAT;
                frame.a = [abi::AT_FDCWD, path, frame.scratch + TS_PAIR, 0, 0, 0];
                Pre::Run { post: None }
            }
        }
        Special::Futimesat(dfd, path, buf) => {
            if buf == 0 {
                frame.nr = A_UTIMENSAT;
                frame.a = [dfd, path, 0, 0, 0, 0];
                Pre::Run { post: None }
            } else {
                let Some(ts) = timeval_pair(buf, mem) else {
                    return Pre::Done(EINVAL);
                };
                if !mem.store(frame.scratch + TS_PAIR, &ts) {
                    return Pre::Done(EFAULT);
                }
                frame.nr = A_UTIMENSAT;
                frame.a = [dfd, path, frame.scratch + TS_PAIR, 0, 0, 0];
                Pre::Run { post: None }
            }
        }
        // (c): the handler writes dirent64 records into the scratch and
        // the post converts them to the x86_64 linux_dirent layout.
        Special::Getdents(fd, buf, count) => {
            frame.nr = A_GETDENTS64;
            frame.a = [fd, frame.scratch + DIRENT, count.min(DIRENT_MAX), 0, 0, 0];
            Pre::Run {
                post: Some(Post::Getdents { buf, scratch: frame.scratch, count }),
            }
        }
    }
}

/// Apply the post-fixup to the dispatcher's answer and return the value
/// the user space gets.
pub fn post(p: Post, ret: i64, mem: &mut impl UserMem) -> i64 {
    match p {
        Post::Stat { buf } => {
            if ret < 0 {
                return ret;
            }
            let mut arm = [0u8; abi::ARM_STAT_SIZE];
            if !mem.load(buf, &mut arm) {
                return EFAULT;
            }
            if !mem.store(buf, &abi::stat_arm_to_x86(&arm)) {
                return EFAULT;
            }
            ret
        }
        Post::Getfl => {
            if ret < 0 {
                ret
            } else {
                abi::oflags_to_x86(ret as u64) as i64
            }
        }
        Post::Time { tloc, scratch } => {
            if ret < 0 {
                return ret;
            }
            let mut ts = [0u8; 16];
            if !mem.load(scratch + TS, &mut ts) {
                return EFAULT;
            }
            let sec = i64::from_le_bytes(ts[0..8].try_into().unwrap());
            if tloc == 0 {
                sec
            } else if mem.store(tloc, &sec.to_le_bytes()) {
                0
            } else {
                EFAULT
            }
        }
        Post::Alarm { scratch } => {
            if ret < 0 {
                return ret;
            }
            let mut old = [0u8; 8];
            if !mem.load(scratch + ITIM + 16, &mut old) {
                return EFAULT;
            }
            u64::from_le_bytes(old) as i64
        }
        Post::Semctl { buf, cmd, scratch } => {
            if ret < 0 || cmd != 0 {
                return ret;
            }
            let mut arm = [0u8; abi::ARM_SEMID_DS_SIZE];
            if !mem.load(scratch + SEM, &mut arm) {
                return EFAULT;
            }
            if !mem.store(buf, &abi::semid_ds_arm_to_x86(&arm)) {
                return EFAULT;
            }
            ret
        }
        Post::Epoll { events, scratch } => {
            if ret < 0 {
                return ret;
            }
            let n = (ret as u64).min(EPOLL_MAX);
            for i in 0..n {
                let mut e = [0u8; abi::ARM_EPOLL_EVENT_SIZE];
                if !mem.load(scratch + EPOLL + i * abi::ARM_EPOLL_EVENT_SIZE as u64, &mut e) {
                    return EFAULT;
                }
                if !mem.store(
                    events + i * abi::X86_EPOLL_EVENT_SIZE as u64,
                    &abi::epoll_event_arm_to_x86(&e),
                ) {
                    return EFAULT;
                }
            }
            ret
        }
        Post::Getdents { buf, scratch, count } => {
            if ret < 0 {
                return ret;
            }
            getdents(scratch + DIRENT, buf, ret as u64, count, mem)
        }
    }
}

/// One user timeval (16 bytes) as a timespec, None on fault or a usec
/// outside [0, 999999].
fn timeval_at(tv: u64, mem: &mut impl UserMem) -> Option<[u8; 16]> {
    let mut t = [0u8; 16];
    if !mem.load(tv, &mut t) {
        return None;
    }
    abi::timeval_to_timespec(&t)
}

/// A utimes/futimesat pair of 16-byte timevals as a timespec pair.
fn timeval_pair(buf: u64, mem: &mut impl UserMem) -> Option<[u8; 32]> {
    let mut t = [0u8; 32];
    if !mem.load(buf, &mut t) {
        return None;
    }
    let a = abi::timeval_to_timespec(&t[0..16].try_into().unwrap())?;
    let b = abi::timeval_to_timespec(&t[16..32].try_into().unwrap())?;
    let mut out = [0u8; 32];
    out[..16].copy_from_slice(&a);
    out[16..].copy_from_slice(&b);
    Some(out)
}

const DIRWIN: usize = 512;
const DIRREC: usize = 280;

/// Convert the dirent64 records the handler left in the scratch to the
/// x86_64 linux_dirent layout at `buf`; returns the bytes written, never
/// more than `count` (the size of the user buffer, the original getdents
/// count). A dirent64 record is at most 19 + 255 bytes, so a record that
/// starts inside a 512-byte window and straddles its end is re-read at the
/// head of the next window, where the rest of the batch guarantees it
/// fits; a straddle at the head can only mean a corrupt batch.
fn getdents(dir: u64, buf: u64, total: u64, count: u64, mem: &mut impl UserMem) -> i64 {
    let mut off = 0u64;
    let mut out = 0u64;
    let mut win = [0u8; DIRWIN];
    let mut rec = [0u8; DIRREC];
    while off < total && out < count {
        let want = (total - off).min(DIRWIN as u64) as usize;
        if !mem.load(dir + off, &mut win[..want]) {
            return EFAULT;
        }
        let mut at = 0usize;
        while at + 20 <= want {
            let reclen = win[at + 16] as usize | (win[at + 17] as usize) << 8;
            if reclen < 20 || at + reclen > want {
                break;
            }
            let n = abi::dirent64_to_linux_dirent(&win[at..at + reclen], &mut rec);
            // A record that does not fit the rest of the user buffer is
            // not written: getdents returns what it did write and the
            // next call resumes with it.
            if n == 0 || out + n as u64 > count {
                return out as i64;
            }
            if !mem.store(buf + out, &rec[..n]) {
                return EFAULT;
            }
            out += n as u64;
            at += reclen;
            if out >= count {
                break;
            }
        }
        // A record straddling the window edge is re-read from the next
        // window; only a truncated tail (fewer than 20 bytes left) can
        // leave the walk stuck, and that is a clean stop, not an error.
        if at == 0 {
            return out as i64;
        }
        off += at as u64;
    }
    out as i64
}
