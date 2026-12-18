use alloc::collections::VecDeque;
use alloc::format;
use alloc::rc::{Rc, Weak};
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::cell::RefCell;
use core::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

use super::files::{self, Desc, PipeEnd, Table, BLOCK};
use crate::app::PERM_NETWORK;
use crate::net::{self, Ip6, Listener, Raw, Recv, Tcp, TcpCare, TcpState, Udp, ipv6};
use crate::syscall::{self, EACCES, EBADF, EFAULT, EINVAL};
use crate::task::Task;
use crate::timer;

const AF_UNIX: u64 = 1;
const AF_INET: u16 = 2;
const AF_INET6: u16 = 10;
const SOCK_STREAM: u64 = 1;
const SOCK_DGRAM: u64 = 2;
const SOCK_SEQPACKET: u64 = 5;
const MSG_TRUNC: u64 = 0x20;
const PACKET_MAX: u64 = 212992;
const PACKET_ROOM: usize = 256 << 10;
const EMSGSIZE: i64 = -90;
const SOCK_TYPE: u64 = 0xf;
const SOCK_RAW: u64 = 3;
const AF_NETLINK: u64 = 16;
const NETLINK_ADDR: usize = 12;
const SOCK_NONBLOCK: u64 = 0o4000;
const SOCK_CLOEXEC: u64 = 0o2000000;
const SOL_SOCKET: u64 = 1;
const IPPROTO_IP: u64 = 0;
const IPPROTO_ICMP: u64 = 1;
const IPPROTO_TCP: u64 = 6;
const IPPROTO_UDP: u64 = 17;
const IPPROTO_IPV6: u64 = 41;
const IPPROTO_ICMPV6: u64 = 58;
const SOL_RAW: u64 = 255;
const IP_TOS: u64 = 1;
const IP_TTL: u64 = 2;
const IP_PKTINFO: u64 = 8;
const IP_RECVERR: u64 = 11;
const IP_RECVTTL: u64 = 12;
const IP_RECVTOS: u64 = 13;
const IP_MULTICAST_IF: u64 = 32;
const IP_MULTICAST_TTL: u64 = 33;
const IP_MULTICAST_LOOP: u64 = 34;
const IP_ADD_MEMBERSHIP: u64 = 35;
const IP_DROP_MEMBERSHIP: u64 = 36;
const IPV6_UNICAST_HOPS: u64 = 16;
const IPV6_RECVERR: u64 = 25;
const IPV6_V6ONLY: u64 = 26;
const IPV6_RECVHOPLIMIT: u64 = 51;
const IPV6_HOPLIMIT: u64 = 52;
const IPV6_MULTICAST_IF: u64 = 17;
const IPV6_MULTICAST_HOPS: u64 = 18;
const IPV6_MULTICAST_LOOP: u64 = 19;
const IPV6_JOIN_GROUP: u64 = 20;
const IPV6_LEAVE_GROUP: u64 = 21;
const IPV6_RECVPKTINFO: u64 = 49;
const IPV6_PKTINFO: u64 = 50;
const IPV6_RECVTCLASS: u64 = 66;
const IPV6_TCLASS: u64 = 67;
const ICMP_FILTER: u64 = 1;
const SO_PROTOCOL: u64 = 38;
const SO_DOMAIN: u64 = 39;
const SO_TYPE: u64 = 3;
const SO_ERROR: u64 = 4;
const SO_SNDBUF: u64 = 7;
const SO_RCVBUF: u64 = 8;
const SO_RCVTIMEO: u64 = 20;
const SO_SNDTIMEO: u64 = 21;
const SO_REUSEADDR: u64 = 2;
const SO_REUSEPORT: u64 = 15;
const SO_BROADCAST: u64 = 6;
const SO_KEEPALIVE: u64 = 9;
const SO_OOBINLINE: u64 = 10;
const SO_PRIORITY: u64 = 12;
const SO_LINGER: u64 = 13;
const SO_BINDTODEVICE: u64 = 25;
const IFNAMSIZ: u64 = 16;
const ENODEV: i64 = -19;
const MSG_PEEK: u64 = 2;
const MSG_CTRUNC: u32 = 8;
const MSG_CMSG_CLOEXEC: u64 = 0x4000_0000;
const SCM_RIGHTS: i32 = 1;
const SCM_CREDENTIALS: i32 = 2;
const SO_PASSCRED: u64 = 16;
const SO_PEERCRED: u64 = 17;
const UCRED: usize = 12;
const SO_ACCEPTCONN: u64 = 30;
const SUN_PATH: u64 = 108;
const CMSG_HDR: usize = 16;
const RIGHTS_MAX: usize = 253;
const MSG_DONTWAIT: u64 = 0x40;
const MSG_ERRQUEUE: u64 = 0x2000;
const SHUT_RD: u64 = 0;
const SADDR: u64 = 16;
const SADDR6: u64 = 28;
const MSGHDR: u64 = 56;
const IOV_MAX: u64 = 1024;
const IO_MAX: u64 = 64 << 10;

const EAFNOSUPPORT: i64 = -97;
const EADDRNOTAVAIL: i64 = -99;
const EPROTONOSUPPORT: i64 = -93;
const ESOCKTNOSUPPORT: i64 = -94;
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
const EDOM: i64 = -33;
const ENOMEM: i64 = -12;
const TCP_INFO: u64 = 11;
const TCP_NODELAY: u64 = 1;
const TCP_MAXSEG: u64 = 2;
const TCP_CORK: u64 = 3;
const TCP_KEEPIDLE: u64 = 4;
const TCP_KEEPINTVL: u64 = 5;
const TCP_KEEPCNT: u64 = 6;
const TCP_USER_TIMEOUT: u64 = 18;
/// The most that TCP_KEEPIDLE and TCP_KEEPINTVL take, and TCP_KEEPCNT.
const KEEP_SECS: i32 = 32767;
const KEEP_PROBES: i32 = 127;
const TCP_INFO_LEN: usize = 232;
const EIO: i64 = -5;

type Peer = (Ip6, u16, u32);
type Received = (Vec<u8>, Option<Peer>, Option<Way>);
type Message = (u64, u64, Vec<(u64, u64)>);

/// How a packet came: the hops it had left, its type of service, the address it was sent to and
/// the interface.
#[derive(Clone, Copy)]
struct Way {
    hops: u8,
    tos: u8,
    to: Ip6,
    link: u32,
}

type Shared = Rc<RefCell<Desc>>;

#[derive(Default)]
pub struct Rights {
    queue: VecDeque<(u64, Vec<Shared>)>,
}

pub struct Link {
    local: Option<Vec<u8>>,
    peer: Option<Vec<u8>>,
    cred: [u32; 3],
    out: Rc<RefCell<Rights>>,
    inp: Rc<RefCell<Rights>>,
}

struct Backlog {
    pending: VecDeque<Socket>,
    waiting: Arc<AtomicUsize>,
    limit: usize,
    cred: [u32; 3],
    seq: bool,
}

impl Backlog {
    fn put(&mut self, s: Socket) {
        self.pending.push_back(s);
        self.waiting.store(self.pending.len(), Ordering::Release);
    }

    fn take(&mut self) -> Option<Socket> {
        let s = self.pending.pop_front();
        self.waiting.store(self.pending.len(), Ordering::Release);
        s
    }
}

struct Registry(Vec<(String, Rc<RefCell<Backlog>>)>);

unsafe impl Send for Registry {}

static UNIX: crate::sync::SpinLock<Registry> = crate::sync::SpinLock::new(Registry(Vec::new()));

struct Boxes(Vec<(String, Weak<RefCell<Queue>>)>);

unsafe impl Send for Boxes {}

static DGRAMS: crate::sync::SpinLock<Boxes> = crate::sync::SpinLock::new(Boxes(Vec::new()));

struct Packet {
    data: Vec<u8>,
    fds: Vec<Shared>,
    from: Option<Vec<u8>>,
    cred: [u32; 3],
}

#[derive(Default)]
pub struct Queue {
    messages: VecDeque<Packet>,
    bytes: usize,
    closed: bool,
    seen: Arc<Seen>,
}

#[derive(Default)]
pub struct Seen {
    messages: AtomicUsize,
    bytes: AtomicUsize,
    closed: AtomicBool,
    gone: AtomicBool,
    epoch: AtomicU64,
}

impl Queue {
    fn publish(&self) {
        self.seen.messages.store(self.messages.len(), Ordering::Release);
        self.seen.bytes.store(self.bytes, Ordering::Release);
        self.seen.closed.store(self.closed, Ordering::Release);
    }
}

impl Drop for Queue {
    fn drop(&mut self) {
        self.seen.gone.store(true, Ordering::Release);
    }
}

pub struct PacketView {
    inp: Arc<Seen>,
    out: Option<Arc<Seen>>,
    seq: bool,
    open: bool,
    keys: [usize; 2],
    epoch: u64,
}

impl PacketView {
    pub fn state(&self) -> Option<(bool, bool, bool)> {
        if self.inp.epoch.load(Ordering::Acquire) != self.epoch {
            return None;
        }
        let hup = self.seq && self.inp.closed.load(Ordering::Acquire);
        let readable = self.inp.messages.load(Ordering::Acquire) > 0 || hup;
        let writable = self.open && self.out.as_ref().is_none_or(|o| !o.gone.load(Ordering::Acquire) && o.bytes.load(Ordering::Acquire) < PACKET_ROOM);
        Some((readable, writable, hup))
    }

    pub fn keys(&self) -> [usize; 2] {
        self.keys
    }
}

pub struct Packets {
    seq: bool,
    inp: Rc<RefCell<Queue>>,
    out: Option<Weak<RefCell<Queue>>>,
    local: Option<Vec<u8>>,
    peer: Option<Vec<u8>>,
    cred: [u32; 3],
    key: Option<String>,
    shut_write: bool,
    seen: Arc<Seen>,
}

impl Packets {
    fn new(seq: bool, cred: [u32; 3]) -> Self {
        let q = Queue::default();
        let seen = q.seen.clone();
        Self { seq, inp: Rc::new(RefCell::new(q)), out: None, local: None, peer: None, cred, key: None, shut_write: false, seen }
    }

    fn target(&self) -> Option<Rc<RefCell<Queue>>> {
        self.out.as_ref().and_then(Weak::upgrade)
    }

    fn view(&self) -> Option<PacketView> {
        let target = self.target();
        let out = match &target {
            Some(q) => Some(q.try_borrow().ok()?.seen.clone()),
            None => None,
        };
        let inp = self.seen.clone();
        let epoch = inp.epoch.load(Ordering::Acquire);
        let open = !self.shut_write && if self.out.is_some() { target.is_some() } else { !self.seq };
        let keys = [Rc::as_ptr(&self.inp) as usize, target.as_ref().map_or(0, |t| Rc::as_ptr(t) as usize)];
        Some(PacketView { inp, out, seq: self.seq, open, keys, epoch })
    }

    fn changed(&self) {
        self.seen.epoch.fetch_add(1, Ordering::AcqRel);
    }

    fn hang_up(&mut self) {
        self.shut_write = true;
        self.changed();
        if self.seq
            && let Some(q) = self.target()
        {
            let mut q = q.borrow_mut();
            q.closed = true;
            q.publish();
        }
    }
}

impl Drop for Packets {
    fn drop(&mut self) {
        self.hang_up();
        if let Some(key) = &self.key {
            DGRAMS.lock().0.retain(|(k, w)| !(k == key && core::ptr::eq(w.as_ptr(), Rc::as_ptr(&self.inp))));
        }
        files::wake();
    }
}

#[derive(Default)]
pub struct Got {
    fds: Vec<Shared>,
    truncated: bool,
    /// Control messages about the packet: level, type and what they carry.
    notes: Vec<(u64, u64, Vec<u8>)>,
    cred: Option<[u32; 3]>,
}

#[derive(Clone, Copy, Default)]
pub struct Inet {
    v6: bool,
    v6only: bool,
    addr: Option<Ip6>,
    recv_ttl: bool,
    proto: u8,
    ttl: u8,
    device: u32,
    /// SO_REUSEADDR: bind(2) takes a TCP port that only connections still have, and UDP sockets
    /// that all ask for it share one.
    reuse: bool,
    /// SO_REUSEPORT: the same for UDP. For TCP it is only remembered: one listener has a port.
    reuse_port: bool,
}

impl Inet {
    /// The families a socket speaks: IPv4, IPv6.
    fn families(&self) -> (bool, bool) {
        if self.v6 { (!self.v6only, true) } else { (true, false) }
    }

    fn any(self) -> Ip6 {
        if self.v6 { ipv6::UNSPECIFIED } else { ipv6::mapped([0; 4]) }
    }

    fn local(self) -> Ip6 {
        self.addr.unwrap_or(self.any())
    }

    fn hops_note(self, hops: u8) -> (u64, u64, Vec<u8>) {
        let (level, kind) = if self.v6 { (IPPROTO_IPV6, IPV6_HOPLIMIT) } else { (IPPROTO_IP, IP_TTL) };
        (level, kind, (hops as i32).to_le_bytes().to_vec())
    }

