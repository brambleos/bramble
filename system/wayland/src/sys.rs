use bramble_gui::sys::{syscall, syscall6};

#[cfg(target_arch = "aarch64")]
const SYS_FCNTL: u64 = 25;
#[cfg(target_arch = "x86_64")]
const SYS_FCNTL: u64 = 72;
#[cfg(target_arch = "aarch64")]
const SYS_MKDIRAT: u64 = 34;
#[cfg(target_arch = "x86_64")]
const SYS_MKDIRAT: u64 = 258;
#[cfg(target_arch = "aarch64")]
const SYS_UNLINKAT: u64 = 35;
#[cfg(target_arch = "x86_64")]
const SYS_UNLINKAT: u64 = 263;
#[cfg(target_arch = "aarch64")]
const SYS_FTRUNCATE: u64 = 46;
#[cfg(target_arch = "x86_64")]
const SYS_FTRUNCATE: u64 = 77;
#[cfg(target_arch = "aarch64")]
const SYS_CLOSE: u64 = 57;
#[cfg(target_arch = "x86_64")]
const SYS_CLOSE: u64 = 3;
#[cfg(target_arch = "aarch64")]
const SYS_PIPE2: u64 = 59;
#[cfg(target_arch = "x86_64")]
const SYS_PIPE2: u64 = 293;
#[cfg(target_arch = "aarch64")]
const SYS_READ: u64 = 63;
#[cfg(target_arch = "x86_64")]
const SYS_READ: u64 = 0;
#[cfg(target_arch = "aarch64")]
const SYS_WRITE: u64 = 64;
#[cfg(target_arch = "x86_64")]
const SYS_WRITE: u64 = 1;
#[cfg(target_arch = "aarch64")]
const SYS_PPOLL: u64 = 73;
#[cfg(target_arch = "x86_64")]
const SYS_PPOLL: u64 = 271;
#[cfg(target_arch = "aarch64")]
const SYS_CLOCK_GETTIME: u64 = 113;
#[cfg(target_arch = "x86_64")]
const SYS_CLOCK_GETTIME: u64 = 228;
#[cfg(target_arch = "aarch64")]
const SYS_GETUID: u64 = 174;
#[cfg(target_arch = "x86_64")]
const SYS_GETUID: u64 = 102;
#[cfg(target_arch = "aarch64")]
const SYS_SOCKET: u64 = 198;
#[cfg(target_arch = "x86_64")]
const SYS_SOCKET: u64 = 41;
#[cfg(target_arch = "aarch64")]
const SYS_BIND: u64 = 200;
#[cfg(target_arch = "x86_64")]
const SYS_BIND: u64 = 49;
#[cfg(target_arch = "aarch64")]
const SYS_LISTEN: u64 = 201;
#[cfg(target_arch = "x86_64")]
const SYS_LISTEN: u64 = 50;
#[cfg(target_arch = "aarch64")]
const SYS_SENDMSG: u64 = 211;
#[cfg(target_arch = "x86_64")]
const SYS_SENDMSG: u64 = 46;
#[cfg(target_arch = "aarch64")]
const SYS_RECVMSG: u64 = 212;
#[cfg(target_arch = "x86_64")]
const SYS_RECVMSG: u64 = 47;
#[cfg(target_arch = "aarch64")]
const SYS_MUNMAP: u64 = 215;
#[cfg(target_arch = "x86_64")]
const SYS_MUNMAP: u64 = 11;
#[cfg(target_arch = "aarch64")]
const SYS_MMAP: u64 = 222;
#[cfg(target_arch = "x86_64")]
const SYS_MMAP: u64 = 9;
#[cfg(target_arch = "aarch64")]
const SYS_ACCEPT4: u64 = 242;
#[cfg(target_arch = "x86_64")]
const SYS_ACCEPT4: u64 = 288;
#[cfg(target_arch = "aarch64")]
const SYS_MEMFD_CREATE: u64 = 279;
#[cfg(target_arch = "x86_64")]
const SYS_MEMFD_CREATE: u64 = 319;

const AT_FDCWD: i64 = -100;
const AF_UNIX: u64 = 1;
const SOCK_STREAM: u64 = 1;
pub const O_NONBLOCK: u64 = 0o4000;
pub const O_CLOEXEC: u64 = 0o2000000;
const F_SETFL: u64 = 4;
const F_GETFL: u64 = 3;
const PROT_READ: u64 = 1;
const PROT_WRITE: u64 = 2;
const MAP_SHARED: u64 = 1;
const SOL_SOCKET: i32 = 1;
const SCM_RIGHTS: i32 = 1;
const MSG_DONTWAIT: u64 = 0x40;
const MSG_NOSIGNAL: u64 = 0x4000;
const MSG_CMSG_CLOEXEC: u64 = 0x4000_0000;
pub const EAGAIN: i64 = -11;
pub const EINTR: i64 = -4;
pub const FDS_MAX: usize = 28;

