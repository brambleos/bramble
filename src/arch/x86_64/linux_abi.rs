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
    /// semctl(semid, semnum, cmd, union): the x86_64 semid_ds is 96 bytes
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

/// Bramble's private system calls (shell run, window server, clipboard, desktop,
/// decoder): same numbers on every arch. 1024 is the shell-run call
/// (Call::BrambleRun), the first of them.
pub const PRIVATE_FIRST: u64 = 1024;
pub const PRIVATE_LAST: u64 = 2047;

/// User signal-set size in bytes: _NSIG / 8 = 8 on both arches.
pub const USIG_SIZE: u64 = 8;
/// Current working directory for the *at translations (as a signed -100).
pub const AT_FDCWD: u64 = 0xffff_ffff_ffff_ff9c;
pub const AT_SYMLINK_NOFOLLOW: u64 = 0x100;
/// Linux AT_REMOVEDIR (0x200, the same on every arch). It was 0x1000
/// (AT_EMPTY_PATH) here, so rmdir became an unlink of a folder: EISDIR.
pub const AT_REMOVEDIR: u64 = 0x200;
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
/// Linux CLONE_VM, the same on every arch (0x100). It was 0x1 here, which
/// made the translated vfork a copying fork: the child's stores never
/// reached the parent.
pub const CLONE_VM: u64 = 0x100;
pub const CLONE_VFORK: u64 = 0x4000;
pub const SIGCHLD: u64 = 17;
/// fork is clone(SIGCHLD).
pub const FORK_FLAGS: u64 = SIGCHLD;
/// vfork is clone(CLONE_VM|CLONE_VFORK|SIGCHLD).
pub const VFORK_FLAGS: u64 = CLONE_VM | CLONE_VFORK | SIGCHLD;

// arm64 syscall numbers used by the translations above, by name.
const A_CLONE: u64 = 220; // clone
const A_DUP3: u64 = 24; // dup3
const A_EPOLL_CREATE1: u64 = 20; // epoll_create1
const A_EVENTFD2: u64 = 19; // eventfd2
const A_FACCESSAT: u64 = 48; // faccessat
const A_FCNTL: u64 = 25; // fcntl
const A_FCHMODAT: u64 = 53; // fchmodat
const A_FCHOWNAT: u64 = 54; // fchownat
const A_FANOTIFY_INIT: u64 = 262; // fanotify_init
const A_GETPGID: u64 = 155; // getpgid
const A_INOTIFY_INIT1: u64 = 26; // inotify_init1
const A_LINKAT: u64 = 37; // linkat
const A_MKDIRAT: u64 = 34; // mkdirat
const A_MKNODAT: u64 = 33; // mknodat
const A_OPENAT: u64 = 56; // openat
const A_OPEN_BY_HANDLE_AT: u64 = 265; // open_by_handle_at
const A_PIPE2: u64 = 59; // pipe2
const A_PSELECT6: u64 = 72; // pselect6
const A_PPOLL: u64 = 73; // ppoll
const A_READLINKAT: u64 = 78; // readlinkat
const A_RENAMEAT: u64 = 38; // renameat
const A_SIGNALFD4: u64 = 74; // signalfd4
const A_SYMLINKAT: u64 = 36; // symlinkat
const A_UNLINKAT: u64 = 35; // unlinkat

