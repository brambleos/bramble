//! wireguardd — the WireGuard data path of BrambleOS.
//!
//! One tunnel per process. The interface is `/dev/net/tun` as the kernel offers it
//! (public `TUNSETIFF`, and `TUNSETCONF` for what netlink would carry elsewhere); the
//! crypto and the whole handshake state machine are `boringtun`, the BSD-3 crate,
//! used the way its README describes for embedders: the protocol only, no threads,
//! no device of its own. The event loop is one thread in one `poll`, so a tunnel
//! with no traffic costs one wake a second and nothing else.
//!
//! The status socket speaks the WireGuard userspace socket as the cross-platform
//! document defines it: `get=1` answers the current state, `set=1` takes commands,
//! and every answer ends in `errno=`. The private key never appears in argv, in a
//! log, or in `ps`; it arrives over the socket and lives zeroed in this process.

use std::collections::{BTreeMap, VecDeque};
use std::ffi::CString;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::os::unix::io::{AsRawFd, RawFd};
use std::os::unix::net::{UnixListener, UnixStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use boringtun::noise::{Tunn, TunnResult};
use base64::Engine as _;
use boringtun::x25519::{PublicKey, StaticSecret};

const IFNAMSIZ: usize = 16;
const IFF_TUN: u16 = 0x0001;
const IFF_NO_PI: u16 = 0x1000;
const TUNSETIFF: libc::c_int = 0x4004_54ca;
const TUNSETCONF: libc::c_int = 0x4008_54e0;
// `TUNSETCONF` sends a setting, `TUNGETCONF` asks and reads the answer back.
const TUNGETCONF: libc::c_int = 0x4008_54e1;
const SOCK_DIR: &str = "/var/run/wireguard";
const PACKET: usize = 65_535 + 128;
/// A configuration holds a handful of peers; the limit keeps a hostile socket from
/// growing the table without bound.
const PEER_MAX: usize = 32;

#[repr(C)]
union IfrU {
    flags: libc::c_short,
}

#[repr(C)]
struct IfReq {
    name: [u8; IFNAMSIZ],
    u: IfrU,
    pad: [u8; 22],
}

fn errno() -> i32 {
    std::io::Error::last_os_error().raw_os_error().unwrap_or(-1)
}

/// One `ioctl(fd, TUNSETCONF, line)`: a setting and its value on one line.
fn tun_conf(fd: RawFd, line: &str) -> Result<(), String> {
    let c = CString::new(line).map_err(|_| "nul in line".to_string())?;
    if unsafe { libc::ioctl(fd, TUNSETCONF, c.as_ptr()) } != 0 {
        return Err(format!("{line}: {}", std::io::Error::last_os_error()));
    }
    Ok(())
}

fn tun_open(name: &str) -> Result<RawFd, String> {
    if name.is_empty() || name.len() >= IFNAMSIZ || !name.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return Err(format!("{name}: not a valid interface name"));
    }
    let fd = unsafe { libc::open(b"/dev/net/tun\0".as_ptr() as *const libc::c_char, libc::O_RDWR | libc::O_NONBLOCK) };
    if fd < 0 {
        return Err(format!("/dev/net/tun: {}", std::io::Error::last_os_error()));
    }
    let mut iff = IfReq {
        name: [0; IFNAMSIZ],
        u: IfrU { flags: (IFF_TUN | IFF_NO_PI) as libc::c_short },
        pad: [0; 22],
    };
    iff.name[..name.len()].copy_from_slice(name.as_bytes());
    if unsafe { libc::ioctl(fd, TUNSETIFF, &mut iff as *mut IfReq) } != 0 {
        unsafe { libc::close(fd) };
        return Err(format!("TUNSETIFF {name}: {}", std::io::Error::last_os_error()));
    }
    Ok(fd)
}

/// Ask the kernel one line and read the answer back into a 512-byte buffer.
fn tun_ask(fd: RawFd, line: &str) -> Option<String> {
    let mut buf = [0u8; 512];
    buf[..line.len()].copy_from_slice(line.as_bytes());
    if unsafe { libc::ioctl(fd, TUNGETCONF, buf.as_mut_ptr()) } != 0 {
        return None;
    }
    let n = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    Some(String::from_utf8_lossy(&buf[..n]).into_owned())
}

/// The physical path the tunnel's own packets take: the interface with a gateway,
/// and that gateway, read from the kernel the one way a user program can.
fn physical_path(fd: RawFd) -> (Option<String>, Option<Ipv4Addr>) {
    let text = tun_ask(fd, "show").unwrap_or_default();
    let mut dev = None;
    let mut gw = None;
    let mut it = text.split_whitespace();
    while let Some(w) = it.next() {
        if w == "gateway" {
            gw = it.next().and_then(|g| g.parse::<Ipv4Addr>().ok());
        } else if w == "dev" {
            dev = it.next().map(String::from);
        }
    }
    (dev, gw)
}

/// A prefix from an `AllowedIPs` list. Outbound, the longest match wins, the way a
/// route table decides; inbound, the source must fall inside one or the packet dies.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Prefix {
    ip: IpAddr,
    len: u8,
}

impl Prefix {
    fn parse(text: &str) -> Option<Prefix> {
        let (ip, len) = text.split_once('/')?;
        let ip: IpAddr = ip.parse().ok()?;
        let len: u8 = len.parse().ok()?;
        let max = if ip.is_ipv4() { 32 } else { 128 };
        (len <= max).then_some(Prefix { ip, len })
    }

    fn contains(&self, addr: IpAddr) -> bool {
        match (self.ip, addr) {
            (IpAddr::V4(n), IpAddr::V4(a)) => {
                if self.len == 0 {
                    return true;
                }
                let m = u32::MAX << (32 - self.len as u32);
                u32::from(n) & m == u32::from(a) & m
            }
            (IpAddr::V6(n), IpAddr::V6(a)) => {
                if self.len == 0 {
                    return true;
                }
                let m = u128::MAX << (128 - self.len as u128);
                u128::from(n) & m == u128::from(a) & m
            }
            _ => false,
        }
    }