    fn tos_note(self, tos: u8) -> (u64, u64, Vec<u8>) {
        if self.v6 { (IPPROTO_IPV6, IPV6_TCLASS, (tos as i32).to_le_bytes().to_vec()) } else { (IPPROTO_IP, IP_TOS, alloc::vec![tos]) }
    }

    /// `struct in6_pktinfo`, or `struct in_pktinfo` with the address twice: as the one to answer
    /// from and as the one in the packet.
    fn way_note(self, way: Way) -> (u64, u64, Vec<u8>) {
        let link = way.link.to_le_bytes();
        match ipv6::v4(&way.to).filter(|_| !self.v6) {
            Some(ip) => (IPPROTO_IP, IP_PKTINFO, [link, ip, ip].concat()),
            None => (IPPROTO_IPV6, IPV6_PKTINFO, [&way.to[..], &link].concat()),
        }
    }
}

enum Dest {
    Inet(Peer),
    Unix(String),
}

static MADE: crate::sync::SpinLock<Vec<(String, u8, u64)>> = crate::sync::SpinLock::new(Vec::new());
static PACKET_SENDS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

fn made(kind: u8) {
    let pid = crate::process::current();
    let name = crate::process::list().into_iter().find(|p| p.pid == pid).map(|p| p.name).unwrap_or_default();
    let mut m = MADE.lock();
    if let Some(e) = m.iter_mut().find(|e| e.0 == name && e.1 == kind) {
        e.2 += 1;
    } else if m.len() < 24 {
        m.push((name, kind, 1));
    }
}

pub fn packet_report() -> (Vec<(String, u8, u64)>, [u64; 2]) {
    (MADE.lock().clone(), PACKET_SENDS.each_ref().map(|c| c.load(Ordering::Relaxed)))
}

fn paired(seq: bool, nonblock: bool, a: (Option<Vec<u8>>, [u32; 3]), b: (Option<Vec<u8>>, [u32; 3])) -> (Socket, Socket) {
    made(if !seq { 1 } else if a.0.is_some() || b.0.is_some() { 2 } else { 0 });
    let mut x = Packets::new(seq, b.1);
    let mut y = Packets::new(seq, a.1);
    x.out = Some(Rc::downgrade(&y.inp));
    y.out = Some(Rc::downgrade(&x.inp));
    (x.local, x.peer) = (a.0.clone(), b.0.clone());
    (y.local, y.peer) = (b.0, a.0);
    let wrap = |p| Socket { kind: Kind::Packet(p), nonblock, timeout: 0, shut_read: false, inet: Inet::default(), passcred: false, opts: Opts::default() };
    (wrap(x), wrap(y))
}

fn unix_key(task: &Task, table: &Table, at: u64, len: u64) -> Result<(String, Vec<u8>), i64> {
    match unix_addr(task, at, len)? {
        Where::Path(p) => {
            let inode = files::socket_at(table, &p)?;
            Ok((format!("/{inode}"), p.into_bytes()))
        }
        Where::Abstract(n) => {
            let mut name = Vec::from([0u8]);
            name.extend_from_slice(&n);
            Ok((format!("@{}", String::from_utf8_lossy(&n)), name))
        }
    }
}

fn dest(task: &Task, table: &Table, fd: u64, at: u64, len: u64) -> Result<Option<Dest>, i64> {
    if at == 0 {
        return Ok(None);
    }
    if family(task, at, len) == Some(AF_UNIX) {
        return unix_key(task, table, at, len).map(|(k, _)| Some(Dest::Unix(k)));
    }
    let inet = with(table, fd, |s| s.inet).unwrap_or_default();
    read_addr(task, at, len, inet).map(|a| Some(Dest::Inet(toward(a))))
}

fn unspecified(ip: &Ip6) -> bool {
    *ip == ipv6::UNSPECIFIED || *ip == ipv6::mapped([0; 4])
}

fn toward((ip, port, scope): Peer) -> Peer {
    match ip {
        ipv6::UNSPECIFIED => (ipv6::LOOPBACK, port, scope),
        _ if unspecified(&ip) => (ipv6::mapped(net::LOOPBACK), port, scope),
        _ => (ip, port, scope),
    }
}

fn mailbox(key: &str) -> Option<Rc<RefCell<Queue>>> {
    DGRAMS.lock().0.iter().find(|(k, _)| k == key).and_then(|(_, w)| w.upgrade())
}

fn send_packet(p: &Packets, data: Vec<u8>, fds: Vec<Shared>, to: Option<String>, cred: [u32; 3]) -> Result<i64, Option<i64>> {
    if p.shut_write {
        return Err(Some(syscall::EPIPE));
    }
    let target = match to {
        Some(key) if !p.seq => mailbox(&key).ok_or(Some(ECONNREFUSED))?,
        _ => match &p.out {
            None => return Err(Some(if p.seq { ENOTCONN } else { EDESTADDRREQ })),
            Some(w) => w.upgrade().ok_or(Some(if p.seq { syscall::EPIPE } else { ECONNREFUSED }))?,
        },
    };
    let mut q = target.borrow_mut();
    if q.closed && !p.seq {
        return Err(Some(ECONNREFUSED));
    }
    if q.bytes + data.len() > PACKET_ROOM && !q.messages.is_empty() {
        return Err(None);
    }
    let n = data.len() as i64;
    q.bytes += data.len();
    PACKET_SENDS[usize::from(!fds.is_empty())].fetch_add(1, Ordering::Relaxed);
    q.messages.push_back(Packet { data, fds, from: p.local.clone(), cred });
    q.publish();
    drop(q);
    files::stir(Rc::as_ptr(&target) as usize);
    Ok(n)
}

pub struct UnixListener {
    key: String,
    name: Vec<u8>,
    backlog: Rc<RefCell<Backlog>>,
}

impl Drop for UnixListener {
    fn drop(&mut self) {
        UNIX.lock().0.retain(|(k, b)| !(k == &self.key && Rc::ptr_eq(b, &self.backlog)));
    }
}

pub enum Kind {
    /// `hold` is the port bind(2) took, held until the socket closes or listens.
    Tcp { conn: Option<Tcp>, told: bool, error: i64, bound: u16, hold: Hold },
    Listen(Listener),
    Udp { sock: Option<Udp>, port: u16, peer: Option<Peer> },
    Raw { sock: Raw, ping: bool, peer: Option<Peer> },
    Pair { read: PipeEnd, write: PipeEnd, link: Link },
    Unix { bound: Option<(Vec<u8>, String)>, seq: bool },
    UnixListen(UnixListener),
    Packet(Packets),
}

enum Where {
    Path(String),
    Abstract(Vec<u8>),
}

fn connected(nonblock: bool, a: (Option<Vec<u8>>, [u32; 3]), b: (Option<Vec<u8>>, [u32; 3])) -> (Socket, Socket) {
    let (one, two) = (files::Pipe::shared(), files::Pipe::shared());
    let (ab, ba) = (Rc::new(RefCell::new(Rights::default())), Rc::new(RefCell::new(Rights::default())));
    let first = Link { local: a.0.clone(), peer: b.0.clone(), cred: b.1, out: ab.clone(), inp: ba.clone() };
    let second = Link { local: b.0, peer: a.0, cred: a.1, out: ba, inp: ab };
    let x = Socket { kind: Kind::Pair { read: PipeEnd::new(&two, false, nonblock), write: PipeEnd::new(&one, true, nonblock), link: first }, nonblock, timeout: 0, shut_read: false, inet: Inet::default(), passcred: false, opts: Opts::default() };
    let y = Socket { kind: Kind::Pair { read: PipeEnd::new(&one, false, nonblock), write: PipeEnd::new(&two, true, nonblock), link: second }, nonblock, timeout: 0, shut_read: false, inet: Inet::default(), passcred: false, opts: Opts::default() };
    (x, y)
}

fn family(task: &Task, at: u64, len: u64) -> Option<u64> {
    if len < 2 {
        return None;
    }
    task.read(at, 2).map(|r| u16::from_le_bytes([r[0], r[1]]) as u64)
}

fn unix_addr(task: &Task, at: u64, len: u64) -> Result<Where, i64> {
    if !(3..=2 + SUN_PATH).contains(&len) {
        return Err(EINVAL);
    }
    let raw = task.read(at, len).ok_or(EFAULT)?;
    if u16::from_le_bytes([raw[0], raw[1]]) as u64 != AF_UNIX {
        return Err(EINVAL);
    }
    let path = &raw[2..];
    if path[0] == 0 {
        return Ok(Where::Abstract(path[1..].to_vec()));
    }
    let end = path.iter().position(|&b| b == 0).unwrap_or(path.len());
    String::from_utf8(path[..end].to_vec()).map(Where::Path).map_err(|_| EINVAL)
}

fn write_unix(task: &mut Task, at: u64, len_at: u64, name: Option<&[u8]>) -> i64 {
    if at == 0 || len_at == 0 {
        return 0;
    }
    let Some(raw) = task.read(len_at, 4) else { return EFAULT };
    let room = u32::from_le_bytes(raw[..4].try_into().unwrap()) as usize;
    let mut a = Vec::from((AF_UNIX as u16).to_le_bytes());
    if let Some(n) = name {
        a.extend_from_slice(n);
        if n.first() != Some(&0) {
            a.push(0);
        }
    }
    if !task.write(at, &a[..room.min(a.len())]) || !task.write(len_at, &(a.len() as u32).to_le_bytes()) {
        return EFAULT;
    }
    0
}

fn creds(table: &Table) -> [u32; 3] {
    [crate::process::current(), table.uid(), table.gid()]
}

pub struct Socket {
    pub kind: Kind,
    pub nonblock: bool,
    timeout: u64,
    shut_read: bool,
    inet: Inet,
    passcred: bool,
    opts: Opts,
}

/// Options a program sets and reads back; accept(2) gives the new socket a copy.
#[derive(Clone)]
struct Opts {
    care: TcpCare,
    /// SO_SNDTIMEO in microseconds; 0 waits for ever.
    sndtimeo: u64,
    linger_on: bool,
    linger_sec: i32,
    /// IP_TOS or IPV6_TCLASS, SO_PRIORITY, SO_OOBINLINE: kept, as nothing here acts on them.
    tos: u8,
    priority: u8,
    oobinline: bool,
    /// TCP_NODELAY and TCP_CORK: kept, as a segment is never held back.
    nodelay: bool,
    cork: bool,
    broadcast: bool,
    /// IP_PKTINFO, IPV6_RECVPKTINFO.
    pktinfo: bool,
    /// IP_RECVTOS, IPV6_RECVTCLASS.
    recv_tos: bool,
    /// IP_RECVERR, IPV6_RECVERR: kept, as a connected socket is told of a refusal with it or
    /// without, and there is nothing in the error queue.
    recv_err: bool,
    /// IP_MULTICAST_TTL, IPV6_MULTICAST_HOPS.
    group_ttl: u8,
    /// IP_MULTICAST_IF, IPV6_MULTICAST_IF: the interface a send to a group leaves by, as the
    /// number this machine gives it. Zero leaves the choice to the stack.
    mc_if: u32,
    /// IP_MULTICAST_IF in the older shape, which names the interface by one of its addresses.
    mc_addr: net::Ip,
    /// IP_MULTICAST_LOOP, IPV6_MULTICAST_LOOP: on until a socket says otherwise
    /// (RFC 3493 §5.3; IPv4 has no document of its own).
    mc_loop: bool,
    /// The joins this socket asked for before it had a port, in the order they were asked for,
    /// which the port takes up as soon as it exists. A program that joins and then binds is the
    /// normal shape of a multicast client, and the join may not wait for the bind (RFC 3678 §4.1,
    /// RFC 3493 §5.1); the list is capped at the same `mcast::PER_SOCKET` as the port's own.
    mc_want: Vec<net::Join>,
}

impl Default for Opts {
    fn default() -> Self {
        Opts { care: TcpCare::NONE, sndtimeo: 0, linger_on: false, linger_sec: 0, tos: 0, priority: 0, oobinline: false, nodelay: false, cork: false, broadcast: false, pktinfo: false, recv_tos: false, recv_err: false, group_ttl: 1, mc_if: 0, mc_addr: [0; 4], mc_loop: true, mc_want: Vec::new() }
    }
}

/// The number of a TCP port held in the network stack, or 0 for none. Letting go of it frees the
/// port; a listener has taken it over by then (`net::Listener::bind6`).
pub(crate) struct Hold(u32);

impl Drop for Hold {
    fn drop(&mut self) {
        if self.0 != 0 {
            net::tcp_unhold(self.0);
        }
    }
}

impl Socket {
    pub fn queued(&self) -> usize {
        match &self.kind {
            Kind::Tcp { conn: Some(c), .. } => c.queued(),
            Kind::Udp { sock: Some(u), .. } => u.peek6().map_or(0, |d| d.data.len()),
            Kind::Raw { sock, .. } => sock.peek().map_or(0, |d| d.data.len()),
            Kind::Pair { read, .. } => read.queued(),
            Kind::Packet(p) => p.inp.borrow().messages.front().map_or(0, |m| m.data.len()),
            _ => 0,
        }
    }