/// The number table for calls that pass through unchanged: each
/// defined x86_64 number maps to the arm64 number of the call of
/// the same name. Generated from musl `bits/syscall.h` (Zig
/// 0.17.1); the host tests re-check it against those headers.
fn direct(nr: u64) -> Option<u64> {
    match nr {
        0 => Some(63), // read
        1 => Some(64), // write
        3 => Some(57), // close
        5 => Some(80), // fstat
        8 => Some(62), // lseek
        9 => Some(222), // mmap
        10 => Some(226), // mprotect
        11 => Some(215), // munmap
        12 => Some(214), // brk
        13 => Some(134), // rt_sigaction
        14 => Some(135), // rt_sigprocmask
        15 => Some(139), // rt_sigreturn
        16 => Some(29), // ioctl
        17 => Some(67), // pread64
        18 => Some(68), // pwrite64
        19 => Some(65), // readv
        20 => Some(66), // writev
        24 => Some(124), // sched_yield
        25 => Some(216), // mremap
        26 => Some(227), // msync
        27 => Some(232), // mincore
        28 => Some(233), // madvise
        29 => Some(194), // shmget
        30 => Some(196), // shmat
        31 => Some(195), // shmctl
        32 => Some(23), // dup
        35 => Some(101), // nanosleep
        36 => Some(102), // getitimer
        38 => Some(103), // setitimer
        39 => Some(172), // getpid
        40 => Some(71), // sendfile
        41 => Some(198), // socket
        42 => Some(203), // connect
        43 => Some(202), // accept
        44 => Some(206), // sendto
        45 => Some(207), // recvfrom
        46 => Some(211), // sendmsg
        47 => Some(212), // recvmsg
        48 => Some(210), // shutdown
        49 => Some(200), // bind
        50 => Some(201), // listen
        51 => Some(204), // getsockname
        52 => Some(205), // getpeername
        53 => Some(199), // socketpair
        54 => Some(208), // setsockopt
        55 => Some(209), // getsockopt
        56 => Some(220), // clone
        59 => Some(221), // execve
        60 => Some(93), // exit
        61 => Some(260), // wait4
        62 => Some(129), // kill
        63 => Some(160), // uname
        64 => Some(190), // semget
        65 => Some(193), // semop
        66 => Some(191), // semctl
        67 => Some(197), // shmdt
        68 => Some(186), // msgget
        69 => Some(189), // msgsnd
        70 => Some(188), // msgrcv
        71 => Some(187), // msgctl
        72 => Some(25), // fcntl
        73 => Some(32), // flock
        74 => Some(82), // fsync
        75 => Some(83), // fdatasync
        76 => Some(45), // truncate
        77 => Some(46), // ftruncate
        79 => Some(17), // getcwd
        80 => Some(49), // chdir
        81 => Some(50), // fchdir
        91 => Some(52), // fchmod
        93 => Some(55), // fchown
        95 => Some(166), // umask
        96 => Some(169), // gettimeofday
        97 => Some(163), // getrlimit
        98 => Some(165), // getrusage
        99 => Some(179), // sysinfo
        100 => Some(153), // times
        101 => Some(117), // ptrace
        102 => Some(174), // getuid
        103 => Some(116), // syslog
        104 => Some(176), // getgid
        105 => Some(146), // setuid
        106 => Some(144), // setgid
        107 => Some(175), // geteuid
        108 => Some(177), // getegid
        109 => Some(154), // setpgid
        110 => Some(173), // getppid
        112 => Some(157), // setsid
        113 => Some(145), // setreuid
        114 => Some(143), // setregid
        115 => Some(158), // getgroups
        116 => Some(159), // setgroups
        117 => Some(147), // setresuid
        118 => Some(148), // getresuid
        119 => Some(149), // setresgid
        120 => Some(150), // getresgid
        121 => Some(155), // getpgid
        122 => Some(151), // setfsuid
        123 => Some(152), // setfsgid
        124 => Some(156), // getsid
        125 => Some(90), // capget
        126 => Some(91), // capset
        127 => Some(136), // rt_sigpending
        128 => Some(137), // rt_sigtimedwait
        129 => Some(138), // rt_sigqueueinfo
        130 => Some(133), // rt_sigsuspend
        131 => Some(132), // sigaltstack
        135 => Some(92), // personality
        137 => Some(43), // statfs
        138 => Some(44), // fstatfs
        140 => Some(141), // getpriority
        141 => Some(140), // setpriority
        142 => Some(118), // sched_setparam
        143 => Some(121), // sched_getparam
        144 => Some(119), // sched_setscheduler
        145 => Some(120), // sched_getscheduler
        146 => Some(125), // sched_get_priority_max
        147 => Some(126), // sched_get_priority_min
        148 => Some(127), // sched_rr_get_interval
        149 => Some(228), // mlock
        150 => Some(229), // munlock
        151 => Some(230), // mlockall
        152 => Some(231), // munlockall
        153 => Some(58), // vhangup
        155 => Some(41), // pivot_root
        157 => Some(167), // prctl
        159 => Some(171), // adjtimex
        160 => Some(164), // setrlimit
        161 => Some(51), // chroot
        162 => Some(81), // sync
        163 => Some(89), // acct
        164 => Some(170), // settimeofday
        165 => Some(40), // mount
        166 => Some(39), // umount2
        167 => Some(224), // swapon
        168 => Some(225), // swapoff
        169 => Some(142), // reboot
        170 => Some(161), // sethostname
        171 => Some(162), // setdomainname
        175 => Some(105), // init_module
        176 => Some(106), // delete_module
        179 => Some(60), // quotactl
        180 => Some(42), // nfsservctl
        186 => Some(178), // gettid
        187 => Some(213), // readahead
        188 => Some(5), // setxattr
        189 => Some(6), // lsetxattr
        190 => Some(7), // fsetxattr
        191 => Some(8), // getxattr
        192 => Some(9), // lgetxattr
        193 => Some(10), // fgetxattr
        194 => Some(11), // listxattr
        195 => Some(12), // llistxattr
        196 => Some(13), // flistxattr
        197 => Some(14), // removexattr
        198 => Some(15), // lremovexattr
        199 => Some(16), // fremovexattr
        200 => Some(130), // tkill
        202 => Some(98), // futex
        203 => Some(122), // sched_setaffinity
        204 => Some(123), // sched_getaffinity
        206 => Some(0), // io_setup
        207 => Some(1), // io_destroy
        208 => Some(4), // io_getevents
        209 => Some(2), // io_submit
        210 => Some(3), // io_cancel
        212 => Some(18), // lookup_dcookie
        216 => Some(234), // remap_file_pages
        217 => Some(61), // getdents64
        218 => Some(96), // set_tid_address
        219 => Some(128), // restart_syscall
        220 => Some(192), // semtimedop
        221 => Some(223), // fadvise64
        222 => Some(107), // timer_create
        223 => Some(110), // timer_settime
        224 => Some(108), // timer_gettime
        225 => Some(109), // timer_getoverrun
        226 => Some(111), // timer_delete
        227 => Some(112), // clock_settime
        228 => Some(113), // clock_gettime
        229 => Some(114), // clock_getres
        230 => Some(115), // clock_nanosleep
        231 => Some(94), // exit_group
        233 => Some(21), // epoll_ctl
        234 => Some(131), // tgkill
        237 => Some(235), // mbind
        238 => Some(237), // set_mempolicy
        239 => Some(236), // get_mempolicy
        240 => Some(180), // mq_open
        241 => Some(181), // mq_unlink
        242 => Some(182), // mq_timedsend
        243 => Some(183), // mq_timedreceive
        244 => Some(184), // mq_notify
        245 => Some(185), // mq_getsetattr
        246 => Some(104), // kexec_load
        247 => Some(95), // waitid
        248 => Some(217), // add_key
        249 => Some(218), // request_key
        250 => Some(219), // keyctl
        251 => Some(30), // ioprio_set
        252 => Some(31), // ioprio_get
        254 => Some(27), // inotify_add_watch
        255 => Some(28), // inotify_rm_watch
        256 => Some(238), // migrate_pages
        257 => Some(56), // openat
        258 => Some(34), // mkdirat
        259 => Some(33), // mknodat
        260 => Some(54), // fchownat
        262 => Some(79), // newfstatat
        263 => Some(35), // unlinkat
        264 => Some(38), // renameat
        265 => Some(37), // linkat
        266 => Some(36), // symlinkat
        267 => Some(78), // readlinkat
        268 => Some(53), // fchmodat
        269 => Some(48), // faccessat
        270 => Some(72), // pselect6
        271 => Some(73), // ppoll
        272 => Some(97), // unshare
        273 => Some(99), // set_robust_list
        274 => Some(100), // get_robust_list
        275 => Some(76), // splice
        276 => Some(77), // tee
        277 => Some(84), // sync_file_range
        278 => Some(75), // vmsplice
        279 => Some(239), // move_pages
        280 => Some(88), // utimensat
        281 => Some(22), // epoll_pwait
        283 => Some(85), // timerfd_create
        285 => Some(47), // fallocate
        286 => Some(86), // timerfd_settime
        287 => Some(87), // timerfd_gettime
        288 => Some(242), // accept4
        289 => Some(74), // signalfd4
        290 => Some(19), // eventfd2
        291 => Some(20), // epoll_create1
        292 => Some(24), // dup3
        293 => Some(59), // pipe2
        294 => Some(26), // inotify_init1
        295 => Some(69), // preadv
        296 => Some(70), // pwritev
        297 => Some(240), // rt_tgsigqueueinfo
        298 => Some(241), // perf_event_open
        299 => Some(243), // recvmmsg
        300 => Some(262), // fanotify_init
        301 => Some(263), // fanotify_mark
        302 => Some(261), // prlimit64
        303 => Some(264), // name_to_handle_at
        304 => Some(265), // open_by_handle_at
        305 => Some(266), // clock_adjtime
        306 => Some(267), // syncfs
        307 => Some(269), // sendmmsg
        308 => Some(268), // setns
        309 => Some(168), // getcpu
        310 => Some(270), // process_vm_readv
        311 => Some(271), // process_vm_writev
        312 => Some(272), // kcmp
        313 => Some(273), // finit_module
        314 => Some(274), // sched_setattr
        315 => Some(275), // sched_getattr
        316 => Some(276), // renameat2
        317 => Some(277), // seccomp
        318 => Some(278), // getrandom
        319 => Some(279), // memfd_create
        320 => Some(294), // kexec_file_load
        321 => Some(280), // bpf
        322 => Some(281), // execveat
        323 => Some(282), // userfaultfd
        324 => Some(283), // membarrier
        325 => Some(284), // mlock2
        326 => Some(285), // copy_file_range
        327 => Some(286), // preadv2
        328 => Some(287), // pwritev2
        329 => Some(288), // pkey_mprotect
        330 => Some(289), // pkey_alloc
        331 => Some(290), // pkey_free
        332 => Some(291), // statx
        333 => Some(292), // io_pgetevents
        334 => Some(293), // rseq
        424 => Some(424), // pidfd_send_signal
        425 => Some(425), // io_uring_setup
        426 => Some(426), // io_uring_enter
        427 => Some(427), // io_uring_register
        428 => Some(428), // open_tree
        429 => Some(429), // move_mount
        430 => Some(430), // fsopen
        431 => Some(431), // fsconfig
        432 => Some(432), // fsmount
        433 => Some(433), // fspick
        434 => Some(434), // pidfd_open
        435 => Some(435), // clone3
        436 => Some(436), // close_range
        437 => Some(437), // openat2
        438 => Some(438), // pidfd_getfd
        439 => Some(439), // faccessat2
        440 => Some(440), // process_madvise
        441 => Some(441), // epoll_pwait2
        442 => Some(442), // mount_setattr
        444 => Some(444), // landlock_create_ruleset
        445 => Some(445), // landlock_add_rule
        446 => Some(446), // landlock_restrict_self
        448 => Some(448), // process_mrelease
        449 => Some(449), // futex_waitv
        450 => Some(450), // set_mempolicy_home_node
        451 => Some(451), // cachestat
        452 => Some(452), // fchmodat2
        _ => None,
    }
}


