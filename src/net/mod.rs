#![cfg_attr(not(feature = "virt"), allow(dead_code))]

use alloc::boxed::Box;
use alloc::collections::VecDeque;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use crate::sync::SpinLock;
use crate::timer;

mod dhcp;
pub mod dns;
pub mod sntp;
mod tcp;
#[cfg(feature = "virt")]
mod virtio;
mod wire;

use wire::{be16, broadcast_of, in_subnet, ip_at};

pub type Ip = [u8; 4];
pub type Mac = [u8; 6];
pub type Datagram = (Ip, u16, Vec<u8>);

const BROADCAST: Mac = [0xFF; 6];
const ARP_ENTRIES: usize = 32;
const ARP_WAITING: usize = 16;
const ARP_TTL_US: u64 = 300_000_000;
const ARP_RETRY_US: u64 = 1_000_000;
const ARP_TRIES: u8 = 3;
const RX_BUDGET: usize = 128;
const UDP_SOCKETS: usize = 8;
const UDP_QUEUE: usize = 16;
const ECHO_QUEUE: usize = 16;
const ECHO_KEEP_US: u64 = 30_000_000;
const BUSY_US: u64 = 2_000_000;
const BUSY_POLL_US: u64 = 1_000;
const BOOT_WAIT_US: u64 = 500_000;

pub trait Device: Send {
    fn name(&self) -> &str;
    fn mac(&self) -> [u8; 6];
    fn link_up(&self) -> bool;
    fn transmit(&mut self, frame: &[u8]) -> bool;
    fn receive(&mut self) -> Option<Vec<u8>>;
    fn poll(&mut self, now: u64);
    fn next_wake(&self, now: u64) -> u64 {
        now.saturating_add(crate::timer::us_to_ticks(10_000))
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Error {
    NoNetwork,
    Unreachable,
    TimedOut,
    Refused,
    Reset,
    Closed,
    Busy,
    NotFound,
    NoAnswer,
    BadName,
    Interrupted,
}

impl Error {
    pub fn text(self) -> &'static str {
        match self {
            Error::NoNetwork => "Network is unreachable (no address yet)",
            Error::Unreachable => "No route to host",
            Error::TimedOut => "Connection timed out",
            Error::Refused => "Connection refused",
            Error::Reset => "Connection reset by peer",
            Error::Closed => "Connection closed",
            Error::Busy => "Too many open connections",
            Error::NotFound => "Name or service not known",
            Error::NoAnswer => "Temporary failure in name resolution",
            Error::BadName => "Invalid host name",
            Error::Interrupted => "Interrupted",
        }
    }
}

#[derive(Clone, Copy, Default)]
pub struct Stats {
    pub rx_packets: u64,
    pub rx_bytes: u64,
    pub tx_packets: u64,
    pub tx_bytes: u64,
    pub dropped: u64,
}

pub struct Info {
    pub name: String,
    pub mac: Mac,
    pub up: bool,
    pub addr: Option<(Ip, u8)>,
    pub gateway: Option<Ip>,
    pub dns: Vec<Ip>,
    pub dhcp: &'static str,
    pub lease_left_s: Option<u64>,
    pub stats: Stats,
}

#[derive(Clone, Copy)]
pub struct Echo {
    pub from: Ip,
    pub seq: u16,
    pub ttl: u8,
    pub len: usize,
    pub at: u64,
    id: u16,
}

struct Arp {
    ip: Ip,
    mac: Option<Mac>,
    at: u64,
    tries: u8,
}

struct Iface {
    dev: Box<dyn Device>,
    mac: Mac,
    up: bool,
    addr: Option<(Ip, u8)>,
    gateway: Option<Ip>,
    dns: Vec<Ip>,
    dhcp: dhcp::Client,
    arp: Vec<Arp>,
    waiting: VecDeque<(Ip, Vec<u8>)>,
    stats: Stats,
}

impl Iface {
    fn forget(&mut self) {
        self.addr = None;
        self.gateway = None;
        self.dns.clear();
        self.arp.clear();
        self.stats.dropped += self.waiting.len() as u64;
        self.waiting.clear();
    }

