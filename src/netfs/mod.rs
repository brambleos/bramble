mod backend;
mod browse;
mod calls;
pub mod crypto;
pub mod dcerpc;
mod engine;
pub mod keychain;
pub mod link;
pub mod mdns;
mod nfs;
mod ntlm;
mod rpc;
mod smb;
mod sys;
mod volume;

use alloc::boxed::Box;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};

#[allow(unused_imports)] // `abandon`/`attempt`/`kernel_id` are referenced by winserver on aarch64; unused on the wyse path
pub use calls::{abandon, attempt, enter, kernel_id, leave, patient, signature};
pub use dcerpc::Share;
pub use link::{Fail, Wait};
pub use mdns::Server;
use crate::net::{self, Ip, Tcp};
use crate::sync::SpinLock;
use crate::{cpu, println, timer, vfs};

pub const CONNECT_US: u64 = 5_000_000;
const IO_US: u64 = 15_000_000;
const SMB_PORT: u16 = 445;
const NFS_PORT: u16 = 2049;
const RPCBIND_PORT: u16 = 111;
pub const BLOCK_BASE: u32 = 0x4e46_0000;

pub struct TcpLink {
    tcp: Tcp,
}

impl TcpLink {
    pub fn new(tcp: Tcp) -> Self {
        TcpLink { tcp }
    }
}

fn net_fail(e: net::Error) -> Fail {
    match e {
        net::Error::Interrupted => Fail::Interrupted,
        net::Error::TimedOut => Fail::TimedOut,
        _ => Fail::Lost,
    }
}

impl link::Link for TcpLink {
    fn send(&mut self, data: &[u8], w: Wait) -> Result<(), Fail> {
        self.tcp.write_all(data, IO_US, w).map_err(net_fail)
    }

    fn recv(&mut self, max: usize, w: Wait) -> Result<Vec<u8>, Fail> {
        match self.tcp.read(max, IO_US, w) {
            Ok(Some(d)) => Ok(d),
            Ok(None) => Err(Fail::Lost),
            Err(e) => Err(net_fail(e)),
        }
    }
}

pub fn dial(ip: Ip, port: u16, reserved: bool, w: Wait) -> Result<Box<dyn link::Link>, Fail> {
    let t = if reserved { Tcp::connect_reserved(ip, port, CONNECT_US, w) } else { Tcp::connect(ip, port, CONNECT_US, w) };
    match t {
        Ok(t) => Ok(Box::new(TcpLink::new(t))),
        Err(net::Error::Interrupted) => Err(Fail::Interrupted),
        Err(e) => Err(Fail::Connect(e.text())),
    }
}

pub fn quiet(until: u64) -> bool {
    let now = timer::now();
    // The Pi DWC2/xhci-OF bus stack is not wired on the Wyse yet (the xHCI
    // PCI front ends its own step); only the net poller runs here.
    #[cfg(not(feature = "wyse"))]
    crate::usb::poll(now);
    net::poll(now);
    crate::power::watchdog_pet(crate::WATCHDOG_SECONDS);
    #[cfg(feature = "wyse")]
    let wake = net::next_wake(now).min(until);
    #[cfg(not(feature = "wyse"))]
    let wake = net::next_wake(now).min(crate::usb::next_wake(now)).min(until);
    cpu::irq_disable();
    let start = timer::now();
    if start < wake {
        timer::wake_at(wake);
        cpu::wfi();
        timer::add_idle(timer::now().saturating_sub(start));
    }
    cpu::irq_enable();
    false
}