/// Generated classification of every defined x86_64 number:
/// `(x86 number, kind, arm64 target number)` with kind 0 = Arm
/// (direct or converted), 1 = Special, 2 = NoSys, 3 = Arm with a
/// conditional fast path (may return a Special for the same call).
/// The host tests use this to cross-check the documentation table.
pub const CLASSIFY: &[(u64, u8, u64)] = &[
    (0, 0, 63), // read
    (1, 0, 64), // write
    (2, 0, 56), // open
    (3, 0, 57), // close
    (4, 1, 79), // stat
    (5, 1, 80), // fstat
    (6, 1, 79), // lstat
    (7, 3, 73), // poll
    (8, 0, 62), // lseek
    (9, 0, 222), // mmap
    (10, 0, 226), // mprotect
    (11, 0, 215), // munmap
    (12, 0, 214), // brk
    (13, 1, 134), // rt_sigaction
    (14, 0, 135), // rt_sigprocmask
    (15, 1, 139), // rt_sigreturn
    (16, 0, 29), // ioctl
    (17, 0, 67), // pread64
    (18, 0, 68), // pwrite64
    (19, 0, 65), // readv
    (20, 0, 66), // writev
    (21, 0, 48), // access
    (22, 0, 59), // pipe
    (23, 3, 72), // select
    (24, 0, 124), // sched_yield
    (25, 0, 216), // mremap
    (26, 0, 227), // msync
    (27, 0, 232), // mincore
    (28, 0, 233), // madvise
    (29, 0, 194), // shmget
    (30, 0, 196), // shmat
    (31, 0, 195), // shmctl
    (32, 0, 23), // dup
    (33, 3, 24), // dup2
    (34, 0, 73), // pause
    (35, 0, 101), // nanosleep
    (36, 0, 102), // getitimer
    (37, 1, 103), // alarm
    (38, 0, 103), // setitimer
    (39, 0, 172), // getpid
    (40, 0, 71), // sendfile
    (41, 0, 198), // socket
    (42, 0, 203), // connect
    (43, 0, 202), // accept
    (44, 0, 206), // sendto
    (45, 0, 207), // recvfrom
    (46, 0, 211), // sendmsg
    (47, 0, 212), // recvmsg
    (48, 0, 210), // shutdown
    (49, 0, 200), // bind
    (50, 0, 201), // listen
    (51, 0, 204), // getsockname
    (52, 0, 205), // getpeername
    (53, 0, 199), // socketpair
    (54, 0, 208), // setsockopt
    (55, 0, 209), // getsockopt
    (56, 0, 220), // clone
    (57, 0, 220), // fork
    (58, 0, 220), // vfork
    (59, 0, 221), // execve
    (60, 0, 93), // exit
    (61, 0, 260), // wait4
    (62, 0, 129), // kill
    (63, 0, 160), // uname
    (64, 0, 190), // semget
    (65, 0, 193), // semop
    (66, 1, 191), // semctl
    (67, 0, 197), // shmdt
    (68, 0, 186), // msgget
    (69, 0, 189), // msgsnd
    (70, 0, 188), // msgrcv
    (71, 0, 187), // msgctl
    (72, 3, 25), // fcntl
    (73, 0, 32), // flock
    (74, 0, 82), // fsync
    (75, 0, 83), // fdatasync
    (76, 0, 45), // truncate
    (77, 0, 46), // ftruncate
    (78, 1, 61), // getdents
    (79, 0, 17), // getcwd
    (80, 0, 49), // chdir
    (81, 0, 50), // fchdir
    (82, 0, 38), // rename
    (83, 0, 34), // mkdir
    (84, 0, 35), // rmdir
    (85, 0, 56), // creat
    (86, 0, 37), // link
    (87, 0, 35), // unlink
    (88, 0, 36), // symlink
    (89, 0, 78), // readlink
    (90, 0, 53), // chmod
    (91, 0, 52), // fchmod
    (92, 0, 54), // chown
    (93, 0, 55), // fchown
    (94, 0, 54), // lchown
    (95, 0, 166), // umask
    (96, 1, 113), // gettimeofday
    (97, 0, 163), // getrlimit
    (98, 0, 165), // getrusage
    (99, 0, 179), // sysinfo
    (100, 0, 153), // times
    (101, 0, 117), // ptrace
    (102, 0, 174), // getuid
    (103, 0, 116), // syslog
    (104, 0, 176), // getgid
    (105, 0, 146), // setuid
    (106, 0, 144), // setgid
    (107, 0, 175), // geteuid
    (108, 0, 177), // getegid
    (109, 0, 154), // setpgid
    (110, 0, 173), // getppid
    (111, 0, 155), // getpgrp
    (112, 0, 157), // setsid
    (113, 0, 145), // setreuid
    (114, 0, 143), // setregid
    (115, 0, 158), // getgroups
    (116, 0, 159), // setgroups
    (117, 0, 147), // setresuid
    (118, 0, 148), // getresuid
    (119, 0, 149), // setresgid
    (120, 0, 150), // getresgid
    (121, 0, 155), // getpgid
    (122, 0, 151), // setfsuid
    (123, 0, 152), // setfsgid
    (124, 0, 156), // getsid
    (125, 0, 90), // capget
    (126, 0, 91), // capset
    (127, 0, 136), // rt_sigpending
    (128, 0, 137), // rt_sigtimedwait
    (129, 0, 138), // rt_sigqueueinfo
    (130, 0, 133), // rt_sigsuspend
    (131, 0, 132), // sigaltstack
    (132, 1, 88), // utime
    (133, 0, 33), // mknod
    (134, 2, 0), // uselib
    (135, 0, 92), // personality
    (136, 2, 0), // ustat
    (137, 0, 43), // statfs
    (138, 0, 44), // fstatfs
    (139, 2, 0), // sysfs
    (140, 0, 141), // getpriority
    (141, 0, 140), // setpriority
    (142, 0, 118), // sched_setparam
    (143, 0, 121), // sched_getparam
    (144, 0, 119), // sched_setscheduler
    (145, 0, 120), // sched_getscheduler
    (146, 0, 125), // sched_get_priority_max
    (147, 0, 126), // sched_get_priority_min
    (148, 0, 127), // sched_rr_get_interval
    (149, 0, 228), // mlock
    (150, 0, 229), // munlock
    (151, 0, 230), // mlockall
    (152, 0, 231), // munlockall
    (153, 0, 58), // vhangup
    (154, 1, 0), // modify_ldt
    (155, 0, 41), // pivot_root
    (156, 2, 0), // _sysctl
    (157, 0, 167), // prctl
    (158, 1, 0), // arch_prctl
    (159, 0, 171), // adjtimex
    (160, 0, 164), // setrlimit
    (161, 0, 51), // chroot
    (162, 0, 81), // sync
    (163, 0, 89), // acct
    (164, 0, 170), // settimeofday
    (165, 0, 40), // mount
    (166, 0, 39), // umount2
    (167, 0, 224), // swapon
    (168, 0, 225), // swapoff
    (169, 0, 142), // reboot
    (170, 0, 161), // sethostname
    (171, 0, 162), // setdomainname
    (172, 1, 0), // iopl
    (173, 1, 0), // ioperm
    (174, 2, 0), // create_module
    (175, 0, 105), // init_module
    (176, 0, 106), // delete_module
    (177, 2, 0), // get_kernel_syms
    (178, 2, 0), // query_module
    (179, 0, 60), // quotactl
    (180, 0, 42), // nfsservctl
    (181, 2, 0), // getpmsg
    (182, 2, 0), // putpmsg
    (183, 2, 0), // afs_syscall
    (184, 2, 0), // tuxcall
    (185, 2, 0), // security
    (186, 0, 178), // gettid
    (187, 0, 213), // readahead
    (188, 0, 5), // setxattr
    (189, 0, 6), // lsetxattr
    (190, 0, 7), // fsetxattr
    (191, 0, 8), // getxattr
    (192, 0, 9), // lgetxattr
    (193, 0, 10), // fgetxattr
    (194, 0, 11), // listxattr
    (195, 0, 12), // llistxattr
    (196, 0, 13), // flistxattr
    (197, 0, 14), // removexattr
    (198, 0, 15), // lremovexattr
    (199, 0, 16), // fremovexattr
    (200, 0, 130), // tkill
    (201, 1, 113), // time
    (202, 0, 98), // futex
    (203, 0, 122), // sched_setaffinity
    (204, 0, 123), // sched_getaffinity
    (205, 2, 0), // set_thread_area
    (206, 0, 0), // io_setup
    (207, 0, 1), // io_destroy
    (208, 0, 4), // io_getevents
    (209, 0, 2), // io_submit
    (210, 0, 3), // io_cancel
    (211, 2, 0), // get_thread_area
    (212, 0, 18), // lookup_dcookie
    (213, 0, 20), // epoll_create
    (214, 2, 0), // epoll_ctl_old
    (215, 2, 0), // epoll_wait_old
    (216, 0, 234), // remap_file_pages
    (217, 0, 61), // getdents64
    (218, 0, 96), // set_tid_address
    (219, 0, 128), // restart_syscall
    (220, 0, 192), // semtimedop
    (221, 0, 223), // fadvise64
    (222, 0, 107), // timer_create
    (223, 0, 110), // timer_settime
    (224, 0, 108), // timer_gettime
    (225, 0, 109), // timer_getoverrun
    (226, 0, 111), // timer_delete
    (227, 0, 112), // clock_settime
    (228, 0, 113), // clock_gettime
    (229, 0, 114), // clock_getres
    (230, 0, 115), // clock_nanosleep
    (231, 0, 94), // exit_group
    (232, 1, 22), // epoll_wait
    (233, 1, 21), // epoll_ctl
    (234, 0, 131), // tgkill
    (235, 1, 88), // utimes
    (236, 2, 0), // vserver
    (237, 0, 235), // mbind
    (238, 0, 237), // set_mempolicy
    (239, 0, 236), // get_mempolicy
    (240, 0, 180), // mq_open
    (241, 0, 181), // mq_unlink
    (242, 0, 182), // mq_timedsend
    (243, 0, 183), // mq_timedreceive
    (244, 0, 184), // mq_notify
    (245, 0, 185), // mq_getsetattr
    (246, 0, 104), // kexec_load
    (247, 0, 95), // waitid
    (248, 0, 217), // add_key
    (249, 0, 218), // request_key
    (250, 0, 219), // keyctl
    (251, 0, 30), // ioprio_set
    (252, 0, 31), // ioprio_get
    (253, 0, 26), // inotify_init
    (254, 0, 27), // inotify_add_watch
    (255, 0, 28), // inotify_rm_watch
    (256, 0, 238), // migrate_pages
    (257, 0, 56), // openat
    (258, 0, 34), // mkdirat
    (259, 0, 33), // mknodat
    (260, 0, 54), // fchownat
    (261, 1, 88), // futimesat
    (262, 1, 79), // newfstatat
    (263, 0, 35), // unlinkat
    (264, 0, 38), // renameat
    (265, 0, 37), // linkat
    (266, 0, 36), // symlinkat
    (267, 0, 78), // readlinkat
    (268, 0, 53), // fchmodat
    (269, 0, 48), // faccessat
    (270, 0, 72), // pselect6
    (271, 0, 73), // ppoll
    (272, 0, 97), // unshare
    (273, 0, 99), // set_robust_list
    (274, 0, 100), // get_robust_list
    (275, 0, 76), // splice
    (276, 0, 77), // tee
    (277, 0, 84), // sync_file_range
    (278, 0, 75), // vmsplice
    (279, 0, 239), // move_pages
    (280, 0, 88), // utimensat
    (281, 1, 22), // epoll_pwait
    (282, 0, 74), // signalfd
    (283, 0, 85), // timerfd_create
    (284, 0, 19), // eventfd
    (285, 0, 47), // fallocate
    (286, 0, 86), // timerfd_settime
    (287, 0, 87), // timerfd_gettime
    (288, 0, 242), // accept4
    (289, 0, 74), // signalfd4
    (290, 0, 19), // eventfd2
    (291, 0, 20), // epoll_create1
    (292, 0, 24), // dup3
    (293, 0, 59), // pipe2
    (294, 0, 26), // inotify_init1
    (295, 0, 69), // preadv
    (296, 0, 70), // pwritev
    (297, 0, 240), // rt_tgsigqueueinfo
    (298, 0, 241), // perf_event_open
    (299, 0, 243), // recvmmsg
    (300, 0, 262), // fanotify_init
    (301, 0, 263), // fanotify_mark
    (302, 0, 261), // prlimit64
    (303, 0, 264), // name_to_handle_at
    (304, 0, 265), // open_by_handle_at
    (305, 0, 266), // clock_adjtime
    (306, 0, 267), // syncfs
    (307, 0, 269), // sendmmsg
    (308, 0, 268), // setns
    (309, 0, 168), // getcpu
    (310, 0, 270), // process_vm_readv
    (311, 0, 271), // process_vm_writev
    (312, 0, 272), // kcmp
    (313, 0, 273), // finit_module
    (314, 0, 274), // sched_setattr
    (315, 0, 275), // sched_getattr
    (316, 0, 276), // renameat2
    (317, 0, 277), // seccomp
    (318, 0, 278), // getrandom
    (319, 0, 279), // memfd_create
    (320, 0, 294), // kexec_file_load
    (321, 0, 280), // bpf
    (322, 0, 281), // execveat
    (323, 0, 282), // userfaultfd
    (324, 0, 283), // membarrier
    (325, 0, 284), // mlock2
    (326, 0, 285), // copy_file_range
    (327, 0, 286), // preadv2
    (328, 0, 287), // pwritev2
    (329, 0, 288), // pkey_mprotect
    (330, 0, 289), // pkey_alloc
    (331, 0, 290), // pkey_free
    (332, 0, 291), // statx
    (333, 0, 292), // io_pgetevents
    (334, 0, 293), // rseq
    (424, 0, 424), // pidfd_send_signal
    (425, 0, 425), // io_uring_setup
    (426, 0, 426), // io_uring_enter
    (427, 0, 427), // io_uring_register
    (428, 0, 428), // open_tree
    (429, 0, 429), // move_mount
    (430, 0, 430), // fsopen
    (431, 0, 431), // fsconfig
    (432, 0, 432), // fsmount
    (433, 0, 433), // fspick
    (434, 0, 434), // pidfd_open
    (435, 0, 435), // clone3
    (436, 0, 436), // close_range
    (437, 1, 437), // openat2
    (438, 0, 438), // pidfd_getfd
    (439, 0, 439), // faccessat2
    (440, 0, 440), // process_madvise
    (441, 1, 441), // epoll_pwait2
    (442, 0, 442), // mount_setattr
    (444, 0, 444), // landlock_create_ruleset
    (445, 0, 445), // landlock_add_rule
    (446, 0, 446), // landlock_restrict_self
    (447, 2, 0), // memfd_secret
    (448, 0, 448), // process_mrelease
    (449, 0, 449), // futex_waitv
    (450, 0, 450), // set_mempolicy_home_node
    (451, 0, 451), // cachestat
    (452, 0, 452), // fchmodat2
];