    fn lookup(&self, ip: Ip) -> Option<Mac> {
        self.arp.iter().find(|e| e.ip == ip).and_then(|e| e.mac)
    }
}

struct Stack {
    ifaces: Vec<Iface>,
    tcp: tcp::Table,
    udp: Vec<(u16, VecDeque<Datagram>)>,
    echoes: VecDeque<Echo>,
    next_port: u16,
    ip_id: u16,
    seed: u64,
    backlog: bool,
    busy_until: u64,
}

static NET: SpinLock<Stack> = SpinLock::new(Stack::new());
static COUNT: AtomicUsize = AtomicUsize::new(0);
static EVENTS: AtomicU64 = AtomicU64::new(0);

pub fn events() -> u64 {
    EVENTS.load(Ordering::Relaxed)
}

fn happened() {
    EVENTS.fetch_add(1, Ordering::Relaxed);
}

pub fn register(dev: Box<dyn Device>) {
    let mut s = NET.lock();
    let mac = dev.mac();
    s.seed ^= u64::from_be_bytes([0, 0, mac[0], mac[1], mac[2], mac[3], mac[4], mac[5]]).rotate_left(17) ^ timer::now();
    s.ifaces.push(Iface {
        dev,
        mac,
        up: false,
        addr: None,
        gateway: None,
        dns: Vec::new(),
        dhcp: dhcp::Client::new(),
        arp: Vec::new(),
        waiting: VecDeque::new(),
        stats: Stats::default(),
    });
    COUNT.store(s.ifaces.len(), Ordering::Release);
}

pub fn init() {
    #[cfg(feature = "virt")]
    virtio::probe();
    if COUNT.load(Ordering::Acquire) == 0 {
        return;
    }
    let end = timer::deadline_us(BOOT_WAIT_US);
    loop {
        let now = timer::now();
        poll(now);
        let s = NET.lock();
        let waiting = s.ifaces.iter().any(|f| f.up && f.addr.is_none());
        if !waiting || now >= end {
            break;
        }
        drop(s);
        timer::delay_us(1_000);
    }
    for f in interfaces() {
        let mac = f.mac.map(|b| alloc::format!("{b:02x}")).join(":");
        match (f.addr, f.gateway) {
            (Some((ip, p)), Some(gw)) => crate::println!("net: {} {} {}/{} via {}", f.name, mac, show(ip), p, show(gw)),
            (Some((ip, p)), None) => crate::println!("net: {} {} {}/{}", f.name, mac, show(ip), p),
            _ => crate::println!("net: {} {} {}", f.name, mac, if f.up { "waiting for DHCP" } else { "link down" }),
        }
    }
}

pub fn poll(now: u64) {
    if COUNT.load(Ordering::Relaxed) == 0 {
        return;
    }
    if let Some(mut s) = NET.try_lock() {
        s.poll(now);
    }
    sntp::tick(now);
    resolv();
}

static RESOLV: AtomicU64 = AtomicU64::new(0);

fn resolv() {
    let Some(s) = NET.try_lock() else { return };
    let mut sign = 0xcbf2_9ce4_8422_2325u64;
    let mut servers: Vec<Ip> = Vec::new();
    for ip in s.ifaces.iter().filter(|f| f.addr.is_some()).flat_map(|f| f.dns.iter()) {
        if !servers.contains(ip) {
            servers.push(*ip);
            sign = (sign ^ u32::from_be_bytes(*ip) as u64).wrapping_mul(0x100_0000_01b3);
        }
    }
    drop(s);
    if RESOLV.load(Ordering::Relaxed) == sign {
        return;
    }
    let text: String = servers.iter().map(|ip| alloc::format!("nameserver {}\n", show(*ip))).collect();
    if crate::ramfs::put_etc("resolv.conf", &text) {
        RESOLV.store(sign, Ordering::Relaxed);
    }
}

pub fn next_wake(now: u64) -> u64 {
    if COUNT.load(Ordering::Relaxed) == 0 {
        return u64::MAX;
    }
    match NET.try_lock() {
        Some(s) => s.next_wake(now),
        None => now.saturating_add(timer::us_to_ticks(BUSY_POLL_US)),
    }
}

pub fn interfaces() -> Vec<Info> {
    let now = timer::now();
    NET.lock()
        .ifaces
        .iter()
        .map(|f| Info {
            name: f.dev.name().to_string(),
            mac: f.mac,
            up: f.up,
            addr: f.addr,
            gateway: f.gateway,
            dns: f.dns.clone(),
            dhcp: f.dhcp.phase.name(),
            lease_left_s: (f.addr.is_some() && f.dhcp.expiry != u64::MAX)
                .then(|| timer::ticks_to_us(f.dhcp.expiry.saturating_sub(now)) / 1_000_000),
            stats: f.stats,
        })
        .collect()
}

pub fn dns_servers() -> Vec<Ip> {
    let s = NET.lock();
    let mut v: Vec<Ip> = Vec::new();
    for ip in s.ifaces.iter().filter(|f| f.addr.is_some()).flat_map(|f| f.dns.iter()) {
        if !v.contains(ip) {
            v.push(*ip);
        }
    }
    v
}

pub fn show(ip: Ip) -> String {
    alloc::format!("{}.{}.{}.{}", ip[0], ip[1], ip[2], ip[3])
}

pub fn parse_ip(s: &str) -> Option<Ip> {
    let mut ip = [0u8; 4];
    let mut parts = s.split('.');
    for b in ip.iter_mut() {
        let p = parts.next()?;
        if p.is_empty() || p.len() > 3 || !p.bytes().all(|c| c.is_ascii_digit()) {
            return None;
        }
        *b = p.parse().ok()?;
    }
    parts.next().is_none().then_some(ip)
}

pub fn random() -> u32 {
    NET.lock().rand()
}

pub fn ping(dst: Ip, id: u16, seq: u16, size: usize) -> Result<(), Error> {
    let mut s = NET.lock();
    let now = timer::now();
    s.busy_until = now + timer::us_to_ticks(BUSY_US);
    let mut m = alloc::vec![0u8; 8 + size];
    m[0] = 8;
    m[4..6].copy_from_slice(&id.to_be_bytes());
    m[6..8].copy_from_slice(&seq.to_be_bytes());
    for (i, b) in m[8..].iter_mut().enumerate() {
        *b = 0x10u8.wrapping_add(i as u8);
    }
    let c = wire::checksum(&m);
    m[2..4].copy_from_slice(&c.to_be_bytes());
    s.send_ip(None, dst, 1, &m, now)
}

pub fn echo(id: u16) -> Option<Echo> {
    let mut s = NET.lock();
    let now = timer::now();
    s.busy_until = now + timer::us_to_ticks(BUSY_US);
    let keep = timer::us_to_ticks(ECHO_KEEP_US);
    s.echoes.retain(|e| now.saturating_sub(e.at) < keep);
    let i = s.echoes.iter().position(|e| e.id == id)?;
    s.echoes.remove(i)
}

pub type Wait<'a> = &'a mut dyn FnMut(u64) -> bool;

pub fn step(wait: Wait, deadline: u64) -> Result<(), Error> {
    let now = timer::now();
    if now >= deadline {
        return Err(Error::TimedOut);
    }
    if wait(next_wake(now).min(deadline)) {
        return Err(Error::Interrupted);
    }
    Ok(())
}

pub struct Udp(u16);

impl Udp {
    pub fn open() -> Result<Self, Error> {
        let mut s = NET.lock();
        if s.udp.len() >= UDP_SOCKETS {
            return Err(Error::Busy);
        }
        let mut port = s.next_port;
        while port < 49152 || s.udp.iter().any(|u| u.0 == port) {
            port = if port < 49152 { 49152 + (s.rand() % 16384) as u16 } else { port.wrapping_add(1) };
        }
        s.next_port = port.wrapping_add(1);
        s.udp.push((port, VecDeque::new()));
        Ok(Udp(port))
    }

