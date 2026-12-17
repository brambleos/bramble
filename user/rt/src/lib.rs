#![no_std]

use core::fmt;

pub const STDOUT: u64 = 1;
pub const STDERR: u64 = 2;
pub const EBADF: i64 = -9;
pub const EFAULT: i64 = -14;
pub const EINVAL: i64 = -22;
pub const ENOSYS: i64 = -38;
pub const ENOMEM: i64 = -12;
pub const EACCES: i64 = -13;
pub const EEXIST: i64 = -17;
pub const PROT_READ: u64 = 1;
pub const PROT_WRITE: u64 = 2;
pub const PROT_EXEC: u64 = 4;
pub const MAP_PRIVATE: u64 = 0x02;
pub const MAP_ANONYMOUS: u64 = 0x20;
pub const MAP_FIXED: u64 = 0x10;
pub const MAP_FIXED_NOREPLACE: u64 = 0x100000;
pub const MAP_NORESERVE: u64 = 0x4000;
pub const CLOCK_REALTIME: u64 = 0;
pub const CLOCK_MONOTONIC: u64 = 1;

// arm64 Linux syscall numbers.
#[cfg(target_arch = "aarch64")]
pub const SYS_WRITE: u64 = 64;
#[cfg(target_arch = "aarch64")]
pub const SYS_EXIT: u64 = 93;
#[cfg(target_arch = "aarch64")]
pub const SYS_EXIT_GROUP: u64 = 94;
#[cfg(target_arch = "aarch64")]
pub const SYS_NANOSLEEP: u64 = 101;
#[cfg(target_arch = "aarch64")]
pub const SYS_CLOCK_GETTIME: u64 = 113;
#[cfg(target_arch = "aarch64")]
pub const SYS_SET_TID_ADDRESS: u64 = 96;
#[cfg(target_arch = "aarch64")]
pub const SYS_SET_ROBUST_LIST: u64 = 99;
#[cfg(target_arch = "aarch64")]
pub const SYS_SCHED_GETAFFINITY: u64 = 123;
#[cfg(target_arch = "aarch64")]
pub const SYS_SCHED_YIELD: u64 = 124;
#[cfg(target_arch = "aarch64")]
pub const SYS_SIGALTSTACK: u64 = 132;
#[cfg(target_arch = "aarch64")]
pub const SYS_RT_SIGACTION: u64 = 134;
#[cfg(target_arch = "aarch64")]
pub const SYS_RT_SIGPROCMASK: u64 = 135;
#[cfg(target_arch = "aarch64")]
pub const SYS_UNAME: u64 = 160;
#[cfg(target_arch = "aarch64")]
pub const SYS_UMASK: u64 = 166;
#[cfg(target_arch = "aarch64")]
pub const SYS_PRCTL: u64 = 167;
#[cfg(target_arch = "aarch64")]
pub const SYS_GETPID: u64 = 172;
#[cfg(target_arch = "aarch64")]
pub const SYS_GETPPID: u64 = 173;
#[cfg(target_arch = "aarch64")]
pub const SYS_GETUID: u64 = 174;
#[cfg(target_arch = "aarch64")]
pub const SYS_GETEUID: u64 = 175;
#[cfg(target_arch = "aarch64")]
pub const SYS_GETGID: u64 = 176;
#[cfg(target_arch = "aarch64")]
pub const SYS_GETEGID: u64 = 177;
#[cfg(target_arch = "aarch64")]
pub const SYS_GETTID: u64 = 178;
#[cfg(target_arch = "aarch64")]
pub const SYS_SYSINFO: u64 = 179;
#[cfg(target_arch = "aarch64")]
pub const SYS_DUP: u64 = 23;
#[cfg(target_arch = "aarch64")]
pub const SYS_DUP3: u64 = 24;
#[cfg(target_arch = "aarch64")]
pub const SYS_FCNTL: u64 = 25;
#[cfg(target_arch = "aarch64")]
pub const SYS_IOCTL: u64 = 29;
#[cfg(target_arch = "aarch64")]
pub const SYS_CLOSE: u64 = 57;
#[cfg(target_arch = "aarch64")]
pub const SYS_READ: u64 = 63;
#[cfg(target_arch = "aarch64")]
pub const SYS_READV: u64 = 65;
#[cfg(target_arch = "aarch64")]
pub const SYS_WRITEV: u64 = 66;
#[cfg(target_arch = "aarch64")]
pub const SYS_PPOLL: u64 = 73;
#[cfg(target_arch = "aarch64")]
pub const SYS_FUTEX: u64 = 98;
#[cfg(target_arch = "aarch64")]
pub const SYS_BRK: u64 = 214;
#[cfg(target_arch = "aarch64")]
pub const SYS_MUNMAP: u64 = 215;
#[cfg(target_arch = "aarch64")]
pub const SYS_MREMAP: u64 = 216;
#[cfg(target_arch = "aarch64")]
pub const SYS_MMAP: u64 = 222;
#[cfg(target_arch = "aarch64")]
pub const SYS_MPROTECT: u64 = 226;
#[cfg(target_arch = "aarch64")]
pub const SYS_MADVISE: u64 = 233;
#[cfg(target_arch = "aarch64")]
pub const SYS_PRLIMIT64: u64 = 261;
#[cfg(target_arch = "aarch64")]
pub const SYS_GETRANDOM: u64 = 278;

