use alloc::string::String;
use alloc::vec::Vec;

use crate::sync::SpinLock;
use crate::timer;

pub const EPERM: i64 = -1;
pub const EBADF: i64 = -9;
pub const ENOMEM: i64 = -12;
pub const EACCES: i64 = -13;
pub const EEXIST: i64 = -17;
pub const EFAULT: i64 = -14;
pub const EINVAL: i64 = -22;
pub const EMFILE: i64 = -24;
pub const ENOENT: i64 = -2;
pub const EINTR: i64 = -4;
pub const EIO: i64 = -5;
pub const EAGAIN: i64 = -11;
pub const EBUSY: i64 = -16;
pub const ENODEV: i64 = -19;
pub const ENOSPC: i64 = -28;
pub const ERANGE: i64 = -34;
pub const ENOTEMPTY: i64 = -39;
pub const EXDEV: i64 = -18;
pub const EISDIR: i64 = -21;
pub const ENOTDIR: i64 = -20;
pub const EFBIG: i64 = -27;
pub const EPIPE: i64 = -32;
pub const ESPIPE: i64 = -29;
pub const ECHILD: i64 = -10;
pub const ESRCH: i64 = -3;
pub const ELOOP: i64 = -40;
pub const ENOTTY: i64 = -25;
pub const ETIMEDOUT: i64 = -110;
pub const EMSGSIZE: i64 = -90;
pub const ENOSYS: i64 = -38;
pub const EOPNOTSUPP: i64 = -95;

pub const UTSNAME: u64 = 390;
pub const SYSINFO: u64 = 112;
const SYSNAME: &str = "Bramble";
const NODENAME: &str = "bramble";
const MACHINE: &str = if cfg!(feature = "wyse") { "x86_64" } else { "aarch64" };
const RELEASE: &str = "6.6.0-bramble";
const VERSION: &str = "#1 SMP PREEMPT";
const DOMAIN: &str = "";
const RLIMIT_STACK: u64 = 3;

pub const TIMESPEC: u64 = 16;
const CLOCK_REALTIME: u64 = 0;
const CLOCK_MONOTONIC: u64 = 1;
const CLOCK_MONOTONIC_RAW: u64 = 4;
const CLOCK_REALTIME_COARSE: u64 = 5;
const CLOCK_MONOTONIC_COARSE: u64 = 6;
const CLOCK_BOOTTIME: u64 = 7;
const NANOS: u64 = 1_000_000_000;