pub fn quiet_until(deadline: u64) -> impl FnMut(u64) -> bool {
    move |until| {
        quiet(until.min(deadline));
        timer::now() >= deadline
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Proto {
    Smb,
    Nfs,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Url {
    pub proto: Proto,
    pub domain: String,
    pub user: Option<String>,
    pub password: Option<String>,
    pub host: String,
    pub port: Option<u16>,
    pub path: String,
    pub query: String,
}

impl Url {
    pub fn share(&self) -> &str {
        self.path.trim_matches('/').split('/').next().unwrap_or("")
    }

    pub fn text(&self) -> String {
        let port = self.port.map(|p| format!(":{p}")).unwrap_or_default();
        match self.proto {
            Proto::Smb => {
                let who = match &self.user {
                    Some(u) if !self.domain.is_empty() => format!("{};{u}@", self.domain),
                    Some(u) => format!("{u}@"),
                    None => String::new(),
                };
                format!("smb://{who}{}{port}/{}", self.host, self.share())
            }
            Proto::Nfs => format!("nfs://{}{port}{}", self.host, self.path),
        }
    }

    pub fn server(&self) -> String {
        let port = self.port.map(|p| format!(":{p}")).unwrap_or_default();
        match self.proto {
            Proto::Smb => format!("smb://{}{port}", self.host),
            Proto::Nfs => format!("nfs://{}{port}", self.host),
        }
    }
}

fn unescape(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && i + 2 < b.len()
            && let Ok(v) = u8::from_str_radix(core::str::from_utf8(&b[i + 1..i + 3]).unwrap_or("x"), 16)
        {
            out.push(v);
            i += 3;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn host_port(s: &str) -> Result<(String, Option<u16>), Error> {
    let (host, port) = match s.rsplit_once(':') {
        Some((h, p)) if !p.is_empty() && p.bytes().all(|c| c.is_ascii_digit()) => (h, Some(p.parse::<u16>().map_err(|_| Error::bad("the port is not a number from 1 to 65535"))?)),
        _ => (s, None),
    };
    if host.is_empty() || host.len() > 253 || !host.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'.' || c == b'-' || c == b'_') {
        return Err(Error::bad("the server name is not valid"));
    }
    if port == Some(0) {
        return Err(Error::bad("the port is not a number from 1 to 65535"));
    }
    Ok((host.to_ascii_lowercase(), port))
}

pub fn parse_url(s: &str) -> Result<Url, Error> {
    let s = s.trim();
    let lower = s.to_ascii_lowercase();
    let (proto, rest) = if let Some(r) = lower.strip_prefix("smb://").or_else(|| lower.strip_prefix("cifs://")) {
        (Proto::Smb, &s[s.len() - r.len()..])
    } else if let Some(r) = lower.strip_prefix("nfs://") {
        (Proto::Nfs, &s[s.len() - r.len()..])
    } else if let Some(r) = s.strip_prefix("//") {
        (Proto::Smb, r)
    } else if let Some((h, p)) = s.split_once(":/") {
        let (host, port) = host_port(h)?;
        return Ok(Url { proto: Proto::Nfs, domain: String::new(), user: None, password: None, host, port, path: format!("/{}", p.trim_end_matches('/')), query: String::new() });
    } else {
        return Err(Error::bad("use smb://server/share, //user@server/share, nfs://server/path or server:/path"));
    };
    let (rest, query) = rest.split_once('?').unwrap_or((rest, ""));
    let (auth, hostpath) = match rest.rfind('@') {
        Some(i) if !rest[..i].contains('/') => (Some(&rest[..i]), &rest[i + 1..]),
        _ => (None, rest),
    };
    let (hp, path) = match hostpath.find('/') {
        Some(i) => (&hostpath[..i], &hostpath[i..]),
        None => (hostpath, ""),
    };
    let (host, port) = host_port(hp)?;
    let mut url = Url { proto, domain: String::new(), user: None, password: None, host, port, path: unescape(path.trim_end_matches('/')), query: query.to_string() };
    if let Some(a) = auth {
        let (who, pass) = match a.split_once(':') {
            Some((u, p)) => (u, Some(unescape(p))),
            None => (a, None),
        };
        let (domain, user) = match who.split_once(';') {
            Some((d, u)) => (unescape(d), unescape(u)),
            None => (String::new(), unescape(who)),
        };
        if user.is_empty() && pass.is_none() {
            url.user = None;
        } else {
            url.user = Some(user);
            url.password = pass;
            url.domain = domain;
        }
    }
    if proto == Proto::Nfs && url.path.is_empty() {
        url.path = String::from("/");
    }
    Ok(url)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    BadUrl,
    NotFound,
    Unreachable,
    NeedPassword,
    Auth,
    NoShare,
    Denied,
    Busy,
    Protocol,
    Interrupted,
    Io,
}

#[derive(Clone, Debug)]
pub struct Error {
    pub kind: Kind,
    pub text: String,
}

impl Error {
    fn bad(why: &str) -> Self {
        Error { kind: Kind::BadUrl, text: why.to_string() }
    }

    fn new(kind: Kind, text: String) -> Self {
        Error { kind, text }
    }

    fn from(f: Fail) -> Self {
        let kind = match &f {
            Fail::Interrupted => Kind::Interrupted,
            Fail::Connect(_) => Kind::Unreachable,
            Fail::Auth | Fail::Status(0xC000_006D) | Fail::Status(0xC000_006E) | Fail::Status(0xC000_0199) => Kind::Auth,
            Fail::Status(0xC000_00CC) | Fail::Mount(2) | Fail::Mount(20) => Kind::NoShare,
            Fail::Status(0xC000_0022) | Fail::Mount(1) | Fail::Mount(13) | Fail::Nfs(13) | Fail::Nfs(1) => Kind::Denied,
            Fail::Lost | Fail::TimedOut => Kind::Io,
            _ => Kind::Protocol,
        };
        Error { kind, text: f.text() }
    }
}

pub struct Shared {
    pub url: String,
    pub proto: Proto,
    pub user: String,
    pub owner: u32,
    pub block: u32,
    pub point: SpinLock<String>,
    pub online: AtomicBool,
    pub detail: SpinLock<String>,
}

static MOUNTS: SpinLock<Vec<Arc<Shared>>> = SpinLock::new(Vec::new());
static NEXT_BLOCK: AtomicU32 = AtomicU32::new(BLOCK_BASE);

fn forget(s: &Arc<Shared>) {
    MOUNTS.lock().retain(|m| !Arc::ptr_eq(m, s));
}

#[derive(Clone, Debug)]
pub struct Mounted {
    pub point: String,
    pub url: String,
    pub proto: Proto,
    pub user: String,
    pub owner: u32,
    pub online: bool,
    pub detail: String,
}

pub fn mounts() -> Vec<Mounted> {
    MOUNTS
        .lock()
        .iter()
        .map(|m| Mounted {
            point: m.point.lock().clone(),
            url: m.url.clone(),
            proto: m.proto,
            user: m.user.clone(),
            owner: m.owner,
            online: m.online.load(Ordering::Acquire),
            detail: m.detail.lock().clone(),
        })
        .collect()
}

#[derive(Clone, Debug)]
pub struct Owner {
    pub uid: u32,
    pub gid: u32,
    pub home: String,
}

impl Owner {
    pub fn of(a: &crate::accounts::Account) -> Self {
        Owner { uid: a.uid, gid: a.gid, home: a.home.to_string() }
    }
}

#[derive(Clone, Debug)]
pub struct Options {
    pub point: Option<String>,
    pub read_only: bool,
    pub file_mode: u32,
    pub dir_mode: u32,
    pub max_dialect: u16,
    pub guest: bool,
    pub mount_port: Option<u16>,
    pub rpc_port: Option<u16>,
    pub reserved: bool,
}

impl Default for Options {
    fn default() -> Self {
        Options { point: None, read_only: false, file_mode: 0o600, dir_mode: 0o700, max_dialect: smb::D311, guest: false, mount_port: None, rpc_port: None, reserved: false }
    }
}

fn port_of(v: &str) -> Result<u16, Error> {
    v.parse::<u16>().ok().filter(|p| *p != 0).ok_or_else(|| Error::bad("a port must be a number from 1 to 65535"))
}

impl Options {
    pub fn apply(&mut self, list: &str) -> Result<(), Error> {
        for item in list.split([',', '&']).map(str::trim).filter(|i| !i.is_empty()) {
            let (k, v) = item.split_once('=').unwrap_or((item, ""));
            match k.to_ascii_lowercase().as_str() {
                "ro" | "rdonly" => self.read_only = true,
                "rw" => self.read_only = false,
                "guest" => self.guest = true,
                "resvport" => self.reserved = true,
                "noresvport" => self.reserved = false,
                "mountport" => self.mount_port = Some(port_of(v)?),
                "rpcport" => self.rpc_port = Some(port_of(v)?),
                "filemode" | "file_mode" => self.file_mode = u32::from_str_radix(v, 8).map_err(|_| Error::bad("filemode is an octal number such as 600"))? & 0o777,
                "dirmode" | "dir_mode" => self.dir_mode = u32::from_str_radix(v, 8).map_err(|_| Error::bad("dirmode is an octal number such as 700"))? & 0o777,
                "vers" | "smb" | "protocol_vers_map" => {
                    self.max_dialect = match v {
                        "3.1.1" | "3.11" | "3" => smb::D311,
                        "3.0.2" | "3.02" => smb::D302,
                        "3.0" => smb::D300,
                        "2.1" => smb::D210,
                        "2.0" | "2.02" | "2" => smb::D202,
                        _ => return Err(Error::bad("vers is one of 2.0, 2.1, 3.0, 3.0.2 or 3.1.1")),
                    }
                }
                "nobrowse" | "nodev" | "nosuid" | "soft" | "hard" | "tcp" | "intr" | "nolocks" | "nfsvers" => {}
                _ => return Err(Error::bad(&format!("unknown option {k}"))),
            }
        }
        Ok(())
    }
}

pub fn resolve(host: &str, w: Wait) -> Result<Ip, Error> {
    if let Some(ip) = net::parse_ip(host) {
        return Ok(ip);
    }
    if host.ends_with(".local") {
        return browse::resolve(host, w).ok_or_else(|| Error::new(Kind::NotFound, format!("{host}: no answer on the local network")));
    }
    net::dns::resolve(host, w).map_err(|e| Error::new(if e == net::Error::Interrupted { Kind::Interrupted } else { Kind::NotFound }, format!("{host}: {}", e.text())))
}

fn login_for(url: &Url, opts: &Options, owner: &Owner) -> Result<ntlm::Login, Error> {
    match &url.user {
        Some(u) if !opts.guest && !u.eq_ignore_ascii_case("guest") => {
            let password = match &url.password {
                Some(p) => p.clone(),
                None => keychain::find(owner, &url.server(), u).ok_or_else(|| Error::new(Kind::NeedPassword, format!("a password for {u} is needed")))?,
            };
            Ok(ntlm::Login::User { user: u.clone(), domain: url.domain.clone(), password })
        }
        _ => Ok(ntlm::Login::Guest),
    }
}

fn volume_name(url: &Url, opts: &Options) -> Result<String, Error> {
    if let Some(p) = &opts.point {
        let p = p.trim_end_matches('/');
        let name = p.strip_prefix("/Volumes/").unwrap_or(p);
        if name.is_empty() || name.contains('/') || name == "." || name == ".." {
            return Err(Error::bad("the mount point must be a folder in /Volumes"));
        }
        return Ok(name.to_string());
    }
    let base = match url.proto {
        Proto::Smb => url.share().to_string(),
        Proto::Nfs => url.path.trim_end_matches('/').rsplit('/').next().unwrap_or("").to_string(),
    };
    Ok(if base.is_empty() { url.host.clone() } else { base })
}

#[allow(dead_code)]
pub fn connect(url: &str, user: Option<&str>, password: Option<&str>, remember: bool, owner: &Owner) -> Result<String, Error> {
    let mut u = parse_url(url)?;
    if let Some(name) = user {
        u.user = Some(name.to_string());
    }
    if let Some(p) = password {
        u.password = Some(p.to_string());
    }
    let mut w = quiet;
    connect_with(&u, &Options::default(), owner, remember, &mut w)
}

pub fn connect_with(url: &Url, opts: &Options, owner: &Owner, remember: bool, w: Wait) -> Result<String, Error> {
    let mut merged = opts.clone();
    merged.apply(&url.query)?;
    let opts = &merged;
    let canonical = url.text();
    let name = volume_name(url, opts)?;
    if let Some(m) = MOUNTS.lock().iter().find(|m| m.url == canonical && m.owner == owner.uid) {
        let point = m.point.lock().clone();
        if opts.point.is_some() && point != format!("{}/{name}", vfs::VOLUMES) {
            return Err(Error::new(Kind::Busy, format!("already mounted on {point}")));
        }
        return Ok(point);
    }
    let ip = resolve(&url.host, w)?;
    let shared = Arc::new(Shared {
        url: canonical.clone(),
        proto: url.proto,
        user: url.user.clone().unwrap_or_default(),
        owner: owner.uid,
        block: NEXT_BLOCK.fetch_add(1, Ordering::Relaxed),
        point: SpinLock::new(String::new()),
        online: AtomicBool::new(true),
        detail: SpinLock::new(String::new()),
    });
    let (fs, label, kind): (Box<dyn backend::Backend>, String, &'static str) = match url.proto {
        Proto::Smb => {
            if url.share().is_empty() {
                return Err(Error::new(Kind::NoShare, String::from("name a share, for example smb://server/share")));
            }
            let login = login_for(url, opts, owner)?;
            let port = url.port.unwrap_or(SMB_PORT);
            let link = dial(ip, port, false, w).map_err(Error::from)?;
            let b = backend::SmbBack::open(link, ip, port, &url.host, url.share(), login.clone(), opts.max_dialect, w).map_err(Error::from)?;
            if remember
                && let ntlm::Login::User { user, password, .. } = &login
                && let Err(e) = keychain::save(owner, &url.server(), user, password)
            {
                println!("netfs: the password was not saved: {e}");
            }
            (Box::new(b), url.share().to_string(), "smbfs")
        }
        Proto::Nfs => {
            let cred = rpc::Cred::Sys { uid: owner.uid, gid: owner.gid, gids: alloc::vec![owner.gid], host: crate::syscall::hostname() };
            let rpc_port = opts.rpc_port.unwrap_or(RPCBIND_PORT);
            let mport = match opts.mount_port {
                Some(p) => p,
                None => rpc::getport(dial(ip, rpc_port, false, w).map_err(Error::from)?, nfs::MOUNT_PROG, 3, w).map_err(Error::from)?,
            };
            let nport = match url.port {
                Some(p) => p,
                None => match dial(ip, rpc_port, false, w) {
                    Ok(l) => rpc::getport(l, nfs::NFS_PROG, 3, w).unwrap_or(NFS_PORT),
                    Err(_) => NFS_PORT,
                },
            };
            let root = nfs::Mount::new(dial(ip, mport, opts.reserved, w).map_err(Error::from)?, cred.clone()).mnt(&url.path, w).map_err(Error::from)?;
            let link = dial(ip, nport, opts.reserved, w).map_err(Error::from)?;
            let b = backend::NfsBack::open(link, root, &url.path, cred, ip, nport, mport, opts.reserved, w).map_err(Error::from)?;
            (Box::new(b), name.clone(), "nfs")
        }
    };
    let vol = volume::Volume::new(fs, shared.clone(), kind, &label, (owner.uid, owner.gid), (opts.file_mode, opts.dir_mode), opts.read_only);
    let model = format!("{} ({})", canonical, shared.detail.lock().clone());
    MOUNTS.lock().push(shared.clone());
    let mounted = vfs::with(|v| v.mount_network(Box::new(vol), &name, &canonical, &model, shared.block, opts.read_only));
    match mounted {
        Some(Ok(point)) => {
            *shared.point.lock() = point.clone();
            let detail = shared.detail.lock().clone();
            println!("netfs: {canonical} on {point} ({detail})");
            Ok(point)
        }
        Some(Err(e)) => Err(Error::new(Kind::Busy, format!("could not make the mount point: {}", e.text()))),
        None => Err(Error::new(Kind::Busy, String::from("the file system is busy; try again"))),
    }
}

#[allow(dead_code)]
pub fn shares(url: &str, user: Option<&str>, password: Option<&str>, owner: &Owner) -> Result<Vec<Share>, Error> {
    let mut u = parse_url(url)?;
    if let Some(name) = user {
        u.user = Some(name.to_string());
    }
    if let Some(p) = password {
        u.password = Some(p.to_string());
    }
    let mut w = quiet;
    shares_with(&u, owner, &mut w)
}

pub fn shares_with(url: &Url, owner: &Owner, w: Wait) -> Result<Vec<Share>, Error> {
    if url.proto != Proto::Smb {
        return Err(Error::bad("shares are listed for SMB servers; use exports for NFS"));
    }
    let ip = resolve(&url.host, w)?;
    let login = login_for(url, &Options::default(), owner)?;
    let link = dial(ip, url.port.unwrap_or(SMB_PORT), false, w).map_err(Error::from)?;
    let mut s = smb::Smb::connect(link, &url.host, &login, smb::D311, w).map_err(Error::from)?;
    let list = dcerpc::shares(&mut s, &url.host, w).map_err(Error::from);
    let _ = s.logoff(w);
    list
}

pub fn exports(host: &str, rpc_port: Option<u16>, w: Wait) -> Result<Vec<(String, Vec<String>)>, Error> {
    let (host, port) = host_port(host)?;
    let ip = resolve(&host, w)?;
    let rport = rpc_port.or(port).unwrap_or(RPCBIND_PORT);
    let mport = rpc::getport(dial(ip, rport, false, w).map_err(Error::from)?, nfs::MOUNT_PROG, 3, w).map_err(Error::from)?;
    nfs::Mount::new(dial(ip, mport, false, w).map_err(Error::from)?, rpc::Cred::None).exports(w).map_err(Error::from)
}

pub fn unmount(point: &str, uid: u32) -> Result<String, Error> {
    let target = point.trim_end_matches('/');
    let found = MOUNTS.lock().iter().find(|m| *m.point.lock() == target || m.url == target).cloned();
    let Some(m) = found else {
        return Err(Error::new(Kind::NoShare, format!("{target}: not a network volume")));
    };
    if uid != 0 && uid != m.owner {
        return Err(Error::new(Kind::Denied, String::from("only the user who connected it (or root) can disconnect it")));
    }
    let at = m.point.lock().clone();
    match vfs::with(|v| v.eject_block(m.block)) {
        Some(Ok(_)) => Ok(at),
        Some(Err(e)) => Err(Error::new(Kind::Busy, format!("{at}: {}", e.text()))),
        None => Err(Error::new(Kind::Busy, String::from("the file system is busy; try again"))),
    }
}

pub fn browse() -> Vec<Server> {
    let mut w = quiet;
    browse::browse(&mut w)
}

pub fn browse_now() -> Vec<Server> {
    browse::wake();
    browse::cached()
}

pub fn network_text(servers: &[Server]) -> String {
    let mut s = String::new();
    for srv in servers {
        let services: Vec<String> = srv.services.iter().map(|(k, p)| format!("{k}:{p}")).collect();
        let addr = srv.addr.map(net::show).unwrap_or_else(|| String::from("-"));
        let host = if srv.host.is_empty() { "-" } else { &srv.host };
        s += &format!("{}\t{host}\t{addr}\t{}\t{}\n", srv.name, srv.port, services.join(","));
    }
    s
}

pub fn proc_network() -> String {
    let servers = if browse::active() { browse::cached() } else { browse() };
    network_text(&servers)
}

pub fn poll(now: u64) {
    browse::tick(now);
}
