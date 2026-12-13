use core::ffi::CStr;

// Linux syscall numbers; the arm64 table and the x86_64 table (the values
// the kernel's linux_abi layer expects from Intel user space).
#[cfg(target_arch = "aarch64")]
pub const SYS_READ: u64 = 63;
#[cfg(target_arch = "aarch64")]
pub const SYS_WRITE: u64 = 64;
#[cfg(target_arch = "aarch64")]
pub const SYS_OPENAT: u64 = 56;
#[cfg(target_arch = "aarch64")]
pub const SYS_CLOSE: u64 = 57;
#[cfg(target_arch = "aarch64")]
pub const SYS_LSEEK: u64 = 62;
#[cfg(target_arch = "aarch64")]
pub const SYS_PREAD64: u64 = 67;
#[cfg(target_arch = "aarch64")]
pub const SYS_PWRITE64: u64 = 68;
#[cfg(target_arch = "aarch64")]
pub const SYS_GETDENTS64: u64 = 61;
#[cfg(target_arch = "aarch64")]
pub const SYS_FSTAT: u64 = 80;
#[cfg(target_arch = "aarch64")]
pub const SYS_NEWFSTATAT: u64 = 79;
#[cfg(target_arch = "aarch64")]
pub const SYS_FTRUNCATE: u64 = 46;
#[cfg(target_arch = "aarch64")]
pub const SYS_FSYNC: u64 = 82;
#[cfg(target_arch = "aarch64")]
pub const SYS_MKDIRAT: u64 = 34;
#[cfg(target_arch = "aarch64")]
pub const SYS_UNLINKAT: u64 = 35;
#[cfg(target_arch = "aarch64")]
pub const SYS_RENAMEAT: u64 = 38;
#[cfg(target_arch = "aarch64")]
pub const SYS_NANOSLEEP: u64 = 101;
#[cfg(target_arch = "aarch64")]
pub const SYS_CLOCK_GETTIME: u64 = 113;
#[cfg(target_arch = "aarch64")]
pub const SYS_PPOLL: u64 = 73;
#[cfg(target_arch = "aarch64")]
pub const SYS_IOCTL: u64 = 29;
#[cfg(target_arch = "aarch64")]
pub const SYS_EXIT: u64 = 93;
#[cfg(target_arch = "aarch64")]
pub const SYS_GETCWD: u64 = 17;
#[cfg(target_arch = "aarch64")]
pub const SYS_FACCESSAT: u64 = 48;
#[cfg(target_arch = "x86_64")]
pub const SYS_READ: u64 = 0;
#[cfg(target_arch = "x86_64")]
pub const SYS_WRITE: u64 = 1;
#[cfg(target_arch = "x86_64")]
pub const SYS_OPENAT: u64 = 257;
#[cfg(target_arch = "x86_64")]
pub const SYS_CLOSE: u64 = 3;
#[cfg(target_arch = "x86_64")]
pub const SYS_LSEEK: u64 = 8;
#[cfg(target_arch = "x86_64")]
pub const SYS_PREAD64: u64 = 17;
#[cfg(target_arch = "x86_64")]
pub const SYS_PWRITE64: u64 = 18;
#[cfg(target_arch = "x86_64")]
pub const SYS_GETDENTS64: u64 = 217;
#[cfg(target_arch = "x86_64")]
pub const SYS_FSTAT: u64 = 5;
#[cfg(target_arch = "x86_64")]
pub const SYS_NEWFSTATAT: u64 = 262;
#[cfg(target_arch = "x86_64")]
pub const SYS_FTRUNCATE: u64 = 77;
#[cfg(target_arch = "x86_64")]
pub const SYS_FSYNC: u64 = 74;
#[cfg(target_arch = "x86_64")]
pub const SYS_MKDIRAT: u64 = 258;
#[cfg(target_arch = "x86_64")]
pub const SYS_UNLINKAT: u64 = 263;
#[cfg(target_arch = "x86_64")]
pub const SYS_RENAMEAT: u64 = 264;
#[cfg(target_arch = "x86_64")]
pub const SYS_NANOSLEEP: u64 = 35;
#[cfg(target_arch = "x86_64")]
pub const SYS_CLOCK_GETTIME: u64 = 228;
#[cfg(target_arch = "x86_64")]
pub const SYS_PPOLL: u64 = 271;
#[cfg(target_arch = "x86_64")]
pub const SYS_IOCTL: u64 = 16;
#[cfg(target_arch = "x86_64")]
pub const SYS_EXIT: u64 = 60;
#[cfg(target_arch = "x86_64")]
pub const SYS_GETCWD: u64 = 79;
#[cfg(target_arch = "x86_64")]
pub const SYS_FACCESSAT: u64 = 269;
// Private to Bramble, and deliberately the same number on both arches.
pub const SYS_BRAMBLE_RUN: u64 = 1024;

pub const AT_FDCWD: i64 = -100;
pub const AT_REMOVEDIR: u64 = 0x200;