#[derive(Clone, Copy)]
pub enum Call {
    Write,
    Exit,
    Nanosleep,
    ClockGettime,
    ClockGetres,
    Eventfd2,
    TimerfdCreate,
    Signalfd4,
    TimerfdSettime,
    TimerfdGettime,
    EpollCreate1,
    EpollCtl,
    EpollPwait,
    EpollPwait2,
    SetTidAddress,
    GetTid,
    GetPid,
    Getrusage,
    GetPpid,
    GetUid,
    GetEuid,
    GetGid,
    GetEgid,
    Uname,
    Umask,
    Prctl,
    Getrandom,
    BrambleRun,
    SchedYield,
    SchedGetaffinity,
    Prlimit64,
    Sysinfo,
    RtSigaction,
    RtSigprocmask,
    Sigaltstack,
    SetRobustList,
    GetRobustList,
    Brk,
    Munmap,
    Mremap,
    Mmap,
    Mprotect,
    Madvise,
    Read,
    Readv,
    Writev,
    Close,
    Dup,
    Dup3,
    Fcntl,
    Ppoll,
    Ioctl,
    Futex,
    ClockNanosleep,
    Openat,
    Pread64,
    Pwrite64,
    Lseek,
    Fstat,
    Newfstatat,
    Statx,
    Xattr,
    Getdents64,
    Mkdirat,
    Unlinkat,
    Renameat,
    Renameat2,
    Getcwd,
    Chdir,
    Fchdir,
    Faccessat,
    Fchmod,
    Fchmodat,
    Fchown,
    Fchownat,
    Readlinkat,
    Utimensat,
    Statfs,
    Fstatfs,
    ExitGroup,
    Socket,
    Socketpair,
    Bind,
    Listen,
    Accept,
    Connect,
    Getsockname,
    Getpeername,
    Sendto,
    Recvfrom,
    Setsockopt,
    Getsockopt,
    Shutdown,
    Sendmsg,
    Recvmsg,
    Accept4,
    Pselect6,
    Setregid,
    Setgid,
    Setreuid,
    Setuid,
    Setresuid,
    Getresuid,
    Setresgid,
    Getresgid,
    Setfsuid,
    Setfsgid,
    Getgroups,
    Setgroups,
    Clone,
    Execve,
    Wait4,
    Kill,
    Tkill,
    Tgkill,
    Pipe2,
    Setpgid,
    Getpgid,
    Getsid,
    Setsid,
    RtSigreturn,
    Symlinkat,
    Linkat,
    Ftruncate,
    Fsync,
    Setitimer,
    Getitimer,
    TimerCreate,
    TimerSettime,
    TimerGettime,
    TimerGetoverrun,
    TimerDelete,
    Setpriority,
    Getpriority,
    Mknodat,
    RtSigtimedwait,
    RtSigpending,
    Fadvise64,
    CopyFileRange,
    InotifyInit1,
    InotifyAddWatch,
    InotifyRmWatch,
    Truncate,
    Fallocate,
    Preadv,
    Pwritev,
    Preadv2,
    Pwritev2,
    Sendfile,
    Splice,
    Tee,
    Vmsplice,
    Flock,
    Mount,
    Umount2,
    Chroot,
    Sethostname,
    Setdomainname,
    Reboot,
    Settimeofday,
    ClockSettime,
    Adjtimex,
    ClockAdjtime,
    MqOpen,
    MqUnlink,
    MqTimedsend,
    MqTimedreceive,
    MqNotify,
    MqGetsetattr,
    Getcpu,
    SchedSetparam,
    SchedSetscheduler,
    SchedGetscheduler,
    SchedGetparam,
    SchedGetPriorityMax,
    SchedGetPriorityMin,
    SchedRrGetInterval,
    Mlock,
    Munlock,
    Mlockall,
    Munlockall,
    Mlock2,
    Personality,
    Capget,
    Capset,
    RestartSyscall,
    Ptrace,
    ProcessVmReadv,
    ProcessVmWritev,
    BrambleOpenApp,
    Sound(u64),
    WinServer(u64),
    Hat,
    MemfdCreate,
    Msync,
    Shmget,
    Shmctl,
    Shmat,
    Shmdt,
    Semget,
    Semctl,
    Semtimedop,
    Msgget,
    Msgctl,
    Msgrcv,
    Msgsnd,
    Semop,
    SchedSetaffinity,
    Membarrier,
    Rseq,
    Clone3,
    Getrlimit,
    Setrlimit,
    Fdatasync,
    Sync,
    Syncfs,
    SyncFileRange,
    RtSigsuspend,
    Waitid,
    Times,
    CloseRange,
    Swapon,
    Swapoff,
    /// `pidfd_open(pid, flags)` and `pidfd_send_signal(pidfd, sig, info, flags)`:
    /// a process as a descriptor, so that a reference to one cannot be tricked
    /// by the number coming round to a later process. See `shell/pidfd.rs`.
    PidfdOpen,
    PidfdSendSignal,
    SchedSetattr,
    SchedGetattr,
    IoUring,
    Compat(u64),
    Seccomp,
}