    /// The seconds close(2) may wait for the peer to take what was sent (SO_LINGER).
    pub fn lingers(&self) -> Option<u64> {
        let asked = self.opts.linger_on && self.opts.linger_sec > 0 && matches!(self.kind, Kind::Tcp { conn: Some(_), .. });
        asked.then_some(self.opts.linger_sec as u64)
    }

    /// Send the end of the data, and say whether the peer has taken all of it.
    pub fn hang_up(&self) -> bool {
        match &self.kind {
            Kind::Tcp { conn: Some(c), .. } => {
                c.shutdown();
                c.settled()
            }
            _ => true,
        }
    }

    /// Tell the connection, when there is one, what this socket asks of it.
    fn take_care(&self) {
        if let Kind::Tcp { conn: Some(c), .. } = &self.kind {
            c.care(self.opts.care);
        }
    }

    pub fn stir_keys(&self) -> [usize; 2] {
        match &self.kind {
            Kind::Pair { read, write, .. } => [read.key(), write.key()],
            Kind::Packet(p) => [Rc::as_ptr(&p.inp) as usize, p.target().map_or(0, |t| Rc::as_ptr(&t) as usize)],
            Kind::Tcp { .. } | Kind::Listen(_) | Kind::Udp { .. } | Kind::Raw { .. } | Kind::Unix { .. } | Kind::UnixListen(_) => [0, 0],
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
            Kind::Udp { sock, peer, .. } => (sock.as_ref().is_some_and(|s| s.peek6().is_some()) || udp_refused(sock, peer, false), true, false),
            Kind::Raw { sock, .. } => (sock.peek().is_some(), true, false),
            Kind::Pair { read, write, .. } => {
                let (r, _, hup) = read.poll();
                let (_, w, _) = write.poll();
                (r || hup, w, hup)
            }
            Kind::Unix { .. } => (false, false, false),
            Kind::UnixListen(l) => (!l.backlog.borrow().pending.is_empty(), false, false),
            Kind::Packet(p) => {
                let q = p.inp.borrow();
                let hup = p.seq && q.closed;
                let w = !p.shut_write && p.target().map_or(!p.seq && p.out.is_none(), |o| o.borrow().bytes < PACKET_ROOM);
                (!q.messages.is_empty() || hup, w, hup)
            }
        }
    }

    pub fn flags(&self) -> i64 {
        2 | if self.nonblock { files::O_NONBLOCK as i64 } else { 0 }
    }

    pub fn poll_class(&self) -> usize {
        match &self.kind {
            Kind::Tcp { .. } | Kind::Listen(_) => 5,
            Kind::Udp { .. } | Kind::Raw { .. } => 6,
            Kind::Packet(_) => 7,
            Kind::Unix { .. } | Kind::UnixListen(_) => 8,
            Kind::Pair { .. } => 9,
        }
    }

    pub fn local(&self) -> bool {
        matches!(self.kind, Kind::Pair { .. } | Kind::Packet(_) | Kind::Unix { .. } | Kind::UnixListen(_))
    }

    pub fn keyed(&self) -> bool {
        matches!(&self.kind, Kind::Pair { link, .. } if !self.shut_read && !self.passcred && !netlink(link))
    }

