//! x86_64 to arm64 Linux system-call translation.
//!
//! The kernel runs x86_64 Linux user processes on top of its native arm64
//! syscall table. `translate` maps one x86_64 call (number in RAX, six
//! arguments in RDI, RSI, RDX, R10, R8, R9) onto the arm64 call the
//! dispatcher executes.
//!
//! Number table: musl `bits/syscall.h` (Zig 0.17.1 `x86_64-linux-musl` and
//! `aarch64-linux-musl`): 363 x86_64 calls, 306 arm64 calls, and every
//! arm64 name exists on x86_64. The `tools/x86abi-host` tests re-derive the
//! same table from those headers at test time.
//!
//! A `Special` result marks a call whose x86_64 argument, return or timeout
//! representation differs from the arm64 one; the dispatcher then calls a
//! kernel-side helper that reads the x86_64 user structures and runs the
//! native arm64 call. The struct and flag conversions are part 2 of this
//! task.
//!
//! times, getitimer and setitimer pass through unchanged: tms is
//! 4 x 8-byte clock_t and itimerval is 2 x 16-byte timespec on both
//! arches, so the same bytes are read back.
//!
//! Two arch-specific notes for the dispatcher: MAP_32BIT (0x40) is an
//! x86_64-only mmap flag; honour it (map below 2 GiB) or strip it, never
//! pass it to the arm64 mmap handler. And the four O_ bits O_DIRECT,
//! O_LARGEFILE, O_DIRECTORY and O_NOFOLLOW have different values per arch;
//! `oflags_to_arm` / `oflags_to_x86` translate them, and `translate` already
//! applies them where it can. All other O_ bits are identical.
//!
//! Full table and rationale: docs/x86_64-linux-abi.md.

/// The translated form of an x86_64 Linux syscall.
#[derive(Debug, PartialEq, Eq)]
pub enum Call {
    /// Native arm64 syscall number plus six arm64 arguments. For a plain
    /// translation the arguments are the x86_64 ones unchanged (RDI..R9 map
    /// one-to-one to X0..X5); `clone` is the only call whose argument order
    /// differs.
    Arm(u64, [u64; 6]),
    /// Needs a kernel-side helper before the native call can run.
    Special(Special),
    /// No arm64 equivalent; the dispatcher answers -ENOSYS.
    NoSys,
}