    pub fn send(&self, dst: Ip, port: u16, data: &[u8]) -> Result<(), Error> {
        let mut s = NET.lock();
        let now = timer::now();
        s.busy_until = now + timer::us_to_ticks(BUSY_US);
        let (_, _, src) = s.route(dst)?;
        let u = wire::udp(src, dst, self.0, port, data);
        s.send_ip(Some(src), dst, 17, &u, now)
    }

    pub fn recv(&self) -> Option<Datagram> {
        let mut s = NET.lock();
        s.busy_until = timer::now() + timer::us_to_ticks(BUSY_US);
        s.udp.iter_mut().find(|u| u.0 == self.0)?.1.pop_front()
    }

    pub fn bind(port: u16) -> Result<Self, Error> {
        if port == 0 {
            return Self::open();
        }
        let mut s = NET.lock();
        if s.udp.len() >= UDP_SOCKETS || s.udp.iter().any(|u| u.0 == port) {
            return Err(Error::Busy);
        }
        s.udp.push((port, VecDeque::new()));
        Ok(Udp(port))
    }

    pub fn port(&self) -> u16 {
        self.0
    }

    pub fn peek(&self) -> Option<Datagram> {
        NET.lock().udp.iter().find(|u| u.0 == self.0)?.1.front().cloned()
    }