/// Translate one x86_64 Linux syscall. `nr` is the x86_64 number (RAX),
/// `a` the six x86_64 arguments (RDI, RSI, RDX, R10, R8, R9).
pub fn translate(nr: u64, a: [u64; 6]) -> Call {
    match nr {
        // x86_64-only calls whose arm64 equivalents take extra arguments
        // (an AT_FDCWD-relative directory, a flags word) the old call
        // never had.
        2 => Call::Arm(A_OPENAT, [AT_FDCWD, a[0], oflags_to_arm(a[1]), a[2], 0, 0]), // open
        85 => Call::Arm(A_OPENAT, [AT_FDCWD, a[0], CREAT_FLAGS, a[1], 0, 0]), // creat
        21 => Call::Arm(A_FACCESSAT, [AT_FDCWD, a[0], a[1], 0, 0, 0]), // access
        22 => Call::Arm(A_PIPE2, [a[0], 0, 0, 0, 0, 0]), // pipe
        7 => {
            // poll(fds, nfds, int milliseconds): a negative timeout is an
            // infinite wait, which ppoll spells with a NULL timespec; any
            // other value needs the helper to build a timespec.
            if (a[2] as i32) < 0 {
                Call::Arm(A_PPOLL, [a[0], a[1], 0, 0, 0, 0])
            } else {
                Call::Special(Special::Poll(a[0], a[1], a[2]))
            }
        }
        23 => {
            // select: same split, via pselect6.
            if a[4] == 0 {
                Call::Arm(A_PSELECT6, [a[0], a[1], a[2], a[3], 0, 0])
            } else {
                Call::Special(Special::Select(a[0], a[1], a[2], a[3], a[4]))
            }
        }
        33 => {
            // dup2: oldfd == newfd must return the fd itself (or -EBADF).
            if a[0] == a[1] {
                Call::Special(Special::Dup2(a[0]))
            } else {
                Call::Arm(A_DUP3, [a[0], a[1], 0, 0, 0, 0])
            }
        }
        57 => Call::Arm(A_CLONE, [FORK_FLAGS, 0, 0, 0, 0, 0]), // fork
        58 => Call::Arm(A_CLONE, [VFORK_FLAGS, 0, 0, 0, 0, 0]), // vfork
        34 => Call::Arm(A_PPOLL, [0, 0, 0, 0, 0, 0]), // pause
        213 => Call::Arm(A_EPOLL_CREATE1, [0, 0, 0, 0, 0, 0]), // epoll_create(size) -> create1(0)
        284 => Call::Arm(A_EVENTFD2, [a[0], 0, 0, 0, 0, 0]), // eventfd(initval)
        253 => Call::Arm(A_INOTIFY_INIT1, [0, 0, 0, 0, 0, 0]), // inotify_init
        282 => Call::Arm(A_SIGNALFD4, [a[0], a[1], a[2], 0, 0, 0]), // signalfd
        111 => Call::Arm(A_GETPGID, [a[0], 0, 0, 0, 0, 0]), // getpgrp
        90 => Call::Arm(A_FCHMODAT, [AT_FDCWD, a[0], a[1], 0, 0, 0]), // chmod
        92 => Call::Arm(A_FCHOWNAT, [AT_FDCWD, a[0], a[1], a[2], 0, 0]), // chown
        94 => Call::Arm(A_FCHOWNAT, [AT_FDCWD, a[0], a[1], a[2], AT_SYMLINK_NOFOLLOW, 0]), // lchown
        // No arm64 gettimeofday; run the kernel's clock_gettime(113) into the
        // buffer and fix up the nsec->usec shape after (see Special::Gettimeofday).
        96 => Call::Special(Special::Gettimeofday { ts: a[0], tz: a[1] }), // gettimeofday
        86 => Call::Arm(A_LINKAT, [AT_FDCWD, a[0], AT_FDCWD, a[1], 0, 0]), // link
        83 => Call::Arm(A_MKDIRAT, [AT_FDCWD, a[0], a[1], 0, 0, 0]), // mkdir
        133 => Call::Arm(A_MKNODAT, [AT_FDCWD, a[0], a[1], a[2], 0, 0]), // mknod
        88 => Call::Arm(A_SYMLINKAT, [a[0], AT_FDCWD, a[1], 0, 0, 0]), // symlink
        89 => Call::Arm(A_READLINKAT, [AT_FDCWD, a[0], a[1], a[2], 0, 0]), // readlink
        82 => Call::Arm(A_RENAMEAT, [AT_FDCWD, a[0], AT_FDCWD, a[1], 0, 0]), // rename
        84 => Call::Arm(A_UNLINKAT, [AT_FDCWD, a[0], AT_REMOVEDIR, 0, 0, 0]), // rmdir
        87 => Call::Arm(A_UNLINKAT, [AT_FDCWD, a[0], 0, 0, 0, 0]), // unlink
        // Common names that need converted arguments.
        257 => Call::Arm(A_OPENAT, [a[0], a[1], oflags_to_arm(a[2]), a[3], 0, 0]), // openat
        304 => Call::Arm(A_OPEN_BY_HANDLE_AT, [a[0], a[1], oflags_to_arm(a[2]), a[3], 0, 0]), // open_by_handle_at
        300 => Call::Arm(A_FANOTIFY_INIT, [a[0], oflags_to_arm(a[1]), a[2], a[3], 0, 0]), // fanotify_init
        72 => match a[1] {
            F_GETFL => Call::Special(Special::FcntlGetfl(a[0])),
            F_SETFL => Call::Arm(A_FCNTL, [a[0], F_SETFL, oflags_to_arm(a[2]), 0, 0, 0]),
            _ => Call::Arm(A_FCNTL, a),
        },
        // Common names that do not pass through unchanged.
        56 => Call::Arm(A_CLONE, [a[0], a[1], a[2], a[4], a[3], 0]), // clone: x86_64 (flags, stack, parent, child, tls) -> arm64 (..., tls, child)
        13 => Call::Special(Special::RtSigaction(a[0], a[1], a[2])), // rt_sigaction
        15 => Call::Special(Special::RtSigreturn(a[0])), // rt_sigreturn
        4 => Call::Special(Special::Newfstatat(AT_FDCWD, a[0], a[1], 0)), // stat
        6 => Call::Special(Special::Newfstatat(AT_FDCWD, a[0], a[1], AT_SYMLINK_NOFOLLOW)), // lstat
        5 => Call::Special(Special::Fstat(a[0], a[1])), // fstat
        262 => Call::Special(Special::Newfstatat(a[0], a[1], a[2], a[3])), // newfstatat
        233 => Call::Special(Special::EpollCtl(a[0], a[1], a[2], a[3])), // epoll_ctl
        232 => Call::Special(Special::EpollWait(a[0], a[1], a[2], a[3])), // epoll_wait
        281 => Call::Special(Special::EpollPwait(a[0], a[1], a[2], a[3], a[4], a[5])), // epoll_pwait
        441 => Call::Special(Special::EpollPwait2(a[0], a[1], a[2], a[3], a[4], a[5])), // epoll_pwait2
        437 => Call::Special(Special::Openat2(a[0], a[1], a[2])), // openat2
        66 => Call::Special(Special::Semctl(a[0], a[1], a[2], a[3])), // semctl
        // x86_64-only with no arm64 counterpart.
        158 => Call::Special(Special::ArchPrctl(a[0], a[1])), // arch_prctl
        172 => Call::Special(Special::Iopl(a[0])), // iopl
        173 => Call::Special(Special::Ioperm(a[0], a[1])), // ioperm
        154 => Call::Special(Special::ModifyLdt(a[0], a[1], a[2])), // modify_ldt
        78 => Call::Special(Special::Getdents(a[0], a[1], a[2])), // getdents
        201 => Call::Special(Special::Time(a[0])), // time
        37 => Call::Special(Special::Alarm(a[0])), // alarm
        132 => Call::Special(Special::Utime(a[0], a[1])), // utime
        235 => Call::Special(Special::Utimes(a[0], a[1])), // utimes
        261 => Call::Special(Special::Futimesat(a[0], a[1], a[2])), // futimesat
        // Removed or x86_64-only syscalls with no arm64 equivalent:
        // _sysctl afs_syscall create_module epoll_ctl_old epoll_wait_old
        // get_kernel_syms get_thread_area getpmsg putpmsg query_module
        // security set_thread_area sysfs tuxcall uselib ustat vserver
        // memfd_secret.
        156 | 183 | 174 | 214 | 215 | 177 | 211 | 181 | 182 | 178 | 185 | 205
        | 139 | 184 | 134 | 136 | 236 | 447 => Call::NoSys,
        // Every remaining defined call is a direct number translation;
        // Bramble's private range passes through unchanged.
        _ => match direct(nr) {
            Some(n) => Call::Arm(n, a),
            None if (PRIVATE_FIRST..=PRIVATE_LAST).contains(&nr) => Call::Arm(nr, a),
            None => Call::NoSys,
        },
    }
}
// --- Part 2: pure conversion helpers (byte arrays in, byte arrays out) ---
//
// Every helper is a pure fn on fixed-size byte arrays: no_std, no alloc.
// Plain fns rather than const fns: the dynamic indexing below is not
// const-evaluable on the older toolchains the kernel builds on, and
// nothing ever calls these in a const context.
// LE byte order throughout. A None result means the caller must return
// -EINVAL (or, for dirent, 0 records).