/// Calls the dispatcher must route to a kernel-side helper. All payload
/// arguments are the original x86_64 values (pointers unconverted) so the
/// helper can read the x86_64 user structures.
#[derive(Debug, PartialEq, Eq)]
pub enum Special {
    /// arch_prctl(code, arg): x86_64 thread-state control (FS base etc.),
    /// no arm64 equivalent.
    ArchPrctl(u64, u64),
    /// rt_sigreturn(ucontext): the x86_64 signal frame must be interpreted
    /// by the kernel before any native arm64 rt_sigreturn (139) can run.
    RtSigreturn(u64),
    /// rt_sigaction(sig, act, oact): the kernel k_sigaction has the same
    /// layout on both arches (handler, u64 flags, restorer, 8-byte mask),
    /// but x86_64 sets SA_RESTORER (0x0400_0000) and delivery must return
    /// via sa_restorer, while arm64 uses its own trampoline. The sigset is
    /// 8 bytes on both.
    RtSigaction(u64, u64, u64),
    /// iopl(level): x86_64 port access.
    Iopl(u64),
    /// ioperm(from, count): x86_64 port access.
    Ioperm(u64, u64),
    /// modify_ldt(func, segment, base): x86_64 segment table.
    ModifyLdt(u64, u64, u64),
    /// fcntl(fd, F_GETFL): the native call returns arm64 flag values; the
    /// helper must give back oflags_to_x86 of them.
    FcntlGetfl(u64),
    /// poll(fds, nfds, ms): the x86_64 timeout is an int in milliseconds;
    /// the native ppoll wants a 16-byte timespec, which the helper builds.
    Poll(u64, u64, u64),
    /// select(n, in, out, err, timeval): the x86_64 timeout is a 12-byte
    /// 32-bit timeval, the arm64 pselect6 wants a 64-bit timespec.
    Select(u64, u64, u64, u64, u64),
    /// dup2 with oldfd == newfd: return fd if it is open, else -EBADF;
    /// the helper checks it with fcntl(F_GETFD). Never -1 without a check.
    Dup2(u64),
    /// getdents(fd, dirent buffer, count): the x86_64 linux_dirent record
    /// is 64-bit d_ino, 64-bit d_off, u16 reclen, name, d_type in the last
    /// byte of the record; no arm64 getdents (only getdents64).
    Getdents(u64, u64, u64),
    /// newfstatat form (stat, lstat, newfstatat): dfd, path, 144-byte
    /// x86_64-layout stat buffer (nlink before mode, three reserved
    /// longs), at flags. The arm64 buffer is 128 bytes.
    Newfstatat(u64, u64, u64, u64),
    /// fstat(fd, 144-byte x86_64 stat buffer).
    Fstat(u64, u64),
    /// openat2(dfd, how, size): the x86_64 open_how.flags word must go
    /// through oflags_to_arm before the native call.
    Openat2(u64, u64, u64),
    /// semctl(semid, cmd, semnum, union): the x86_64 semid_ds is 96 bytes
    /// (extra reserved words), the arm64 one 72.
    Semctl(u64, u64, u64, u64),
    /// epoll_ctl(epfd, op, fd, event): the x86_64 epoll_event is packed
    /// 12 bytes, the arm64 one 16.
    EpollCtl(u64, u64, u64, u64),
    /// epoll_wait(epfd, event array, max, ms): the timeout is an int in
    /// milliseconds on both arches; the only conversion is the 12-byte
    /// packed event.
    EpollWait(u64, u64, u64, u64),
    /// epoll_pwait(epfd, event array, max, ms, mask, setsize): event
    /// conversion only; the timeout is milliseconds on both.
    EpollPwait(u64, u64, u64, u64, u64, u64),
    /// epoll_pwait2: event array conversion as for epoll_pwait.
    EpollPwait2(u64, u64, u64, u64, u64, u64),
    /// time(tloc): no arm64 time call; the helper reads CLOCK_REALTIME
    /// via clock_gettime and stores 8 bytes.
    Time(u64),
    /// alarm(seconds): no arm64 alarm call; the helper uses setitimer.
    Alarm(u64),
    /// utime(path, utimbuf): the 16-byte {tv_sec i64, tv_usec i32} with
    /// the old -1 sentinels; becomes the kernel's utimensat pair.
    Utime(u64, u64),
    /// utimes(path, 2 x 16-byte timevals {sec i64, usec i32}): per-field
    /// sec == -1 means now, usec == -1 means zero subseconds.
    Utimes(u64, u64),
    /// futimesat(dfd, path, 2 x 16-byte timevals): the arm64 utimensat
    /// wants timespecs with tv_nsec = usec * 1000; a NULL stays NULL.
    Futimesat(u64, u64, u64),
    /// gettimeofday(tv, tz): the x86_64 answer is a 12-byte struct timeval
    /// ({time_t sec, suseconds_t usec} + 4 pad) while the arm64
    /// clock_gettime(CLOCK_REALTIME) writes a 16-byte timespec
    /// ({time_t sec, long nsec}). The pre-rewrite runs the clock_gettime
    /// (arm 113) directly into the user buffer with the tz argument
    /// dropped (both kernels ignore it); the post-fixup rewrites the
    /// 8-byte nsec at tv+8 as the 32-bit usec (nsec / 1000) with a zeroed
    /// pad, and zero-fills the 8-byte timezone (tz_minuteswest, tz_dstflag)
    /// when tz is non-null.
    Gettimeofday { ts: u64, tz: u64 },
}

