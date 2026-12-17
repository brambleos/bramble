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
// The modern errno table (kernel asm-generic and musl's generic, both for
// x86_64 and arm64): ENOSYS is 38 and ENOTEMPTY is 39. The old x86 table
// (ENOSYS=39, shared with ENOTEMPTY) is what -39 would mean to this
// userland: "Directory not empty".
pub const ENOSYS: i64 = -38;

/// Sentinel for [`Pre::Done`]: the call needs a native kernel helper
/// (arch_prctl, the one x86_64 call with no arm64 twin at all).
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
/// | 0x0030 | 32   | itimerval set (alarm)                      |
/// | 0x0050 | 72   | arm64 semid_ds (semctl)                    |
/// | 0x00A0 | 8192 | 512 arm64 epoll_event (epoll family)       |
/// | 0x20A0 | 4096 | dirent64 staging (getdents)                |
/// | 0x1F80 | 64   | itimerval new (0x1F80) and old (0x1FA0)    |
///
/// so the whole area fits in 16 KiB.
pub const SCRATCH_SIZE: u64 = 16 * 1024;
const TS: u64 = 0x0000;
const TS_PAIR: u64 = 0x0010;
const ITIM: u64 = 0x0030;
/// The alarm-to-setitimer staging: the new itimerval at ALARM and the old
/// one the kernel writes at ALARM + 32. They cannot share ITIM (the old
/// would land on the new it_value at ITIM + 16, and the handler writes the
/// old before it reads the new: every alarm() zeroed its own timer). The
/// 64-byte slot sits at 0x1F80..0x1FC0, inside the two pages each thread's
/// scratch slot maps (task.rs: 2 * PAGE). A thread has one adapter call
/// in flight, so the slot's overlap with the tail of the epoll window is
/// only nominal: no call stages both.
const ALARM: u64 = 0x1F80;
const SEM: u64 = 0x0050;
const EPOLL: u64 = 0x00A0;
const EPOLL_MAX: u64 = 512;
const DIRENT: u64 = 0x20A0;
const DIRENT_MAX: u64 = 4096;

// arm64 targets the pre-rewrite points at (musl aarch64 bits/syscall.h).
const A_CLOCK_GETTIME: u64 = 113;
const A_EPOLL_CTL: u64 = 21;
const EPOLL_CTL_ADD: u64 = 1;
const EPOLL_CTL_MOD: u64 = 3;
const A_EPOLL_PWAIT: u64 = 22;
const A_EPOLL_PWAIT2: u64 = 441;
const A_FCNTL: u64 = 25;
const A_RT_SIGACTION: u64 = 134;
const A_RT_SIGRETURN: u64 = 139;
/// fcntl F_GETFD: the cheapest call that says whether a descriptor is open.
const F_GETFD: u64 = 1;
const A_FSTAT: u64 = 80;
const A_GETDENTS64: u64 = 61;
const A_OPENAT2: u64 = 437;
// The kernel's newfstatat (79), whose handler writes the 128-byte arm64
// stat this adapter's post converts; 291 is statx and its handler's
// argument reading does not match the stat shape.
const A_NEWFSTATAT: u64 = 79;
const A_PSELECT6: u64 = 72;
const A_PPOLL: u64 = 73;
const A_SEMCTL: u64 = 191;
// semctl commands (the same numbers on both arches).
const IPC_SET: u64 = 1;
const IPC_STAT: u64 = 2;
const SEM_STAT: u64 = 18;
const SEM_STAT_ANY: u64 = 20;
const A_SETITIMER: u64 = 103;
const A_UTIMENSAT: u64 = 88;

/// utime/utimes/futimesat, all of them to the kernel's utimensat: a NULL
/// times pointer is the handler's "now" case; otherwise the 32-byte
/// timespec pair lands in the scratch and the handler applies the mtime
/// half. `utimbuf` selects the 16-byte utimbuf shape (utime) over the
/// two-timeval shape (utimes, futimesat).
fn utimensat_pre(dfd: u64, path: u64, buf: u64, utimbuf: bool, mem: &mut impl UserMem, frame: &mut Frame) -> Pre {
    if buf == 0 {
        frame.nr = A_UTIMENSAT;
        frame.a = [dfd, path, 0, 0, 0, 0];
        return Pre::Run { post: None };
    }
    let pair = if utimbuf {
        let mut u = [0u8; abi::X86_UTIMBUF_SIZE];
        if !mem.load(buf, &mut u) {
            return Pre::Done(EFAULT);
        }
        match abi::utimbuf_to_utimensat(&u) {
            Some(p) => p,
            None => return Pre::Done(EINVAL),
        }
    } else {
        let mut t = [0u8; 32];
        if !mem.load(buf, &mut t) {
            return Pre::Done(EFAULT);
        }
        match abi::timeval_pair_to_utimensat(&t) {
            Some(p) => p,
            None => return Pre::Done(EINVAL),
        }
    };
    if !mem.store(frame.scratch + TS_PAIR, &pair) {
        return Pre::Done(EFAULT);
    }
    frame.nr = A_UTIMENSAT;
    frame.a = [dfd, path, frame.scratch + TS_PAIR, 0, 0, 0];
    Pre::Run { post: None }
}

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
    /// semctl IPC_STAT: the kernel's 88-byte semid_ds wire blob in the
    /// scratch becomes the 96-byte x86_64 userspace one at `buf`.
    Semctl { buf: u64, cmd: u64, scratch: u64 },
    /// epoll_wait / pwait / pwait2: the 16-byte events in the scratch are
    /// packed to the 12-byte ones at the user array `events`.
    Epoll { events: u64, scratch: u64 },
    /// getdents: the dirent64 records in the scratch become linux_dirent
    /// records at `buf`, stopping at `count` user bytes.
    Getdents { buf: u64, scratch: u64, count: u64 },
    /// gettimeofday: the kernel's clock_gettime wrote an arm64 timespec
    /// (8-byte nsec at +8) into the user buffer; the post rewrites those
    /// 8 bytes as the 32-bit usec (nsec / 1000) with a zeroed pad — the
    /// x86_64 struct timeval shape — and zero-fills the 8-byte timezone
    /// at `tz` when it is non-null.
    Gettimeofday { ts: u64, tz: u64 },
    /// dup2(fd, fd): the fcntl(F_GETFD) answer becomes `fd`, or stays
    /// the error (EBADF for a closed descriptor).
    Dup2Same { fd: u64 },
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