    pub fn source_for(dst: Ip) -> Option<Ip> {
        NET.lock().route(dst).ok().map(|(_, _, src)| src)
    }
}

impl Drop for Udp {
    fn drop(&mut self) {
        NET.lock().udp.retain(|u| u.0 != self.0);
    }
}

pub use tcp::{Recv, State as TcpState};

pub struct Tcp(tcp::Handle);

impl Tcp {
    pub fn connect(ip: Ip, port: u16, timeout_us: u64, wait: Wait) -> Result<Self, Error> {
        let deadline = timer::deadline_us(timeout_us);
        let h = {
            let mut s = NET.lock();
            let now = timer::now();
            let (_, _, src) = s.route(ip)?;
            let rnd = s.rand();
            let h = s.tcp.connect(src, ip, port, now, rnd)?;
            s.flush(now);
            h
        };
        let t = Tcp(h);
        while t.with(|s, _| s.tcp.state(h))? == tcp::State::SynSent {
            step(wait, deadline)?;
        }
        Ok(t)
    }

    pub fn start(ip: Ip, port: u16) -> Result<Self, Error> {
        let mut s = NET.lock();
        let now = timer::now();
        let (_, _, src) = s.route(ip)?;
        let rnd = s.rand();
        let h = s.tcp.connect(src, ip, port, now, rnd)?;
        s.flush(now);
        Ok(Tcp(h))
    }

    pub fn state(&self) -> Result<tcp::State, Error> {
        self.with(|s, _| s.tcp.state(self.0))
    }

    pub fn try_send(&self, data: &[u8]) -> Result<usize, Error> {
        self.with(|s, now| s.tcp.send(self.0, data, now))
    }

    pub fn try_recv(&self, max: usize) -> Result<Recv, Error> {
        self.with(|s, _| s.tcp.recv(self.0, max))
    }

    pub fn shutdown(&self) {
        self.with(|s, now| s.tcp.close(self.0, now));
    }

    pub fn ends(&self) -> Option<((Ip, u16), (Ip, u16))> {
        NET.lock().tcp.ends(self.0)
    }

    pub fn readable(&self) -> bool {
        NET.lock().tcp.readable(self.0)
    }

    pub fn queued(&self) -> usize {
        NET.lock().tcp.queued(self.0)
    }

    pub fn writable(&self) -> bool {
        NET.lock().tcp.writable(self.0)
    }

    fn with<R>(&self, f: impl FnOnce(&mut Stack, u64) -> R) -> R {
        let mut s = NET.lock();
        let now = timer::now();
        s.busy_until = now + timer::us_to_ticks(BUSY_US);
        let r = f(&mut s, now);
        s.flush(now);
        r
    }