// x86_64 Linux syscall numbers (the values the kernel's linux_abi layer
// expects from Intel user space).
#[cfg(target_arch = "x86_64")]
pub const SYS_WRITE: u64 = 1;
#[cfg(target_arch = "x86_64")]
pub const SYS_EXIT: u64 = 60;
#[cfg(target_arch = "x86_64")]
pub const SYS_EXIT_GROUP: u64 = 231;
#[cfg(target_arch = "x86_64")]
pub const SYS_NANOSLEEP: u64 = 35;
#[cfg(target_arch = "x86_64")]
pub const SYS_CLOCK_GETTIME: u64 = 228;
#[cfg(target_arch = "x86_64")]
pub const SYS_SET_TID_ADDRESS: u64 = 218;
#[cfg(target_arch = "x86_64")]
pub const SYS_SET_ROBUST_LIST: u64 = 273;
#[cfg(target_arch = "x86_64")]
pub const SYS_SCHED_GETAFFINITY: u64 = 204;
#[cfg(target_arch = "x86_64")]
pub const SYS_SCHED_YIELD: u64 = 24;
#[cfg(target_arch = "x86_64")]
pub const SYS_SIGALTSTACK: u64 = 131;
#[cfg(target_arch = "x86_64")]
pub const SYS_RT_SIGACTION: u64 = 13;
#[cfg(target_arch = "x86_64")]
pub const SYS_RT_SIGPROCMASK: u64 = 14;
#[cfg(target_arch = "x86_64")]
pub const SYS_UNAME: u64 = 63;
#[cfg(target_arch = "x86_64")]
pub const SYS_UMASK: u64 = 95;
#[cfg(target_arch = "x86_64")]
pub const SYS_PRCTL: u64 = 157;
#[cfg(target_arch = "x86_64")]
pub const SYS_GETPID: u64 = 39;
#[cfg(target_arch = "x86_64")]
pub const SYS_GETPPID: u64 = 110;
#[cfg(target_arch = "x86_64")]
pub const SYS_GETUID: u64 = 102;
#[cfg(target_arch = "x86_64")]
pub const SYS_GETEUID: u64 = 107;
#[cfg(target_arch = "x86_64")]
pub const SYS_GETGID: u64 = 104;
#[cfg(target_arch = "x86_64")]
pub const SYS_GETEGID: u64 = 108;
#[cfg(target_arch = "x86_64")]
pub const SYS_GETTID: u64 = 186;
#[cfg(target_arch = "x86_64")]
pub const SYS_SYSINFO: u64 = 99;
#[cfg(target_arch = "x86_64")]
pub const SYS_DUP: u64 = 32;
#[cfg(target_arch = "x86_64")]
pub const SYS_DUP3: u64 = 292;
#[cfg(target_arch = "x86_64")]
pub const SYS_FCNTL: u64 = 72;
#[cfg(target_arch = "x86_64")]
pub const SYS_IOCTL: u64 = 16;
#[cfg(target_arch = "x86_64")]
pub const SYS_CLOSE: u64 = 3;
#[cfg(target_arch = "x86_64")]
pub const SYS_READ: u64 = 0;
#[cfg(target_arch = "x86_64")]
pub const SYS_READV: u64 = 19;
#[cfg(target_arch = "x86_64")]
pub const SYS_WRITEV: u64 = 20;
#[cfg(target_arch = "x86_64")]
pub const SYS_PPOLL: u64 = 271;
#[cfg(target_arch = "x86_64")]
pub const SYS_FUTEX: u64 = 202;
#[cfg(target_arch = "x86_64")]
pub const SYS_BRK: u64 = 12;
#[cfg(target_arch = "x86_64")]
pub const SYS_MUNMAP: u64 = 11;
#[cfg(target_arch = "x86_64")]
pub const SYS_MREMAP: u64 = 25;
#[cfg(target_arch = "x86_64")]
pub const SYS_MMAP: u64 = 9;
#[cfg(target_arch = "x86_64")]
pub const SYS_MPROTECT: u64 = 10;
#[cfg(target_arch = "x86_64")]
pub const SYS_MADVISE: u64 = 28;
#[cfg(target_arch = "x86_64")]
pub const SYS_PRLIMIT64: u64 = 302;
#[cfg(target_arch = "x86_64")]
pub const SYS_GETRANDOM: u64 = 318;
// x86_64 arch_prctl, the per-thread FS-base register that the arm64 tpidr
// wrappers map onto (the kernel's ArchPrctl helper answers it).
#[cfg(target_arch = "x86_64")]
pub const SYS_ARCH_PRCTL: u64 = 158;