const CALLS: [(u64, Call); 262] = [
    (64, Call::Write),
    (93, Call::Exit),
    (94, Call::ExitGroup),
    (96, Call::SetTidAddress),
    (99, Call::SetRobustList),
    (100, Call::GetRobustList),
    (101, Call::Nanosleep),
    (113, Call::ClockGettime),
    (114, Call::ClockGetres),
    (19, Call::Eventfd2),
    (85, Call::TimerfdCreate),
    (74, Call::Signalfd4),
    (86, Call::TimerfdSettime),
    (87, Call::TimerfdGettime),
    (20, Call::EpollCreate1),
    (21, Call::EpollCtl),
    (22, Call::EpollPwait),
    (441, Call::EpollPwait2),
    (115, Call::ClockNanosleep),
    (123, Call::SchedGetaffinity),
    (124, Call::SchedYield),
    (132, Call::Sigaltstack),
    (134, Call::RtSigaction),
    (135, Call::RtSigprocmask),
    (160, Call::Uname),
    (165, Call::Getrusage),
    (166, Call::Umask),
    (167, Call::Prctl),
    (172, Call::GetPid),
    (173, Call::GetPpid),
    (174, Call::GetUid),
    (175, Call::GetEuid),
    (176, Call::GetGid),
    (177, Call::GetEgid),
    (178, Call::GetTid),
    (179, Call::Sysinfo),
    (17, Call::Getcwd),
    (23, Call::Dup),
    (24, Call::Dup3),
    (25, Call::Fcntl),
    (29, Call::Ioctl),
    (34, Call::Mkdirat),
    (35, Call::Unlinkat),
    (38, Call::Renameat),
    (46, Call::Ftruncate),
    (48, Call::Faccessat),
    (49, Call::Chdir),
    (50, Call::Fchdir),
    (52, Call::Fchmod),
    (53, Call::Fchmodat),
    (54, Call::Fchownat),
    (55, Call::Fchown),
    (56, Call::Openat),
    (57, Call::Close),
    (61, Call::Getdents64),
    (62, Call::Lseek),
    (63, Call::Read),
    (65, Call::Readv),
    (67, Call::Pread64),
    (68, Call::Pwrite64),
    (66, Call::Writev),
    (73, Call::Ppoll),
    (78, Call::Readlinkat),
    (5, Call::Xattr),
    (6, Call::Xattr),
    (7, Call::Xattr),
    (8, Call::Xattr),
    (9, Call::Xattr),
    (10, Call::Xattr),
    (11, Call::Xattr),
    (12, Call::Xattr),
    (13, Call::Xattr),
    (14, Call::Xattr),
    (15, Call::Xattr),
    (16, Call::Xattr),
    (88, Call::Utimensat),
    (43, Call::Statfs),
    (44, Call::Fstatfs),
    (198, Call::Socket),
    (199, Call::Socketpair),
    (200, Call::Bind),
    (201, Call::Listen),
    (202, Call::Accept),
    (203, Call::Connect),
    (204, Call::Getsockname),
    (205, Call::Getpeername),
    (206, Call::Sendto),
    (207, Call::Recvfrom),
    (208, Call::Setsockopt),
    (209, Call::Getsockopt),
    (210, Call::Shutdown),
    (211, Call::Sendmsg),
    (212, Call::Recvmsg),
    (242, Call::Accept4),
    (72, Call::Pselect6),
    (143, Call::Setregid),
    (144, Call::Setgid),
    (145, Call::Setreuid),
    (146, Call::Setuid),
    (147, Call::Setresuid),
    (148, Call::Getresuid),
    (149, Call::Setresgid),
    (150, Call::Getresgid),
    (151, Call::Setfsuid),
    (152, Call::Setfsgid),
    (158, Call::Getgroups),
    (159, Call::Setgroups),
    (220, Call::Clone),
    (221, Call::Execve),
    (260, Call::Wait4),
    (129, Call::Kill),
    (130, Call::Tkill),
    (131, Call::Tgkill),
    (59, Call::Pipe2),
    (154, Call::Setpgid),
    (155, Call::Getpgid),
    (156, Call::Getsid),
    (157, Call::Setsid),
    (139, Call::RtSigreturn),
    (36, Call::Symlinkat),
    (37, Call::Linkat),
    (79, Call::Newfstatat),
    (80, Call::Fstat),
    (82, Call::Fsync),
    (98, Call::Futex),
    (214, Call::Brk),
    (215, Call::Munmap),
    (216, Call::Mremap),
    (222, Call::Mmap),
    (226, Call::Mprotect),
    (233, Call::Madvise),
    (261, Call::Prlimit64),
    (276, Call::Renameat2),
    (278, Call::Getrandom),
    (1024, Call::BrambleRun),
    (1042, Call::Sound(1042)),
    (1043, Call::Sound(1043)),
    (1044, Call::Sound(1044)),
    (1045, Call::Sound(1045)),
    (1046, Call::Sound(1046)),
    (1060, Call::Hat),
    (291, Call::Statx),
    (103, Call::Setitimer),
    (107, Call::TimerCreate),
    (108, Call::TimerGettime),
    (109, Call::TimerGetoverrun),
    (110, Call::TimerSettime),
    (111, Call::TimerDelete),
    (102, Call::Getitimer),
    (140, Call::Setpriority),
    (141, Call::Getpriority),
    (33, Call::Mknodat),
    (137, Call::RtSigtimedwait),
    (136, Call::RtSigpending),
    (223, Call::Fadvise64),
    (285, Call::CopyFileRange),
    (26, Call::InotifyInit1),
    (27, Call::InotifyAddWatch),
    (28, Call::InotifyRmWatch),
    (45, Call::Truncate),
    (47, Call::Fallocate),
    (69, Call::Preadv),
    (70, Call::Pwritev),
    (286, Call::Preadv2),
    (287, Call::Pwritev2),
    (71, Call::Sendfile),
    (76, Call::Splice),
    (77, Call::Tee),
    (75, Call::Vmsplice),
    (32, Call::Flock),
    (439, Call::Faccessat),
    (279, Call::MemfdCreate),
    (227, Call::Msync),
    (194, Call::Shmget),
    (195, Call::Shmctl),
    (196, Call::Shmat),
    (197, Call::Shmdt),
    (186, Call::Msgget),
    (187, Call::Msgctl),
    (188, Call::Msgrcv),
    (189, Call::Msgsnd),
    (190, Call::Semget),
    (191, Call::Semctl),
    (192, Call::Semtimedop),
    (193, Call::Semop),
    (122, Call::SchedSetaffinity),
    (283, Call::Membarrier),
    (293, Call::Rseq),
    (435, Call::Clone3),
    (163, Call::Getrlimit),
    (164, Call::Setrlimit),
    (83, Call::Fdatasync),
    (81, Call::Sync),
    (267, Call::Syncfs),
    (84, Call::SyncFileRange),
    (133, Call::RtSigsuspend),
    (95, Call::Waitid),
    (153, Call::Times),
    (436, Call::CloseRange),
    (40, Call::Mount),
    (39, Call::Umount2),
    (51, Call::Chroot),
    (161, Call::Sethostname),
    (162, Call::Setdomainname),
    (142, Call::Reboot),
    (170, Call::Settimeofday),
    (112, Call::ClockSettime),
    (171, Call::Adjtimex),
    (266, Call::ClockAdjtime),
    (180, Call::MqOpen),
    (181, Call::MqUnlink),
    (182, Call::MqTimedsend),
    (183, Call::MqTimedreceive),
    (184, Call::MqNotify),
    (185, Call::MqGetsetattr),
    (168, Call::Getcpu),
    (118, Call::SchedSetparam),
    (119, Call::SchedSetscheduler),
    (120, Call::SchedGetscheduler),
    (121, Call::SchedGetparam),
    (125, Call::SchedGetPriorityMax),
    (126, Call::SchedGetPriorityMin),
    (127, Call::SchedRrGetInterval),
    (228, Call::Mlock),
    (229, Call::Munlock),
    (230, Call::Mlockall),
    (231, Call::Munlockall),
    (284, Call::Mlock2),
    (92, Call::Personality),
    (90, Call::Capget),
    (91, Call::Capset),
    (128, Call::RestartSyscall),
    (117, Call::Ptrace),
    (270, Call::ProcessVmReadv),
    (271, Call::ProcessVmWritev),
    (424, Call::PidfdSendSignal),
    (434, Call::PidfdOpen),
    (1049, Call::BrambleOpenApp),
    (224, Call::Swapon),
    (225, Call::Swapoff),
    (1050, Call::WinServer(1050)),
    (1051, Call::WinServer(1051)),
    (1052, Call::WinServer(1052)),
    (1053, Call::WinServer(1053)),
    (1054, Call::WinServer(1054)),
    (1055, Call::WinServer(1055)),
    (1056, Call::WinServer(1056)),
    (1057, Call::WinServer(1057)),
    (274, Call::SchedSetattr),
    (275, Call::SchedGetattr),
    (425, Call::IoUring),
    (426, Call::IoUring),
    (427, Call::IoUring),
    (169, Call::Compat(169)),
    (138, Call::Compat(138)),
    (213, Call::Compat(213)),
    (30, Call::Compat(30)),
    (31, Call::Compat(31)),
    (452, Call::Compat(452)),
    (269, Call::Compat(269)),
    (243, Call::Compat(243)),
    (277, Call::Seccomp),
];