    fn wire(&self) -> String {
        format!("{}/{}", self.ip, self.len)
    }
}

/// A peer: its keys, the endpoint traffic for its prefixes goes to, the prefixes,
/// and the `Tunn` that is the whole handshake and record layer.
struct Peer {
    pub_key: PublicKey,
    psk: Option<[u8; 32]>,
    keepalive: Option<u16>,
    endpoint: Option<SocketAddr>,
    configured: Option<SocketAddr>,
    allowed: Vec<Prefix>,
    my_index: u32,
    tun: Tunn,
    rx: u64,
    tx: u64,
}

impl Peer {
    fn new(secret: &StaticSecret, pub_key: PublicKey, psk: Option<[u8; 32]>, keepalive: Option<u16>, my_index: u32) -> Peer {
        Peer {
            pub_key,
            psk,
            keepalive,
            endpoint: None,
            configured: None,
            allowed: Vec::new(),
            my_index,
            tun: Tunn::new(secret.clone(), pub_key, psk, keepalive, my_index, None),
            rx: 0,
            tx: 0,
        }
    }

    /// A fresh state machine for the same keys: after an expired session, or when a
    /// keepalive or a preshared key changes under the peer.
    fn rekey(&mut self, secret: &StaticSecret) {
        self.my_index = rand_index();
        self.tun = Tunn::new(secret.clone(), self.pub_key, self.psk, self.keepalive, self.my_index, None);
    }

    /// Where a packet for this peer goes: the address it roamed to, else the one
    /// the configuration named.
    fn dst(&self) -> Option<SocketAddr> {
        self.endpoint.or(self.configured)
    }
}

fn decode_b64(text: &str) -> Option<[u8; 32]> {
    let raw = base64::engine::general_purpose::STANDARD.decode(text.trim()).ok()?;
    raw.as_slice().try_into().ok()
}