/// Bramble's private system calls (window server, clipboard, desktop, decoder): same numbers on every arch.
pub const PRIVATE_FIRST: u64 = 1025;
pub const PRIVATE_LAST: u64 = 2047;

/// User signal-set size in bytes: _NSIG / 8 = 8 on both arches.
pub const USIG_SIZE: u64 = 8;
/// Current working directory for the *at translations (as a signed -100).
pub const AT_FDCWD: u64 = 0xffff_ffff_ffff_ff9c;
pub const AT_SYMLINK_NOFOLLOW: u64 = 0x100;
pub const AT_REMOVEDIR: u64 = 0x1000;
pub const O_WRONLY: u64 = 0x1;
pub const O_CREAT: u64 = 0x40;
pub const O_TRUNC: u64 = 0x200;
/// The four O_ bits whose values differ between the arches. x86_64 values,
/// with the arm64 value in the comment.
pub const O_DIRECT: u64 = 0x4000; // arm64: 0x10000
pub const O_LARGEFILE: u64 = 0x8000; // arm64: 0x20000
pub const O_DIRECTORY: u64 = 0x10000; // arm64: 0x4000
pub const O_NOFOLLOW: u64 = 0x20000; // arm64: 0x8000
pub const O_DIRECT_ARM: u64 = 0x10000;
pub const O_LARGEFILE_ARM: u64 = 0x20000;
pub const O_DIRECTORY_ARM: u64 = 0x4000;
pub const O_NOFOLLOW_ARM: u64 = 0x8000;
/// fcntl commands: identical on both arches.
pub const F_GETFL: u64 = 3;
pub const F_SETFL: u64 = 4;
/// O_ flag translation. The four arch-differing bits are swapped, every
/// other bit passes through unchanged.
pub const fn oflags_to_arm(x: u64) -> u64 {
    let d = (x & O_DIRECT) != 0;
    let l = (x & O_LARGEFILE) != 0;
    let o = (x & O_DIRECTORY) != 0;
    let n = (x & O_NOFOLLOW) != 0;
    let mut y = x & !(O_DIRECT | O_LARGEFILE | O_DIRECTORY | O_NOFOLLOW);
    if d {
        y |= O_DIRECT_ARM;
    }
    if l {
        y |= O_LARGEFILE_ARM;
    }
    if o {
        y |= O_DIRECTORY_ARM;
    }
    if n {
        y |= O_NOFOLLOW_ARM;
    }
    y
}
pub const fn oflags_to_x86(x: u64) -> u64 {
    let d = (x & O_DIRECT_ARM) != 0;
    let l = (x & O_LARGEFILE_ARM) != 0;
    let o = (x & O_DIRECTORY_ARM) != 0;
    let n = (x & O_NOFOLLOW_ARM) != 0;
    let mut y = x & !(O_DIRECT | O_LARGEFILE | O_DIRECTORY | O_NOFOLLOW);
    if d {
        y |= O_DIRECT;
    }
    if l {
        y |= O_LARGEFILE;
    }
    if o {
        y |= O_DIRECTORY;
    }
    if n {
        y |= O_NOFOLLOW;
    }
    y
}
/// O_WRONLY|O_CREAT|O_TRUNC, what creat(2) adds to its mode.
pub const CREAT_FLAGS: u64 = O_WRONLY | O_CREAT | O_TRUNC;
pub const CLONE_VM: u64 = 0x1;
pub const CLONE_VFORK: u64 = 0x4000;
pub const SIGCHLD: u64 = 17;
/// fork is clone(SIGCHLD).
pub const FORK_FLAGS: u64 = SIGCHLD;
/// vfork is clone(CLONE_VM|CLONE_VFORK|SIGCHLD).
pub const VFORK_FLAGS: u64 = CLONE_VM | CLONE_VFORK | SIGCHLD;