pub const AT_NULL: u64 = 0;
pub const AT_PHDR: u64 = 3;
pub const AT_PHENT: u64 = 4;
pub const AT_PHNUM: u64 = 5;
pub const AT_PAGESZ: u64 = 6;
pub const AT_BASE: u64 = 7;
pub const AT_FLAGS: u64 = 8;
pub const AT_ENTRY: u64 = 9;
pub const AT_UID: u64 = 11;
pub const AT_EUID: u64 = 12;
pub const AT_GID: u64 = 13;
pub const AT_EGID: u64 = 14;
pub const AT_PLATFORM: u64 = 15;
pub const AT_HWCAP: u64 = 16;
pub const AT_CLKTCK: u64 = 17;
pub const AT_SECURE: u64 = 23;
pub const AT_RANDOM: u64 = 25;
pub const AT_HWCAP2: u64 = 26;
pub const AT_EXECFN: u64 = 31;

/// One raw syscall, six arguments. On arm64 the number goes in x8, the
/// arguments in x0 through x5, and the result comes back in x0; on x86_64
/// the number goes in rax, the arguments in rdi, rsi, rdx, r10, r8, r9, and
/// the result comes back in rax, with rcx and r11 clobbered by the
/// instruction.
#[cfg(target_arch = "aarch64")]
pub fn syscall6(n: u64, a0: u64, a1: u64, a2: u64, a3: u64, a4: u64, a5: u64) -> i64 {
    let r: i64;
    unsafe {
        core::arch::asm!("svc #0", inlateout("x0") a0 => r, in("x1") a1, in("x2") a2, in("x3") a3, in("x4") a4, in("x5") a5, in("x8") n, options(nostack))
    };
    r
}

#[cfg(target_arch = "x86_64")]
pub fn syscall6(n: u64, a0: u64, a1: u64, a2: u64, a3: u64, a4: u64, a5: u64) -> i64 {
    let r: i64;
    unsafe {
        core::arch::asm!("syscall", inlateout("rax") n => r, in("rdi") a0, in("rsi") a1, in("rdx") a2, in("r10") a3, in("r8") a4, in("r9") a5, out("rcx") _, out("r11") _, options(nostack))
    };
    r
}

pub fn stack() -> u64 {
    unsafe { core::ptr::read_volatile(core::ptr::addr_of!(INIT_SP)) }
}

pub fn argc() -> usize {
    unsafe { *(stack() as *const u64) as usize }
}

pub fn argv(i: usize) -> Option<&'static str> {
    let sp = stack();
    let n = unsafe { *(sp as *const u64) as usize };
    if i >= n {
        return None;
    }
    let p = unsafe { *((sp + 8 * (1 + i) as u64) as *const u64) };
    unsafe { cstr(p) }
}

