use std::ffi::{c_char, c_int, c_void};

pub const SIGHUP: i32 = 1;
pub const SIGINT: i32 = 2;
pub const SIGKILL: i32 = 9;
pub const SIGUSR1: i32 = 10;
pub const SIGTERM: i32 = 15;
pub const SIGCHLD: i32 = 17;
pub const WNOHANG: i32 = 1;
pub const POLLIN: i16 = 1;
pub const POLLOUT: i16 = 4;
pub const POLLERR: i16 = 8;
pub const POLLHUP: i16 = 16;
pub const SOL_SOCKET: i32 = 1;
pub const SO_PEERCRED: i32 = 17;
pub const SO_REUSEADDR: i32 = 2;
pub const SO_REUSEPORT: i32 = 15;
pub const IPPROTO_IP: i32 = 0;
pub const IPPROTO_IPV6: i32 = 41;
pub const IP_ADD_MEMBERSHIP: i32 = 35;
pub const IP_DROP_MEMBERSHIP: i32 = 36;
pub const IP_MULTICAST_TTL: i32 = 33;
pub const IP_MULTICAST_IF: i32 = 32;
pub const IPV6_JOIN_GROUP: i32 = 20;
pub const IPV6_LEAVE_GROUP: i32 = 21;
pub const IPV6_MULTICAST_HOPS: i32 = 18;
pub const IPV6_MULTICAST_IF: i32 = 19;
/// The inotify watch and the events it reports, in the layout the kernel fills
/// (src/notify.rs): a sixteen-byte head and the name of what it happened to.
pub const IN_MODIFY: i32 = 0x2;
pub const IN_CLOSE_WRITE: i32 = 0x8;
pub const IN_CREATE: i32 = 0x100;
pub const IN_DELETE: i32 = 0x200;
pub const IN_DELETE_SELF: i32 = 0x400;
pub const IN_IGNORED: i32 = 0x8000;
/// The watch opens non-blocking, so a read in the poll loop never waits on it.
pub const IN_NONBLOCK: i32 = 0x800;
pub const F_GETFL: i32 = 3;
pub const F_SETFL: i32 = 4;
pub const O_NONBLOCK: i32 = 0o4000;
pub const LOG_PID: i32 = 1;
pub const LOG_CONS: i32 = 2;
pub const LOG_USER: i32 = 8;
pub const SYS_OPEN_APP: i64 = 1049;
pub const ESRCH: i32 = 3;
/// The address family and the datagram type, by the number every architecture agrees on:
/// these are the shapes the caller writes, not the number of a call the kernel has to pick.
pub const AF_INET: i32 = 2;
pub const SOCK_DGRAM: i32 = 2;

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct PollFd {
    pub fd: i32,
    pub events: i16,
    pub revents: i16,
}

