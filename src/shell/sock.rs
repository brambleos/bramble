use alloc::vec::Vec;

use super::files::{self, Desc, PipeEnd, Table, BLOCK};
use crate::app::PERM_NETWORK;
use crate::net::{self, Ip, Listener, Recv, Tcp, TcpState, Udp};
use crate::syscall::{self, EBADF, EFAULT, EINVAL};
use crate::task::Task;
use crate::timer;

const AF_UNIX: u64 = 1;
const AF_INET: u16 = 2;
const SOCK_STREAM: u64 = 1;
const SOCK_DGRAM: u64 = 2;
const SOCK_TYPE: u64 = 0xf;
const SOCK_NONBLOCK: u64 = 0o4000;
const SOCK_CLOEXEC: u64 = 0o2000000;
const SOL_SOCKET: u64 = 1;
const IPPROTO_TCP: u64 = 6;
const SO_TYPE: u64 = 3;
const SO_ERROR: u64 = 4;
const SO_SNDBUF: u64 = 7;
const SO_RCVBUF: u64 = 8;
const SO_RCVTIMEO: u64 = 20;
const MSG_PEEK: u64 = 2;
const MSG_DONTWAIT: u64 = 0x40;
const SHUT_RD: u64 = 0;
const SADDR: u64 = 16;
const MSGHDR: u64 = 56;
const IOV_MAX: u64 = 1024;
const IO_MAX: u64 = 64 << 10;

const EAFNOSUPPORT: i64 = -97;
const EPROTONOSUPPORT: i64 = -93;
const ENOTSOCK: i64 = -88;
const EDESTADDRREQ: i64 = -89;
const EOPNOTSUPP: i64 = -95;
const EADDRINUSE: i64 = -98;
const ENETUNREACH: i64 = -101;
const ECONNRESET: i64 = -104;
const EISCONN: i64 = -106;
const ENOTCONN: i64 = -107;
const ETIMEDOUT: i64 = -110;
const ECONNREFUSED: i64 = -111;
const EHOSTUNREACH: i64 = -113;
const EALREADY: i64 = -114;
const EINPROGRESS: i64 = -115;
const ENOPROTOOPT: i64 = -92;
const EIO: i64 = -5;

type Peer = (Ip, u16);
type Received = (Vec<u8>, Option<Peer>);
type Message = (u64, u64, Vec<(u64, u64)>);

pub enum Kind {
    Tcp { conn: Option<Tcp>, told: bool, error: i64, bound: u16 },
    Listen(Listener),
    Udp { sock: Option<Udp>, port: u16, peer: Option<(Ip, u16)> },
    Pair { read: PipeEnd, write: PipeEnd },
}

pub struct Socket {
    pub kind: Kind,
    pub nonblock: bool,
    timeout: u64,
    shut_read: bool,
}

impl Socket {
    pub fn queued(&self) -> usize {
        match &self.kind {
            Kind::Tcp { conn: Some(c), .. } => c.queued(),
            Kind::Udp { sock: Some(u), .. } => u.peek().map_or(0, |d| d.2.len()),
            Kind::Pair { read, .. } => read.queued(),
            _ => 0,
        }
    }

    pub fn poll(&self) -> (bool, bool, bool) {
        match &self.kind {
            Kind::Tcp { conn: Some(c), .. } => {
                let state = c.state();
                let hup = matches!(state, Err(_) | Ok(TcpState::Closed));
                (c.readable(), c.writable() && !matches!(state, Ok(TcpState::SynSent)), hup)
            }
            Kind::Tcp { conn: None, .. } => (false, false, true),
            Kind::Listen(l) => (l.pending(), false, false),
            Kind::Udp { sock, .. } => (sock.as_ref().is_some_and(|s| s.peek().is_some()), true, false),
            Kind::Pair { read, write } => {
                let (r, _, hup) = read.poll();
                let (_, w, _) = write.poll();
                (r || hup, w, hup)
            }
        }
    }

    pub fn flags(&self) -> i64 {
        2 | if self.nonblock { files::O_NONBLOCK as i64 } else { 0 }
    }
}

fn code(e: net::Error) -> i64 {
    match e {
        net::Error::NoNetwork => ENETUNREACH,
        net::Error::Unreachable => EHOSTUNREACH,
        net::Error::TimedOut => ETIMEDOUT,
        net::Error::Refused => ECONNREFUSED,
        net::Error::Reset => ECONNRESET,
        net::Error::Closed => ENOTCONN,
        net::Error::Busy => syscall::EAGAIN,
        net::Error::Interrupted => syscall::EINTR,
        _ => EIO,
    }
}