    pub fn write_all(&self, mut data: &[u8], timeout_us: u64, wait: Wait) -> Result<(), Error> {
        let mut deadline = timer::deadline_us(timeout_us);
        while !data.is_empty() {
            let n = self.with(|s, now| s.tcp.send(self.0, data, now))?;
            if n > 0 {
                data = &data[n..];
                deadline = timer::deadline_us(timeout_us);
            } else {
                step(wait, deadline)?;
            }
        }
        Ok(())
    }

    pub fn read(&self, max: usize, timeout_us: u64, wait: Wait) -> Result<Option<Vec<u8>>, Error> {
        let deadline = timer::deadline_us(timeout_us);
        loop {
            match self.with(|s, _| s.tcp.recv(self.0, max))? {
                Recv::Data(d) => return Ok(Some(d)),
                Recv::Eof => return Ok(None),
                Recv::Empty => step(wait, deadline)?,
            }
        }
    }
}

pub struct Listener(u16);

impl Listener {
    pub fn bind(port: u16, backlog: usize) -> Result<Self, Error> {
        let mut s = NET.lock();
        let rnd = s.rand();
        s.tcp.listen(port, backlog, rnd).map(Listener)
    }

    pub fn port(&self) -> u16 {
        self.0
    }

    pub fn accept(&self) -> Option<Tcp> {
        NET.lock().tcp.accept(self.0).map(Tcp)
    }

    pub fn pending(&self) -> bool {
        NET.lock().tcp.pending(self.0)
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        let mut s = NET.lock();
        let now = timer::now();
        s.tcp.unlisten(self.0, now);
        s.flush(now);
    }
}

impl Drop for Tcp {
    fn drop(&mut self) {
        self.with(|s, now| s.tcp.release(self.0, now));
    }
}

impl Stack {
    const fn new() -> Self {
        Self {
            ifaces: Vec::new(),
            tcp: tcp::Table::new(),
            udp: Vec::new(),
            echoes: VecDeque::new(),
            next_port: 0,
            ip_id: 0,
            seed: 0x2545_F491_4F6C_DD1D,
            backlog: false,
            busy_until: 0,
        }
    }

    fn rand(&mut self) -> u32 {
        let mut x = self.seed ^ timer::now().rotate_left(29);
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.seed = x;
        (x.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 32) as u32
    }

    fn poll(&mut self, now: u64) {
        self.backlog = false;
        for i in 0..self.ifaces.len() {
            self.link(i, now);
            let mut budget = RX_BUDGET;
            while let Some(frame) = self.ifaces[i].dev.receive() {
                self.input(i, &frame, now);
                budget -= 1;
                if budget == 0 {
                    self.backlog = true;
                    break;
                }
            }
            if self.ifaces[i].up {
                let xid = self.rand();
                let f = &mut self.ifaces[i];
                let (event, send) = f.dhcp.tick(now, f.mac, xid);
                self.dhcp_result(i, event, send, now);
                self.arp_tick(i, now);
            }
        }
        if self.tcp.tick(now) {
            happened();
        }
        self.flush(now);
    }

    fn next_wake(&self, now: u64) -> u64 {
        if self.backlog {
            return now;
        }
        let mut wake = u64::MAX;
        let retry = timer::us_to_ticks(ARP_RETRY_US);
        for f in &self.ifaces {
            wake = wake.min(f.dev.next_wake(now));
            if let Some(t) = f.dhcp.deadline() {
                wake = wake.min(t);
            }
            for e in f.arp.iter().filter(|e| e.mac.is_none()) {
                wake = wake.min(e.at + retry);
            }
        }
        if let Some(t) = self.tcp.next_wake() {
            wake = wake.min(t);
        }
        if now < self.busy_until {
            wake = wake.min(now + timer::us_to_ticks(BUSY_POLL_US));
        }
        wake.max(now)
    }

    fn link(&mut self, i: usize, now: u64) {
        let xid = self.rand();
        let f = &mut self.ifaces[i];
        f.dev.poll(now);
        let up = f.dev.link_up();
        if up == f.up {
            return;
        }
        f.up = up;
        f.forget();
        if up {
            f.mac = f.dev.mac();
            f.dhcp.start(now, xid);
        } else {
            f.dhcp.stop();
        }
    }