pub fn close(fd: i32) {
    if fd >= 0 {
        syscall(SYS_CLOSE, fd as u64, 0, 0, 0);
    }
}

pub fn read(fd: i32, buf: &mut [u8]) -> i64 {
    syscall(SYS_READ, fd as u64, buf.as_mut_ptr() as u64, buf.len() as u64, 0)
}

pub fn write(fd: i32, buf: &[u8]) -> i64 {
    syscall(SYS_WRITE, fd as u64, buf.as_ptr() as u64, buf.len() as u64, 0)
}

pub fn nonblock(fd: i32) {
    let flags = syscall(SYS_FCNTL, fd as u64, F_GETFL, 0, 0);
    if flags >= 0 {
        syscall(SYS_FCNTL, fd as u64, F_SETFL, flags as u64 | O_NONBLOCK, 0);
    }
}

pub fn now_ms() -> u64 {
    let mut ts = [0i64; 2];
    syscall(SYS_CLOCK_GETTIME, 1, ts.as_mut_ptr() as u64, 0, 0);
    ts[0] as u64 * 1000 + ts[1] as u64 / 1_000_000
}

pub fn uid() -> u32 {
    syscall(SYS_GETUID, 0, 0, 0, 0) as u32
}

fn cstr(path: &str) -> Vec<u8> {
    let mut v = path.as_bytes().to_vec();
    v.push(0);
    v
}

pub fn mkdir(path: &str, mode: u32) -> i64 {
    let p = cstr(path);
    syscall(SYS_MKDIRAT, AT_FDCWD as u64, p.as_ptr() as u64, mode as u64, 0)
}

pub fn unlink(path: &str) -> i64 {
    let p = cstr(path);
    syscall(SYS_UNLINKAT, AT_FDCWD as u64, p.as_ptr() as u64, 0, 0)
}

pub fn listen(path: &str) -> Result<i32, i64> {
    let fd = syscall(SYS_SOCKET, AF_UNIX, SOCK_STREAM | O_NONBLOCK | O_CLOEXEC, 0, 0);
    if fd < 0 {
        return Err(fd);
    }
    let mut addr = [0u8; 110];
    addr[0] = AF_UNIX as u8;
    let b = path.as_bytes();
    if b.len() >= 107 {
        close(fd as i32);
        return Err(-36);
    }
    addr[2..2 + b.len()].copy_from_slice(b);
    let r = syscall(SYS_BIND, fd as u64, addr.as_ptr() as u64, (2 + b.len() + 1) as u64, 0);
    if r < 0 {
        close(fd as i32);
        return Err(r);
    }
    let r = syscall(SYS_LISTEN, fd as u64, 64, 0, 0);
    if r < 0 {
        close(fd as i32);
        return Err(r);
    }
    Ok(fd as i32)
}

pub fn accept(fd: i32) -> Option<i32> {
    let r = syscall(SYS_ACCEPT4, fd as u64, 0, 0, O_NONBLOCK | O_CLOEXEC);
    (r >= 0).then_some(r as i32)
}

/// getsockopt(SOL_SOCKET, SO_PEERCRED): the process that connected this socket. The kernel
/// records the peer of a unix connection when it builds the pair (`sock.rs` `creds`, and
/// `accept` hands that socket over unchanged), so this is the client's real pid and not a number
/// the client could choose.
const SO_PEERCRED: u64 = 17;
#[cfg(target_arch = "aarch64")]
const SYS_GETSOCKOPT: u64 = 209;
#[cfg(target_arch = "x86_64")]
const SYS_GETSOCKOPT: u64 = 55;

pub fn peer_pid(fd: i32) -> u32 {
    let mut cred = [0u8; 12];
    let mut len = 12u32;
    let r = syscall6(SYS_GETSOCKOPT, fd as u64, SOL_SOCKET as u64, SO_PEERCRED,
                     cred.as_mut_ptr() as u64, &mut len as *mut u32 as u64, 0);
    if r < 0 {
        return 0;
    }
    u32::from_le_bytes([cred[0], cred[1], cred[2], cred[3]])
}

#[repr(C)]
struct MsgHdr {
    name: u64,
    name_len: u32,
    pad: u32,
    iov: u64,
    iov_len: u64,
    control: u64,
    control_len: u64,
    flags: i32,
    pad2: i32,
}