fn read_addr(task: &Task, at: u64, len: u64) -> Result<(Ip, u16), i64> {
    if len < SADDR {
        return Err(EINVAL);
    }
    let raw = task.read(at, SADDR).ok_or(EFAULT)?;
    if u16::from_le_bytes([raw[0], raw[1]]) != AF_INET {
        return Err(EAFNOSUPPORT);
    }
    Ok(([raw[4], raw[5], raw[6], raw[7]], u16::from_be_bytes([raw[2], raw[3]])))
}

fn write_addr(task: &mut Task, at: u64, len_at: u64, ip: Ip, port: u16) -> i64 {
    if at == 0 || len_at == 0 {
        return 0;
    }
    let Some(raw) = task.read(len_at, 4) else { return EFAULT };
    let room = u32::from_le_bytes(raw[..4].try_into().unwrap()) as usize;
    let mut a = [0u8; SADDR as usize];
    a[0..2].copy_from_slice(&AF_INET.to_le_bytes());
    a[2..4].copy_from_slice(&port.to_be_bytes());
    a[4..8].copy_from_slice(&ip);
    if !task.write(at, &a[..room.min(a.len())]) || !task.write(len_at, &(SADDR as u32).to_le_bytes()) {
        return EFAULT;
    }
    0
}

fn with<R>(table: &Table, fd: u64, f: impl FnOnce(&mut Socket) -> R) -> Result<R, i64> {
    let desc = table.desc(fd).ok_or(EBADF)?;
    let mut d = desc.borrow_mut();
    match &mut *d {
        Desc::Socket(s) => Ok(f(s)),
        _ => Err(ENOTSOCK),
    }
}

fn wait(s: &Socket, nonblock: bool, retry: &mut Option<u64>) -> i64 {
    if s.nonblock || nonblock {
        return syscall::EAGAIN;
    }
    if s.timeout > 0 {
        let until = *retry.get_or_insert_with(|| timer::deadline_us(s.timeout));
        if timer::now() >= until {
            *retry = None;
            return syscall::EAGAIN;
        }
    }
    BLOCK
}

pub fn socket(table: &mut Table, domain: u64, ty: u64, protocol: u64) -> i64 {
    if domain != AF_INET as u64 {
        return EAFNOSUPPORT;
    }
    if table.permissions & PERM_NETWORK == 0 {
        return syscall::EACCES;
    }
    let kind = match (ty & SOCK_TYPE, protocol) {
        (SOCK_STREAM, 0 | 6) => Kind::Tcp { conn: None, told: false, error: 0, bound: 0 },
        (SOCK_DGRAM, 0 | 17) => Kind::Udp { sock: None, port: 0, peer: None },
        (SOCK_STREAM | SOCK_DGRAM, _) => return EPROTONOSUPPORT,
        _ => return EINVAL,
    };
    let s = Socket { kind, nonblock: ty & SOCK_NONBLOCK != 0, timeout: 0, shut_read: false };
    table.install(Desc::Socket(s), ty & SOCK_CLOEXEC != 0).map_or(syscall::EMFILE, |fd| fd as i64)
}

pub fn socketpair(task: &mut Task, table: &mut Table, domain: u64, ty: u64, at: u64) -> i64 {
    if domain != AF_UNIX {
        return if domain == AF_INET as u64 { EOPNOTSUPP } else { EAFNOSUPPORT };
    }
    if !matches!(ty & SOCK_TYPE, SOCK_STREAM | SOCK_DGRAM) {
        return EINVAL;
    }
    let nonblock = ty & SOCK_NONBLOCK != 0;
    let cloexec = ty & SOCK_CLOEXEC != 0;
    let (one, two) = (files::Pipe::shared(), files::Pipe::shared());
    let a = Socket { kind: Kind::Pair { read: PipeEnd::new(&two, false, nonblock), write: PipeEnd::new(&one, true, nonblock) }, nonblock, timeout: 0, shut_read: false };
    let b = Socket { kind: Kind::Pair { read: PipeEnd::new(&one, false, nonblock), write: PipeEnd::new(&two, true, nonblock) }, nonblock, timeout: 0, shut_read: false };
    let Some(fa) = table.install(Desc::Socket(a), cloexec) else { return syscall::EMFILE };
    let Some(fb) = table.install(Desc::Socket(b), cloexec) else {
        table.clear(fa);
        return syscall::EMFILE;
    };
    let mut out = [0u8; 8];
    out[..4].copy_from_slice(&(fa as i32).to_le_bytes());
    out[4..].copy_from_slice(&(fb as i32).to_le_bytes());
    if !task.write(at, &out) {
        table.clear(fa);
        table.clear(fb);
        return EFAULT;
    }
    0
}