/// Sizes of the structures that differ between the arches.
pub const X86_STAT_SIZE: usize = 144;
pub const ARM_STAT_SIZE: usize = 128;
pub const X86_EPOLL_EVENT_SIZE: usize = 12;
pub const ARM_EPOLL_EVENT_SIZE: usize = 16;
pub const X86_DIRENT_BASE: usize = 18; // ino(8) off(8) reclen(2) name(1)
pub const X86_DIRENT_ALIGN: usize = 8;
pub const ARM_DIRENT64_BASE: usize = 20; // ino(8) off(8) reclen(2) type(1) name(1)
/// x86_64 struct semid_ds (musl arch/x86_64/bits/sem.h): the 48-byte
/// ipc_perm, sem_otime @ 48, a reserved word @ 56, sem_ctime @ 64, a
/// reserved word @ 72, sem_nsems @ 80 (u16 and its pad), two reserved
/// words @ 88 and @ 96.
pub const X86_SEMID_DS_SIZE: usize = 104;
/// The kernel's semctl(2) IPC_STAT result blob (its own wire format, not
/// the userspace struct of either arch): perm 48 bytes (key i32 @ 0, uid
/// u32 @ 4, gid u32 @ 8, zero, zero, mode u32 @ 20, seq u32 @ 24, zero to
/// 48), sem_ctime u64 @ 48, sem_otime u64 @ 56, sem_nsems u64 @ 64, zero
/// to 88.
pub const SEMCTL_STAT_WIRE: usize = 88;
/// The 48-byte perm the kernel's semctl(2) IPC_SET reads: uid u32 @ 4,
/// gid u32 @ 8, mode u32 @ 20 (it &0o777s the mode).
pub const SEMCTL_SET_WIRE: usize = 48;
/// UTIME_OMIT, the nsec marker that leaves a timestamp untouched.
pub const UTIME_OMIT: i64 = 0x3fff_fffe;
/// UTIME_NOW, the nsec marker that sets a timestamp to the current time.
pub const UTIME_NOW: i64 = 0x3fff_ffff;
pub const TIMEVAL_SIZE: usize = 16;
pub const TIMESPEC_SIZE: usize = 16;
/// The x86_64 utimbuf(8): tv_sec i64 @ 0, tv_usec i32 @ 8, pad to 16.
pub const X86_UTIMBUF_SIZE: usize = 16;
pub const X86_RT_SIGFRAME_SIZE: usize = 792; // rt_sigcontext + 512B FP + retcode + mask

