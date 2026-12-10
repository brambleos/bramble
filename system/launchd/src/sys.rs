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
pub const F_GETFL: i32 = 3;
pub const F_SETFL: i32 = 4;
pub const O_NONBLOCK: i32 = 0o4000;
pub const LOG_PID: i32 = 1;
pub const LOG_CONS: i32 = 2;
pub const LOG_USER: i32 = 8;
pub const SYS_OPEN_APP: i64 = 1049;
pub const ESRCH: i32 = 3;

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct PollFd {
    pub fd: i32,
    pub events: i16,
    pub revents: i16,
}

unsafe extern "C" {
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