pub const O_RDONLY: u64 = 0;
pub const O_WRONLY: u64 = 1;
pub const O_RDWR: u64 = 2;
pub const O_CREAT: u64 = 0o100;
pub const O_TRUNC: u64 = 0o1000;
pub const O_APPEND: u64 = 0o2000;
#[cfg(target_arch = "aarch64")]
pub const O_DIRECTORY: u64 = 0o40000;
#[cfg(target_arch = "x86_64")]
pub const O_DIRECTORY: u64 = 0x10000;

pub const SEEK_SET: i64 = 0;
pub const SEEK_CUR: i64 = 1;
pub const SEEK_END: i64 = 2;

pub const POLLIN: i16 = 1;
pub const POLLOUT: i16 = 4;

pub const CLOCK_REALTIME: u64 = 0;
pub const CLOCK_MONOTONIC: u64 = 1;

pub const ENOENT: i64 = -2;
pub const EINTR: i64 = -4;
pub const EIO: i64 = -5;
pub const EBADF: i64 = -9;
pub const EAGAIN: i64 = -11;
pub const ENOMEM: i64 = -12;
pub const EACCES: i64 = -13;
pub const EFAULT: i64 = -14;
pub const EEXIST: i64 = -17;
pub const EXDEV: i64 = -18;
pub const ENOTDIR: i64 = -20;
pub const EISDIR: i64 = -21;
pub const EINVAL: i64 = -22;
pub const ENFILE: i64 = -23;
pub const EMFILE: i64 = -24;
pub const ENOTTY: i64 = -25;
pub const EFBIG: i64 = -27;
pub const ENOSPC: i64 = -28;
pub const EPIPE: i64 = -32;
pub const ERANGE: i64 = -34;
pub const ENOSYS: i64 = -38;
pub const ENOTEMPTY: i64 = -39;
pub const ETIMEDOUT: i64 = -110;

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct Timespec {
    pub tv_sec: i64,
    pub tv_nsec: i64,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct PollFd {
    pub fd: i32,
    pub events: i16,
    pub revents: i16,
}

/// One raw syscall, four arguments. On arm64 the number goes in x8, the
/// arguments in x0-x3, result in x0; on x86_64 the number goes in rax, the
/// arguments in rdi, rsi, rdx, r10, result in rax (rcx/r11 clobbered).
#[cfg(target_arch = "aarch64")]
#[inline(always)]
pub fn syscall(n: u64, a0: u64, a1: u64, a2: u64, a3: u64) -> i64 {
    let r: i64;
    unsafe {
        core::arch::asm!(
            "svc #0",
            inlateout("x0") a0 => r,
            in("x1") a1,
            in("x2") a2,
            in("x3") a3,
            in("x8") n,
            options(nostack)
        )
    };
    r
}

#[cfg(target_arch = "x86_64")]
#[inline(always)]
pub fn syscall(n: u64, a0: u64, a1: u64, a2: u64, a3: u64) -> i64 {
    let r: i64;
    unsafe {
        core::arch::asm!(
            "syscall",
            inlateout("rax") n => r,
            in("rdi") a0,
            in("rsi") a1,
            in("rdx") a2,
            in("r10") a3,
            out("rcx") _,
            out("r11") _,
            options(nostack)
        )
    };
    r
}

/// One raw syscall, six arguments (same convention as `syscall`).
#[cfg(target_arch = "aarch64")]
#[inline(always)]
pub fn syscall6(n: u64, a0: u64, a1: u64, a2: u64, a3: u64, a4: u64, a5: u64) -> i64 {
    let r: i64;
    unsafe {
        core::arch::asm!(
            "svc #0",
            inlateout("x0") a0 => r,
            in("x1") a1,
            in("x2") a2,
            in("x3") a3,
            in("x4") a4,
            in("x5") a5,
            in("x8") n,
            options(nostack)
        )
    };
    r
}

#[cfg(target_arch = "x86_64")]
#[inline(always)]
pub fn syscall6(n: u64, a0: u64, a1: u64, a2: u64, a3: u64, a4: u64, a5: u64) -> i64 {
    let r: i64;
    unsafe {
        core::arch::asm!(
            "syscall",
            inlateout("rax") n => r,
            in("rdi") a0,
            in("rsi") a1,
            in("rdx") a2,
            in("r10") a3,
            in("r8") a4,
            in("r9") a5,
            out("rcx") _,
            out("r11") _,
            options(nostack)
        )
    };
    r
}

pub fn write(fd: i32, buf: &[u8]) -> i64 {
    syscall(SYS_WRITE, fd as u64, buf.as_ptr() as u64, buf.len() as u64, 0)
}

pub fn write_all(fd: i32, mut data: &[u8]) -> bool {
    while !data.is_empty() {
        let n = write(fd, data);
        if n <= 0 {
            return false;
        }
        data = &data[(n as usize).min(data.len())..];
    }
    true
}

pub fn read(fd: i32, buf: &mut [u8]) -> i64 {
    syscall(SYS_READ, fd as u64, buf.as_mut_ptr() as u64, buf.len() as u64, 0)
}

pub fn read_timeout(fd: i32, buf: &mut [u8], timeout_us: u64) -> i64 {
    let mut poll = [PollFd { fd, events: POLLIN, revents: 0 }];
    let spec = Timespec { tv_sec: (timeout_us / 1_000_000) as i64, tv_nsec: (timeout_us % 1_000_000 * 1000) as i64 };
    let ready = syscall6(SYS_PPOLL, poll.as_mut_ptr() as u64, 1, &spec as *const Timespec as u64, 0, 0, 0);
    if ready < 0 {
        return ready;
    }
    if ready == 0 {
        return 0;
    }
    read(fd, buf)
}

pub fn open(path: &CStr, flags: u64) -> i64 {
    syscall(SYS_OPENAT, AT_FDCWD as u64, path.as_ptr() as u64, flags, 0)
}

pub fn close(fd: i32) -> i64 {
    syscall(SYS_CLOSE, fd as u64, 0, 0, 0)
}

pub fn lseek(fd: i32, offset: i64, whence: i64) -> i64 {
    syscall(SYS_LSEEK, fd as u64, offset as u64, whence as u64, 0)
}

pub fn pread(fd: i32, buf: &mut [u8], offset: u64) -> i64 {
    syscall(SYS_PREAD64, fd as u64, buf.as_mut_ptr() as u64, buf.len() as u64, offset)
}

pub fn pwrite(fd: i32, buf: &[u8], offset: u64) -> i64 {
    syscall(SYS_PWRITE64, fd as u64, buf.as_ptr() as u64, buf.len() as u64, offset)
}

pub fn getdents(fd: i32, buf: &mut [u8]) -> i64 {
    syscall(SYS_GETDENTS64, fd as u64, buf.as_mut_ptr() as u64, buf.len() as u64, 0)
}

pub fn fstat(fd: i32, buf: &mut [u8]) -> i64 {
    syscall(SYS_FSTAT, fd as u64, buf.as_mut_ptr() as u64, 0, 0)
}

pub fn stat(path: &CStr, buf: &mut [u8]) -> i64 {
    syscall(SYS_NEWFSTATAT, AT_FDCWD as u64, path.as_ptr() as u64, buf.as_mut_ptr() as u64, 0)
}

pub fn ftruncate(fd: i32, len: u64) -> i64 {
    syscall(SYS_FTRUNCATE, fd as u64, len, 0, 0)
}

pub fn fsync(fd: i32) -> i64 {
    syscall(SYS_FSYNC, fd as u64, 0, 0, 0)
}

pub fn unlink(path: &CStr) -> i64 {
    syscall(SYS_UNLINKAT, AT_FDCWD as u64, path.as_ptr() as u64, 0, 0)
}

pub fn rename(from: &CStr, to: &CStr) -> i64 {
    syscall(SYS_RENAMEAT, AT_FDCWD as u64, from.as_ptr() as u64, AT_FDCWD as u64, to.as_ptr() as u64)
}

pub fn ioctl(fd: i32, request: u64, arg: u64) -> i64 {
    syscall(SYS_IOCTL, fd as u64, request, arg, 0)
}

pub fn clock_gettime(id: u64) -> Timespec {
    let mut ts = Timespec::default();
    syscall(SYS_CLOCK_GETTIME, id, &mut ts as *mut Timespec as u64, 0, 0);
    ts
}

pub fn now_seconds() -> u64 {
    clock_gettime(CLOCK_REALTIME).tv_sec.max(0) as u64
}

pub fn monotonic_us() -> u64 {
    let ts = clock_gettime(CLOCK_MONOTONIC);
    (ts.tv_sec as u64).saturating_mul(1_000_000) + (ts.tv_nsec as u64 / 1000)
}

pub fn sleep_us(us: u64) {
    let req = Timespec { tv_sec: (us / 1_000_000) as i64, tv_nsec: (us % 1_000_000 * 1000) as i64 };
    syscall(SYS_NANOSLEEP, &req as *const Timespec as u64, 0, 0, 0);
}

pub fn exit(code: i32) -> ! {
    syscall(SYS_EXIT, code as u64, 0, 0, 0);
    loop {
        core::hint::spin_loop();
    }
}

pub fn run_command(line: &str, cap: usize) -> Result<(i32, alloc::vec::Vec<u8>), i64> {
    let mut out = alloc::vec![0u8; cap];
    let mut status = 0i32;
    let n = syscall6(SYS_BRAMBLE_RUN, line.as_ptr() as u64, line.len() as u64, out.as_mut_ptr() as u64, cap as u64, &mut status as *mut i32 as u64, 0);
    if n < 0 {
        return Err(n);
    }
    out.truncate((n as usize).min(cap));
    Ok((status, out))
}