pub fn env(name: &str) -> Option<&'static str> {
    let sp = stack();
    let n = unsafe { *(sp as *const u64) as usize };
    let mut at = sp + 8 * (1 + n + 1) as u64;
    loop {
        let p = unsafe { *(at as *const u64) };
        if p == 0 {
            return None;
        }
        let text = unsafe { cstr(p) }?;
        if let Some((k, v)) = text.split_once('=') {
            if k == name {
                return Some(v);
            }
        }
        at += 8;
    }
}

pub fn auxv(key: u64) -> Option<u64> {
    let sp = stack();
    let n = unsafe { *(sp as *const u64) as usize };
    let mut at = sp + 8 * (1 + n + 1) as u64;
    while unsafe { *(at as *const u64) } != 0 {
        at += 8;
    }
    at += 8;
    loop {
        let k = unsafe { *(at as *const u64) };
        let v = unsafe { *((at + 8) as *const u64) };
        if k == AT_NULL {
            return None;
        }
        if k == key {
            return Some(v);
        }
        at += 16;
    }
}

unsafe fn cstr(p: u64) -> Option<&'static str> {
    if p == 0 {
        return None;
    }
    let mut n = 0usize;
    while unsafe { *((p + n as u64) as *const u8) } != 0 {
        n += 1;
        if n > 4096 {
            return None;
        }
    }
    core::str::from_utf8(unsafe { core::slice::from_raw_parts(p as *const u8, n) }).ok()
}

/// Read the thread pointer register: tpidr_el0 on arm64, the per-thread FS
/// base (`rdfsbase`, CR4.FSGSBASE set by the kernel on every core) on x86_64.
#[cfg(target_arch = "aarch64")]
#[inline(always)]
pub fn get_tpidr() -> u64 {
    let v: u64;
    unsafe { core::arch::asm!("mrs {}, tpidr_el0", out(reg) v, options(nomem, nostack)) };
    v
}

#[cfg(target_arch = "x86_64")]
#[inline(always)]
pub fn get_tpidr() -> u64 {
    let v: u64;
    unsafe { core::arch::asm!("rdfsbase {v}", v = out(reg) v, options(nomem, nostack, preserves_flags)) };
    v
}

/// Write the thread pointer register. The kernel's new thread start clears it
/// to zero.
#[cfg(target_arch = "aarch64")]
#[inline(always)]
pub fn set_tpidr(v: u64) {
    unsafe { core::arch::asm!("msr tpidr_el0, {}", in(reg) v, options(nomem, nostack)) };
}

/// x86_64: `wrfsbase`; the kernel saves and restores the FS base on every
/// context switch.
#[cfg(target_arch = "x86_64")]
#[inline(always)]
pub fn set_tpidr(v: u64) {
    unsafe { core::arch::asm!("wrfsbase {v}", v = in(reg) v, options(nomem, nostack, preserves_flags)) };
}

pub fn gettid() -> i64 {
    syscall(SYS_GETTID, 0, 0, 0)
}

pub fn getpid() -> i64 {
    syscall(SYS_GETPID, 0, 0, 0)
}