pub fn fixed_string(out: &mut [u8], text: &str) {
    out.fill(0);
    let n = text.len().min(out.len() - 1);
    out[..n].copy_from_slice(&text.as_bytes()[..n]);
}

pub const NAME_MAX: usize = 64;

static NAMES: SpinLock<[Option<Vec<u8>>; 2]> = SpinLock::new([None, None]);

fn name_bytes(which: usize) -> Vec<u8> {
    NAMES.lock()[which].clone().unwrap_or_else(|| Vec::from([NODENAME, DOMAIN][which].as_bytes()))
}

pub fn hostname() -> String {
    String::from_utf8_lossy(&name_bytes(0)).into_owned()
}

pub fn domainname() -> String {
    String::from_utf8_lossy(&name_bytes(1)).into_owned()
}

pub fn set_names(host: Option<&[u8]>, domain: Option<&[u8]>) {
    let mut names = NAMES.lock();
    for (slot, value) in names.iter_mut().zip([host, domain]) {
        if let Some(v) = value {
            *slot = Some(Vec::from(&v[..v.len().min(NAME_MAX)]));
        }
    }
}

pub fn utsname() -> [u8; UTSNAME as usize] {
    let mut out = [0; UTSNAME as usize];
    for (i, text) in [SYSNAME, NODENAME, RELEASE, VERSION, MACHINE, DOMAIN].iter().enumerate() {
        fixed_string(&mut out[i * 65..(i + 1) * 65], text);
    }
    for (field, which) in [(1, 0), (5, 1)] {
        let name = name_bytes(which);
        let slot = &mut out[field * 65..(field + 1) * 65];
        slot.fill(0);
        slot[..name.len().min(NAME_MAX)].copy_from_slice(&name[..name.len().min(NAME_MAX)]);
    }
    out
}