pub fn bind(task: &Task, table: &Table, fd: u64, at: u64, len: u64) -> i64 {
    let (_, port) = match read_addr(task, at, len) {
        Ok(a) => a,
        Err(e) => return e,
    };
    with(table, fd, |s| match &mut s.kind {
        Kind::Udp { sock, port: want, .. } => {
            if sock.is_some() {
                return EINVAL;
            }
            match Udp::bind(port) {
                Ok(u) => {
                    *want = u.port();
                    *sock = Some(u);
                    0
                }
                Err(net::Error::Busy) => EADDRINUSE,
                Err(e) => code(e),
            }
        }
        Kind::Tcp { conn: None, bound, .. } if *bound == 0 => {
            *bound = port;
            0
        }
        Kind::Tcp { .. } | Kind::Listen(_) | Kind::Pair { .. } => EINVAL,
    })
    .unwrap_or_else(|e| e)
}

pub fn listen(table: &Table, fd: u64, backlog: u64) -> i64 {
    with(table, fd, |s| match &s.kind {
        Kind::Listen(_) => 0,
        Kind::Tcp { conn: None, bound, .. } => match Listener::bind(*bound, backlog.min(128) as usize) {
            Ok(l) => {
                s.kind = Kind::Listen(l);
                0
            }
            Err(net::Error::Busy) => EADDRINUSE,
            Err(e) => code(e),
        },
        Kind::Tcp { .. } => EINVAL,
        Kind::Udp { .. } | Kind::Pair { .. } => EOPNOTSUPP,
    })
    .unwrap_or_else(|e| e)
}

pub fn accept(task: &mut Task, table: &mut Table, fd: u64, at: u64, len_at: u64, flags: u64, retry: &mut Option<u64>) -> i64 {
    if flags & !(SOCK_NONBLOCK | SOCK_CLOEXEC) != 0 {
        return EINVAL;
    }
    let got = with(table, fd, |s| match &s.kind {
        Kind::Listen(l) => match l.accept() {
            Some(c) => Ok(c),
            None => Err(wait(s, false, retry)),
        },
        _ => Err(EINVAL),
    });
    let conn = match got {
        Ok(Ok(c)) => c,
        Ok(Err(e)) | Err(e) => return e,
    };
    *retry = None;
    let peer = conn.ends().map(|(_, r)| r);
    let s = Socket { kind: Kind::Tcp { conn: Some(conn), told: true, error: 0, bound: 0 }, nonblock: flags & SOCK_NONBLOCK != 0, timeout: 0, shut_read: false };
    let Some(new) = table.install(Desc::Socket(s), flags & SOCK_CLOEXEC != 0) else { return syscall::EMFILE };
    if let Some((ip, port)) = peer {
        let e = write_addr(task, at, len_at, ip, port);
        if e != 0 {
            table.clear(new);
            return e;
        }
    }
    new as i64
}

pub fn connect(task: &Task, table: &Table, fd: u64, at: u64, len: u64, retry: &mut Option<u64>) -> i64 {
    let to = read_addr(task, at, len);
    with(table, fd, |s| {
        let nonblock = s.nonblock;
        match &mut s.kind {
            Kind::Udp { sock, port, peer } => {
                let (ip, p) = match to {
                    Ok(a) => a,
                    Err(e) => return e,
                };
                if sock.is_none() {
                    match Udp::open() {
                        Ok(u) => {
                            *port = u.port();
                            *sock = Some(u);
                        }
                        Err(e) => return code(e),
                    }
                }
                *peer = Some((ip, p));
                0
            }
            Kind::Tcp { conn, told, error, .. } => {
                if let Some(c) = conn {
                    return match c.state() {
                        Ok(TcpState::SynSent) if nonblock => EALREADY,
                        Ok(TcpState::SynSent) => BLOCK,
                        Ok(_) if *told => EISCONN,
                        Ok(_) => {
                            *told = true;
                            *retry = None;
                            0
                        }
                        Err(e) => {
                            *conn = None;
                            *error = 0;
                            code(e)
                        }
                    };
                }
                let (ip, p) = match to {
                    Ok(a) => a,
                    Err(e) => return e,
                };
                match Tcp::start(ip, p) {
                    Ok(c) => {
                        *conn = Some(c);
                        if nonblock { EINPROGRESS } else { BLOCK }
                    }
                    Err(e) => code(e),
                }
            }
            Kind::Pair { .. } => EISCONN,
            Kind::Listen(_) => EINVAL,
        }
    })
    .unwrap_or_else(|e| e)
}