pub fn recv(fd: i32, buf: &mut [u8], fds: &mut Vec<i32>) -> i64 {
    let iov = [buf.as_mut_ptr() as u64, buf.len() as u64];
    let mut control = [0u64; 2 + FDS_MAX / 2];
    let mut m = MsgHdr {
        name: 0,
        name_len: 0,
        pad: 0,
        iov: iov.as_ptr() as u64,
        iov_len: 1,
        control: control.as_mut_ptr() as u64,
        control_len: core::mem::size_of_val(&control) as u64,
        flags: 0,
        pad2: 0,
    };
    let n = syscall(SYS_RECVMSG, fd as u64, &mut m as *mut MsgHdr as u64, MSG_DONTWAIT | MSG_CMSG_CLOEXEC, 0);
    if n < 0 {
        return n;
    }
    let bytes = unsafe { core::slice::from_raw_parts(control.as_ptr() as *const u8, (m.control_len as usize).min(core::mem::size_of_val(&control))) };
    let mut off = 0;
    while off + 16 <= bytes.len() {
        let len = u64::from_le_bytes(bytes[off..off + 8].try_into().unwrap()) as usize;
        let level = i32::from_le_bytes(bytes[off + 8..off + 12].try_into().unwrap());
        let ty = i32::from_le_bytes(bytes[off + 12..off + 16].try_into().unwrap());
        if len < 16 || off + len > bytes.len() {
            break;
        }
        if level == SOL_SOCKET && ty == SCM_RIGHTS {
            for c in bytes[off + 16..off + len].as_chunks::<4>().0 {
                fds.push(i32::from_le_bytes(*c));
            }
        }
        off += (len + 7) & !7;
    }
    n
}

pub fn send(fd: i32, data: &[u8], fds: &[i32]) -> i64 {
    let iov = [data.as_ptr() as u64, data.len() as u64];
    let mut control = [0u64; 2 + FDS_MAX / 2];
    let n = fds.len().min(FDS_MAX);
    let len = 16 + 4 * n;
    if n > 0 {
        let bytes = unsafe { core::slice::from_raw_parts_mut(control.as_mut_ptr() as *mut u8, core::mem::size_of_val(&control)) };
        bytes[..8].copy_from_slice(&(len as u64).to_le_bytes());
        bytes[8..12].copy_from_slice(&SOL_SOCKET.to_le_bytes());
        bytes[12..16].copy_from_slice(&SCM_RIGHTS.to_le_bytes());
        for (i, f) in fds[..n].iter().enumerate() {
            bytes[16 + i * 4..20 + i * 4].copy_from_slice(&f.to_le_bytes());
        }
    }
    let m = MsgHdr {
        name: 0,
        name_len: 0,
        pad: 0,
        iov: iov.as_ptr() as u64,
        iov_len: 1,
        control: if n > 0 { control.as_ptr() as u64 } else { 0 },
        control_len: if n > 0 { ((len + 7) & !7) as u64 } else { 0 },
        flags: 0,
        pad2: 0,
    };
    syscall(SYS_SENDMSG, fd as u64, &m as *const MsgHdr as u64, MSG_DONTWAIT | MSG_NOSIGNAL, 0)
}

pub fn map(fd: i32, size: usize) -> Option<*mut u8> {
    let r = syscall6(SYS_MMAP, 0, size as u64, PROT_READ, MAP_SHARED, fd as u64, 0);
    (!(-4095..=0).contains(&r)).then_some(r as *mut u8)
}

pub fn unmap(ptr: *mut u8, size: usize) {
    syscall(SYS_MUNMAP, ptr as u64, size as u64, 0, 0);
}

pub fn memfd(name: &str, data: &[u8]) -> Option<i32> {
    let n = cstr(name);
    let fd = syscall(SYS_MEMFD_CREATE, n.as_ptr() as u64, 1, 0, 0);
    if fd < 0 {
        return None;
    }
    let fd = fd as i32;
    if syscall(SYS_FTRUNCATE, fd as u64, data.len() as u64, 0, 0) < 0 {
        close(fd);
        return None;
    }
    let r = syscall6(SYS_MMAP, 0, data.len() as u64, PROT_READ | PROT_WRITE, MAP_SHARED, fd as u64, 0);
    if r < 0 && r > -4096 {
        close(fd);
        return None;
    }
    unsafe { core::ptr::copy_nonoverlapping(data.as_ptr(), r as *mut u8, data.len()) };
    unmap(r as *mut u8, data.len());
    Some(fd)
}

pub fn pipe() -> Option<(i32, i32)> {
    let mut fds = [0i32; 2];
    let r = syscall(SYS_PIPE2, fds.as_mut_ptr() as u64, O_CLOEXEC, 0, 0);
    (r == 0).then_some((fds[0], fds[1]))
}

pub fn ready(fds: &[i32]) -> Vec<bool> {
    let mut p: Vec<u64> = fds.iter().map(|&fd| (fd as u32 as u64) | (1u64 << 32)).collect();
    let ts = [0i64; 2];
    let n = syscall6(SYS_PPOLL, p.as_mut_ptr() as u64, p.len() as u64, ts.as_ptr() as u64, 0, 8, 0);
    if n <= 0 {
        return vec![false; fds.len()];
    }
    p.iter().map(|v| (v >> 48) & 0x19 != 0).collect()
}