/// Little-endian readers and writers over byte arrays.
fn le_u64<const S: usize>(b: &[u8; S], off: usize) -> u64 {
    let mut v = b[off + 7] as u64;
    let mut i = 6usize;
    loop {
        v = (v << 8) | b[off + i] as u64;
        if i == 0 {
            break;
        }
        i -= 1;
    }
    v
}

fn le_u32<const S: usize>(b: &[u8; S], off: usize) -> u64 {
    let mut v = b[off + 3] as u64;
    let mut i = 2usize;
    loop {
        v = (v << 8) | b[off + i] as u64;
        if i == 0 {
            break;
        }
        i -= 1;
    }
    v
}

fn le_i64<const S: usize>(b: &[u8; S], off: usize) -> i64 {
    le_u64(b, off) as i64
}

fn put_le_u64<const D: usize>(dst: &mut [u8; D], off: usize, v: u64) {
    let mut i = 0usize;
    while i < 8 {
        dst[off + i] = (v >> (8 * i)) as u8;
        i += 1;
    }
}

fn put_le_i64<const D: usize>(dst: &mut [u8; D], off: usize, v: i64) {
    put_le_u64(dst, off, v as u64);
}

fn put_le_u32<const D: usize>(dst: &mut [u8; D], off: usize, v: u32) {
    let mut i = 0usize;
    while i < 4 {
        dst[off + i] = (v >> (8 * i)) as u8;
        i += 1;
    }
}