    fn dhcp_result(&mut self, i: usize, event: dhcp::Event, send: Option<dhcp::Send>, now: u64) {
        let f = &mut self.ifaces[i];
        match event {
            dhcp::Event::Bound(l) => {
                if f.addr != Some((l.ip, l.prefix)) {
                    f.forget();
                }
                f.addr = Some((l.ip, l.prefix));
                f.gateway = l.gateway.filter(|g| in_subnet(*g, l.ip, l.prefix));
                f.dns = l.dns;
            }
            dhcp::Event::Lost => f.forget(),
            dhcp::Event::None => {}
        }
        let Some(s) = send else { return };
        let kind = match s.data.get(242) {
            Some(1) => "discover",
            Some(3) => "request",
            _ => "message",
        };
        crate::println!("dhcp: {} sent a {kind} ({})", self.ifaces[i].dev.name(), self.ifaces[i].dhcp.phase.name());
        let u = wire::udp(s.src, s.dst, 68, 67, &s.data);
        let id = self.next_id();
        let packet = wire::ipv4(s.src, s.dst, 17, id, &u);
        let hop = match self.ifaces[i].addr {
            Some((ip, p)) if !in_subnet(s.dst, ip, p) => self.ifaces[i].gateway.unwrap_or(s.dst),
            _ => s.dst,
        };
        self.send_to(i, hop, packet, now);
    }

    fn next_id(&mut self) -> u16 {
        self.ip_id = self.ip_id.wrapping_add(1);
        self.ip_id
    }

    fn route(&self, dst: Ip) -> Result<(usize, Ip, Ip), Error> {
        let mut gateway = None;
        for (i, f) in self.ifaces.iter().enumerate().filter(|(_, f)| f.up) {
            let Some((ip, p)) = f.addr else { continue };
            if in_subnet(dst, ip, p) || dst == [255; 4] {
                return Ok((i, dst, ip));
            }
            if gateway.is_none()
                && let Some(g) = f.gateway
            {
                gateway = Some((i, g, ip));
            }
        }
        match gateway {
            Some(r) => Ok(r),
            None if self.ifaces.iter().any(|f| f.addr.is_some()) => Err(Error::Unreachable),
            None => Err(Error::NoNetwork),
        }
    }

    fn send_ip(&mut self, src: Option<Ip>, dst: Ip, proto: u8, payload: &[u8], now: u64) -> Result<(), Error> {
        let (i, hop, ip) = self.route(dst)?;
        if src.is_some_and(|s| s != ip) {
            return Err(Error::Unreachable);
        }
        let id = self.next_id();
        let packet = wire::ipv4(ip, dst, proto, id, payload);
        self.send_to(i, hop, packet, now);
        Ok(())
    }

    fn send_to(&mut self, i: usize, hop: Ip, packet: Vec<u8>, now: u64) {
        let f = &mut self.ifaces[i];
        let broadcast = hop == [255; 4] || f.addr.is_some_and(|(ip, p)| hop == broadcast_of(ip, p));
        if broadcast {
            self.transmit(i, BROADCAST, 0x0800, &packet);
            return;
        }
        if let Some(mac) = f.lookup(hop) {
            self.transmit(i, mac, 0x0800, &packet);
            return;
        }
        if f.waiting.len() >= ARP_WAITING {
            f.waiting.pop_front();
            f.stats.dropped += 1;
        }
        f.waiting.push_back((hop, packet));
        if f.arp.iter().any(|e| e.ip == hop) {
            return;
        }
        if f.arp.len() >= ARP_ENTRIES {
            let oldest = f.arp.iter().enumerate().min_by_key(|(_, e)| e.at).map_or(0, |(k, _)| k);
            f.arp.swap_remove(oldest);
        }
        f.arp.push(Arp { ip: hop, mac: None, at: now, tries: 1 });
        self.arp_request(i, hop);
    }