    pub fn quick(&self) -> Option<files::Quick> {
        match &self.kind {
            Kind::Pair { read, write, .. } if self.keyed() => Some(PipeEnd::quick_pair(read, write)),
            Kind::Tcp { conn: Some(c), .. } if !self.shut_read => Some(files::Quick::Tcp(c.quick())),
            Kind::Listen(l) => l.quick().map(files::Quick::Listen),
            Kind::UnixListen(l) => Some(files::Quick::Backlog(l.backlog.borrow().waiting.clone())),
            Kind::Udp { sock: Some(u), peer, .. } => u.quick(peer.and_then(|(ip, port, _)| ipv6::v4(&ip).map(|v| (v, port)))).map(files::Quick::Udp),
            Kind::Packet(p) => p.view().map(|v| files::Quick::Packet(Arc::new(v))),
            _ => None,
        }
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

fn read_addr(task: &Task, at: u64, len: u64, inet: Inet) -> Result<Peer, i64> {
    if len < SADDR {
        return Err(EINVAL);
    }
    let raw = task.read(at, len.min(SADDR6)).ok_or(EFAULT)?;
    let port = u16::from_be_bytes([raw[2], raw[3]]);
    match u16::from_le_bytes([raw[0], raw[1]]) {
        AF_INET if !inet.v6 || !inet.v6only => Ok((ipv6::mapped([raw[4], raw[5], raw[6], raw[7]]), port, 0)),
        AF_INET6 if inet.v6 => {
            if len < SADDR6 {
                return Err(EINVAL);
            }
            let ip = ipv6::at16(&raw, 8);
            if inet.v6only && ipv6::v4(&ip).is_some() {
                return Err(ENETUNREACH);
            }
            Ok((ip, port, u32::from_le_bytes([raw[24], raw[25], raw[26], raw[27]])))
        }
        _ => Err(EAFNOSUPPORT),
    }
}

fn write_addr(task: &mut Task, at: u64, len_at: u64, v6: bool, (ip, port, scope): Peer) -> i64 {
    if at == 0 || len_at == 0 {
        return 0;
    }
    let Some(raw) = task.read(len_at, 4) else { return EFAULT };
    let room = u32::from_le_bytes(raw[..4].try_into().unwrap()) as usize;
    let mut a = [0u8; SADDR6 as usize];
    let len = if v6 {
        a[0..2].copy_from_slice(&AF_INET6.to_le_bytes());
        a[8..24].copy_from_slice(&ip);
        if ipv6::link_scope(&ip) {
            a[24..28].copy_from_slice(&scope.to_le_bytes());
        }
        SADDR6 as usize
    } else {
        a[0..2].copy_from_slice(&AF_INET.to_le_bytes());
        a[4..8].copy_from_slice(&ipv6::v4(&ip).unwrap_or([0; 4]));
        SADDR as usize
    };
    a[2..4].copy_from_slice(&port.to_be_bytes());
    if !task.write(at, &a[..room.min(len)]) || !task.write(len_at, &(len as u32).to_le_bytes()) {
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
    wait_for(s.nonblock || nonblock, s.timeout, retry)
}

fn wait_for(nonblock: bool, limit: u64, retry: &mut Option<u64>) -> i64 {
    if nonblock {
        return syscall::EAGAIN;
    }
    if limit > 0 {
        let until = *retry.get_or_insert_with(|| timer::deadline_us(limit));
        if timer::now() >= until {
            *retry = None;
            return syscall::EAGAIN;
        }
    }
    BLOCK
}

/// The same for a call that sends or connects, which SO_SNDTIMEO bounds.
fn wait_to_send(s: &Socket, nonblock: bool, retry: &mut Option<u64>) -> i64 {
    wait_for(s.nonblock || nonblock, s.opts.sndtimeo, retry)
}

/// Which interface a socket's sends to a group leave by, and how far. The number and the address
/// are both kept, for a socket is asked for one shape or the other and the stack takes whichever
/// the send itself is made with (RFC 3493 §5.1 of RFC 3493 §5.1 and §5.3). The interface is named and answered for
/// without bringing a port into being, because setting this option before binding is as normal as
/// joining before binding.
fn set_mc_if(s: &mut Socket, index: u32, addr: net::Ip) -> bool {
    if net::mc_index(s.inet.v6, index, addr).is_err() {
        return false;
    }
    s.opts.mc_if = index;
    s.opts.mc_addr = addr;
    s.mc_tune(index, addr, s.opts.mc_loop);
    true
}

impl Socket {
    /// Where a send to a group goes and who sees it, on the port if there is one. The socket's own
    /// copy of the answer is what a `getsockopt` reads, and is kept in step here.
    fn mc_tune(&mut self, index: u32, addr: net::Ip, loop_: bool) {
        // The socket's own answer comes first: what a getsockopt gives back is what was set, and a
        // socket with no port yet keeps it for the port it will get (RFC 3493 §5.1).
        self.opts.mc_if = index;
        self.opts.mc_addr = addr;
        self.opts.mc_loop = loop_;
        if let Kind::Udp { sock: Some(u), .. } = &mut self.kind {
            u.set_mc(self.inet.v6, index, addr, loop_);
        }
    }

    /// Take a port that has just been opened or bound, and put on it everything the socket was
    /// told before it had anywhere to keep it.
    fn udp_put(&mut self, u: Udp) -> Result<(), i64> {
        match &mut self.kind {
            Kind::Udp { sock, port, .. } => {
                *port = u.port();
                *sock = Some(u);
            }
            _ => return Err(ENOTSOCK),
        }
        self.mc_start()
    }

    /// Everything the socket was told about groups, put in force on the port it has just got: the
    /// options, then the joins in the order they were asked for. A socket is created, joined and
    /// bound in that order by the programs that answer on a well-known port, and none of what they
    /// asked may be lost between the join and the bind (RFC 3678 §4.1 of RFC 3493 §5.1 and §5.3).
    fn mc_start(&mut self) -> Result<(), i64> {
        let (want, v6) = (self.opts.mc_want.clone(), self.inet.v6);
        let (index, addr, loop_) = (self.opts.mc_if, self.opts.mc_addr, self.opts.mc_loop);
        let (ttl, hops) = (self.inet.ttl, self.opts.group_ttl);
        match &mut self.kind {
            Kind::Udp { sock: Some(u), .. } => {
                u.set_ttl(ttl, hops);
                u.set_mc(v6, index, addr, loop_);
                self.opts.mc_want.clear();
                for j in want {
                    u.join_on(j).map_err(|e| mcerr(Err(e), true))?;
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }

    /// A membership asked for: checked at once, kept with the socket until it has a port, and put
    /// in force on the port when it has one (RFC 3678 §4.1, §5.1).
    fn mc_join(&mut self, group: net::Ip6, link: u32, by_number: bool) -> i64 {
        let j = net::Join { group, link };
        match &mut self.kind {
            Kind::Udp { sock: Some(u), .. } => match u.join_on(j) {
                Ok(()) => 0,
                Err(e) => mcerr(Err(e), by_number),
            },
            Kind::Udp { sock: None, .. } => {
                if !net::mc_joinable(&group) {
                    return EINVAL;
                }
                if self.opts.mc_want.contains(&j) {
                    return 0;
                }
                if self.opts.mc_want.len() >= net::MC_PER_SOCKET {
                    return ENOMEM;
                }
                self.opts.mc_want.push(j);
                0
            }
            _ => ENOTSOCK,
        }
    }

    /// The end of a membership. A socket that does not hold the group is told so, in whichever
    /// order it holds it (RFC 3678 §5.1).
    fn mc_leave(&mut self, group: net::Ip6, link: u32, by_number: bool) -> i64 {
        let j = net::Join { group, link };
        match &mut self.kind {
            Kind::Udp { sock: Some(u), .. } => match u.leave_on(j) {
                Ok(()) => 0,
                Err(e) => mcerr(Err(e), by_number),
            },
            Kind::Udp { sock: None, .. } => match self.opts.mc_want.iter().position(|x| *x == j) {
                Some(i) => {
                    self.opts.mc_want.remove(i);
                    0
                }
                None => EADDRNOTAVAIL,
            },
            _ => ENOTSOCK,
        }
    }
}

/// What going wrong with a membership costs the application. Not a group, an interface that is
/// not one of ours, and no room left are the three answers the stack gives, and a missing
/// interface is named by number in one family and by address in the other.
fn mcerr(out: Result<(), net::McError>, by_number: bool) -> i64 {
    match out {
        Ok(()) => 0,
        Err(net::McError::Group) => EINVAL,
        Err(net::McError::NoIface) if by_number => ENODEV,
        Err(net::McError::NoIface) => EADDRNOTAVAIL,
        // A group the socket never joined is not available to leave, whichever family asked.
        Err(net::McError::NotMember) => EADDRNOTAVAIL,
        Err(net::McError::Full) => ENOMEM,
    }
}

fn netlink(link: &Link) -> bool {
    link.local.as_deref().is_some_and(|l| l.len() == NETLINK_ADDR && l[0] == AF_NETLINK as u8)
}

pub fn netlink_writer(s: &Socket) -> Option<PipeEnd> {
    match &s.kind {
        Kind::Pair { read, link, .. } if link.local.as_deref().is_some_and(|l| l.len() == NETLINK_ADDR && l[0] == AF_NETLINK as u8) => Some(read.writer()),
        _ => None,
    }
}

pub fn socket(table: &mut Table, domain: u64, ty: u64, protocol: u64) -> i64 {
    if domain == AF_NETLINK {
        if !matches!(ty & SOCK_TYPE, SOCK_RAW | SOCK_DGRAM) {
            return ESOCKTNOSUPPORT;
        }
        let nonblock = ty & SOCK_NONBLOCK != 0;
        let mut local = alloc::vec![0u8; NETLINK_ADDR];
        local[0] = AF_NETLINK as u8;
        let link = Link { local: Some(local), peer: None, cred: creds(table), out: Rc::default(), inp: Rc::default() };
        let read = PipeEnd::new(&files::Pipe::shared(), false, nonblock);
        let s = Socket { kind: Kind::Pair { read, write: PipeEnd::closed(), link }, nonblock, timeout: 0, shut_read: false, inet: Inet::default(), passcred: false, opts: Opts::default() };
        return table.install(Desc::Socket(s), ty & SOCK_CLOEXEC != 0).map_or(syscall::EMFILE, |fd| fd as i64);
    }
    if domain == AF_UNIX {
        let kind = match (ty & SOCK_TYPE, protocol) {
            (SOCK_STREAM, 0) => Kind::Unix { bound: None, seq: false },
            (SOCK_SEQPACKET, 0) => Kind::Unix { bound: None, seq: true },
            (SOCK_DGRAM, 0) => {
                made(3);
                Kind::Packet(Packets::new(false, creds(table)))
            }
            (SOCK_STREAM | SOCK_DGRAM | SOCK_SEQPACKET, _) => return EPROTONOSUPPORT,
            _ => return EINVAL,
        };
        let s = Socket { kind, nonblock: ty & SOCK_NONBLOCK != 0, timeout: 0, shut_read: false, inet: Inet::default(), passcred: false, opts: Opts::default() };
        return table.install(Desc::Socket(s), ty & SOCK_CLOEXEC != 0).map_or(syscall::EMFILE, |fd| fd as i64);
    }
    let v6 = domain == AF_INET6 as u64;
    if domain != AF_INET as u64 && !v6 {
        return EAFNOSUPPORT;
    }
    if table.permissions & PERM_NETWORK == 0 {
        return syscall::EACCES;
    }
    let icmp = if v6 { IPPROTO_ICMPV6 } else { IPPROTO_ICMP };
    let raw = |ping: bool| Raw::open(v6, ping).map(|sock| Kind::Raw { sock, ping, peer: None });
    let kind = match (ty & SOCK_TYPE, protocol) {
        (SOCK_STREAM, 0 | IPPROTO_TCP) => Kind::Tcp { conn: None, told: false, error: 0, bound: 0, hold: Hold(0) },
        (SOCK_DGRAM, 0 | IPPROTO_UDP) => Kind::Udp { sock: None, port: 0, peer: None },
        (SOCK_DGRAM, p) if p == icmp => match raw(true) {
            Ok(k) => k,
            Err(e) => return code(e),
        },
        (SOCK_RAW, _) if table.uid() != 0 => return syscall::EPERM,
        (SOCK_RAW, p) if p == icmp => match raw(false) {
            Ok(k) => k,
            Err(e) => return code(e),
        },
        (SOCK_STREAM | SOCK_DGRAM | SOCK_RAW, _) => return EPROTONOSUPPORT,
        _ => return EINVAL,
    };
    let inet = Inet { v6, v6only: false, addr: None, recv_ttl: false, proto: protocol as u8, ttl: 0, device: 0, reuse: false, reuse_port: false };
    let s = Socket { kind, nonblock: ty & SOCK_NONBLOCK != 0, timeout: 0, shut_read: false, inet, passcred: false, opts: Opts::default() };
    table.install(Desc::Socket(s), ty & SOCK_CLOEXEC != 0).map_or(syscall::EMFILE, |fd| fd as i64)
}

pub fn socketpair(task: &mut Task, table: &mut Table, domain: u64, ty: u64, at: u64) -> i64 {
    if domain != AF_UNIX {
        return if domain == AF_INET as u64 || domain == AF_INET6 as u64 { EOPNOTSUPP } else { EAFNOSUPPORT };
    }
    let nonblock = ty & SOCK_NONBLOCK != 0;
    let cloexec = ty & SOCK_CLOEXEC != 0;
    let me = creds(table);
    let (a, b) = match ty & SOCK_TYPE {
        SOCK_STREAM => connected(nonblock, (None, me), (None, me)),
        SOCK_SEQPACKET | SOCK_DGRAM => paired(ty & SOCK_TYPE == SOCK_SEQPACKET, nonblock, (None, me), (None, me)),
        _ => return EINVAL,
    };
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

fn unix_bind(task: &Task, table: &Table, fd: u64, at: u64, len: u64, umask: u32) -> i64 {
    let target = match unix_addr(task, at, len) {
        Ok(t) => t,
        Err(e) => return e,
    };
    let free = with(table, fd, |s| matches!(&s.kind, Kind::Unix { bound: None, .. }) || matches!(&s.kind, Kind::Packet(p) if !p.seq && p.local.is_none()));
    match free {
        Ok(true) => {}
        Ok(false) => return EINVAL,
        Err(e) => return e,
    }
    let (name, key) = match target {
        Where::Path(p) => match files::bind_socket(table, &p, 0o777 & !(umask as u64)) {
            Ok(inode) => (p.into_bytes(), format!("/{inode}")),
            Err(e) => return e,
        },
        Where::Abstract(n) => {
            let key = format!("@{}", String::from_utf8_lossy(&n));
            if UNIX.lock().0.iter().any(|(k, _)| k == &key) || mailbox(&key).is_some() {
                return EADDRINUSE;
            }
            let mut name = Vec::from([0u8]);
            name.extend_from_slice(&n);
            (name, key)
        }
    };
    with(table, fd, |s| {
        match &mut s.kind {
            Kind::Unix { bound, .. } => *bound = Some((name, key)),
            Kind::Packet(p) => {
                let mut boxes = DGRAMS.lock();
                boxes.0.retain(|(k, w)| k != &key || w.strong_count() > 0);
                boxes.0.push((key.clone(), Rc::downgrade(&p.inp)));
                p.local = Some(name);
                p.key = Some(key);
            }
            _ => {}
        }
        0
    })
    .unwrap_or_else(|e| e)
}

pub fn bind(task: &Task, table: &Table, fd: u64, at: u64, len: u64, umask: u32) -> i64 {
    if family(task, at, len) == Some(AF_UNIX) {
        return unix_bind(task, table, fd, at, len, umask);
    }
    let inet = match with(table, fd, |s| s.inet) {
        Ok(i) => i,
        Err(e) => return e,
    };
    let (ip, port, _) = match read_addr(task, at, len, inet) {
        Ok(a) => a,
        Err(e) => return e,
    };
    let at = (!unspecified(&ip)).then_some(ip);
    let here = at.is_some_and(net::is_local);
    let r = with(table, fd, |s| match &mut s.kind {
        Kind::Udp { sock, .. } => {
            if sock.is_some() {
                return EINVAL;
            }
            match Udp::bind_on((at.filter(|_| here), port, inet.reuse || inet.reuse_port), inet.families()) {
                Ok(u) => {
                    s.inet.addr = at;
                    // The joins and the options this socket was given before it had anywhere to
                    // put them belong to the port as soon as it exists.
                    match s.udp_put(u) {
                        Ok(()) => 0,
                        Err(e) => e,
                    }
                }
                Err(net::Error::Busy) => EADDRINUSE,
                Err(e) => code(e),
            }
        }
        Kind::Tcp { conn: None, .. } if at.is_some() && !here => EADDRNOTAVAIL,
        Kind::Tcp { conn: None, bound, hold, .. } if *bound == 0 => {
            // POSIX: port 0 asks for one now, and getsockname(2) tells it before listen(2). The
            // port is held from here on, so that a second bind hears of it and not its listen(2).
            match net::tcp_hold((at, port), inet.families(), inet.reuse) {
                Ok((port, id)) => {
                    *bound = port;
                    *hold = Hold(id);
                }
                Err(net::Error::Busy) => return EADDRINUSE,
                Err(e) => return code(e),
            }
            s.inet.addr = at;
            0
        }
        Kind::Raw { sock, ping: true, .. } => match sock.bind(port) {
            Ok(()) => 0,
            Err(net::Error::Busy) => EADDRINUSE,
            Err(e) => code(e),
        },
        Kind::Raw { .. } => 0,
        Kind::Tcp { .. } | Kind::Listen(_) | Kind::Pair { .. } | Kind::Unix { .. } | Kind::UnixListen(_) | Kind::Packet(_) => EINVAL,
    })
    .unwrap_or_else(|e| e);
    table.remirror(fd);
    r
}

pub fn listen(table: &Table, fd: u64, backlog: u64) -> i64 {
    let cred = creds(table);
    let limit = backlog.clamp(1, 128) as usize;
    let r = with(table, fd, |s| match &s.kind {
        Kind::Listen(_) => 0,
        Kind::UnixListen(l) => {
            l.backlog.borrow_mut().limit = limit;
            0
        }
        Kind::Unix { bound: Some((name, key)), seq } => {
            let backlog = Rc::new(RefCell::new(Backlog { pending: VecDeque::new(), waiting: Arc::new(AtomicUsize::new(0)), limit, cred, seq: *seq }));
            let mut reg = UNIX.lock();
            reg.0.retain(|(k, _)| k != key);
            reg.0.push((key.clone(), backlog.clone()));
            drop(reg);
            s.kind = Kind::UnixListen(UnixListener { key: key.clone(), name: name.clone(), backlog });
            0
        }
        Kind::Unix { bound: None, .. } => EINVAL,
        Kind::Packet(_) => EOPNOTSUPP,
        Kind::Tcp { conn: None, bound, hold, .. } => match Listener::bind6((s.inet.addr, *bound), backlog.min(128) as usize, s.inet.families(), hold.0) {
            Ok(l) => {
                s.kind = Kind::Listen(l);
                0
            }
            Err(net::Error::Busy) => EADDRINUSE,
            Err(e) => code(e),
        },
        Kind::Tcp { .. } => EINVAL,
        Kind::Udp { .. } | Kind::Raw { .. } | Kind::Pair { .. } => EOPNOTSUPP,
    })
    .unwrap_or_else(|e| e);
    table.remirror(fd);
    r
}

pub fn accept(task: &mut Task, table: &mut Table, fd: u64, at: u64, len_at: u64, flags: u64, retry: &mut Option<u64>) -> i64 {
    if flags & !(SOCK_NONBLOCK | SOCK_CLOEXEC) != 0 {
        return EINVAL;
    }
    let unix = with(table, fd, |s| match &s.kind {
        Kind::UnixListen(l) => {
            let next = l.backlog.borrow_mut().take();
            Some(next.ok_or_else(|| wait(s, false, retry)))
        }
        _ => None,
    });
    match unix {
        Ok(Some(Ok(mut sock))) => {
            *retry = None;
            sock.nonblock = flags & SOCK_NONBLOCK != 0;
            sock.passcred = with(table, fd, |s| s.passcred).unwrap_or(false);
            let peer = match &sock.kind {
                Kind::Pair { link, .. } => link.peer.clone(),
                Kind::Packet(p) => p.peer.clone(),
                _ => None,
            };
            files::wake();
            let Some(new) = table.install(Desc::Socket(sock), flags & SOCK_CLOEXEC != 0) else { return syscall::EMFILE };
            let e = write_unix(task, at, len_at, peer.as_deref());
            if e != 0 {
                table.clear(new);
                return e;
            }
            return new as i64;
        }
        Ok(Some(Err(e))) | Err(e) => return e,
        Ok(None) => {}
    }
    let got = with(table, fd, |s| match &s.kind {
        Kind::Listen(l) => match l.accept() {
            Some(c) => Ok((c, s.inet, s.opts.clone())),
            None => Err(wait(s, false, retry)),
        },
        _ => Err(EINVAL),
    });
    let (conn, inet, opts) = match got {
        Ok(Ok(c)) => c,
        Ok(Err(e)) | Err(e) => return e,
    };
    *retry = None;
    let peer = conn.ends6().map(|(_, r)| r);
    let s = Socket { kind: Kind::Tcp { conn: Some(conn), told: true, error: 0, bound: 0, hold: Hold(0) }, nonblock: flags & SOCK_NONBLOCK != 0, timeout: 0, shut_read: false, inet, passcred: false, opts };
    if s.opts.care != TcpCare::NONE {
        s.take_care();
    }
    let Some(new) = table.install(Desc::Socket(s), flags & SOCK_CLOEXEC != 0) else { return syscall::EMFILE };
    if let Some((ip, port)) = peer {
        let e = write_addr(task, at, len_at, inet.v6, (ip, port, 0));
        if e != 0 {
            table.clear(new);
            return e;
        }
    }
    new as i64
}

fn unix_connect(task: &Task, table: &Table, fd: u64, at: u64, len: u64, retry: &mut Option<u64>) -> i64 {
    let key = match unix_key(task, table, at, len) {
        Ok(k) => k,
        Err(e) => return e,
    };
    let me = creds(table);
    with(table, fd, |s| {
        let (local, seq) = match &mut s.kind {
            Kind::Packet(p) if !p.seq => {
                let Some(q) = mailbox(&key.0) else { return ECONNREFUSED };
                p.out = Some(Rc::downgrade(&q));
                p.peer = Some(key.1.clone());
                p.changed();
                return 0;
            }
            Kind::Unix { bound, seq } => (bound.as_ref().map(|(n, _)| n.clone()), *seq),
            Kind::Pair { .. } | Kind::Packet(_) => return EISCONN,
            Kind::UnixListen(_) => return EINVAL,
            _ => return EAFNOSUPPORT,
        };
        let found = UNIX.lock().0.iter().find(|(k, _)| k == &key.0).map(|(_, b)| b.clone());
        let Some(backlog) = found.filter(|b| b.borrow().seq == seq) else { return ECONNREFUSED };
        if backlog.borrow().pending.len() >= backlog.borrow().limit {
            return wait(s, false, retry);
        }
        *retry = None;
        let cred = backlog.borrow().cred;
        let (client, server) = if seq { paired(true, s.nonblock, (local, me), (Some(key.1.clone()), cred)) } else { connected(s.nonblock, (local, me), (Some(key.1.clone()), cred)) };
        backlog.borrow_mut().put(server);
        s.kind = client.kind;
        files::wake();
        0
    })
    .unwrap_or_else(|e| e)
}

pub fn connect(task: &Task, table: &Table, fd: u64, at: u64, len: u64, retry: &mut Option<u64>) -> i64 {
    if family(task, at, len) == Some(AF_UNIX) {
        let r = unix_connect(task, table, fd, at, len, retry);
        if r == 0 {
            table.remirror_all();
        }
        return r;
    }
    let r = with(table, fd, |s| {
        let nonblock = s.nonblock;
        let inet = s.inet;
        let to = read_addr(task, at, len, inet).map(toward);
        match &mut s.kind {
            Kind::Udp { sock, port, peer } => {
                let (ip, p, scope) = match to {
                    Ok(a) => a,
                    Err(e) => return e,
                };
                if ipv6::v4(&ip).is_none() && ip != ipv6::LOOPBACK && net::source_for(ip, scope).is_none() {
                    return ENETUNREACH;
                }
                if sock.is_none() {
                    match if inet.v6 { Udp::open6(inet.v6only) } else { Udp::open() } {
                        Ok(u) => {
                            *port = u.port();
                            *sock = Some(u);
                        }
                        Err(e) => return code(e),
                    }
                }
                *peer = Some((ip, p, scope));
                0
            }
            Kind::Raw { peer, .. } => match to {
                Ok(a) => {
                    *peer = Some(a);
                    0
                }
                Err(e) => e,
            },
            Kind::Tcp { conn, told, error, bound, .. } => {
                if let Some(c) = conn {
                    return match c.state() {
                        Ok(TcpState::SynSent) if nonblock => EALREADY,
                        Ok(TcpState::SynSent) => match wait_for(false, s.opts.sndtimeo, retry) {
                            BLOCK => BLOCK,
                            _ => EINPROGRESS,
                        },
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
                let (ip, p, scope) = match to {
                    Ok(a) => a,
                    Err(e) => return e,
                };
                match Tcp::start6(ip, scope, p, Some((inet.addr, *bound))) {
                    Ok(c) => {
                        if s.opts.care != TcpCare::NONE {
                            c.care(s.opts.care);
                        }
                        *conn = Some(c);
                        if nonblock { EINPROGRESS } else { BLOCK }
                    }
                    Err(net::Error::Busy) if *bound != 0 => EADDRNOTAVAIL,
                    Err(e) => code(e),
                }
            }
            Kind::Pair { .. } => EISCONN,
            Kind::Listen(_) | Kind::UnixListen(_) => EINVAL,
            Kind::Unix { .. } | Kind::Packet(_) => EAFNOSUPPORT,
        }
    })
    .unwrap_or_else(|e| e);
    table.remirror_all();
    r
}

pub fn name(task: &mut Task, table: &Table, fd: u64, at: u64, len_at: u64, peer: bool) -> i64 {
    let unix = with(table, fd, |s| match &s.kind {
        Kind::Pair { link, .. } => Some(Ok(if peer { link.peer.clone() } else { link.local.clone() })),
        Kind::Packet(p) if peer && !p.seq && p.peer.is_none() => Some(Err(ENOTCONN)),
        Kind::Packet(p) => Some(Ok(if peer { p.peer.clone() } else { p.local.clone() })),
        Kind::Unix { .. } | Kind::UnixListen(_) if peer => Some(Err(ENOTCONN)),
        Kind::Unix { bound, .. } => Some(Ok(bound.as_ref().map(|(n, _)| n.clone()))),
        Kind::UnixListen(l) => Some(Ok(Some(l.name.clone()))),
        _ => None,
    });
    match unix {
        Ok(Some(Ok(n))) => return write_unix(task, at, len_at, n.as_deref()),
        Ok(Some(Err(e))) | Err(e) => return e,
        Ok(None) => {}
    }
    let ends = with(table, fd, |s| {
        let any = s.inet.local();
        let local = |to: &Option<Peer>| s.inet.addr.or_else(|| to.and_then(|(ip, _, scope)| net::source_for(ip, scope))).unwrap_or(any);
        let r = match &s.kind {
            Kind::Tcp { conn: Some(c), .. } => c.ends6().map(|(l, r)| if peer { r } else { l }).map(|(ip, port)| (ip, port, 0)).ok_or(ENOTCONN),
            Kind::Tcp { conn: None, bound, .. } => if peer { Err(ENOTCONN) } else { Ok((any, *bound, 0)) },
            Kind::Listen(l) => if peer { Err(ENOTCONN) } else { Ok((any, l.port(), 0)) },
            Kind::Udp { port, peer: to, .. } => if peer { to.ok_or(ENOTCONN) } else { Ok((local(to), *port, 0)) },
            Kind::Raw { sock, ping, peer: to } => {
                if peer {
                    to.map(|(ip, _, scope)| (ip, 0, scope)).ok_or(ENOTCONN)
                } else {
                    Ok((local(to), if *ping { sock.ident() } else { 0 }, 0))
                }
            }
            Kind::Pair { .. } | Kind::Unix { .. } | Kind::UnixListen(_) | Kind::Packet(_) => Err(EOPNOTSUPP),
        };
        r.map(|a| (s.inet.v6, a))
    });
    match ends {
        Ok(Ok((v6, a))) => write_addr(task, at, len_at, v6, a),
        Ok(Err(e)) | Err(e) => e,
    }
}

fn udp_refused(sock: &Option<Udp>, peer: &Option<Peer>, take: bool) -> bool {
    match (sock, peer.and_then(|(ip, port, _)| ipv6::v4(&ip).map(|v| (v, port)))) {
        (Some(u), Some((ip, port))) => u.refused(ip, port, take),
        _ => false,
    }
}

fn send_bytes(s: &mut Socket, data: &[u8], (from, to): (Option<Ip6>, Option<Peer>), nonblock: bool, retry: &mut Option<u64>) -> i64 {
    let inet = s.inet;
    match &mut s.kind {
        Kind::Tcp { conn: Some(c), .. } => match c.try_send(data) {
            Ok(0) if !data.is_empty() => wait_to_send(s, nonblock, retry),
            Ok(n) => n as i64,
            Err(net::Error::Closed) => syscall::EPIPE,
            Err(e) => code(e),
        },
        Kind::Tcp { conn: None, .. } | Kind::Listen(_) | Kind::Unix { .. } | Kind::UnixListen(_) => ENOTCONN,
        Kind::Udp { sock, port, peer } => {
            let Some((ip, p, scope)) = to.or(*peer) else { return EDESTADDRREQ };
            if !s.opts.broadcast && ipv6::v4(&ip) == Some([255; 4]) {
                return EACCES;
            }
            if sock.is_none() {
                match if inet.v6 { Udp::open6(inet.v6only) } else { Udp::open() } {
                    Ok(u) => {
                        *port = u.port();
                        *sock = Some(u);
                    }
                    Err(e) => return code(e),
                }
                // A port brought into being by a send is armed on the spot, the same as one made by
                // a bind or a connect: the options the socket was given before it had anywhere to
                // keep them, and the joins it was given, all of it before the datagram goes (RFC 3493 §5.1,
                // RFC 3678 §4.1).
                let u = sock.as_ref().unwrap();
                u.set_ttl(inet.ttl, s.opts.group_ttl);
                u.set_mc(inet.v6, s.opts.mc_if, s.opts.mc_addr, s.opts.mc_loop);
                for j in core::mem::take(&mut s.opts.mc_want) {
                    let _ = u.join_on(j);
                }
            }
            if to.is_none() && udp_refused(sock, peer, true) {
                return ECONNREFUSED;
            }
            // The options were put on the port when the port was made, whether that was a bind, a
            // connect or an earlier send, and this send reads nothing off the socket but the
            // datagram: a `sendto` costs the one lock the send itself needs and not one per option
            // the socket was told years ago (RFC 3493 §5.2 of RFC 3493 §5.1 and §5.3).
            let u = sock.as_ref().unwrap();
            match u.send_as(from, (ip, scope, p), data) {
                Ok(()) => data.len() as i64,
                Err(net::Error::NotFound) => EINVAL,
                Err(e) => code(e),
            }
        }
        Kind::Raw { sock, ping, peer } => {
            let Some((ip, _, scope)) = to.or(*peer) else { return EDESTADDRREQ };
            let echo = if inet.v6 { 128 } else { 8 };
            if *ping && (data.len() < 8 || data[0] != echo || data[1] != 0) {
                return EINVAL;
            }
            sock.set_ttl(inet.ttl);
            match sock.send(ip, scope, data) {
                Ok(()) => data.len() as i64,
                Err(e) => code(e),
            }
        }
        Kind::Pair { .. } | Kind::Packet(_) => EINVAL,
    }
}

fn recv_bytes(s: &mut Socket, max: u64, flags: u64, retry: &mut Option<u64>) -> Result<Received, i64> {
    if s.shut_read {
        return Ok((Vec::new(), None, None));
    }
    let nonblock = flags & MSG_DONTWAIT != 0;
    let got = |p: net::Packet, max: u64| {
        let mut data = p.data;
        data.truncate(max as usize);
        (data, Some((p.from, p.port, p.scope)), Some(Way { hops: p.hops, tos: p.tos, to: p.to, link: p.link }))
    };
    match &mut s.kind {
        Kind::Tcp { conn: Some(c), .. } => match if flags & MSG_PEEK != 0 { c.try_peek(max as usize) } else { c.try_recv(max as usize) } {
            Ok(Recv::Data(d)) => {
                *retry = None;
                Ok((d, None, None))
            }
            Ok(Recv::Eof) => Ok((Vec::new(), None, None)),
            Ok(Recv::Empty) => Err(wait(s, nonblock, retry)),
            Err(e) => Err(code(e)),
        },
        Kind::Tcp { conn: None, .. } | Kind::Listen(_) | Kind::Unix { .. } | Kind::UnixListen(_) => Err(ENOTCONN),
        Kind::Udp { sock, peer, .. } if udp_refused(sock, peer, flags & MSG_PEEK == 0) => Err(ECONNREFUSED),
        Kind::Udp { sock: Some(u), .. } => match if flags & MSG_PEEK != 0 { u.peek6() } else { u.recv6() } {
            Some(p) => {
                *retry = None;
                Ok(got(p, max))
            }
            None => Err(wait(s, nonblock, retry)),
        },
        Kind::Raw { sock, .. } => match if flags & MSG_PEEK != 0 { sock.peek() } else { sock.recv() } {
            Some(p) => {
                *retry = None;
                Ok(got(net::Packet { port: 0, ..p }, max))
            }
            None => Err(wait(s, nonblock, retry)),
        },
        Kind::Udp { sock: None, .. } => Err(wait(s, nonblock, retry)),
        Kind::Pair { .. } | Kind::Packet(_) => Err(EINVAL),
    }
}

pub fn read(task: &mut Task, table: &Table, fd: u64, ptr: u64, len: u64, retry: &mut Option<u64>) -> i64 {
    recv_into(task, table, fd, &[(ptr, len)], 0, (0, 0), retry, &mut Got::default())
}

pub fn write(task: &Task, table: &Table, fd: u64, ptr: u64, len: u64, retry: &mut Option<u64>) -> i64 {
    send_from(task, table, fd, &[(ptr, len)], None, 0, retry, Sent::plain(table))
}

pub fn send_buffer(table: &Table, fd: u64, data: &[u8], retry: &mut Option<u64>) -> i64 {
    let Some(desc) = table.desc(fd) else { return EBADF };
    let mut d = desc.borrow_mut();
    let Desc::Socket(s) = &mut *d else { return ENOTSOCK };
    if let Kind::Pair { write, .. } = &s.kind {
        return write.push(&data[..data.len().min(IO_MAX as usize)], s.nonblock);
    }
    send_bytes(s, &data[..data.len().min(IO_MAX as usize)], (None, None), false, retry)
}

pub fn recv_buffer(table: &Table, fd: u64, max: u64, retry: &mut Option<u64>) -> Result<Vec<u8>, i64> {
    let desc = table.desc(fd).ok_or(EBADF)?;
    let mut d = desc.borrow_mut();
    let Desc::Socket(s) = &mut *d else { return Err(ENOTSOCK) };
    if s.shut_read && matches!(s.kind, Kind::Pair { .. }) {
        return Ok(Vec::new());
    }
    if let Kind::Pair { read, link, .. } = &s.kind {
        let mut r = link.inp.borrow_mut();
        let here = read.taken();
        let next = r.queue.iter().map(|(p, _)| *p).find(|&p| p > here);
        let max = next.map_or(max, |p| max.min(p - here)).min(IO_MAX);
        let data = read.take(max as usize, s.nonblock)?;
        if !data.is_empty() && r.queue.front().is_some_and(|(p, _)| *p <= here) {
            r.queue.pop_front();
            read.unmark();
        }
        return Ok(data);
    }
    recv_bytes(s, max.min(IO_MAX), 0, retry).map(|(data, _, _)| data)
}

#[allow(clippy::too_many_arguments)]
fn send_from(task: &Task, table: &Table, fd: u64, iov: &[(u64, u64)], to: Option<Dest>, flags: u64, retry: &mut Option<u64>, Sent { fds, cred, from }: Sent) -> i64 {
    let packet = with(table, fd, |s| matches!(s.kind, Kind::Packet(_))).unwrap_or(false);
    let limit = if packet { PACKET_MAX } else { IO_MAX };
    if packet && iov.iter().try_fold(0u64, |a, (_, l)| a.checked_add(*l)).is_none_or(|t| t > PACKET_MAX) {
        return EMSGSIZE;
    }
    let mut data = Vec::new();
    for &(at, len) in iov {
        let len = len.min(limit - data.len() as u64);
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
    let nonblock = s.nonblock || flags & MSG_DONTWAIT != 0;
    if let Kind::Packet(p) = &s.kind {
        let to = match to {
            Some(Dest::Unix(k)) => Some(k),
            Some(Dest::Inet(_)) => return EINVAL,
            None => None,
        };
        return match send_packet(p, data, fds, to, cred) {
            Ok(n) => {
                *retry = None;
                n
            }
            Err(Some(e)) => e,
            Err(None) => wait_to_send(s, flags & MSG_DONTWAIT != 0, retry),
        };
    }
    if let Kind::Pair { write, link, .. } = &s.kind {
        let mark = (!fds.is_empty()).then(|| write.mark());
        let mut n = 0i64;
        for &(at, len) in iov.iter().filter(|(_, l)| *l > 0) {
            let room = len.min(IO_MAX - n as u64);
            let put = if room == 0 { 0 } else { files::pipe_write(task, write, at, room) };
            if put <= 0 {
                n = if n == 0 { put } else { n };
                break;
            }
            n += put;
            if (put as u64) < len {
                break;
            }
        }
        if let Some(at) = mark {
            if n > 0 {
                link.out.borrow_mut().queue.push_back((at, fds));
            } else {
                write.unmark();
            }
        }
        return if n == BLOCK { wait_to_send(s, nonblock, retry) } else { n };
    }
    let to = match to {
        Some(Dest::Inet(a)) => Some(a),
        Some(Dest::Unix(_)) => return EINVAL,
        None => None,
    };
    let fresh = matches!(s.kind, Kind::Udp { sock: None, .. });
    let r = send_bytes(s, &data, (from, to), flags & MSG_DONTWAIT != 0, retry);
    if fresh && matches!(s.kind, Kind::Udp { sock: Some(_), .. }) {
        drop(d);
        table.remirror(fd);
    }
    r
}

#[allow(clippy::too_many_arguments)]
fn recv_into(task: &mut Task, table: &Table, fd: u64, iov: &[(u64, u64)], flags: u64, (from, from_len): (u64, u64), retry: &mut Option<u64>, got: &mut Got) -> i64 {
    let total: u64 = iov.iter().map(|(_, l)| *l).sum::<u64>().min(IO_MAX);
    let desc = match table.desc(fd) {
        Some(d) => d,
        None => return EBADF,
    };
    let mut d = desc.borrow_mut();
    let Desc::Socket(s) = &mut *d else { return ENOTSOCK };
    if flags & MSG_ERRQUEUE != 0 {
        return syscall::EAGAIN;
    }
    let nonblock = s.nonblock || flags & MSG_DONTWAIT != 0;
    if s.shut_read && matches!(s.kind, Kind::Pair { .. } | Kind::Packet(_)) {
        return 0;
    }
    if let Kind::Packet(p) = &s.kind {
        let mut q = p.inp.borrow_mut();
        let Some(m) = q.messages.front() else {
            let closed = p.seq && q.closed;
            drop(q);
            return if closed { 0 } else { wait(s, flags & MSG_DONTWAIT != 0, retry) };
        };
        *retry = None;
        let mut done = 0usize;
        for &(at, len) in iov {
            if done >= m.data.len() {
                break;
            }
            let n = (len as usize).min(m.data.len() - done);
            if !task.write(at, &m.data[done..done + n]) {
                return EFAULT;
            }
            done += n;
        }
        let size = m.data.len();
        got.truncated = done < size;
        if from_len != 0 {
            let e = match &m.from {
                Some(name) => write_unix(task, from, from_len, Some(name)),
                None if task.write(from_len, &0u32.to_le_bytes()) => 0,
                None => EFAULT,
            };
            if e != 0 {
                return e;
            }
        }
        got.cred = Some(m.cred);
        if flags & MSG_PEEK == 0
            && let Some(m) = q.messages.pop_front()
        {
            q.bytes -= m.data.len();
            q.publish();
            got.fds.extend(m.fds);
            drop(q);
            files::stir(Rc::as_ptr(&p.inp) as usize);
        }
        return if flags & MSG_TRUNC != 0 { size as i64 } else { done as i64 };
    }
    if let Kind::Pair { read, link, .. } = &s.kind {
        let Some(&(at, len)) = iov.iter().find(|(_, l)| *l > 0) else { return 0 };
        let mut r = link.inp.borrow_mut();
        let here = read.taken();
        let attached = r.queue.front().is_some_and(|(p, _)| *p <= here);
        let next = r.queue.iter().map(|(p, _)| *p).find(|&p| p > here);
        let len = next.map_or(len, |p| len.min(p - here));
        if let Some(n) = super::streamrecv::before_read(task, read, at, len.min(IO_MAX), flags, nonblock) {
            if n > 0 {
                got.cred = Some(link.cred);
            }
            return n;
        }
        let n = files::pipe_read(task, read, at, len.min(IO_MAX));
        if n > 0 {
            got.cred = Some(link.cred);
            if attached && let Some((_, fds)) = r.queue.pop_front() {
                got.fds.extend(fds);
                read.unmark();
            }
        }
        return if n == BLOCK { wait(s, nonblock, retry) } else { n };
    }
    let (inet, pktinfo, recv_tos) = (s.inet, s.opts.pktinfo, s.opts.recv_tos);
    let (data, src, way) = match recv_bytes(s, total, flags, retry) {
        Ok(v) => v,
        Err(e) => return e,
    };
    drop(d);
    if let Some(way) = way {
        if pktinfo {
            got.notes.push(inet.way_note(way));
        }
        if inet.recv_ttl {
            got.notes.push(inet.hops_note(way.hops));
        }
        if recv_tos {
            got.notes.push(inet.tos_note(way.tos));
        }
    }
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
    if let Some(peer) = src {
        let r = write_addr(task, from, from_len, inet.v6, peer);
        if r < 0 {
            return r;
        }
    }
    done as i64
}

#[allow(clippy::too_many_arguments)]
pub fn sendto(task: &Task, table: &Table, fd: u64, buf: u64, len: u64, flags: u64, at: u64, alen: u64, retry: &mut Option<u64>) -> i64 {
    let to = match dest(task, table, fd, at, alen) {
        Ok(d) => d,
        Err(e) => return e,
    };
    send_from(task, table, fd, &[(buf, len)], to, flags, retry, Sent::plain(table))
}

static RECV_WHY: [core::sync::atomic::AtomicU64; 9] = [const { core::sync::atomic::AtomicU64::new(0) }; 9];

pub fn recv_whys() -> [u64; 9] {
    RECV_WHY.each_ref().map(|c| c.load(core::sync::atomic::Ordering::Relaxed))
}

#[allow(clippy::too_many_arguments)]
pub fn recvfrom(task: &mut Task, table: &Table, fd: u64, buf: u64, len: u64, flags: u64, at: u64, alen: u64, retry: &mut Option<u64>) -> i64 {
    let class = match table.desc(fd).as_deref().map(|d| d.borrow().kind_of()) {
        Some(5) => 0,
        Some(6) => 1,
        _ => 2,
    };
    let r = recv_into(task, table, fd, &[(buf, len)], flags, (at, alen), retry, &mut Got::default());
    let outcome = if r > 0 { 0 } else if r == BLOCK || r == syscall::EAGAIN { 1 } else { 2 };
    RECV_WHY[class * 3 + outcome].fetch_add(1, core::sync::atomic::Ordering::Relaxed);
    r
}

fn control(task: &Task, at: u64) -> Result<(u64, u64), i64> {
    let raw = task.read(at + 32, 16).ok_or(EFAULT)?;
    Ok((u64::from_le_bytes(raw[..8].try_into().unwrap()), u64::from_le_bytes(raw[8..].try_into().unwrap())))
}

/// What the control messages of a sendmsg(2) asked for.
struct Sent {
    fds: Vec<Shared>,
    cred: [u32; 3],
    /// The address to send from (IP_PKTINFO, IPV6_PKTINFO).
    from: Option<Ip6>,
}

impl Sent {
    fn plain(table: &Table) -> Self {
        Self { fds: Vec::new(), cred: creds(table), from: None }
    }
}

fn sent(task: &Task, table: &Table, at: u64) -> Result<Sent, i64> {
    let (ptr, len) = control(task, at)?;
    let Sent { mut fds, mut cred, mut from } = Sent::plain(table);
    if ptr == 0 || len < CMSG_HDR as u64 {
        return Ok(Sent { fds, cred, from });
    }
    let buf = task.read(ptr, len.min(4096)).ok_or(EFAULT)?;
    let mut off = 0;
    while off + CMSG_HDR <= buf.len() {
        let size = u64::from_le_bytes(buf[off..off + 8].try_into().unwrap()) as usize;
        let level = i32::from_le_bytes(buf[off + 8..off + 12].try_into().unwrap());
        let ty = i32::from_le_bytes(buf[off + 12..off + 16].try_into().unwrap());
        if size < CMSG_HDR || off + size > buf.len() {
            return Err(EINVAL);
        }
        if level == SOL_SOCKET as i32 && ty == SCM_RIGHTS {
            for c in buf[off + CMSG_HDR..off + size].as_chunks::<4>().0 {
                let fd = i32::from_le_bytes(*c);
                fds.push(if fd < 0 { None } else { table.desc(fd as u64) }.ok_or(EBADF)?);
            }
        }
        if level == SOL_SOCKET as i32 && ty == SCM_CREDENTIALS {
            if size != CMSG_HDR + UCRED {
                return Err(EINVAL);
            }
            let w = |k: usize| u32::from_le_bytes(buf[off + CMSG_HDR + k * 4..off + CMSG_HDR + k * 4 + 4].try_into().unwrap());
            let asked = [w(0), w(1), w(2)];
            let uids = [table.uid(), table.ruid, table.suid];
            let gids = [table.gid(), table.rgid, table.sgid];
            if table.uid() != 0 && (asked[0] != cred[0] || !uids.contains(&asked[1]) || !gids.contains(&asked[2])) {
                return Err(syscall::EPERM);
            }
            cred = asked;
        }
        let body = &buf[off + CMSG_HDR..off + size];
        match (level as u64, ty as u64) {
            (IPPROTO_IP, IP_PKTINFO) => from = Some(ipv6::mapped(body.get(4..8).ok_or(EINVAL)?.try_into().unwrap())),
            (IPPROTO_IPV6, IPV6_PKTINFO) => from = Some(body.get(..20).ok_or(EINVAL)?[..16].try_into().unwrap()),
            _ => {}
        }
        off += (size + 7) & !7;
    }
    if fds.len() > RIGHTS_MAX {
        return Err(EINVAL);
    }
    Ok(Sent { fds, cred, from: from.filter(|ip| !unspecified(ip)) })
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
    let to = match dest(task, table, fd, name, name_len) {
        Ok(d) => d,
        Err(e) => return e,
    };
    let sent = match sent(task, table, at) {
        Ok(s) => s,
        Err(e) => return e,
    };
    send_from(task, table, fd, &iov, to, flags, retry, sent)
}

pub fn recvmsg(task: &mut Task, table: &mut Table, fd: u64, at: u64, flags: u64, retry: &mut Option<u64>) -> i64 {
    let (name, _, iov) = match message(task, at) {
        Ok(m) => m,
        Err(e) => return e,
    };
    let (ptr, room) = match control(task, at) {
        Ok(c) => c,
        Err(e) => return e,
    };
    let mut extra = Got::default();
    let n = recv_into(task, table, fd, &iov, flags, (name, if name == 0 { 0 } else { at + 8 }), retry, &mut extra);
    if n < 0 {
        return n;
    }
    let got = extra.fds;
    let (mut used, mut truncated) = (0u64, false);
    if let Some(cred) = extra.cred
        && with(table, fd, |s| s.passcred).unwrap_or(false)
    {
        let size = CMSG_HDR + UCRED;
        if ptr == 0 || room < size as u64 {
            truncated = true;
        } else {
            let mut c = Vec::with_capacity(size);
            c.extend_from_slice(&(size as u64).to_le_bytes());
            c.extend_from_slice(&(SOL_SOCKET as i32).to_le_bytes());
            c.extend_from_slice(&SCM_CREDENTIALS.to_le_bytes());
            for v in cred {
                c.extend_from_slice(&v.to_le_bytes());
            }
            if !task.write(ptr, &c) {
                return EFAULT;
            }
            used = (((size + 7) & !7) as u64).min(room);
        }
    }
    if !got.is_empty() {
        let (ptr, room) = (if ptr == 0 { 0 } else { ptr + used }, room - used);
        let fit = if ptr == 0 { 0 } else { (room.saturating_sub(CMSG_HDR as u64) / 4) as usize };
        truncated |= fit < got.len();
        let mut fds = Vec::new();
        for d in got.into_iter().take(fit) {
            match table.adopt(d, flags & MSG_CMSG_CLOEXEC != 0) {
                Some(fd) => fds.push(fd as i32),
                None => {
                    truncated = true;
                    break;
                }
            }
        }
        if !fds.is_empty() {
            let size = CMSG_HDR + 4 * fds.len();
            let mut c = Vec::with_capacity(size);
            c.extend_from_slice(&(size as u64).to_le_bytes());
            c.extend_from_slice(&(SOL_SOCKET as i32).to_le_bytes());
            c.extend_from_slice(&SCM_RIGHTS.to_le_bytes());
            for fd in &fds {
                c.extend_from_slice(&fd.to_le_bytes());
            }
            if !task.write(ptr, &c) {
                return EFAULT;
            }
            used += (((size + 7) & !7) as u64).min(room);
        }
    }
    for (level, kind, value) in extra.notes {
        let size = CMSG_HDR + value.len();
        if ptr != 0 && room >= used + size as u64 {
            let mut c = Vec::with_capacity(size);
            c.extend_from_slice(&(size as u64).to_le_bytes());
            c.extend_from_slice(&(level as i32).to_le_bytes());
            c.extend_from_slice(&(kind as i32).to_le_bytes());
            c.extend_from_slice(&value);
            if !task.write(ptr + used, &c) {
                return EFAULT;
            }
            used = (used + ((size + 7) & !7) as u64).min(room);
        } else {
            truncated = true;
        }
    }
    let mflags = if truncated { MSG_CTRUNC } else { 0 } | if extra.truncated { MSG_TRUNC as u32 } else { 0 };
    if !task.write(at + 40, &used.to_le_bytes()) || !task.write(at + 48, &mflags.to_le_bytes()) {
        return EFAULT;
    }
    n
}

pub fn setsockopt(task: &Task, table: &Table, fd: u64, level: u64, name: u64, at: u64, len: u64) -> i64 {
    if (level, name) == (IPPROTO_ICMPV6, ICMP_FILTER) || (level, name) == (SOL_RAW, ICMP_FILTER) {
        let words = if level == SOL_RAW { 1 } else { 8 };
        if len < 4 * words {
            return EINVAL;
        }
        let Some(raw) = task.read(at, 4 * words) else { return EFAULT };
        let mut filter = [0u32; 8];
        for (k, c) in raw.as_chunks::<4>().0.iter().enumerate() {
            filter[k] = u32::from_le_bytes(*c);
        }
        return with(table, fd, |s| match &s.kind {
            Kind::Raw { sock, ping: false, .. } if s.inet.v6 == (level == IPPROTO_ICMPV6) => {
                sock.set_filter(filter);
                0
            }
            _ => ENOPROTOOPT,
        })
        .unwrap_or_else(|e| e);
    }
    let room = match (level, name) {
        (SOL_SOCKET, SO_RCVTIMEO | SO_SNDTIMEO) => 16,
        (SOL_SOCKET, SO_LINGER) => 8,
        // The room of an `ip_mreq` and of an `ip_mreqn`, the second of which carries the interface
        // number that wins over the address (RFC 3493 §5.1), and of the `ipv6_mreq` of the other family.
        (IPPROTO_IP, IP_ADD_MEMBERSHIP | IP_DROP_MEMBERSHIP) => len.clamp(8, 12),
        (IPPROTO_IP, IP_MULTICAST_IF) => len.clamp(4, 12),
        (IPPROTO_IPV6, IPV6_JOIN_GROUP | IPV6_LEAVE_GROUP) => 20,
        (SOL_SOCKET, SO_BINDTODEVICE) => len.min(IFNAMSIZ),
        // This level takes a byte for an int.
        (IPPROTO_IP, _) if (1..4).contains(&len) => 1,
        _ => 4,
    };
    if len < room {
        return EINVAL;
    }
    let Some(raw) = task.read(at, room) else { return EFAULT };
    let word = |at: usize| raw.get(at..at + 4).map(|b| i32::from_le_bytes(b.try_into().unwrap()));
    let int = word(0).unwrap_or(raw.first().map_or(0, |&b| b as i32));
    let flag = int != 0;
    with(table, fd, |s| {
        let before = s.opts.care;
        match (level, name) {
            (SOL_SOCKET, SO_RCVTIMEO | SO_SNDTIMEO) => {
                let long = |at: usize| i64::from_le_bytes(raw[at..at + 8].try_into().unwrap());
                let (secs, micros) = (long(0), long(8));
                if secs < 0 || !(0..1_000_000).contains(&micros) {
                    return EDOM;
                }
                let us = (secs as u64).saturating_mul(1_000_000).saturating_add(micros as u64);
                *(if name == SO_RCVTIMEO { &mut s.timeout } else { &mut s.opts.sndtimeo }) = us;
            }
            (SOL_SOCKET, SO_LINGER) => {
                (s.opts.linger_on, s.opts.linger_sec) = (flag, word(4).unwrap_or(0).max(0));
                s.opts.care.reset = flag && s.opts.linger_sec == 0;
            }
            (SOL_SOCKET, SO_KEEPALIVE) => s.opts.care.keep = flag,
            (SOL_SOCKET, SO_BROADCAST) => s.opts.broadcast = flag,
            (SOL_SOCKET, SO_OOBINLINE) => s.opts.oobinline = flag,
            (SOL_SOCKET, SO_PRIORITY) if (0..=6).contains(&int) => s.opts.priority = int as u8,
            // A wish, as everywhere: getsockopt(2) tells the size there is.
            (SOL_SOCKET, SO_SNDBUF | SO_RCVBUF) => {}
            (SOL_SOCKET, SO_REUSEADDR) => s.inet.reuse = flag,
            (SOL_SOCKET, SO_REUSEPORT) => s.inet.reuse_port = flag,
            (SOL_SOCKET, SO_BINDTODEVICE) => {
                if table.uid() != 0 {
                    return syscall::EPERM;
                }
                let name = String::from_utf8_lossy(raw.split(|&b| b == 0).next().unwrap_or(&[]));
                s.inet.device = match net::index_of(&name) {
                    _ if name.is_empty() => 0,
                    Some(i) => i,
                    None => return ENODEV,
                };
            }
            (SOL_SOCKET, SO_PASSCRED) => {
                s.passcred = flag;
                if let Kind::Pair { read, .. } = &s.kind
                    && flag
                {
                    read.keep_on_core0();
                }
            }
            (IPPROTO_IP, IP_TOS) => s.opts.tos = int as u8,
            (IPPROTO_IPV6, IPV6_TCLASS) if s.inet.v6 && (-1..=255).contains(&int) => s.opts.tos = int.max(0) as u8,
            (IPPROTO_IP, IP_TTL) if int == -1 || (1..=255).contains(&int) => s.inet.ttl = int.max(0) as u8,
            (IPPROTO_IPV6, IPV6_UNICAST_HOPS) if s.inet.v6 && (-1..=255).contains(&int) => s.inet.ttl = int.max(0) as u8,
            (IPPROTO_IP, IP_MULTICAST_TTL) if (-1..=255).contains(&int) => s.opts.group_ttl = if int < 0 { 1 } else { int as u8 },
            (IPPROTO_IPV6, IPV6_MULTICAST_HOPS) if s.inet.v6 && (-1..=255).contains(&int) => s.opts.group_ttl = if int < 0 { 1 } else { int as u8 },
            (IPPROTO_IP, IP_TTL | IP_MULTICAST_TTL) => return EINVAL,
            (IPPROTO_IPV6, IPV6_TCLASS | IPV6_UNICAST_HOPS | IPV6_MULTICAST_HOPS) if s.inet.v6 => return EINVAL,
            (IPPROTO_IPV6, IPV6_RECVHOPLIMIT) | (IPPROTO_IP, IP_RECVTTL) => s.inet.recv_ttl = flag,
            (IPPROTO_IPV6, IPV6_RECVPKTINFO) | (IPPROTO_IP, IP_PKTINFO) => s.opts.pktinfo = flag,
            (IPPROTO_IPV6, IPV6_RECVTCLASS) | (IPPROTO_IP, IP_RECVTOS) => s.opts.recv_tos = flag,
            (IPPROTO_IPV6, IPV6_RECVERR) | (IPPROTO_IP, IP_RECVERR) => s.opts.recv_err = flag,
            // The groups this socket listens to and the interface it listens to them through:
            // eight bytes, the group first and the interface address after it, either of them
            // zero to leave the choice to us. The shape of the other family carries the group in
            // sixteen bytes and the interface number after them (RFC 3678 §5.1, RFC 3493 §5.1).
            (IPPROTO_IP, IP_ADD_MEMBERSHIP | IP_DROP_MEMBERSHIP) => {
                let (group, addr) = (net::ipv6::mapped([raw[0], raw[1], raw[2], raw[3]]), [raw[4], raw[5], raw[6], raw[7]]);
                // Twelve bytes is the `ip_mreqn` of RFC 3493 §5.1, whose interface number at 8..12 wins
                // over the address; eight is the `ip_mreq` of RFC 1112 §5, which names the
                // interface by address alone.
                let index = if raw.len() >= 12 { i32::from_ne_bytes(raw[8..12].try_into().unwrap()).max(0) as u32 } else { 0 };
                let link = match net::mc_index(false, index, addr) {
                    Ok(i) => i,
                    Err(e) => return mcerr(Err(e), index != 0),
                };
                // An interface named by number that is not one is a device error; named by an
                // address that is not ours, it is the address that is unavailable.
                let by = index != 0;
                let out = if name == IP_ADD_MEMBERSHIP { s.mc_join(group, link, by) } else { s.mc_leave(group, link, by) };
                if out != 0 {
                    return out;
                }
            }
            (IPPROTO_IPV6, IPV6_JOIN_GROUP | IPV6_LEAVE_GROUP) => {
                let mut group = [0u8; 16];
                group.copy_from_slice(&raw[..16]);
                let link = i32::from_ne_bytes(raw[16..20].try_into().unwrap()).max(0) as u32;
                let link = match net::mc_index(true, link, [0; 4]) {
                    Ok(i) => i,
                    Err(e) => return mcerr(Err(e), true),
                };
                let out = if name == IPV6_JOIN_GROUP { s.mc_join(group, link, true) } else { s.mc_leave(group, link, true) };
                if out != 0 {
                    return out;
                }
            }
            // Which interface a send to a group leaves by, and whether the sockets of this
            // machine see what it sends (RFC 3493 §5.1, §5.3; IPv4 has no document).
            (IPPROTO_IP, IP_MULTICAST_IF) => {
                let (index, addr) = if raw.len() >= 12 {
                    (i32::from_ne_bytes(raw[8..12].try_into().unwrap()).max(0) as u32, [raw[4], raw[5], raw[6], raw[7]])
                } else {
                    (0, [raw[0], raw[1], raw[2], raw[3]])
                };
                if !set_mc_if(s, index, addr) {
                    return EADDRNOTAVAIL;
                }
            }
            (IPPROTO_IPV6, IPV6_MULTICAST_IF) if s.inet.v6 => {
                if !set_mc_if(s, int.max(0) as u32, [0; 4]) {
                    return ENODEV;
                }
            }
            // RFC 3493 §5.3 for the IPv6 one and RFC 3493 §5.1 for both: the flag belongs to the socket,
            // and the port that does the sending has to be told, or a change made after the bind
            // is a change that goes nowhere.
            (IPPROTO_IP, IP_MULTICAST_LOOP) => s.mc_tune(s.opts.mc_if, s.opts.mc_addr, flag),
            (IPPROTO_IPV6, IPV6_MULTICAST_LOOP) if s.inet.v6 => s.mc_tune(s.opts.mc_if, s.opts.mc_addr, flag),
            (IPPROTO_IPV6, IPV6_V6ONLY) if s.inet.v6 => {
                let bound = match &s.kind {
                    Kind::Tcp { conn, bound, .. } => conn.is_some() || *bound != 0,
                    Kind::Udp { sock, .. } => sock.is_some(),
                    _ => true,
                };
                if bound {
                    return EINVAL;
                }
                s.inet.v6only = flag;
            }
            (IPPROTO_TCP, _) if !matches!(s.kind, Kind::Tcp { .. } | Kind::Listen(_)) => return ENOPROTOOPT,
            (IPPROTO_TCP, TCP_NODELAY) => s.opts.nodelay = flag,
            (IPPROTO_TCP, TCP_CORK) => s.opts.cork = flag,
            (IPPROTO_TCP, TCP_KEEPIDLE) if (1..=KEEP_SECS).contains(&int) => s.opts.care.idle = int as u32,
            (IPPROTO_TCP, TCP_KEEPINTVL) if (1..=KEEP_SECS).contains(&int) => s.opts.care.every = int as u32,
            (IPPROTO_TCP, TCP_KEEPCNT) if (1..=KEEP_PROBES).contains(&int) => s.opts.care.count = int as u32,
            (IPPROTO_TCP, TCP_USER_TIMEOUT) if int >= 0 => s.opts.care.patience = int as u32,
            (IPPROTO_TCP, TCP_KEEPIDLE | TCP_KEEPINTVL | TCP_KEEPCNT | TCP_USER_TIMEOUT) => return EINVAL,
            _ => return ENOPROTOOPT,
        }
        if s.opts.care != before {
            s.take_care();
        }
        0
    })
    .unwrap_or_else(|e| e)
}

fn tcp_info(state: u8, info: Option<net::TcpInfo>) -> [u8; TCP_INFO_LEN] {
    let mut b = [0u8; TCP_INFO_LEN];
    b[0] = state;
    if let Some(i) = info {
        b[0] = match i.state {
            TcpState::Established => 1,
            TcpState::SynSent => 2,
            TcpState::SynReceived => 3,
            TcpState::FinWait1 => 4,
            TcpState::FinWait2 => 5,
            TcpState::TimeWait => 6,
            TcpState::Closed => 7,
            TcpState::CloseWait => 8,
            TcpState::LastAck => 9,
            TcpState::Closing => 11,
        };
        b[2] = i.tries;
        let fields = [
            (8, i.rto_us),
            (16, i.mss as u64),
            (20, i.mss as u64),
            (24, i.unacked as u64),
            (68, i.srtt_us),
            (72, i.rttvar_us),
            (76, i.ssthresh as u64),
            (80, i.cwnd as u64),
            (84, i.mss as u64),
            (88, 3),
            (96, i.rcv_wnd as u64),
            (100, i.retrans as u64),
            (228, i.snd_wnd as u64),
        ];
        for (at, v) in fields {
            b[at..at + 4].copy_from_slice(&(v.min(u32::MAX as u64) as u32).to_le_bytes());
        }
    }
    b
}

/// Give back as much of an option as the program has room for, and say how much that is.
fn answer(task: &mut Task, at: u64, len_at: u64, value: &[u8]) -> i64 {
    let Some(raw) = task.read(len_at, 4) else { return EFAULT };
    let room = i32::from_le_bytes(raw[..4].try_into().unwrap());
    if room < 0 {
        return EINVAL;
    }
    let n = value.len().min(room as usize);
    if task.write(at, &value[..n]) && task.write(len_at, &(n as u32).to_le_bytes()) { 0 } else { EFAULT }
}

pub fn getsockopt(task: &mut Task, table: &Table, fd: u64, level: u64, name: u64, at: u64, len_at: u64) -> i64 {
    if (level, name) == (IPPROTO_TCP, TCP_INFO) {
        let info = match with(table, fd, |s| match &s.kind {
            Kind::Tcp { conn, .. } => Ok(tcp_info(7, conn.as_ref().and_then(|c| c.info()))),
            Kind::Listen(_) => Ok(tcp_info(10, None)),
            _ => Err(ENOPROTOOPT),
        }) {
            Ok(Ok(i)) => i,
            Ok(Err(e)) | Err(e) => return e,
        };
        return answer(task, at, len_at, &info);
    }
    if (level, name) == (SOL_SOCKET, SO_PEERCRED) {
        let cred = match with(table, fd, |s| match &s.kind {
            Kind::Pair { link, .. } => Ok(link.cred),
            Kind::Packet(p) if p.seq => Ok(p.cred),
            _ => Err(ENOTCONN),
        }) {
            Ok(Ok(c)) => c,
            Ok(Err(e)) | Err(e) => return e,
        };
        let mut b = [0u8; 12];
        for (k, v) in cred.iter().enumerate() {
            b[k * 4..k * 4 + 4].copy_from_slice(&v.to_le_bytes());
        }
        return answer(task, at, len_at, &b);
    }
    let shaped = with(table, fd, |s| match (level, name) {
        (SOL_SOCKET, SO_LINGER) => Some([(s.opts.linger_on as u32).to_le_bytes(), s.opts.linger_sec.to_le_bytes()].concat()),
        (SOL_SOCKET, SO_RCVTIMEO | SO_SNDTIMEO) => {
            let us = if name == SO_RCVTIMEO { s.timeout } else { s.opts.sndtimeo };
            Some([(us / 1_000_000).to_le_bytes(), (us % 1_000_000).to_le_bytes()].concat())
        }
        _ => None,
    });
    match shaped {
        Ok(Some(b)) => return answer(task, at, len_at, &b),
        Ok(None) => {}
        Err(e) => return e,
    }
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
            Kind::Udp { sock, peer, .. } if udp_refused(sock, peer, true) => Ok(-ECONNREFUSED as i32),
            _ => Ok(0),
        },
        (SOL_SOCKET, SO_TYPE) => Ok(match &s.kind {
            Kind::Udp { .. } | Kind::Raw { ping: true, .. } => SOCK_DGRAM as i32,
            Kind::Raw { ping: false, .. } => SOCK_RAW as i32,
            Kind::Packet(p) if !p.seq => SOCK_DGRAM as i32,
            Kind::Packet(_) | Kind::Unix { seq: true, .. } => SOCK_SEQPACKET as i32,
            _ => SOCK_STREAM as i32,
        }),
        (SOL_SOCKET, SO_DOMAIN) => Ok(match &s.kind {
            Kind::Pair { link, .. } if link.local.as_deref().is_some_and(|l| l.len() == NETLINK_ADDR && l[0] == AF_NETLINK as u8) => AF_NETLINK as i32,
            Kind::Pair { .. } | Kind::Unix { .. } | Kind::UnixListen(_) | Kind::Packet(_) => AF_UNIX as i32,
            _ if s.inet.v6 => AF_INET6 as i32,
            _ => AF_INET as i32,
        }),
        (SOL_SOCKET, SO_PROTOCOL) => Ok(match &s.kind {
            Kind::Tcp { .. } | Kind::Listen(_) => IPPROTO_TCP as i32,
            Kind::Udp { .. } => IPPROTO_UDP as i32,
            _ => s.inet.proto as i32,
        }),
        (SOL_SOCKET, SO_KEEPALIVE) => Ok(s.opts.care.keep as i32),
        (SOL_SOCKET, SO_BROADCAST) => Ok(s.opts.broadcast as i32),
        (SOL_SOCKET, SO_OOBINLINE) => Ok(s.opts.oobinline as i32),
        (SOL_SOCKET, SO_PRIORITY) => Ok(s.opts.priority as i32),
        (SOL_SOCKET, SO_SNDBUF | SO_RCVBUF) => Ok(65536),
        (IPPROTO_IP, IP_TOS) => Ok(s.opts.tos as i32),
        (IPPROTO_IP, IP_TTL) => Ok(if s.inet.ttl == 0 { 64 } else { s.inet.ttl as i32 }),
        (IPPROTO_IP, IP_MULTICAST_TTL) => Ok(s.opts.group_ttl as i32),
        (IPPROTO_IP, IP_MULTICAST_IF) => Ok(i32::from_ne_bytes(s.opts.mc_addr)),
        (IPPROTO_IP, IP_MULTICAST_LOOP) => Ok(s.opts.mc_loop as i32),
        (IPPROTO_IP, IP_PKTINFO) => Ok(s.opts.pktinfo as i32),
        (IPPROTO_IP, IP_RECVTTL) => Ok(s.inet.recv_ttl as i32),
        (IPPROTO_IP, IP_RECVTOS) => Ok(s.opts.recv_tos as i32),
        (IPPROTO_IP, IP_RECVERR) => Ok(s.opts.recv_err as i32),
        (IPPROTO_IPV6, _) if !s.inet.v6 => Err(ENOPROTOOPT),
        (IPPROTO_IPV6, IPV6_TCLASS) => Ok(s.opts.tos as i32),
        (IPPROTO_IPV6, IPV6_UNICAST_HOPS) => Ok(if s.inet.ttl == 0 { 64 } else { s.inet.ttl as i32 }),
        (IPPROTO_IPV6, IPV6_MULTICAST_HOPS) => Ok(s.opts.group_ttl as i32),
        (IPPROTO_IPV6, IPV6_MULTICAST_IF) => Ok(s.opts.mc_if as i32),
        (IPPROTO_IPV6, IPV6_MULTICAST_LOOP) => Ok(s.opts.mc_loop as i32),
        (IPPROTO_IPV6, IPV6_RECVPKTINFO) => Ok(s.opts.pktinfo as i32),
        (IPPROTO_IPV6, IPV6_RECVHOPLIMIT) => Ok(s.inet.recv_ttl as i32),
        (IPPROTO_IPV6, IPV6_RECVTCLASS) => Ok(s.opts.recv_tos as i32),
        (IPPROTO_IPV6, IPV6_RECVERR) => Ok(s.opts.recv_err as i32),
        (IPPROTO_IPV6, IPV6_V6ONLY) => Ok(s.inet.v6only as i32),
        (SOL_RAW, ICMP_FILTER) => match &s.kind {
            Kind::Raw { sock, ping: false, .. } if !s.inet.v6 => Ok(sock.filter()[0] as i32),
            _ => Err(ENOPROTOOPT),
        },
        (SOL_SOCKET, SO_ACCEPTCONN) => Ok(matches!(s.kind, Kind::Listen(_) | Kind::UnixListen(_)) as i32),
        (SOL_SOCKET, SO_REUSEADDR) => Ok(s.inet.reuse as i32),
        (SOL_SOCKET, SO_REUSEPORT) => Ok(s.inet.reuse_port as i32),
        (SOL_SOCKET, SO_PASSCRED) => Ok(s.passcred as i32),
        (IPPROTO_TCP, _) if !matches!(s.kind, Kind::Tcp { .. } | Kind::Listen(_)) => Err(ENOPROTOOPT),
        (IPPROTO_TCP, TCP_NODELAY) => Ok(s.opts.nodelay as i32),
        (IPPROTO_TCP, TCP_CORK) => Ok(s.opts.cork as i32),
        (IPPROTO_TCP, TCP_KEEPIDLE) => Ok(s.opts.care.idle as i32),
        (IPPROTO_TCP, TCP_KEEPINTVL) => Ok(s.opts.care.every as i32),
        (IPPROTO_TCP, TCP_KEEPCNT) => Ok(s.opts.care.count as i32),
        (IPPROTO_TCP, TCP_USER_TIMEOUT) => Ok(s.opts.care.patience as i32),
        (IPPROTO_TCP, TCP_MAXSEG) => {
            let mss = if let Kind::Tcp { conn: Some(c), .. } = &s.kind { c.mss() } else { None };
            Ok(mss.map_or(536, |m| m as i32))
        }
        _ => Err(ENOPROTOOPT),
    });
    match value {
        Ok(Ok(v)) => answer(task, at, len_at, &v.to_le_bytes()),
        Ok(Err(e)) | Err(e) => e,
    }
}

pub fn shutdown(table: &Table, fd: u64, how: u64) -> i64 {
    if how > 2 {
        return EINVAL;
    }
    let r = with(table, fd, |s| {
        if how != SHUT_RD {
            match &mut s.kind {
                Kind::Tcp { conn: Some(c), .. } => c.shutdown(),
                Kind::Tcp { conn: None, .. } | Kind::Listen(_) | Kind::Unix { .. } | Kind::UnixListen(_) => return ENOTCONN,
                Kind::Pair { .. } => {
                    if let Kind::Pair { read, link, .. } = core::mem::replace(&mut s.kind, Kind::Tcp { conn: None, told: true, error: 0, bound: 0, hold: Hold(0) }) {
                        s.kind = Kind::Pair { write: PipeEnd::closed(), read, link };
                    }
                }
                Kind::Udp { .. } | Kind::Raw { .. } => {}
                Kind::Packet(p) => p.hang_up(),
            }
        }
        if how != 1 {
            s.shut_read = true;
            if let Kind::Pair { read, .. } = &s.kind {
                read.keep_on_core0();
            }
        }
        files::wake();
        0
    })
    .unwrap_or_else(|e| e);
    table.remirror_all();
    r
}

pub fn put_stdio(s: &Socket, data: &[u8]) -> Option<usize> {
    let Kind::Pair { write, .. } = &s.kind else { return None };
    match write.push(&data[..data.len().min(IO_MAX as usize)], true) {
        n if n > 0 => Some(n as usize),
        n if n == 0 || n == syscall::EAGAIN => Some(0),
        _ => None,
    }
}

pub fn take_stdio(s: &Socket, max: usize) -> files::Got {
    let Kind::Pair { read, link, .. } = &s.kind else { return files::Got::End };
    if s.shut_read {
        return files::Got::End;
    }
    let mut r = link.inp.borrow_mut();
    let here = read.taken();
    let next = r.queue.iter().map(|(p, _)| *p).find(|&p| p > here);
    let max = next.map_or(max as u64, |p| (max as u64).min(p - here)).min(IO_MAX);
    match read.take(max as usize, true) {
        Ok(data) if data.is_empty() => files::Got::End,
        Ok(data) => {
            if r.queue.front().is_some_and(|(p, _)| *p <= here) {
                r.queue.pop_front();
                read.unmark();
            }
            files::Got::Data(data)
        }
        Err(_) => files::Got::Empty,
    }
}