pub fn name(task: &mut Task, table: &Table, fd: u64, at: u64, len_at: u64, peer: bool) -> i64 {
    let ends = with(table, fd, |s| match &s.kind {
        Kind::Tcp { conn: Some(c), .. } => c.ends().map(|(l, r)| if peer { r } else { l }).ok_or(ENOTCONN),
        Kind::Tcp { conn: None, bound, .. } => if peer { Err(ENOTCONN) } else { Ok(([0; 4], *bound)) },
        Kind::Listen(l) => if peer { Err(ENOTCONN) } else { Ok(([0; 4], l.port())) },
        Kind::Udp { port, peer: to, .. } => {
            if peer {
                to.ok_or(ENOTCONN)
            } else {
                Ok((to.and_then(|(ip, _)| Udp::source_for(ip)).unwrap_or([0; 4]), *port))
            }
        }
        Kind::Pair { .. } => Err(EOPNOTSUPP),
    });
    match ends {
        Ok(Ok((ip, port))) => write_addr(task, at, len_at, ip, port),
        Ok(Err(e)) | Err(e) => e,
    }
}

fn send_bytes(s: &mut Socket, data: &[u8], to: Option<(Ip, u16)>, nonblock: bool, retry: &mut Option<u64>) -> i64 {
    match &mut s.kind {
        Kind::Tcp { conn: Some(c), .. } => match c.try_send(data) {
            Ok(0) if !data.is_empty() => wait(s, nonblock, retry),
            Ok(n) => n as i64,
            Err(net::Error::Closed) => syscall::EPIPE,
            Err(e) => code(e),
        },
        Kind::Tcp { conn: None, .. } | Kind::Listen(_) => ENOTCONN,
        Kind::Udp { sock, port, peer } => {
            let Some((ip, p)) = to.or(*peer) else { return EDESTADDRREQ };
            if sock.is_none() {
                match Udp::open() {
                    Ok(u) => {
                        *port = u.port();
                        *sock = Some(u);
                    }
                    Err(e) => return code(e),
                }
            }
            match sock.as_ref().unwrap().send(ip, p, data) {
                Ok(()) => data.len() as i64,
                Err(e) => code(e),
            }
        }
        Kind::Pair { .. } => EINVAL,
    }
}

fn recv_bytes(s: &mut Socket, max: u64, flags: u64, retry: &mut Option<u64>) -> Result<Received, i64> {
    if s.shut_read {
        return Ok((Vec::new(), None));
    }
    let nonblock = flags & MSG_DONTWAIT != 0;
    match &mut s.kind {
        Kind::Tcp { conn: Some(c), .. } => match c.try_recv(max as usize) {
            Ok(Recv::Data(d)) => {
                *retry = None;
                Ok((d, None))
            }
            Ok(Recv::Eof) => Ok((Vec::new(), None)),
            Ok(Recv::Empty) => Err(wait(s, nonblock, retry)),
            Err(e) => Err(code(e)),
        },
        Kind::Tcp { conn: None, .. } | Kind::Listen(_) => Err(ENOTCONN),
        Kind::Udp { sock: Some(u), .. } => {
            let got = if flags & MSG_PEEK != 0 { u.peek() } else { u.recv() };
            match got {
                Some((ip, port, mut data)) => {
                    data.truncate(max as usize);
                    *retry = None;
                    Ok((data, Some((ip, port))))
                }
                None => Err(wait(s, nonblock, retry)),
            }
        }
        Kind::Udp { sock: None, .. } => Err(wait(s, nonblock, retry)),
        Kind::Pair { .. } => Err(EINVAL),
    }
}