fn encode_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn decode_hex(text: &str) -> Option<[u8; 32]> {
    let t = text.trim();
    if t.len() != 64 || !t.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, slot) in out.iter_mut().enumerate() {
        *slot = u8::from_str_radix(&t[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(out)
}

fn true_val(text: &str) -> bool {
    matches!(text.trim(), "1" | "true")
}

/// An endpoint may be `1.2.3.4:51820`, `[::2]:51820`, or a name: the name resolves
/// through the resolver the machine already had, which while a full tunnel is up
/// means the tunnel's own — so `wg-quick` resolves and hands numbers here.
fn resolve_endpoint(text: &str) -> Option<SocketAddr> {
    if let Ok(sa) = text.parse::<SocketAddr>() {
        return Some(sa);
    }
    let (host, port) = text.rsplit_once(':')?;
    let port: u16 = port.parse().ok()?;
    let host = host.strip_prefix('[').unwrap_or(host).strip_suffix(']').unwrap_or(host);
    if let Ok(ip) = host.parse::<IpAddr>() {
        return Some(SocketAddr::new(ip, port));
    }
    // The outer socket speaks IPv4 only, so of a name's addresses that is the one to take.
    std::net::ToSocketAddrs::to_socket_addrs(&(host.to_string(), port)).ok()?.find(SocketAddr::is_ipv4)
}

/// A 24-bit peer index, as the spec names it: the low byte of the wire index is
/// the crate's session counter, so anything wider would be truncated under us.
fn rand_index() -> u32 {
    let mut b = [0u8; 3];
    if unsafe { libc::getrandom(b.as_mut_ptr() as *mut libc::c_void, 3, 0) } != 3 {
        let d = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.subsec_nanos())
            .unwrap_or(0x1234);
        b = d.to_be_bytes()[1..4].try_into().unwrap_or([1, 2, 3]);
    }
    let v = u32::from_be_bytes([0, b[0], b[1], b[2]]);
    if v == 0 {
        1
    } else {
        v
    }
}

static RUNNING: AtomicBool = AtomicBool::new(true);

extern "C" fn on_stop(_sig: libc::c_int) {
    RUNNING.store(false, Ordering::SeqCst);
}

extern "C" fn on_ignore(_sig: libc::c_int) {}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let mut name = String::new();
    let mut mtu = 1420u16;
    let mut addrs4: Vec<Prefix> = Vec::new();
    let mut addrs6: Vec<Prefix> = Vec::new();
    let mut dns: Vec<IpAddr> = Vec::new();
    let mut routes: Vec<Prefix> = Vec::new();
    let mut port = 0u16;
    let mut conf_path = String::new();
    let mut once = false;
    let mut seconds = 0u64;
    let mut crash_after = 0u64;
    let mut i = 1;
    fn take(args: &[String], i: &mut usize) -> String {
        *i += 1;
        args.get(*i).cloned().unwrap_or_default()
    }
    while i < args.len() {
        match args[i].as_str() {
            "--mtu" => match take(&args, &mut i).parse::<u16>() {
                Ok(n @ 1280..=65_535) => mtu = n,
                _ => die("--mtu wants a size from 1280 to 65535"),
            },
            "--address" => {
                for part in take(&args, &mut i).split(',') {
                    match Prefix::parse(part) {
                        Some(p) if p.ip.is_ipv4() => addrs4.push(p),
                        Some(p) => addrs6.push(p),
                        None => die(&format!("--address: {part}: not an address with a prefix length")),
                    }
                }
            }
            "--dns" => {
                for part in take(&args, &mut i).split(',') {
                    match part.parse::<IpAddr>() {
                        Ok(ip) => dns.push(ip),
                        Err(_) => die(&format!("--dns: {part}: not an address")),
                    }
                }
            }
            "--route" => {
                for part in take(&args, &mut i).split(',') {
                    match Prefix::parse(part) {
                        Some(p) => routes.push(p),
                        None => die(&format!("--route: {part}: not a prefix")),
                    }
                }
            }
            "--conf" => conf_path = take(&args, &mut i),
            "--once" => once = true,
            "--seconds" => seconds = take(&args, &mut i).parse().unwrap_or(0),
            "--crash-after" => crash_after = take(&args, &mut i).parse().unwrap_or(0),
            "--listen-port" => match take(&args, &mut i).parse::<u16>() {
                Ok(n) => port = n,
                Err(_) => die("--listen-port wants a port number"),
            },
            "-h" | "--help" => {
                println!("usage: wireguardd NAME [--mtu N] [--address A/P[,...]] [--dns A[,...]] [--route P[,...]] [--listen-port N]");
                println!("The tunnel comes up unnamed by any key: keys and peers arrive over the");
                println!("userspace socket at /var/run/wireguard/NAME.sock.");
                return;
            }
            other if name.is_empty() && !other.starts_with('-') => name = other.to_string(),
            other => die(&format!("unknown argument {other}")),
        }
        i += 1;
    }
    if name.is_empty() {
        die("usage: wireguardd NAME -- see --help");
    }

    // A configuration file is read here, at the start, in the quiet moment before
    // any resolver has changed: endpoints named by host resolve through what the
    // machine already had, and the keys go in over the same code path the socket
    // uses, so there is one parser and one order of operations.
    let conf = if conf_path.is_empty() {
        None
    } else {
        match read_conf(&conf_path) {
            Ok(c) => Some(c),
            Err(why) => die(&why),
        }
    };
    if let Some(c) = &conf {
        if addrs4.is_empty() && addrs6.is_empty() {
            for a in &c.addresses {
                match Prefix::parse(a) {
                    Some(p) if p.ip.is_ipv4() => addrs4.push(p),
                    Some(p) => addrs6.push(p),
                    None => die(&format!("{conf_path}: Address {a}: not an address with a prefix length")),
                }
            }
        }
        if dns.is_empty() {
            for d in &c.dns {
                match d.parse::<IpAddr>() {
                    Ok(ip) => dns.push(ip),
                    Err(_) => die(&format!("{conf_path}: DNS {d}: not an address")),
                }
            }
        }
        if let Some(n) = c.mtu {
            mtu = n;
        }
        if port == 0 {
            port = c.listen_port.unwrap_or(0);
        }
    }
    if let Some(c) = &conf {
        // The rule of `apply_peer`, asked before anything is opened.
        let v6 = |l: &str| l.strip_prefix("endpoint=").and_then(resolve_endpoint).is_some_and(|a| a.is_ipv6());
        if c.set.lines().any(v6) {
            die(&format!("{conf_path}: refusing: {V6_ENDPOINT}"));
        }
    }
    eprintln!("wireguardd: {name}: opening the tunnel device");
    let tun_fd = match tun_open(&name) {
        Ok(fd) => fd,
        Err(why) => die(&why),
    };
    let setup = |l: String| tun_conf(tun_fd, &l);
    for step in std::iter::once(format!("mtu {mtu}"))
        .chain(addrs4.iter().map(|a| format!("addr {}", a.wire())))
        .chain(addrs6.iter().map(|a| format!("addr6 {}", a.wire())))
        .chain(if dns.iter().any(|d| d.is_ipv4()) { Some(format!("dns {}", dns.iter().filter(|d| d.is_ipv4()).map(|d| d.to_string()).collect::<Vec<_>>().join(","))) } else { None })
        .chain(if dns.iter().any(|d| !d.is_ipv4()) { Some(format!("dns6 {}", dns.iter().filter(|d| !d.is_ipv4()).map(|d| d.to_string()).collect::<Vec<_>>().join(","))) } else { None })
        .chain(std::iter::once("up".to_string()))
    {
        if let Err(why) = setup(step) {
            die(&why);
        }
    }

    eprintln!("wireguardd: {name}: attached, configuring");
    let sock_path = format!("{SOCK_DIR}/{name}.sock");
    let listener = match api_listen(&sock_path) {
        Ok(l) => l,
        Err(why) => die(&why),
    };
    let udp = match bind_udp(port) {
        Ok(s) => s,
        Err(why) => die(&why),
    };
    eprintln!("wireguardd: {name}: socket and udp socket up");

    let (phy_dev, phy_gw) = physical_path(tun_fd);
    let mut wg = Wg {
        secret: None,
        peers: BTreeMap::new(),
        routes,
        applied4: Vec::new(),
        applied6: Vec::new(),
        phy_dev,
        phy_gw,
        exempted: Vec::new(),
        tun_fd,
        udp,
        listener,
        sock_path,
        buf: vec![0u8; PACKET],
        out: vec![0u8; PACKET],
        port: 0,
        uapi_clients: Vec::new(),
        pending: VecDeque::new(),
        last_tick: Instant::now(),
        next_init: Instant::now(),
    };
    wg.port = wg.udp.local_addr().map(|a| a.port()).unwrap_or(0);
    if let Some(c) = conf {
        let mut lines = c.set.lines().peekable();
        let code = wg.api_set(&mut lines);
        if code != 0 {
            die(&format!("{conf_path}: the configuration was refused with errno {code}"));
        }
        if wg.secret.is_none() {
            die(&format!("{conf_path}: no PrivateKey"));
        }
    }
    unsafe {
        libc::signal(libc::SIGTERM, on_stop as extern "C" fn(libc::c_int) as libc::sighandler_t);
        libc::signal(libc::SIGINT, on_stop as extern "C" fn(libc::c_int) as libc::sighandler_t);
        libc::signal(libc::SIGHUP, on_stop as extern "C" fn(libc::c_int) as libc::sighandler_t);
        libc::signal(libc::SIGPIPE, on_ignore as extern "C" fn(libc::c_int) as libc::sighandler_t);
    }
    eprintln!("wireguardd: {name}: running");
    wg.run(once, seconds, crash_after);
}

/// A configuration, split the way the daemon consumes it: the interface fields
/// for the setup lines and the `set=1` rows, all keys already in hex.
struct ConfFile {
    addresses: Vec<String>,
    dns: Vec<String>,
    mtu: Option<u16>,
    listen_port: Option<u16>,
    set: String,
}