fn copy_bytes<const D: usize, const S: usize>(dst: &mut [u8; D], doff: usize, src: &[u8; S], soff: usize, n: usize) {
    let mut i = 0usize;
    while i < n {
        dst[doff + i] = src[soff + i];
        i += 1;
    }
}

/// arm64 struct stat (128 bytes: mode before nlink, 32-bit uid/gid/rdev/
/// blksize) to x86_64 struct stat (144 bytes: nlink before mode, 64-bit
/// uid/gid, three reserved longs).
pub fn stat_arm_to_x86(src: &[u8; ARM_STAT_SIZE]) -> [u8; X86_STAT_SIZE] {
    let mut d = [0u8; X86_STAT_SIZE];
    copy_bytes(&mut d, 0, src, 0, 8); // st_dev
    copy_bytes(&mut d, 8, src, 8, 8); // st_ino
    put_le_u64(&mut d, 16, le_u32(src, 20)); // st_nlink (32-bit on arm)
    put_le_u64(&mut d, 24, le_u32(src, 16)); // st_mode
    put_le_u64(&mut d, 28, le_u32(src, 24)); // st_uid
    put_le_u64(&mut d, 32, le_u32(src, 28)); // st_gid
    // d[36..40] is __pad0 (zero)
    put_le_u64(&mut d, 40, le_u32(src, 32)); // st_rdev (32-bit on arm)
    put_le_i64(&mut d, 48, le_i64(src, 48)); // st_size
    put_le_u64(&mut d, 56, le_u32(src, 56)); // st_blksize (32-bit on arm)
    put_le_u64(&mut d, 64, le_u64(src, 64)); // st_blocks (after __pad2)
    // the three timespecs sit at the same offset on both arches
    copy_bytes(&mut d, 72, src, 72, 48);
    d
}

/// x86_64 struct stat to arm64 (inverse of stat_arm_to_x86).
pub fn stat_x86_to_arm(src: &[u8; X86_STAT_SIZE]) -> [u8; ARM_STAT_SIZE] {
    let mut d = [0u8; ARM_STAT_SIZE];
    copy_bytes(&mut d, 0, src, 0, 8); // st_dev
    copy_bytes(&mut d, 8, src, 8, 8); // st_ino
    put_le_u64(&mut d, 16, le_u64(src, 24) & 0xffff_ffff); // st_mode
    put_le_u64(&mut d, 20, le_u64(src, 16) & 0xffff_ffff); // st_nlink
    put_le_u64(&mut d, 24, le_u64(src, 28) & 0xffff_ffff); // st_uid
    put_le_u64(&mut d, 28, le_u64(src, 32) & 0xffff_ffff); // st_gid
    put_le_u64(&mut d, 32, le_u64(src, 40) & 0xffff_ffff); // st_rdev (32-bit on arm)
    // d[40..48] is __pad (zero)
    put_le_i64(&mut d, 48, le_i64(src, 48)); // st_size
    put_le_u64(&mut d, 56, le_u64(src, 56) & 0xffff_ffff); // st_blksize
    // d[60..64] is __pad2 (zero)
    put_le_u64(&mut d, 64, le_u64(src, 64)); // st_blocks
    copy_bytes(&mut d, 72, src, 72, 48); // atim/mtim/ctim (same offset)
    d
}

/// Packed 12-byte x86_64 epoll_event to 16-byte arm64 (event is 32-bit on
/// x86_64, 64-bit on arm64; data is a 64-bit union on both).
pub fn epoll_event_x86_to_arm(src: &[u8; X86_EPOLL_EVENT_SIZE]) -> [u8; ARM_EPOLL_EVENT_SIZE] {
    let mut d = [0u8; ARM_EPOLL_EVENT_SIZE];
    put_le_u64(&mut d, 0, le_u64(src, 0) & 0xffff_ffff);
    copy_bytes(&mut d, 8, src, 4, 8);
    d
}

/// 16-byte arm64 epoll_event to packed 12-byte x86_64 (for the event
/// arrays the native epoll_wait/pwait writes back).
pub fn epoll_event_arm_to_x86(src: &[u8; ARM_EPOLL_EVENT_SIZE]) -> [u8; X86_EPOLL_EVENT_SIZE] {
    let mut d = [0u8; X86_EPOLL_EVENT_SIZE];
    put_le_u64(&mut d, 0, le_u64(src, 0) & 0xffff_ffff);
    copy_bytes(&mut d, 4, src, 8, 8);
    d
}

/// One arm64 dirent64 record to the x86_64 `linux_dirent` wire layout that
/// the raw `getdents` call hands to user space (getdents(2)): 64-bit
/// `d_ino` @ 0, 64-bit `d_off` @ 8, u16 `d_reclen` @ 16, `d_name` @ 18
/// NUL-terminated, zero padding, and `d_type` in the LAST byte of the
/// record (offset `d_reclen - 1`). `d_reclen = round_up(18 + strlen + 2,
/// 8)`; note the source's `d_type` sits at 18 and its name at 19, so the
/// copy is a shift, not a block move. Returns the number of bytes written
/// to dst, or 0 if the record does not fit.
pub fn dirent64_to_linux_dirent(src: &[u8], dst: &mut [u8]) -> usize {
    if src.len() < ARM_DIRENT64_BASE {
        return 0;
    }
    let reclen = src[16] as usize | ((src[17] as usize) << 8);
    if reclen < ARM_DIRENT64_BASE || reclen > src.len() {
        return 0;
    }
    // strlen of the source name, bounded by the source record (its name
    // region is the bytes after the NUL the kernel wrote at 19 + strlen).
    let mut len = 0;
    while len < reclen - (X86_DIRENT_BASE + 1) && src[X86_DIRENT_BASE + 1 + len] != 0 {
        len += 1;
    }
    // name(18..) + NUL + d_type at the end, padded out to an 8-multiple.
    let out = (X86_DIRENT_BASE + len + 2 + (X86_DIRENT_ALIGN - 1)) & !(X86_DIRENT_ALIGN - 1);
    if out > dst.len() {
        return 0;
    }
    let mut i = 0usize;
    while i < 16 {
        dst[i] = src[i]; // d_ino, d_off
        i += 1;
    }
    dst[16] = out as u8;
    dst[17] = (out >> 8) as u8;
    i = 0;
    while i < len {
        dst[X86_DIRENT_BASE + i] = src[X86_DIRENT_BASE + 1 + i]; // name at 18
        i += 1;
    }
    i = X86_DIRENT_BASE + len;
    while i < out {
        dst[i] = 0; // NUL, then zero padding
        i += 1;
    }
    dst[out - 1] = src[ARM_DIRENT64_BASE - 2]; // d_type is the last byte
    out
}