pub fn read(task: &mut Task, table: &Table, fd: u64, ptr: u64, len: u64, retry: &mut Option<u64>) -> i64 {
    recv_into(task, table, fd, &[(ptr, len)], 0, 0, 0, retry)
}

pub fn write(task: &Task, table: &Table, fd: u64, ptr: u64, len: u64, retry: &mut Option<u64>) -> i64 {
    send_from(task, table, fd, &[(ptr, len)], None, 0, retry)
}

fn send_from(task: &Task, table: &Table, fd: u64, iov: &[(u64, u64)], to: Option<(Ip, u16)>, flags: u64, retry: &mut Option<u64>) -> i64 {
    let mut data = Vec::new();
    for &(at, len) in iov {
        let len = len.min(IO_MAX - data.len() as u64);
        if len == 0 {
            continue;
        }
        let Some(part) = task.read(at, len) else { return EFAULT };
        data.extend_from_slice(&part);
    }
    let desc = match table.desc(fd) {
        Some(d) => d,
        None => return EBADF,
    };
    let mut d = desc.borrow_mut();
    let Desc::Socket(s) = &mut *d else { return ENOTSOCK };
    if let Kind::Pair { write, .. } = &s.kind {
        let Some(&(at, len)) = iov.iter().find(|(_, l)| *l > 0) else { return 0 };
        return files::pipe_write(task, write, at, len.min(IO_MAX));
    }
    send_bytes(s, &data, to, flags & MSG_DONTWAIT != 0, retry)
}

#[allow(clippy::too_many_arguments)]
fn recv_into(task: &mut Task, table: &Table, fd: u64, iov: &[(u64, u64)], flags: u64, from: u64, from_len: u64, retry: &mut Option<u64>) -> i64 {
    let total: u64 = iov.iter().map(|(_, l)| *l).sum::<u64>().min(IO_MAX);
    let desc = match table.desc(fd) {
        Some(d) => d,
        None => return EBADF,
    };
    let mut d = desc.borrow_mut();
    let Desc::Socket(s) = &mut *d else { return ENOTSOCK };
    if let Kind::Pair { read, .. } = &s.kind {
        let Some(&(at, len)) = iov.iter().find(|(_, l)| *l > 0) else { return 0 };
        let n = files::pipe_read(task, read, at, len.min(IO_MAX));
        return if n == BLOCK && flags & MSG_DONTWAIT != 0 { syscall::EAGAIN } else { n };
    }
    let (data, src) = match recv_bytes(s, total, flags, retry) {
        Ok(v) => v,
        Err(e) => return e,
    };
    drop(d);
    let mut done = 0usize;
    for &(at, len) in iov {
        if done >= data.len() {
            break;
        }
        let n = (len as usize).min(data.len() - done);
        if !task.write(at, &data[done..done + n]) {
            return EFAULT;
        }
        done += n;
    }
    if let Some((ip, port)) = src {
        let r = write_addr(task, from, from_len, ip, port);
        if r < 0 {
            return r;
        }
    }
    done as i64
}

#[allow(clippy::too_many_arguments)]
pub fn sendto(task: &Task, table: &Table, fd: u64, buf: u64, len: u64, flags: u64, at: u64, alen: u64, retry: &mut Option<u64>) -> i64 {
    let to = if at == 0 {
        None
    } else {
        match read_addr(task, at, alen) {
            Ok(a) => Some(a),
            Err(e) => return e,
        }
    };
    send_from(task, table, fd, &[(buf, len)], to, flags, retry)
}

#[allow(clippy::too_many_arguments)]
pub fn recvfrom(task: &mut Task, table: &Table, fd: u64, buf: u64, len: u64, flags: u64, at: u64, alen: u64, retry: &mut Option<u64>) -> i64 {
    recv_into(task, table, fd, &[(buf, len)], flags, at, alen, retry)
}

fn message(task: &Task, at: u64) -> Result<Message, i64> {
    let raw = task.read(at, MSGHDR).ok_or(EFAULT)?;
    let w = |o: usize| u64::from_le_bytes(raw[o..o + 8].try_into().unwrap());
    let (name, name_len, iov_at, iov_len) = (w(0), w(8) & 0xffff_ffff, w(16), w(24));
    if iov_len > IOV_MAX {
        return Err(EINVAL);
    }
    let table = task.read(iov_at, iov_len * 16).ok_or(EFAULT)?;
    let iov = table.chunks(16).map(|c| (u64::from_le_bytes(c[..8].try_into().unwrap()), u64::from_le_bytes(c[8..].try_into().unwrap()))).collect();
    Ok((name, name_len, iov))
}