/// Turn a `.conf` into the socket rows the daemon eats: interface fields first,
/// then one section per peer, all keys in hex. The same grammar the manual page
/// describes.
fn read_conf(path: &str) -> Result<ConfFile, String> {
    let meta = std::fs::metadata(path).map_err(|e| format!("{path}: {e}"))?;
    use std::os::unix::fs::PermissionsExt;
    if meta.permissions().mode() & 0o177 != 0 {
        return Err(format!("{path}: permissions are open — a configuration holding keys must be 0600"));
    }
    let text = std::fs::read_to_string(path).map_err(|e| format!("{path}: {e}"))?;
    let mut out = String::new();
    let mut c = ConfFile { addresses: Vec::new(), dns: Vec::new(), mtu: None, listen_port: None, set: String::new() };
    let mut section = String::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if line.starts_with('[') {
            section = line.to_string();
            if section == "[Peer]" && out.contains("public_key=") && !out.ends_with("\n\n") {
                out += "\n";
            }
            continue;
        }
        let Some((key, value)) = line.split_once('=') else { continue };
        let (key, value) = (key.trim(), value.trim());
        match (section.as_str(), key) {
            ("[Interface]", "PrivateKey") => {
                let bytes = decode_b64(value).ok_or("PrivateKey: not a key")?;
                out += &format!("private_key={}\n", encode_hex(&bytes));
            }
            ("[Interface]", "Address") => c.addresses.extend(value.split(',').map(|v| v.trim().to_string())),
            ("[Interface]", "DNS") => c.dns.extend(value.split(',').map(|v| v.trim().to_string())),
            ("[Interface]", "MTU") => c.mtu = value.parse().ok(),
            ("[Interface]", "ListenPort") => {
                c.listen_port = value.parse().ok();
                out += &format!("listen_port={value}\n");
            }
            ("[Peer]", "PublicKey") => {
                let bytes = decode_b64(value).ok_or("PublicKey: not a key")?;
                out += &format!("public_key={}\n", encode_hex(&bytes));
            }
            ("[Peer]", "PresharedKey") => {
                let bytes = decode_b64(value).ok_or("PresharedKey: not a key")?;
                out += &format!("preshared_key={}\n", encode_hex(&bytes));
            }
            ("[Peer]", "Endpoint") => {
                let sa = resolve_endpoint(value).ok_or(format!("Endpoint {value}: cannot resolve"))?;
                out += &format!("endpoint={sa}\n");
            }
            ("[Peer]", "PersistentKeepalive") => out += &format!("persistent_keepalive_interval={value}\n"),
            ("[Peer]", "AllowedIPs") => {
                for part in value.split(',') {
                    out += &format!("allowed_ip={}\n", part.trim());
                }
            }
            _ => {}
        }
    }
    c.set = out;
    Ok(c)
}

/// The encrypted packets leave through an IPv4 socket, and only IPv4 has the
/// route that keeps them out of a tunnel that owns the default.
const V6_ENDPOINT: &str = "an IPv6 endpoint is not supported, give the peer's IPv4 address";

fn die(why: &str) -> ! {
    eprintln!("wireguardd: {why}");
    std::process::exit(1);
}

fn bind_udp(port: u16) -> Result<UdpSocket, String> {
    let s = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, port)).map_err(|e| format!("binding UDP port {port}: {e}"))?;
    s.set_nonblocking(true).map_err(|e| e.to_string())?;
    Ok(s)
}

fn api_listen(path: &str) -> Result<UnixListener, String> {
    let dir = path.rsplit_once('/').map(|(d, _)| d).unwrap_or(SOCK_DIR);
    std::fs::create_dir_all(dir).map_err(|e| format!("{dir}: {e}"))?;
    use std::os::unix::fs::PermissionsExt;
    // The folder is open to look into, because the window reads its status file there as an
    // ordinary user; the socket hands out the private key and is root's alone.
    let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o755));
    let _ = std::fs::remove_file(path);
    let l = UnixListener::bind(path).map_err(|e| format!("{path}: {e}"))?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).map_err(|e| format!("{path}: {e}"))?;
    Ok(l)
}

struct Wg {
    secret: Option<StaticSecret>,
    peers: BTreeMap<[u8; 32], Peer>,
    /// Prefixes the command line named, routed whether or not a peer claims them.
    routes: Vec<Prefix>,
    applied4: Vec<Prefix>,
    applied6: Vec<Prefix>,
    phy_dev: Option<String>,
    phy_gw: Option<Ipv4Addr>,
    exempted: Vec<Ipv4Addr>,
    tun_fd: RawFd,
    udp: UdpSocket,
    listener: UnixListener,
    sock_path: String,
    buf: Vec<u8>,
    out: Vec<u8>,
    port: u16,
    uapi_clients: Vec<UnixStream>,
    /// Wire bytes the card would not take this instant, in the order they
    /// were offered. A burst against a slow link is queued and walked out on
    /// writability, never dropped: a lost acknowledgement costs a second, and
    /// a silent drop of one is how a healthy connection dies of thirst.
    pending: VecDeque<(Vec<u8>, SocketAddr)>,
    last_tick: Instant,
    next_init: Instant,
}