/// The kernel's 88-byte IPC_STAT wire blob, which is the generic (arm64)
/// semid64_ds: the 48-byte ipc_perm (key i32 @ 0, uid @ 4, gid @ 8, cuid
/// @ 12, cgid @ 16, mode u32 @ 20, seq @ 24), sem_otime @ 48 (the kernel's
/// times[0], set by semop), sem_ctime @ 56 (times[1], set at creation and
/// by IPC_SET), sem_nsems u64 @ 64. The x86_64 semid_ds (104 bytes, musl
/// arch/x86_64/bits/sem.h) keeps the same ipc_perm and puts a reserved word
/// after each time: sem_otime @ 48, sem_ctime @ 64, sem_nsems @ 80.
pub fn semctl_stat_wire_to_x86(src: &[u8; SEMCTL_STAT_WIRE]) -> [u8; X86_SEMID_DS_SIZE] {
    let mut d = [0u8; X86_SEMID_DS_SIZE];
    copy_bytes(&mut d, 0, src, 0, 48); // ipc_perm, the same on both
    copy_bytes(&mut d, 48, src, 48, 8); // sem_otime
    copy_bytes(&mut d, 64, src, 56, 8); // sem_ctime
    copy_bytes(&mut d, 80, src, 64, 8); // sem_nsems (u16 + pad, LE)
    d
}

/// The x86_64 semid_ds to the kernel's 48-byte perm wire for IPC_SET: the
/// ipc_perm is the same 48 bytes on both arches, and the kernel reads uid
/// @ 4, gid @ 8 and mode @ 20 from it.
pub fn semctl_set_wire_from_x86(src: &[u8; X86_SEMID_DS_SIZE]) -> [u8; SEMCTL_SET_WIRE] {
    let mut d = [0u8; SEMCTL_SET_WIRE];
    copy_bytes(&mut d, 0, src, 0, 48);
    d
}

/// A user timeval (sec i64, usec u32, 4 bytes of padding) to a timespec
/// (sec, nsec). The padding is ignored, so a caller's uninitialised pad
/// cannot make the conversion fail; None if usec is outside
/// [0, 999999]. Used by the pselect/ppoll duration conversions.
pub fn timeval_to_timespec(src: &[u8; TIMEVAL_SIZE]) -> Option<[u8; TIMESPEC_SIZE]> {
    let sec = le_i64(src, 0);
    let usec = le_u32(src, 8);
    if usec >= 1_000_000 {
        return None;
    }
    let mut d = [0u8; TIMESPEC_SIZE];
    put_le_i64(&mut d, 0, sec);
    put_le_u64(&mut d, 8, usec * 1000);
    Some(d)
}

/// The x86_64 utimbuf (16 bytes: tv_sec i64 @ 0, tv_usec i32 @ 8, pad)
/// to the kernel's 32-byte timespec pair for utimensat. Only the mtime
/// half matters to this kernel (it keeps no access times), so the atime
/// half is carried as {0, 0}. The old utime(2) sentinels apply to the
/// single (sec, usec) pair: (-1, -1) sets the time to now (UTIME_NOW in
/// the nsec slot), (-1, u) zeroes the seconds and keeps u, and (s, -1)
/// zeroes the subsecond part; otherwise nsec is usec * 1000 and a zero
/// usec is an explicit zero, not an omit. None if usec is outside
/// [-1, 999999].
pub fn utimbuf_to_utimensat(src: &[u8; X86_UTIMBUF_SIZE]) -> Option<[u8; 32]> {
    let sec = le_i64(src, 0);
    // Sign-extend the 32-bit usec: a plain `as i64` on the u32 would turn
    // the -1 sentinel (0xFFFF_FFFF) into 4294967295.
    let usec = le_u32(src, 8) as i32 as i64;
    let (ms, ns) = if sec == -1 && usec == -1 {
        (0, UTIME_NOW)
    } else if sec == -1 {
        if usec < 0 || usec >= 1_000_000 {
            return None;
        }
        (0, usec * 1000)
    } else if usec == -1 {
        (sec, 0)
    } else {
        if usec < 0 || usec >= 1_000_000 {
            return None;
        }
        (sec, usec * 1000)
    };
    let mut d = [0u8; 32];
    put_le_i64(&mut d, 16, ms);
    put_le_i64(&mut d, 24, ns);
    Some(d)
}

/// The two user timevals utimes(2)/futimesat(2) pass (16 bytes each:
/// sec i64, usec i32, pad) to the kernel's 32-byte timespec pair.
/// Per field, sec == -1 is "set to now" (UTIME_NOW in the nsec slot, the
/// seconds half zeroed) and usec == -1 is "set the subsecond part to
/// zero"; otherwise nsec is usec * 1000. The atime half is carried but
/// this kernel's utimensat never reads it. None if a usec is outside
/// [-1, 999999].
pub fn timeval_pair_to_utimensat(src: &[u8; 32]) -> Option<[u8; 32]> {
    let a_sec = le_i64(src, 0);
    // Sign-extend each 32-bit usec (a plain `as i64` on the u32 would
    // turn the -1 sentinel into 4294967295).
    let a_usec = le_u32(src, 8) as i32 as i64;
    let m_sec = le_i64(src, 16);
    let m_usec = le_u32(src, 24) as i32 as i64;
    let (a_out, m_out) = {
        let fa = if a_sec == -1 {
            (0, UTIME_NOW)
        } else if a_usec == -1 {
            (a_sec, 0)
        } else {
            if a_usec < 0 || a_usec >= 1_000_000 {
                return None;
            }
            (a_sec, a_usec * 1000)
        };
        let fm = if m_sec == -1 {
            (0, UTIME_NOW)
        } else if m_usec == -1 {
            (m_sec, 0)
        } else {
            if m_usec < 0 || m_usec >= 1_000_000 {
                return None;
            }
            (m_sec, m_usec * 1000)
        };
        (fa, fm)
    };
    let mut d = [0u8; 32];
    put_le_i64(&mut d, 0, a_out.0);
    put_le_i64(&mut d, 8, a_out.1);
    put_le_i64(&mut d, 16, m_out.0);
    put_le_i64(&mut d, 24, m_out.1);
    Some(d)
}

/// Milliseconds (as poll/select pass them) to a timespec. Negative ms is
/// the infinite-wait marker: callers pass it to ppoll/pselect as NULL
/// instead of converting.
pub fn ms_to_timespec(ms: i64) -> [u8; TIMESPEC_SIZE] {
    let mut d = [0u8; TIMESPEC_SIZE];
    put_le_i64(&mut d, 0, ms / 1000);
    put_le_i64(&mut d, 8, (ms % 1000) * 1_000_000);
    d
}