// The socket and the watch are the C library's own calls: each one asks the kernel for
// whatever it is on the machine this binary was built for, so a Pi built for aarch64 and a
// wyse board built for x86_64 both get the right numbers from the same source. A program
// that writes the number itself, as 45 for a socket or 27 for an inotify, asks the Pi for
// a truncate and for a close-range call and gets neither a socket nor a watch. `getsockopt`
// and `setsockopt` are already called this way, and they are the calls the socket's options
// are set with; the names here are the ones the library gives them, and the link points each
// to that symbol.
unsafe extern "C" {
    #[link_name = "socket"]
    fn socket_c(domain: c_int, ty: c_int, proto: c_int) -> c_int;
    #[link_name = "bind"]
    fn bind_c(fd: c_int, addr: *const c_void, len: u32) -> c_int;
    #[link_name = "sendto"]
    fn sendto_c(fd: c_int, buf: *const c_void, len: usize, flags: c_int, addr: *const c_void, alen: u32) -> isize;
    #[link_name = "recvfrom"]
    fn recvfrom_c(fd: c_int, buf: *mut c_void, len: usize, flags: c_int, addr: *mut c_void, alen: *mut u32) -> isize;
    #[link_name = "close"]
    fn close_c(fd: c_int) -> c_int;
    #[link_name = "inotify_init1"]
    fn inotify_init1_c(flags: c_int) -> c_int;
    #[link_name = "inotify_add_watch"]
    fn inotify_add_watch_c(fd: c_int, path: *const c_char, mask: u32) -> c_int;
    #[link_name = "inotify_rm_watch"]
    fn inotify_rm_watch_c(fd: c_int, wd: i32) -> c_int;
    #[link_name = "pipe"]
    fn pipe_c(fds: *mut c_int) -> c_int;
    pub fn kill(pid: c_int, sig: c_int) -> c_int;
    pub fn waitpid(pid: c_int, status: *mut c_int, options: c_int) -> c_int;
    pub fn signal(sig: c_int, handler: usize) -> usize;
    pub fn poll(fds: *mut PollFd, n: u64, timeout: c_int) -> c_int;
    pub fn write(fd: c_int, buf: *const c_void, n: usize) -> isize;
    pub fn read(fd: c_int, buf: *mut c_void, n: usize) -> isize;
    pub fn fcntl(fd: c_int, cmd: c_int, ...) -> c_int;
    pub fn getuid() -> u32;
    pub fn getpid() -> c_int;
    pub fn getsockopt(fd: c_int, level: c_int, name: c_int, value: *mut c_void, len: *mut u32) -> c_int;
    pub fn setsockopt(fd: c_int, level: c_int, name: c_int, value: *const c_void, len: u32) -> c_int;
    pub fn umask(mask: u32) -> u32;
    pub fn setsid() -> c_int;
    pub fn openlog(ident: *const c_char, option: c_int, facility: c_int);
    pub fn syslog(priority: c_int, format: *const c_char, ...);
    pub fn closelog();
    pub fn syscall(n: i64, ...) -> i64;
}

pub fn window_app(path: &str) -> bool {
    use std::io::{Read, Seek, SeekFrom};
    let Ok(mut f) = std::fs::File::open(path) else { return false };
    let mut head = [0u8; 96];
    if f.read_exact(&mut head).is_err() || &head[..8] != b"BRAMBLE\0" {
        return false;
    }
    let at = u32::from_le_bytes([head[44], head[45], head[46], head[47]]) as u64;
    let len = u32::from_le_bytes([head[48], head[49], head[50], head[51]]) as usize;
    if len == 0 || len > 64 << 10 || f.seek(SeekFrom::Start(at)).is_err() {
        return false;
    }
    let mut text = vec![0u8; len];
    if f.read_exact(&mut text).is_err() {
        return false;
    }
    String::from_utf8_lossy(&text).lines().filter_map(|l| l.split_once('=')).any(|(k, v)| k.trim() == "permissions" && v.split(',').any(|p| p.trim() == "window"))
}

pub fn open_app(path: &str, args: &[String], uid: u32) -> Result<i32, String> {
    let blob = args.join("\0");
    let r = unsafe { syscall(SYS_OPEN_APP, path.as_ptr(), path.len(), blob.as_ptr(), blob.len(), uid as u64) };
    if r > 0 {
        return Ok(r as i32);
    }
    let err = std::io::Error::last_os_error();
    Err(match err.raw_os_error() {
        Some(11) => String::from("the user is not logged in to the desktop"),
        Some(8) => format!("{path} is not an app with windows"),
        _ => err.to_string(),
    })
}

pub fn alive(pid: i32) -> bool {
    unsafe { kill(pid, 0) == 0 || std::io::Error::last_os_error().raw_os_error() != Some(ESRCH) }
}

/// Open a datagram socket. The family and the type are the caller's; the library asks the
/// kernel for the right call on the architecture this was built for.
pub fn socket(family: i32, ty: i32, proto: i32) -> i32 {
    unsafe { socket_c(family, ty, proto) }
}

/// Bind a raw address, the way the caller's shape writes a sockaddr. The family it reads
/// back comes from the kernel, not the caller.
pub fn sbind(fd: i32, addr: &[u8]) -> i32 {
    unsafe { bind_c(fd, addr.as_ptr() as *const c_void, addr.len() as u32) }
}

/// One datagram out to one address, the way the caller's shape writes a sockaddr.
pub fn sendto(fd: i32, buf: &[u8], addr: &[u8]) -> isize {
    unsafe {
        sendto_c(
            fd,
            buf.as_ptr() as *const c_void,
            buf.len(),
            0,
            addr.as_ptr() as *const c_void,
            addr.len() as u32,
        )
    }
}