pub fn sysinfo(free_ram: u64, total_ram: u64, procs: u16) -> [u8; SYSINFO as usize] {
    let mut out = [0; SYSINFO as usize];
    out[..8].copy_from_slice(&(timer::ticks_to_us(timer::now()) / 1_000_000).to_le_bytes());
    out[32..40].copy_from_slice(&total_ram.to_le_bytes());
    out[40..48].copy_from_slice(&free_ram.to_le_bytes());
    let (swap_total, swap_free) = crate::swap::totals();
    out[64..72].copy_from_slice(&swap_total.to_le_bytes());
    out[72..80].copy_from_slice(&swap_free.to_le_bytes());
    out[80..82].copy_from_slice(&procs.to_le_bytes());
    out[104..108].copy_from_slice(&1u32.to_le_bytes());
    out
}

pub fn getrandom(buf: &mut [u8]) {
    crate::random::fill(buf);
}

pub fn is_stack_limit(resource: u64) -> bool {
    resource == RLIMIT_STACK
}

pub fn call(number: u64) -> Option<Call> {
    CALLS.iter().find(|c| c.0 == number).map(|c| c.1)
}

pub fn duration_us(timespec: &[u8]) -> Option<u64> {
    let sec = i64::from_le_bytes(timespec[..8].try_into().ok()?);
    let nsec = i64::from_le_bytes(timespec[8..16].try_into().ok()?);
    if sec < 0 || !(0..NANOS as i64).contains(&nsec) {
        return None;
    }
    Some((sec as u64).saturating_mul(1_000_000).saturating_add((nsec as u64).div_ceil(1000)))
}

pub fn resolution(id: u64) -> Option<[u8; TIMESPEC as usize]> {
    clock(id)?;
    let mut out = [0; TIMESPEC as usize];
    out[8..].copy_from_slice(&NANOS.div_ceil(timer::freq().max(1)).max(1).to_le_bytes());
    Some(out)
}

pub fn clock(id: u64) -> Option<[u8; TIMESPEC as usize]> {
    // One source for both paths a program can take: the trap answers from the
    // same counter and the same published base as the vDSO does, and the coarse
    // clocks are truncated the same way in both. Checked on the way through,
    // because a guest whose virtual counter moved is the one case where the page
    // can be quietly wrong and this is a path it still takes.
    crate::vdso::reconcile();
    let ns = match id {
        CLOCK_REALTIME | CLOCK_REALTIME_COARSE => crate::vdso::realtime_ns(),
        CLOCK_MONOTONIC | CLOCK_MONOTONIC_RAW | CLOCK_MONOTONIC_COARSE | CLOCK_BOOTTIME => crate::vdso::clock(id)?,
        _ => return None,
    };
    let ns = match id {
        CLOCK_REALTIME_COARSE | CLOCK_MONOTONIC_COARSE => ns & !crate::vdso::page::COARSE_MASK,
        _ => ns,
    };
    let mut out = [0; TIMESPEC as usize];
    out[..8].copy_from_slice(&(ns / NANOS).to_le_bytes());
    out[8..].copy_from_slice(&(ns % NANOS).to_le_bytes());
    Some(out)
}