/// The 25 Special calls, classified in docs/x86-syscall-adapter.md.
fn special(s: Special, frame: &mut Frame, mem: &mut impl UserMem) -> Pre {
    match s {
        // (d): the native kernel helper; the frame keeps the x86_64 number
        // and its arguments so the dispatcher can re-derive the variant.
        Special::ArchPrctl(..) => Pre::Done(ADAPTER_NATIVE),
        // The k_sigaction has the same layout on both arches, and the
        // wyse delivery returns through the x86_64 sa_restorer it stores,
        // so the arm64 call takes the x86_64 arguments as they are
        // (sigsetsize is the fourth). Until 14 Dec these went to a native
        // helper that did not exist and answered ENOSYS: no x86_64
        // program could install a signal handler.
        Special::RtSigaction(sig, act, oact) => {
            frame.nr = A_RT_SIGACTION;
            frame.a = [sig, act, oact, frame.a[3], 0, 0];
            Pre::Run { post: None }
        }
        // The wyse sigreturn reads the x86_64 frame at the user stack
        // pointer itself; the call needs only its number.
        Special::RtSigreturn(_) => {
            frame.nr = A_RT_SIGRETURN;
            frame.a = [0; 6];
            Pre::Run { post: None }
        }
        // dup2(fd, fd) is fd if fd is open and EBADF if not; arm64 has no
        // dup2, and dup3 refuses equal descriptors.
        Special::Dup2(fd) => {
            frame.nr = A_FCNTL;
            frame.a = [fd, F_GETFD, 0, 0, 0, 0];
            Pre::Run { post: Some(Post::Dup2Same { fd }) }
        }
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
        // semctl(semid, semnum, cmd, arg), the x86_64 order musl passes
        // (IPC_64 is 0 there). Until 14 Dec the adapter read semnum as the
        // command, so SETVAL on semaphore 0 was taken for IPC_STAT into a
        // buffer at address 0 (EFAULT), and IPC_STAT and IPC_RMID were
        // crossed. Only the semid_ds commands differ between the arches;
        // the value, array and info forms pass through as they are.
        Special::Semctl(semid, semnum, cmd, u) => match cmd & 0xff {
            IPC_STAT | SEM_STAT | SEM_STAT_ANY => {
                frame.nr = A_SEMCTL;
                frame.a = [semid, semnum, cmd, frame.scratch + SEM, 0, 0];
                Pre::Run {
                    post: Some(Post::Semctl { buf: u, cmd, scratch: frame.scratch }),
                }
            }
            IPC_SET => {
                let mut x = [0u8; abi::X86_SEMID_DS_SIZE];
                if !mem.load(u, &mut x) {
                    return Pre::Done(EFAULT);
                }
                // The kernel reads its own 48-byte perm wire (uid @ 4, gid
                // @ 8, mode @ 20); the converter picks the fields out of
                // the userspace struct.
                if !mem.store(frame.scratch + SEM, &abi::semctl_set_wire_from_x86(&x)) {
                    return Pre::Done(EFAULT);
                }
                frame.nr = A_SEMCTL;
                frame.a = [semid, semnum, cmd, frame.scratch + SEM, 0, 0];
                Pre::Run { post: None }
            }
            _ => {
                frame.nr = A_SEMCTL;
                frame.a = [semid, semnum, cmd, u, 0, 0];
                Pre::Run { post: None }
            }
        },
        // (c): the 12-byte x86_64 epoll_event is unpacked to the
        // 16-byte arm64 one in the scratch before ADD (1) or MOD (3) reads
        // it; DEL (2) ignores the event. MOD was once left out, and the
        // kernel then read the packed struct's data four bytes late.
        Special::EpollCtl(_epfd, op, _fd, event) => {
            if op == EPOLL_CTL_ADD || op == EPOLL_CTL_MOD {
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
        // post packs them to the 12-byte ones at the user array. The
        // kernel's epoll_pwait takes the millisecond timeout directly in
        // a3 (negative = infinite), so only the event pointer and count
        // move.
        Special::EpollWait(epfd, events, max, ms) => {
            frame.nr = A_EPOLL_PWAIT;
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
        // scratch: the new one at ALARM and the old one the handler writes
        // at ALARM + 32; the post reads the old it_value back as the
        // answer. One-shot: the seconds go in it_value (offset 16), the
        // interval half stays zero.
        Special::Alarm(sec) => {
            let mut it = [0u8; 32];
            it[16..24].copy_from_slice(&sec.to_le_bytes());
            if !mem.store(frame.scratch + ALARM, &it) {
                return Pre::Done(EFAULT);
            }
            frame.nr = A_SETITIMER;
            frame.a = [0, frame.scratch + ALARM, frame.scratch + ALARM + 32, 0, 0, 0];
            Pre::Run { post: Some(Post::Alarm { scratch: frame.scratch }) }
        }
        // (a): the timevals become utimensat timespecs in the scratch.
        // A NULL buffer is EINVAL on x86_64, answered here.
        // (a): the utimbuf/timevals become the inline two-timespec array
        // this kernel's utimensat handler reads (32 bytes, mtime in the
        // second half; the atime half is carried but the handler keeps
        // no access times). A NULL pointer is the handler's "now".
        Special::Utime(path, buf) => utimensat_pre(abi::AT_FDCWD, path, buf, true, mem, frame),
        Special::Utimes(path, buf) => utimensat_pre(abi::AT_FDCWD, path, buf, false, mem, frame),
        Special::Futimesat(dfd, path, buf) => utimensat_pre(dfd, path, buf, false, mem, frame),
        // (c): the handler writes dirent64 records into the scratch and
        // the post converts them to the x86_64 linux_dirent layout.
        Special::Getdents(fd, buf, count) => {
            frame.nr = A_GETDENTS64;
            frame.a = [fd, frame.scratch + DIRENT, count.min(DIRENT_MAX), 0, 0, 0];
            Pre::Run {
                post: Some(Post::Getdents { buf, scratch: frame.scratch, count }),
            }
        }
        // (a)+(b): no arm64 gettimeofday. Run the kernel's clock_gettime
        // (CLOCK_REALTIME) directly into the user buffer; the post fixes
        // the nsec -> usec shape. The tz argument is dropped from the call
        // (both kernels ignore it) but its pointer is remembered so the
        // post can zero-fill the x86_64 timezone on success.
        Special::Gettimeofday { ts, tz } => {
            frame.nr = A_CLOCK_GETTIME;
            frame.a = [0, ts, 0, 0, 0, 0];
            Pre::Run {
                post: Some(Post::Gettimeofday { ts, tz }),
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
            // The whole destination is read first. It is longer than what the
            // kernel wrote, so its end may be on a page of its own, and a miss
            // there must come before anything is converted: a fixup that
            // misses is run again from the start.
            let mut whole = [0u8; abi::X86_STAT_SIZE];
            if !mem.load(buf, &mut whole) {
                return EFAULT;
            }
            let mut arm = [0u8; abi::ARM_STAT_SIZE];
            arm.copy_from_slice(&whole[..abi::ARM_STAT_SIZE]);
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
            // The kernel writes the old itimerval at the old pointer
            // (ALARM + 32): interval first, then value; the answer is the
            // old it_value, sixteen bytes in.
            let mut old = [0u8; 8];
            if !mem.load(scratch + ALARM + 32 + 16, &mut old) {
                return EFAULT;
            }
            u64::from_le_bytes(old) as i64
        }
        Post::Semctl { buf, cmd, scratch } => {
            if ret < 0 || !matches!(cmd & 0xff, IPC_STAT | SEM_STAT | SEM_STAT_ANY) {
                return ret;
            }
            // The kernel writes the generic 88-byte semid64_ds; the
            // converter moves the times and the count to the x86_64
            // 104-byte layout.
            let mut wire = [0u8; abi::SEMCTL_STAT_WIRE];
            if !mem.load(scratch + SEM, &mut wire) {
                return EFAULT;
            }
            if !mem.store(buf, &abi::semctl_stat_wire_to_x86(&wire)) {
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
        Post::Gettimeofday { ts, tz } => {
            if ret < 0 {
                return ret;
            }
            // The zone first: converting the time in place cannot be done twice.
            if tz != 0 && !mem.store(tz, &[0u8; 8]) {
                return EFAULT;
            }
            let mut n = [0u8; 8];
            if !mem.load(ts + 8, &mut n) {
                return EFAULT;
            }
            let usec = (u64::from_le_bytes(n) / 1000) as u32;
            let mut out = [0u8; 8];
            out[..4].copy_from_slice(&usec.to_le_bytes());
            if !mem.store(ts + 8, &out) {
                return EFAULT;
            }
            ret
        }
        Post::Dup2Same { fd } => {
            if ret < 0 {
                return ret;
            }
            fd as i64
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