pub fn sendmsg(task: &Task, table: &Table, fd: u64, at: u64, flags: u64, retry: &mut Option<u64>) -> i64 {
    let (name, name_len, iov) = match message(task, at) {
        Ok(m) => m,
        Err(e) => return e,
    };
    let to = if name == 0 {
        None
    } else {
        match read_addr(task, name, name_len) {
            Ok(a) => Some(a),
            Err(e) => return e,
        }
    };
    send_from(task, table, fd, &iov, to, flags, retry)
}

pub fn recvmsg(task: &mut Task, table: &Table, fd: u64, at: u64, flags: u64, retry: &mut Option<u64>) -> i64 {
    let (name, _, iov) = match message(task, at) {
        Ok(m) => m,
        Err(e) => return e,
    };
    let n = recv_into(task, table, fd, &iov, flags, name, if name == 0 { 0 } else { at + 8 }, retry);
    if n >= 0 && (!task.write(at + 40, &0u64.to_le_bytes()) || !task.write(at + 48, &0u32.to_le_bytes())) {
        return EFAULT;
    }
    n
}

pub fn setsockopt(task: &Task, table: &Table, fd: u64, level: u64, name: u64, at: u64, len: u64) -> i64 {
    let value = if len >= 16 && name == SO_RCVTIMEO {
        match task.read(at, 16) {
            Some(r) => {
                let secs = u64::from_le_bytes(r[..8].try_into().unwrap());
                let micros = u64::from_le_bytes(r[8..].try_into().unwrap());
                secs.saturating_mul(1_000_000).saturating_add(micros)
            }
            None => return EFAULT,
        }
    } else {
        0
    };
    with(table, fd, |s| match (level, name) {
        (SOL_SOCKET, SO_RCVTIMEO) => {
            s.timeout = value;
            0
        }
        (SOL_SOCKET, _) | (IPPROTO_TCP, _) => 0,
        _ => ENOPROTOOPT,
    })
    .unwrap_or_else(|e| e)
}

pub fn getsockopt(task: &mut Task, table: &Table, fd: u64, level: u64, name: u64, at: u64, len_at: u64) -> i64 {
    let value = with(table, fd, |s| match (level, name) {
        (SOL_SOCKET, SO_ERROR) => match &mut s.kind {
            Kind::Tcp { conn, error, .. } => {
                let e = match conn.as_ref().map(|c| c.state()) {
                    Some(Err(e)) => {
                        *conn = None;
                        code(e)
                    }
                    _ => core::mem::take(error),
                };
                Ok(-e as i32)
            }
            _ => Ok(0),
        },
        (SOL_SOCKET, SO_TYPE) => Ok(match s.kind {
            Kind::Udp { .. } => SOCK_DGRAM as i32,
            _ => SOCK_STREAM as i32,
        }),
        (SOL_SOCKET, SO_SNDBUF | SO_RCVBUF) => Ok(65536),
        (IPPROTO_TCP, 1) => Ok(1),
        _ => Err(ENOPROTOOPT),
    });
    let v = match value {
        Ok(Ok(v)) => v,
        Ok(Err(e)) | Err(e) => return e,
    };
    if !task.write(at, &v.to_le_bytes()) || !task.write(len_at, &4u32.to_le_bytes()) {
        return EFAULT;
    }
    0
}

pub fn shutdown(table: &Table, fd: u64, how: u64) -> i64 {
    if how > 2 {
        return EINVAL;
    }
    with(table, fd, |s| {
        if how != SHUT_RD {
            match &s.kind {
                Kind::Tcp { conn: Some(c), .. } => c.shutdown(),
                Kind::Tcp { conn: None, .. } | Kind::Listen(_) => return ENOTCONN,
                Kind::Pair { .. } => {
                    if let Kind::Pair { read, .. } = core::mem::replace(&mut s.kind, Kind::Tcp { conn: None, told: true, error: 0, bound: 0 }) {
                        s.kind = Kind::Pair { write: PipeEnd::closed(), read };
                    }
                }
                Kind::Udp { .. } => {}
            }
        }
        if how != 1 {
            s.shut_read = true;
        }
        files::wake();
        0
    })
    .unwrap_or_else(|e| e)
}
