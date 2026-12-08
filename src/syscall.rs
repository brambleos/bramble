use crate::{clock, timer};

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
pub const ENOSYS: i64 = -38;

pub const UTSNAME: u64 = 390;
pub const SYSINFO: u64 = 112;
const SYSNAME: &str = "Bramble";
const NODENAME: &str = "bramble";
const MACHINE: &str = "aarch64";
const RELEASE: &str = "6.6.0-bramble";
const VERSION: &str = "#1 SMP PREEMPT";
const DOMAIN: &str = "";
const RLIMIT_STACK: u64 = 3;

pub const TIMESPEC: u64 = 16;
const CLOCK_REALTIME: u64 = 0;
const CLOCK_MONOTONIC: u64 = 1;
const NANOS: u64 = 1_000_000_000;

#[derive(Clone, Copy)]
pub enum Call {
    Write,
    Exit,
    Nanosleep,
    ClockGettime,
    SetTidAddress,
    GetTid,
    GetPid,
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
}

const CALLS: [(u64, Call); 96] = [
    (64, Call::Write),
    (93, Call::Exit),
    (94, Call::ExitGroup),
    (96, Call::SetTidAddress),
    (99, Call::SetRobustList),
    (101, Call::Nanosleep),
    (113, Call::ClockGettime),
    (115, Call::ClockNanosleep),
    (123, Call::SchedGetaffinity),
    (124, Call::SchedYield),
    (132, Call::Sigaltstack),
    (134, Call::RtSigaction),
    (135, Call::RtSigprocmask),
    (160, Call::Uname),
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
    (291, Call::Statx),
];

pub fn fixed_string(out: &mut [u8], text: &str) {
    out.fill(0);
    let n = text.len().min(out.len() - 1);
    out[..n].copy_from_slice(&text.as_bytes()[..n]);
}

pub fn utsname() -> [u8; UTSNAME as usize] {
    let mut out = [0; UTSNAME as usize];
    for (i, text) in [SYSNAME, NODENAME, RELEASE, VERSION, MACHINE, DOMAIN].iter().enumerate() {
        fixed_string(&mut out[i * 65..(i + 1) * 65], text);
    }
    out
}

pub fn sysinfo(free_ram: u64, total_ram: u64, procs: u16) -> [u8; SYSINFO as usize] {
    let mut out = [0; SYSINFO as usize];
    out[..8].copy_from_slice(&(clock::now() as i64).to_le_bytes());
    let unit = (total_ram >> 10) as u32;
    let free = (free_ram >> 10) as u32;
    for at in [16, 24, 32] {
        out[at..at + 4].copy_from_slice(&unit.to_le_bytes());
        out[at + 4..at + 8].copy_from_slice(&free.to_le_bytes());
    }
    out[80..82].copy_from_slice(&procs.to_le_bytes());
    out[88..].copy_from_slice(&(1u32).to_le_bytes());
    out
}

pub fn rlimit_stack(size: u64) -> [u8; 16] {
    let mut out = [0; 16];
    out[..8].copy_from_slice(&size.to_le_bytes());
    out[8..].copy_from_slice(&size.to_le_bytes());
    out
}

pub fn getrandom(buf: &mut [u8]) {
    let mut hash = crate::sha512::Sha512::new();
    hash.update(&timer::now().to_le_bytes());
    hash.update(&(buf.as_ptr() as u64).to_le_bytes());
    hash.update(&(buf.len() as u64).to_le_bytes());
    hash.update(&crate::net::random().to_le_bytes());
    let seed = hash.finish();
    let mut x = u64::from_le_bytes(seed[..8].try_into().unwrap()) | 1;
    for chunk in buf.chunks_mut(8) {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        let bytes = x.to_le_bytes();
        chunk.copy_from_slice(&bytes[..chunk.len()]);
    }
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

pub fn clock(id: u64) -> Option<[u8; TIMESPEC as usize]> {
    let base = match id {
        CLOCK_REALTIME => clock::offset(),
        CLOCK_MONOTONIC => 0,
        _ => return None,
    };
    let (ticks, freq) = (timer::now(), timer::freq().max(1));
    let nsec = (ticks % freq) as u128 * NANOS as u128 / freq as u128;
    let mut out = [0; TIMESPEC as usize];
    out[..8].copy_from_slice(&(base + ticks / freq).to_le_bytes());
    out[8..].copy_from_slice(&(nsec as u64).to_le_bytes());
    Some(out)
}