    fn transmit(&mut self, i: usize, dst: Mac, kind: u16, payload: &[u8]) {
        let f = &mut self.ifaces[i];
        let mut frame = Vec::with_capacity((14 + payload.len()).max(60));
        frame.extend_from_slice(&dst);
        frame.extend_from_slice(&f.mac);
        frame.extend_from_slice(&kind.to_be_bytes());
        frame.extend_from_slice(payload);
        frame.resize(frame.len().max(60), 0);
        if f.dev.transmit(&frame) {
            f.stats.tx_packets += 1;
            f.stats.tx_bytes += frame.len() as u64;
        } else {
            f.stats.dropped += 1;
        }
    }

    fn arp_send(&mut self, i: usize, op: u16, dst: Mac, tmac: Mac, tip: Ip) {
        let f = &self.ifaces[i];
        let Some((ip, _)) = f.addr else { return };
        let mut p = Vec::with_capacity(28);
        p.extend_from_slice(&[0, 1, 8, 0, 6, 4]);
        p.extend_from_slice(&op.to_be_bytes());
        p.extend_from_slice(&f.mac);
        p.extend_from_slice(&ip);
        p.extend_from_slice(&tmac);
        p.extend_from_slice(&tip);
        self.transmit(i, dst, 0x0806, &p);
    }

    fn arp_request(&mut self, i: usize, ip: Ip) {
        self.arp_send(i, 1, BROADCAST, [0; 6], ip);
    }

    fn arp_tick(&mut self, i: usize, now: u64) {
        let (retry, ttl) = (timer::us_to_ticks(ARP_RETRY_US), timer::us_to_ticks(ARP_TTL_US));
        let mut k = 0;
        while k < self.ifaces[i].arp.len() {
            let f = &mut self.ifaces[i];
            let e = &mut f.arp[k];
            match e.mac {
                Some(_) if now >= e.at + ttl => {
                    f.arp.swap_remove(k);
                    continue;
                }
                None if now >= e.at + retry && e.tries >= ARP_TRIES => {
                    let ip = e.ip;
                    f.arp.swap_remove(k);
                    let before = f.waiting.len();
                    f.waiting.retain(|w| w.0 != ip);
                    f.stats.dropped += (before - f.waiting.len()) as u64;
                    continue;
                }
                None if now >= e.at + retry => {
                    e.tries += 1;
                    e.at = now;
                    let ip = e.ip;
                    self.arp_request(i, ip);
                }
                _ => {}
            }
            k += 1;
        }
    }

    fn input(&mut self, i: usize, frame: &[u8], now: u64) {
        let f = &mut self.ifaces[i];
        f.stats.rx_packets += 1;
        f.stats.rx_bytes += frame.len() as u64;
        if frame.len() < 14 || (frame[0..6] != f.mac && frame[0..6] != BROADCAST) {
            return;
        }
        match be16(frame, 12) {
            0x0806 => self.arp_input(i, &frame[14..], now),
            0x0800 => self.ip_input(i, &frame[14..], now),
            _ => {}
        }
    }

    fn arp_input(&mut self, i: usize, p: &[u8], now: u64) {
        if p.len() < 28 || p[0..6] != [0, 1, 8, 0, 6, 4] {
            return;
        }
        let op = be16(p, 6);
        let smac: Mac = [p[8], p[9], p[10], p[11], p[12], p[13]];
        let (sip, tip) = (ip_at(p, 14), ip_at(p, 24));
        let f = &mut self.ifaces[i];
        let Some((ip, _)) = f.addr else { return };
        if sip == [0; 4] || sip == ip {
            return;
        }
        match f.arp.iter_mut().find(|e| e.ip == sip) {
            Some(e) => {
                e.mac = Some(smac);
                e.at = now;
                e.tries = 0;
            }
            None if tip == ip => {
                if f.arp.len() >= ARP_ENTRIES {
                    let oldest = f.arp.iter().enumerate().min_by_key(|(_, e)| e.at).map_or(0, |(k, _)| k);
                    f.arp.swap_remove(oldest);
                }
                f.arp.push(Arp { ip: sip, mac: Some(smac), at: now, tries: 0 });
            }
            None => {}
        }
        if f.waiting.iter().any(|w| w.0 == sip) {
            let (ready, rest): (VecDeque<_>, VecDeque<_>) = core::mem::take(&mut f.waiting).into_iter().partition(|w| w.0 == sip);
            f.waiting = rest;
            for (_, packet) in ready {
                self.transmit(i, smac, 0x0800, &packet);
            }
        }
        if op == 1 && tip == ip {
            self.arp_send(i, 2, smac, smac, sip);
        }
    }