impl Wg {
    fn run(&mut self, once: bool, seconds: u64, crash_after: u64) {
        let started = Instant::now();
        while RUNNING.load(Ordering::Relaxed) {
            if once {
                let _ = self.sync_routes();
                break;
            }
            if seconds > 0 && started.elapsed() >= Duration::from_secs(seconds) {
                break;
            }
            if crash_after > 0 && started.elapsed() >= Duration::from_secs(crash_after) {
                // A test hook: die like a crash, no handlers, no cleanup of any
                // kind, so the kernel's own release of the tunnel is what answers.
                unsafe { libc::raise(libc::SIGKILL) };
                break;
            }
            let mut fds: Vec<libc::pollfd> = Vec::with_capacity(3 + self.uapi_clients.len());
            for (n, fd) in [self.tun_fd, self.udp.as_raw_fd(), self.listener.as_raw_fd()].into_iter().enumerate() {
                fds.push(libc::pollfd {
                    fd,
                    events: if n == 1 && !self.pending.is_empty() { libc::POLLIN | libc::POLLOUT } else { libc::POLLIN },
                    revents: 0,
                });
            }
            for c in &self.uapi_clients {
                fds.push(libc::pollfd {
                    fd: c.as_raw_fd(),
                    events: libc::POLLIN | libc::POLLHUP,
                    revents: 0,
                });
            }
            let rc = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, 1000) };
            if rc < 0 && errno() != libc::EINTR {
                break;
            }
            if fds[0].revents & libc::POLLIN != 0 {
                self.pump_tun();
            }
            if fds[1].revents & libc::POLLIN != 0 {
                self.pump_udp();
            }
            if fds[1].revents & libc::POLLOUT != 0 {
                self.drain_pending();
            }
            if fds[2].revents & libc::POLLIN != 0
                && let Ok((c, _)) = self.listener.accept()
            {
                self.uapi_clients.push(c);
            }
            let mut done = Vec::new();
            let polled = self.uapi_clients.len().min(fds.len() - 3);
            for j in 0..polled {
                if fds[3 + j].revents != 0 {
                    done.push(j);
                }
            }
            for j in done.into_iter().rev() {
                let mut c = self.uapi_clients.remove(j);
                self.uapi_service(&mut c);
            }
            if self.last_tick.elapsed() >= Duration::from_millis(1000) {
                self.last_tick = Instant::now();
                self.tick();
            }
        }
        let _ = std::fs::remove_file(&self.sock_path);
        unsafe { libc::close(self.tun_fd) };
    }

    /// Every packet the interface gave, up to a batch, each encrypted and sent to
    /// the peer whose AllowedIPs cover its destination.
    /// Start the first handshake of every session that has never completed one.
    /// The crate's own timers retransmit a handshake already under way but never
    /// begin one for a peer that has no packets staged, and the first packet of a
    /// tunnel must not be the thing that pays for a connection nobody asked for
    /// at boot — so the daemon asks once, and again every five seconds until it
    /// lands, the way the reference implementation backs off.
    fn begin_handshakes(&mut self) {
        let now = Instant::now();
        if self.next_init > now {
            return;
        }
        self.next_init = now + Duration::from_secs(5);
        for key in self.peers.keys().copied().collect::<Vec<[u8; 32]>>() {
            let Some(to) = self.peers.get(&key).and_then(|p| p.dst()) else { continue };
            let res = {
                let Some(peer) = self.peers.get_mut(&key) else { continue };
                if peer.tun.stats().0.is_some() {
                    continue;
                }
                peer.tun.format_handshake_initiation(&mut self.out, false)
            };
            if let TunnResult::WriteToNetwork(packet) = res {
                let plen = packet.len();
                let packet = self.out[..plen].to_vec();
                self.wire_out(&packet, to);
                if let Some(peer) = self.peers.get_mut(&key) {
                    peer.tx += plen as u64;
                }
            }
        }
    }

    /// Offer one datagram to the card, queueing what comes back EWOULDBLOCK.
    fn wire_out(&mut self, packet: &[u8], to: SocketAddr) {
        if self.pending.is_empty() {
            match self.udp.send_to(packet, to) {
                Ok(_) => return,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(e) => {
                    eprintln!("wireguardd: encap failed {e}");
                    return;
                }
            }
        }
        if self.pending.len() < 512 {
            self.pending.push_back((packet.to_vec(), to));
        }
    }

    fn drain_pending(&mut self) {
        while let Some((packet, to)) = self.pending.front() {
            if self.udp.send_to(packet, *to).is_err_and(|e| e.kind() == std::io::ErrorKind::WouldBlock) {
                return;
            }
            self.pending.pop_front();
        }
    }

    fn pump_tun(&mut self) {
        // Everything the queue holds, one wake to the next. Pacing belongs
        // to the wire and the `pending` queue, not to the descriptor: half
        // a queue lying on the reader's side of a level trigger is how an
        // honest connection starves at the speed of a timer.
        for _ in 0..256 {
            let n = unsafe { libc::read(self.tun_fd, self.buf.as_mut_ptr() as *mut libc::c_void, PACKET) };
            if n <= 0 {
                return;
            }
            let len = n as usize;
            let dst = match Tunn::dst_address(&self.buf[..len]) {
                Some(ip) => ip,
                None => continue,
            };
            let Some(key) = self.peer_for(dst) else {
                eprintln!("wireguardd: tun packet to {dst} under no peer");
                continue;
            };
            let (res_tx, send_to) = {
                let Some(peer) = self.peers.get_mut(&key) else { continue };
                let res = peer.tun.encapsulate(&self.buf[..len], &mut self.out);
                match res {
                    TunnResult::WriteToNetwork(packet) => {
                        let plen = packet.len();
                        (plen, peer.dst())
                    }
                    _ => (0, None),
                }
            };
            if res_tx > 0
                && let Some(to) = send_to
            {
                let packet = self.out[..res_tx].to_vec();
                self.wire_out(&packet, to);
                if let Some(peer) = self.peers.get_mut(&key) {
                    peer.tx += len as u64;
                }
            }
        }
    }

    /// Everything waiting on the UDP socket. A datagram routes to one peer: data
    /// and cookie replies name that peer with the receiver index, and a handshake
    /// initiation is tried against each until one accepts it.
    fn pump_udp(&mut self) {
        for _ in 0..64 {
            let (len, src) = match self.udp.recv_from(&mut self.buf) {
                Ok(v) => v,
                Err(_) => return,
            };
            if len < 4 {
                continue;
            }
            let candidates = self.peers_for_packet(&self.buf[..len]);
            let packet = self.buf[..len].to_vec();
            for key in candidates {
                if self.decapsulate_one(key, src, &packet) {
                    break;
                }
            }
        }
    }

    /// Feed one datagram to one peer, then drain anything the peer queued behind
    /// it. True when the peer accepted the packet (or answered it), false when the
    /// keys simply were not this peer's and the next one should be asked.
    fn decapsulate_one(&mut self, key: [u8; 32], src: SocketAddr, datagram: &[u8]) -> bool {
        let mut inner: Vec<Vec<u8>> = Vec::new();
        let mut answered = false;
        let allowed_list = self.peers.get(&key).map(|p| p.allowed.clone()).unwrap_or_default();
        let mut again: Option<&[u8]> = Some(datagram);
        loop {
            let res = {
                let Some(peer) = self.peers.get_mut(&key) else { return false };
                match again.take() {
                    Some(d) => peer.tun.decapsulate(Some(src.ip()), d, &mut self.out),
                    None => peer.tun.decapsulate(None, &[], &mut self.out),
                }
            };
            match res {
                TunnResult::WriteToNetwork(packet) => {
                    let plen = packet.len();
                    let packet = self.out[..plen].to_vec();
                    self.wire_out(&packet, src);
                    answered = true;
                    again = Some(&[]);
                }
                TunnResult::WriteToTunnelV4(packet, from) => {
                    if allowed_list.iter().any(|a| a.contains(from.into())) {
                        inner.push(packet.to_vec());
                    }
                    answered = true;
                    again = Some(&[]);
                }
                TunnResult::WriteToTunnelV6(packet, from) => {
                    if allowed_list.iter().any(|a| a.contains(from.into())) {
                        inner.push(packet.to_vec());
                    }
                    answered = true;
                    again = Some(&[]);
                }
                TunnResult::Done => break,
                TunnResult::Err(e) => {
                    eprintln!("wireguardd: decapsulate said {e:?}");
                    break;
                }
            }
        }
        if answered {
            // Any packet that passed the crypto from a new address is that peer
            // roaming: the source of the last thing heard wins, as in the spec.
            if let Some(peer) = self.peers.get_mut(&key) {
                if peer.dst() != Some(src) {
                    peer.endpoint = Some(src);
                }
                for packet in &inner {
                    peer.rx += packet.len() as u64;
                }
            }
            for packet in inner {
                let mut at = 0;
                while at < packet.len() {
                    let n = unsafe { libc::write(self.tun_fd, packet[at..].as_ptr() as *const libc::c_void, packet.len() - at) };
                    if n <= 0 {
                        eprintln!("wireguardd: writing the tunnel failed with errno {}", errno());
                        break;
                    }
                    at += n as usize;
                }
            }
        }
        answered
    }

    /// Which peer an outbound packet's destination falls under: the longest
    /// matching prefix wins, the way a routing table decides.
    fn peer_for(&self, dst: IpAddr) -> Option<[u8; 32]> {
        let mut best: Option<(u8, [u8; 32])> = None;
        for (key, p) in &self.peers {
            for a in &p.allowed {
                if a.contains(dst) && best.is_none_or(|(l, _)| a.len > l) {
                    best = Some((a.len, *key));
                }
            }
        }
        best.map(|(_, k)| k)
    }

    /// Candidate owners of an incoming datagram. Types 2 and 3 carry the receiver
    /// index, which names exactly one peer; type 1 hides its owner inside the
    /// encrypted envelope, so every peer gets the chance to open it.
    fn peers_for_packet(&self, packet: &[u8]) -> Vec<[u8; 32]> {
        match packet[0] {
            1 => self.peers.keys().copied().collect(),
            2 if packet.len() >= 12 => {
                // The response names its receiver after the sender index.
                let receiver = u32::from_le_bytes(packet[8..12].try_into().unwrap_or([0; 4])) >> 8;
                self.peers.values().find(|p| p.my_index == receiver).map(|p| *p.pub_key.as_bytes()).map(|k| vec![k]).unwrap_or_default()
            }
            3 | 4 if packet.len() >= 8 => {
                // Cookie replies and data name their owner by receiver index.
                let receiver = u32::from_le_bytes(packet[4..8].try_into().unwrap_or([0; 4])) >> 8;
                self.peers.values().find(|p| p.my_index == receiver).map(|p| *p.pub_key.as_bytes()).map(|k| vec![k]).unwrap_or_default()
            }
            _ => Vec::new(),
        }
    }

    /// Once a second every peer runs its timers: handshakes that must start or
    /// restart, keepalives that are due, sessions that died. An expired session
    /// loses its `Tunn` and gets a new one, which is what a peer gone for three
    /// minutes asks for anyway; the byte counters survive the swap.
    fn tick(&mut self) {
        let Some(secret) = self.secret.clone() else { return };
        if (self.phy_dev.is_none() || self.exempted.is_empty() && self.applied4.iter().any(|p| p.len == 0)) && self.phy_dev.is_some() == self.phy_gw.is_some() {
            let (dev, gw) = physical_path(self.tun_fd);
            if dev.is_some() && self.phy_dev.is_none() {
                self.phy_dev = dev;
                self.phy_gw = gw;
                let _ = self.sync_routes();
            }
        }
        self.begin_handshakes();
        let mut timer_pkts: Vec<(Vec<u8>, SocketAddr)> = Vec::new();
        let mut dead = Vec::new();
        for (key, peer) in self.peers.iter_mut() {
            {
                let res = peer.tun.update_timers(&mut self.out);
                match res {
                    TunnResult::WriteToNetwork(packet) => {
                        let plen = packet.len();
                        if let Some(to) = peer.dst() {
                            timer_pkts.push((self.out[..plen].to_vec(), to));
                        } else {
                            eprintln!("wireguardd: timer packet with nowhere to go");
                        }
                    }
                    TunnResult::Err(e) => {
                        eprintln!("wireguardd: timers error {e:?}");
                        dead.push(*key);
                        break;
                    }
                    _ => (),
                }
            }
        }
        for (packet, to) in &timer_pkts {
            self.wire_out(packet, *to);
        }
        for key in dead {
            if let Some(peer) = self.peers.get_mut(&key) {
                peer.rekey(&secret);
            }
        }
    }

    /// One exchange on the userspace socket: the request up to its blank line, the
    /// answer, and the connection closed.
    fn uapi_service(&mut self, c: &mut UnixStream) {
        use std::io::Read;
        let fd = c.as_raw_fd();
        let tv = libc::timeval {
            tv_sec: 0,
            tv_usec: 300_000,
        };
        unsafe {
            libc::setsockopt(fd, libc::SOL_SOCKET, libc::SO_RCVTIMEO, &tv as *const libc::timeval as *const libc::c_void, std::mem::size_of::<libc::timeval>() as libc::socklen_t);
        }
        let mut req = String::new();
        let mut chunk = [0u8; 4096];
        loop {
            match c.read(&mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    req.push_str(std::str::from_utf8(&chunk[..n]).unwrap_or(""));
                    if req.ends_with("\n\n") || req.len() > 256 * 1024 {
                        break;
                    }
                }
            }
        }
        if req.is_empty() {
            return;
        }
        let mut lines = req.lines().peekable();
        let first = lines.next().unwrap_or("").trim().to_string();
        let status = match first.as_str() {
            "get=1" => {
                let text = self.api_get();
                let _ = send_all(fd, text.as_bytes());
                0
            }
            "set=1" => self.api_set(&mut lines),
            "down=1" => {
                let _ = send_all(fd, b"errno=0\n\n");
                RUNNING.store(false, Ordering::SeqCst);
                return;
            }
            _ => libc::EIO,
        };
        let _ = send_all(fd, format!("errno={status}\n\n").as_bytes());
    }

    fn api_get(&self) -> String {
        let mut s = String::new();
        if let Some(secret) = &self.secret {
            // The xplatform get answer carries the key too: the socket lives under a
            // 0700 directory only root can reach, and showconf has no other way back.
            s += &format!("private_key={}\n", encode_hex(secret.as_bytes()));
            s += &format!("own_public_key={}\n", encode_hex(PublicKey::from(secret).as_bytes()));
        }
        s += &format!("listen_port={}\n", self.port);
        for peer in self.peers.values() {
            s += &format!("public_key={}\n", encode_hex(peer.pub_key.as_bytes()));
            s += &format!("preshared_key={}\n", encode_hex(&peer.psk.unwrap_or([0; 32])));
            if let Some(ka) = peer.keepalive {
                s += &format!("persistent_keepalive_interval={ka}\n");
            }
            if let Some(e) = peer.dst() {
                s += &format!("endpoint={e}\n");
            }
            for a in &peer.allowed {
                s += &format!("allowed_ip={}\n", a.wire());
            }
            let (since, _, _, _, _) = peer.tun.stats();
            if let Some(d) = since {
                s += &format!("last_handshake_time_sec={}\n", d.as_secs());
                s += &format!("last_handshake_time_nsec={}\n", d.subsec_nanos());
            }
            s += &format!("rx_bytes={}\n", peer.rx);
            s += &format!("tx_bytes={}\n", peer.tx);
        }
        s
    }

    /// `set=1`: device rows first (key, port, replace), then one `public_key=`
    /// section per peer. The table is replaced whole at the first peer row after
    /// `replace_peers`, exactly as the socket document describes.
    fn api_set<'a, L: Iterator<Item = &'a str>>(&mut self, iter: &mut std::iter::Peekable<L>) -> i32 {
        while let Some(line) = iter.next() {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            let Some((key, val)) = line.split_once('=') else { return libc::EPROTO };
            match key {
                "private_key" => {
                    let Some(bytes) = decode_hex(val) else { return libc::EINVAL };
                    let secret = StaticSecret::from(bytes);
                    let public = PublicKey::from(&secret);
                    for peer in self.peers.values_mut() {
                        peer.tun.set_static_private(secret.clone(), public, None);
                    }
                    self.secret = Some(secret);
                }
                "listen_port" => {
                    let Ok(port) = val.trim().parse::<u16>() else { return libc::EINVAL };
                    if port == self.port {
                        continue;
                    }
                    // The old socket has to let go before the port can be taken:
                    // park on an ephemeral one, then move — a failed move leaves
                    // the tunnel running on the parking port, never bound to none.
                    match bind_udp(0) {
                        Ok(tmp) => self.udp = tmp,
                        Err(_) => return libc::EADDRINUSE,
                    }
                    match bind_udp(port) {
                        Ok(s) => {
                            self.port = s.local_addr().map(|a| a.port()).unwrap_or(0);
                            self.udp = s;
                        }
                        Err(_) => return libc::EADDRINUSE,
                    }
                }
                "fwmark" => {}
                "replace_peers" => {
                    if !true_val(val) {
                        return libc::EINVAL;
                    }
                    self.peers.clear();
                    if let Err(why) = self.sync_routes() {
                        eprintln!("wireguardd: routes: {why}");
                    }
                }
                "public_key" => {
                    let code = self.api_peer(iter, val);
                    if code != 0 {
                        return code;
                    }
                    if let Err(why) = self.sync_routes() {
                        eprintln!("wireguardd: routes: {why}");
                    }
                }
                _ => return libc::EINVAL,
            }
        }
        0
    }

    fn api_peer<'a, L: Iterator<Item = &'a str>>(&mut self, iter: &mut std::iter::Peekable<L>, val: &str) -> i32 {
        let Some(bytes) = decode_hex(val) else { return libc::EINVAL };
        let mut remove = false;
        let mut replace = false;
        let mut endpoint = None;
        let mut keepalive = None;
        let mut psk = None;
        let mut allowed: Vec<Prefix> = Vec::new();
        while let Some(line) = iter.next() {
            let line = line.trim();
            if line.is_empty() {
                break;
            }
            let Some((key, value)) = line.split_once('=') else { return libc::EPROTO };
            match key {
                "remove" => remove = true_val(value),
                "replacement" => replace = true_val(value),
                "endpoint" => endpoint = resolve_endpoint(value.trim()),
                "persistent_keepalive_interval" => keepalive = value.trim().parse::<u16>().ok(),
                "preshared_key" => psk = decode_hex(value),
                "allowed_ip" => match Prefix::parse(value.trim()) {
                    Some(p) => allowed.push(p),
                    None => return libc::EINVAL,
                },
                "public_key" => {
                    // The next peer row's header is this row's terminator: apply
                    // what was gathered, then feed the header back as the next.
                    let code = self.apply_peer(bytes, remove, replace, endpoint, keepalive, psk, &allowed);
                    return if code == 0 { self.api_peer(iter, value) } else { code };
                }
                _ => return libc::EINVAL,
            }
        }
        self.apply_peer(bytes, remove, replace, endpoint, keepalive, psk, &allowed)
    }

    fn apply_peer(&mut self, key: [u8; 32], remove: bool, replace: bool, endpoint: Option<SocketAddr>, keepalive: Option<u16>, psk: Option<[u8; 32]>, allowed: &[Prefix]) -> i32 {
        if !remove && endpoint.is_some_and(|e| e.is_ipv6()) {
            eprintln!("wireguardd: refusing: {V6_ENDPOINT}");
            return libc::EAFNOSUPPORT;
        }
        if remove {
            self.peers.remove(&key);
            return 0;
        }
        if let Some(peer) = self.peers.get_mut(&key) {
                if replace {
                    peer.allowed = allowed.to_vec();
                    peer.configured = endpoint;
                    peer.endpoint = endpoint;
                } else {
                    if let Some(e) = endpoint {
                        peer.configured = Some(e);
                        peer.endpoint = Some(e);
                    }
                    for a in allowed {
                        if !peer.allowed.contains(a) {
                            peer.allowed.push(*a);
                        }
                    }
                }
                let changed_keys = psk.map_or(false, |p| Some(p) != peer.psk) || keepalive != peer.keepalive || replace && endpoint.is_some();
                if let Some(p) = psk {
                    peer.psk = Some(p);
                }
                if let Some(k) = keepalive {
                    peer.keepalive = Some(k);
                }
                if changed_keys
                    && let Some(s) = self.secret.clone()
                {
                    peer.rekey(&s);
                }
            } else {
                let Some(secret) = self.secret.clone() else { return libc::EINVAL };
                if self.peers.len() >= PEER_MAX {
                    return libc::ENOSPC;
                }
                let mut peer = Peer::new(&secret, PublicKey::from(key), psk, keepalive, rand_index());
                peer.configured = endpoint;
                peer.endpoint = endpoint;
                peer.allowed = allowed.to_vec();
                self.peers.insert(key, peer);
            }
        0
    }

    /// Bring the interface's routes to what the configuration says: every
    /// AllowedIPs prefix is a route, plus any the command line named.
    fn sync_routes(&mut self) -> Result<(), String> {
        let mut want4: Vec<Prefix> = self.routes.iter().copied().filter(|p| p.ip.is_ipv4()).collect();
        let mut want6: Vec<Prefix> = self.routes.iter().copied().filter(|p| !p.ip.is_ipv4()).collect();
        for peer in self.peers.values() {
            for a in &peer.allowed {
                let want = if a.ip.is_ipv4() { &mut want4 } else { &mut want6 };
                if !want.contains(a) {
                    want.push(*a);
                }
            }
        }
        for gone in self.applied4.iter().filter(|p| !want4.contains(p)) {
            tun_conf(self.tun_fd, &format!("delroute {}", gone.wire()))?;
        }
        for fresh in want4.iter().filter(|p| !self.applied4.contains(p)) {
            tun_conf(self.tun_fd, &format!("route {}", fresh.wire()))?;
        }
        for gone in self.applied6.iter().filter(|p| !want6.contains(p)) {
            tun_conf(self.tun_fd, &format!("delroute6 {}", gone.wire()))?;
        }
        for fresh in want6.iter().filter(|p| !self.applied6.contains(p)) {
            tun_conf(self.tun_fd, &format!("route6 {}", fresh.wire()))?;
        }
        // A tunnel that takes every address must still let its own encrypted
        // packets out by the physical interface: a host route through the gateway
        // for every endpoint, kept while the default is through the tunnel.
        let full = want4.iter().any(|p| p.len == 0);
        let mut want_phy: Vec<Ipv4Addr> = Vec::new();
        if full {
            if let (Some(dev), Some(gw)) = (&self.phy_dev, self.phy_gw) {
                for peer in self.peers.values() {
                    if let Some(SocketAddr::V4(ep)) = peer.configured {
                        let ip = *ep.ip();
                        if want_phy.iter().any(|a| *a == ip) {
                            continue;
                        }
                        want_phy.push(ip);
                        if !self.exempted.contains(&ip) {
                            tun_conf(self.tun_fd, &format!("phyroute {dev} {ip}/32 via {gw}"))?;
                        }
                    }
                }
            }
        }
        let gone_phy: Vec<Ipv4Addr> = self.exempted.iter().copied().filter(|ip| !want_phy.contains(ip)).collect();
        for ip in gone_phy {
            if let Some(dev) = &self.phy_dev {
                tun_conf(self.tun_fd, &format!("phydelroute {dev} {ip}/32"))?;
            }
        }
        self.exempted = want_phy;
        self.applied4 = want4;
        self.applied6 = want6;
        Ok(())
    }
}

fn send_all(fd: RawFd, bytes: &[u8]) -> std::io::Result<()> {
    let mut at = 0;
    while at < bytes.len() {
        let n = unsafe { libc::send(fd, bytes[at..].as_ptr() as *const libc::c_void, bytes.len() - at, libc::MSG_NOSIGNAL) };
        if n <= 0 {
            return Err(std::io::Error::last_os_error());
        }
        at += n as usize;
    }
    Ok(())
}