/// Take one datagram; the address comes back the way the kernel writes it, the length in the
/// caller's `u32` at the end.
pub fn recvfrom(fd: i32, buf: &mut [u8], addr: &mut [u8]) -> isize {
    let mut alen = addr.len() as u32;
    unsafe {
        recvfrom_c(
            fd,
            buf.as_mut_ptr() as *mut c_void,
            buf.len(),
            0,
            addr.as_mut_ptr() as *mut c_void,
            &mut alen,
        )
    }
}

pub fn close_fd(fd: i32) -> i32 {
    unsafe { close_c(fd) }
}

/// A pipe: the read end and the write end, the way the signal wakes a poll (the write from
/// the handler is the wake, the read from the loop is the answer). The call is the library's
/// own, as the socket is above.
pub fn pipe() -> (i32, i32) {
    let mut fds = [0i32; 2];
    let ok = unsafe { pipe_c(fds.as_mut_ptr()) } == 0;
    if ok {
        (fds[0], fds[1])
    } else {
        (-1, -1)
    }
}

/// The inotify watch, opened non-blocking so a read in the poll loop never waits on it.
pub fn ino_init() -> i32 {
    unsafe { inotify_init1_c(IN_NONBLOCK) }
}

/// Watch a file or a directory for the given events. The watch is a number to use with
/// `ino_rm` and the events come out of the descriptor, each one a sixteen-byte head and the
/// name of what it happened to.
pub fn ino_add(fd: i32, path: &str, mask: i32) -> i32 {
    let p = std::ffi::CString::new(path).unwrap_or_default();
    unsafe { inotify_add_watch_c(fd, p.as_ptr(), mask as u32) }
}

pub fn ino_rm(fd: i32, wd: i32) -> i32 {
    unsafe { inotify_rm_watch_c(fd, wd) }
}

pub fn nonblocking(fd: i32) {
    unsafe {
        let flags = fcntl(fd, F_GETFL);
        if flags >= 0 {
            fcntl(fd, F_SETFL, flags | O_NONBLOCK);
        }
    }
}

pub fn peer_uid(fd: i32) -> Option<u32> {
    let mut cred = [0u32; 3];
    let mut len = 12u32;
    let r = unsafe { getsockopt(fd, SOL_SOCKET, SO_PEERCRED, cred.as_mut_ptr() as *mut c_void, &mut len) };
    (r == 0).then_some(cred[1])
}

pub fn signal_name(sig: i32) -> String {
    let name = match sig {
        1 => "SIGHUP",
        2 => "SIGINT",
        3 => "SIGQUIT",
        4 => "SIGILL",
        5 => "SIGTRAP",
        6 => "SIGABRT",
        7 => "SIGBUS",
        8 => "SIGFPE",
        9 => "SIGKILL",
        10 => "SIGUSR1",
        11 => "SIGSEGV",
        12 => "SIGUSR2",
        13 => "SIGPIPE",
        14 => "SIGALRM",
        15 => "SIGTERM",
        _ => return format!("signal {sig}"),
    };
    name.to_string()
}

pub fn signal_number(text: &str) -> Option<i32> {
    if let Ok(n) = text.parse::<i32>() {
        return (1..=64).contains(&n).then_some(n);
    }
    let upper = text.to_ascii_uppercase();
    let name = upper.strip_prefix("SIG").unwrap_or(&upper);
    (1..=15).find(|&n| signal_name(n).strip_prefix("SIG") == Some(name))
}

pub struct User {
    pub name: String,
    pub uid: u32,
    pub gid: u32,
    pub home: String,
    pub shell: String,
}

pub fn users() -> Vec<User> {
    let text = std::fs::read_to_string("/etc/passwd").unwrap_or_default();
    text.lines()
        .filter_map(|l| {
            let f: Vec<&str> = l.split(':').collect();
            if f.len() < 7 {
                return None;
            }
            Some(User { name: f[0].to_string(), uid: f[2].parse().ok()?, gid: f[3].parse().ok()?, home: f[5].to_string(), shell: f[6].to_string() })
        })
        .collect()
}

pub fn user_by_uid(uid: u32) -> Option<User> {
    users().into_iter().find(|u| u.uid == uid)
}

pub fn user_by_name(name: &str) -> Option<User> {
    users().into_iter().find(|u| u.name == name)
}