pub fn getuid() -> i64 {
    syscall(SYS_GETUID, 0, 0, 0)
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct IoVec {
    pub base: *mut u8,
    pub len: usize,
}

impl IoVec {
    pub fn new(data: &[u8]) -> Self {
        Self { base: data.as_ptr() as *mut u8, len: data.len() }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct PollFd {
    pub fd: i32,
    pub events: i16,
    pub revents: i16,
}

pub const POLLIN: i16 = 1;
pub const POLLOUT: i16 = 4;
pub const F_GETFD: u64 = 1;
pub const F_SETFD: u64 = 2;
pub const F_GETFL: u64 = 3;
pub const F_SETFL: u64 = 4;
pub const TIOCGWINSZ: u64 = 0x5413;
pub const TCGETS: u64 = 0x5401;
pub const FUTEX_WAIT: u64 = 0;
pub const FUTEX_WAKE: u64 = 1;
pub const ETIMEDOUT: i64 = -110;
pub const EAGAIN: i64 = -11;
pub const ENOTTY: i64 = -25;

pub fn read(fd: u64, buf: &mut [u8]) -> i64 {
    syscall(SYS_READ, fd, buf.as_mut_ptr() as u64, buf.len() as u64)
}

pub fn readv(fd: u64, iov: &[IoVec]) -> i64 {
    syscall(SYS_READV, fd, iov.as_ptr() as u64, iov.len() as u64)
}

pub fn writev(fd: u64, iov: &[IoVec]) -> i64 {
    syscall(SYS_WRITEV, fd, iov.as_ptr() as u64, iov.len() as u64)
}

pub fn close(fd: u64) -> i64 {
    syscall(SYS_CLOSE, fd, 0, 0)
}

pub fn dup(fd: u64) -> i64 {
    syscall(SYS_DUP, fd, 0, 0)
}

pub fn dup3(old: u64, new: u64, flags: u64) -> i64 {
    syscall(SYS_DUP3, old, new, flags)
}

pub fn fcntl(fd: u64, cmd: u64, arg: u64) -> i64 {
    syscall(SYS_FCNTL, fd, cmd, arg)
}

pub fn ioctl(fd: u64, request: u64, arg: u64) -> i64 {
    syscall(SYS_IOCTL, fd, request, arg)
}

pub fn ppoll(fds: &mut [PollFd], timeout: Option<&Timespec>) -> i64 {
    let at = timeout.map_or(0, |t| t as *const Timespec as u64);
    syscall6(SYS_PPOLL, fds.as_mut_ptr() as u64, fds.len() as u64, at, 0, 0, 0)
}

pub fn futex(at: &u32, op: u64, value: u32, timeout: Option<&Timespec>) -> i64 {
    let t = timeout.map_or(0, |t| t as *const Timespec as u64);
    syscall6(SYS_FUTEX, at as *const u32 as u64, op, value as u64, t, 0, 0)
}

pub fn brk(at: u64) -> u64 {
    syscall(SYS_BRK, at, 0, 0) as u64
}

pub fn mmap(at: u64, len: u64, prot: u64, flags: u64) -> i64 {
    syscall6(SYS_MMAP, at, len, prot, flags, u64::MAX, 0)
}

pub fn munmap(at: u64, len: u64) -> i64 {
    syscall(SYS_MUNMAP, at, len, 0)
}

pub fn mprotect(at: u64, len: u64, prot: u64) -> i64 {
    syscall(SYS_MPROTECT, at, len, prot)
}

pub fn mremap(at: u64, old: u64, new: u64, flags: u64) -> i64 {
    syscall6(SYS_MREMAP, at, old, new, flags, 0, 0)
}

pub fn madvise(at: u64, len: u64, advice: u64) -> i64 {
    syscall(SYS_MADVISE, at, len, advice)
}

pub fn getrandom(buf: &mut [u8], flags: u64) -> i64 {
    syscall(SYS_GETRANDOM, buf.as_mut_ptr() as u64, buf.len() as u64, flags)
}

// The C entry point. The kernel's execve places argc, argv, envp and the
// auxiliary vector in the first registers (x0-x3 on arm64, rdi rsi rdx rcx
// on x86_64) and on the initial stack, which we adopt directly and record in
// INIT_SP for the stack()/argc()/env()/auxv() readers below.
#[cfg(target_arch = "aarch64")]
core::arch::global_asm!(
    ".section .text._start, \"ax\"",
    ".global _start",
    "_start:",
    "    mov x29, #0",
    "    mov x30, #0",
    "    adrp x9, INIT_SP",
    "    add x9, x9, :lo12:INIT_SP",
    "    mov x10, sp",
    "    str x10, [x9]",
    "    bl main",
    "    bl rt_exit",
);

#[cfg(target_arch = "x86_64")]
core::arch::global_asm!(
    ".section .text._start, \"ax\"",
    ".global _start",
    "_start:",
    "    xor ebp, ebp",
    "    mov [rip + INIT_SP], rsp",
    "    call main",
    // SysV returns main's answer in eax; rt_exit takes its first argument
    // (the exit status) in edi. Pass it on: without the move the answer
    // was whatever edi happened to hold, so `hello` exited 1 on the Wyse.
    "    mov edi, eax",
    "    call rt_exit",
);

#[unsafe(no_mangle)]
static mut INIT_SP: u64 = 0;

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct Timespec {
    pub tv_sec: i64,
    pub tv_nsec: i64,
}

impl Timespec {
    pub const fn from_us(us: u64) -> Self {
        Self { tv_sec: (us / 1_000_000) as i64, tv_nsec: (us % 1_000_000 * 1000) as i64 }
    }

    pub const fn as_us(&self) -> u64 {
        self.tv_sec as u64 * 1_000_000 + self.tv_nsec as u64 / 1000
    }
}

/// One raw syscall, three arguments.
#[cfg(target_arch = "aarch64")]
#[inline(always)]
pub fn syscall(n: u64, a0: u64, a1: u64, a2: u64) -> i64 {
    let r: i64;
    unsafe { core::arch::asm!("svc #0", inlateout("x0") a0 => r, in("x1") a1, in("x2") a2, in("x8") n, options(nostack)) };
    r
}

#[cfg(target_arch = "x86_64")]
#[inline(always)]
pub fn syscall(n: u64, a0: u64, a1: u64, a2: u64) -> i64 {
    let r: i64;
    unsafe { core::arch::asm!("syscall", inlateout("rax") n => r, in("rdi") a0, in("rsi") a1, in("rdx") a2, out("rcx") _, out("r11") _, options(nostack)) };
    r
}

pub fn exit(code: i32) -> ! {
    syscall(SYS_EXIT, code as u64, 0, 0);
    loop {
        core::hint::spin_loop();
    }
}

pub fn exit_group(code: i32) -> ! {
    syscall(SYS_EXIT_GROUP, code as u64, 0, 0);
    loop {
        core::hint::spin_loop();
    }
}

#[unsafe(no_mangle)]
extern "C" fn rt_exit(code: i32) -> ! {
    exit(code)
}

pub fn write(fd: u64, buf: *const u8, count: u64) -> i64 {
    syscall(SYS_WRITE, fd, buf as u64, count)
}

pub fn write_all(fd: u64, mut data: &[u8]) -> bool {
    while !data.is_empty() {
        let n = write(fd, data.as_ptr(), data.len() as u64);
        if n <= 0 {
            return false;
        }
        data = &data[(n as usize).min(data.len())..];
    }
    true
}

pub fn nanosleep(req: &Timespec, rem: Option<&mut Timespec>) -> i64 {
    let rem = rem.map_or(0, |r| r as *mut Timespec as u64);
    syscall(SYS_NANOSLEEP, req as *const Timespec as u64, rem, 0)
}

pub fn clock_gettime(clock: u64, tp: &mut Timespec) -> i64 {
    syscall(SYS_CLOCK_GETTIME, clock, tp as *mut Timespec as u64, 0)
}

pub struct Out {
    fd: u64,
    len: usize,
    buf: [u8; 256],
}

impl Out {
    pub const fn new(fd: u64) -> Self {
        Self { fd, len: 0, buf: [0; 256] }
    }

    pub fn flush(&mut self) -> bool {
        let ok = write_all(self.fd, &self.buf[..self.len]);
        self.len = 0;
        ok
    }
}

impl fmt::Write for Out {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        let mut rest = s.as_bytes();
        while !rest.is_empty() {
            if self.len == self.buf.len() && !self.flush() {
                return Err(fmt::Error);
            }
            let n = rest.len().min(self.buf.len() - self.len);
            self.buf[self.len..self.len + n].copy_from_slice(&rest[..n]);
            self.len += n;
            rest = &rest[n..];
        }
        Ok(())
    }
}

pub fn print_to(fd: u64, args: fmt::Arguments, newline: bool) {
    let mut out = Out::new(fd);
    let _ = fmt::Write::write_fmt(&mut out, args);
    if newline {
        let _ = fmt::Write::write_str(&mut out, "\n");
    }
    out.flush();
}

#[macro_export]
macro_rules! print {
    ($($arg:tt)*) => { $crate::print_to($crate::STDOUT, format_args!($($arg)*), false) };
}

#[macro_export]
macro_rules! println {
    () => { $crate::print_to($crate::STDOUT, format_args!(""), true) };
    ($($arg:tt)*) => { $crate::print_to($crate::STDOUT, format_args!($($arg)*), true) };
}

#[macro_export]
macro_rules! eprintln {
    ($($arg:tt)*) => { $crate::print_to($crate::STDERR, format_args!($($arg)*), true) };
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    eprintln!("panic: {info}");
    exit(101)
}