    fn ip_input(&mut self, i: usize, p: &[u8], now: u64) {
        if p.len() < 20 || p[0] >> 4 != 4 {
            return;
        }
        let ihl = (p[0] & 15) as usize * 4;
        let total = be16(p, 2) as usize;
        if ihl < 20 || total < ihl || total > p.len() || wire::checksum(&p[..ihl]) != 0 || be16(p, 6) & 0x3FFF != 0 {
            return;
        }
        let (src, dst, ttl, proto) = (ip_at(p, 12), ip_at(p, 16), p[8], p[9]);
        let body = &p[ihl..total];
        let local = self.ifaces[i].addr;
        let ours = match local {
            Some((ip, prefix)) => dst == ip || dst == [255; 4] || dst == broadcast_of(ip, prefix),
            None => proto == 17,
        };
        if !ours {
            return;
        }
        match proto {
            1 if local.is_some_and(|(ip, _)| dst == ip) => self.icmp_input(src, dst, ttl, body, now),
            6 if local.is_some_and(|(ip, _)| dst == ip) => {
                let rnd = self.rand();
                self.tcp.input(src, dst, body, now, rnd);
                happened();
            }
            17 => self.udp_input(i, src, dst, body, now),
            _ => {}
        }
    }

    fn icmp_input(&mut self, src: Ip, dst: Ip, ttl: u8, m: &[u8], now: u64) {
        if m.len() < 8 || wire::checksum(m) != 0 {
            return;
        }
        match m[0] {
            8 => {
                let mut r = m.to_vec();
                r[0] = 0;
                r[2..4].copy_from_slice(&[0, 0]);
                let c = wire::checksum(&r);
                r[2..4].copy_from_slice(&c.to_be_bytes());
                let _ = self.send_ip(Some(dst), src, 1, &r, now);
            }
            0 => {
                if self.echoes.len() >= ECHO_QUEUE {
                    self.echoes.pop_front();
                }
                self.echoes.push_back(Echo { from: src, id: be16(m, 4), seq: be16(m, 6), ttl, len: m.len(), at: now });
            }
            _ => {}
        }
    }

    fn udp_input(&mut self, i: usize, src: Ip, dst: Ip, u: &[u8], now: u64) {
        if u.len() < 8 {
            return;
        }
        let len = be16(u, 4) as usize;
        if len < 8 || len > u.len() {
            return;
        }
        let u = &u[..len];
        if be16(u, 6) != 0 && wire::transport_checksum(src, dst, 17, u) != 0 {
            return;
        }
        let (sport, dport) = (be16(u, 0), be16(u, 2));
        if sport == 67 && dport == 68 {
            let f = &mut self.ifaces[i];
            if f.up {
                let kind = dhcp::kind_of(&u[8..]);
                crate::println!("dhcp: {} received {kind}", f.dev.name());
                let (event, send) = f.dhcp.input(now, f.mac, &u[8..]);
                self.dhcp_result(i, event, send, now);
            }
            return;
        }
        if self.ifaces[i].addr.is_none() {
            return;
        }
        if let Some((_, q)) = self.udp.iter_mut().find(|s| s.0 == dport) {
            if q.len() >= UDP_QUEUE {
                q.pop_front();
            }
            q.push_back((src, sport, u[8..].to_vec()));
            happened();
        }
    }

    fn flush(&mut self, now: u64) {
        if self.tcp.out.is_empty() {
            return;
        }
        for (src, dst, seg) in core::mem::take(&mut self.tcp.out) {
            let _ = self.send_ip(Some(src), dst, 6, &seg, now);
        }
    }
}
