#![cfg_attr(not(feature = "virt"), allow(dead_code))]

use alloc::boxed::Box;
use alloc::collections::VecDeque;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use crate::sync::{SpinGuard, SpinLock};
use crate::timer;

mod dhcp;
pub mod dns;
#[cfg(feature = "pi5")]
pub mod gem;
pub mod hwaddr;
pub mod ipv6;
mod mcast;
pub mod tun;
pub use udp::Join;
/// How many groups one socket may hold, for the layer that has to say `ENOMEM` before a port
/// exists to hold them (RFC 3678 §4.1).
pub const MC_PER_SOCKET: usize = mcast::PER_SOCKET;
pub mod mii;
pub mod pf;
mod route;
pub mod sntp;
mod tcp;
mod udp;
#[cfg(any(feature = "virt", feature = "wyse"))]
mod virtio;
#[cfg(feature = "wyse")]
pub mod rtl8111;
#[cfg(feature = "wyse")]
mod virtio_pci;
mod wire;

use wire::{be16, broadcast_of, in_subnet, ip_at};

pub use ipv6::Ip6;

pub type Ip = [u8; 4];
pub type Mac = [u8; 6];
pub type Datagram = (Ip, u16, Vec<u8>);

#[derive(Clone)]
pub struct Packet {
    pub from: Ip6,
    pub port: u16,
    pub scope: u32,
    pub hops: u8,
    pub data: Vec<u8>,
    /// The address it was sent to, and the number of the interface it came in by (0 for none).
    pub to: Ip6,
    pub link: u32,
    /// The type of service, or the traffic class.
    pub tos: u8,
}

const BROADCAST: Mac = [0xFF; 6];
pub const LOOPBACK: Ip = [127, 0, 0, 1];
/// 224.0.0.251, the mDNS group, which the link browser of RFC 6762 §3 asks for by number because a
/// name is the thing it is looking up. It is a group like any other to the stack: it is listened to
/// only because a socket joined it (RFC 6762 §4, §12).
pub const MDNS_GROUP: Ip = [224, 0, 0, 251];
const LOOP_ROUNDS: usize = 64;
const ARP_ENTRIES: usize = 32;
const ARP_WAITING: usize = 16;
const ARP_TTL_US: u64 = 300_000_000;
const DEFAULT_TTL: u8 = 64;
const ARP_RETRY_US: u64 = 1_000_000;
const ARP_TRIES: u8 = 3;
const RX_BUDGET: usize = 128;
const RAW_SOCKETS: usize = 8;
const RAW_QUEUE: usize = 32;
const ECHO_QUEUE: usize = 16;
const ECHO_KEEP_US: u64 = 30_000_000;
const BUSY_US: u64 = 2_000_000;
const BUSY_POLL_US: u64 = 1_000;
const BOOT_WAIT_US: u64 = 500_000;
const TX_BACKLOG: usize = 512;
const TX_STUCK_US: u64 = 50_000;
const TX_RETRY_US: u64 = 200;

pub trait Device: Send {
    fn name(&self) -> &str;
    fn mac(&self) -> [u8; 6];
    fn link_up(&self) -> bool;
    fn transmit(&mut self, frame: &[u8]) -> bool;
    /// Hand everything `transmit` has posted since the last call to the hardware.
    ///
    /// A driver that batches its doorbell needs to be told where the batch ends,
    /// and the stack is the only thing that knows: it is the one that decided this
    /// burst of frames is one burst. A driver that rings its own doorbell per frame
    /// has nothing to close and inherits the default. See the RTL8111's
    /// `Nic::flush`, where the absence of this call means frames are accepted,
    /// reclaimed, and never transmitted.
    fn kick(&mut self) {}
    fn receive(&mut self) -> Option<Vec<u8>>;
    fn poll(&mut self, now: u64);
    fn next_wake(&self, now: u64) -> u64 {
        now.saturating_add(crate::timer::us_to_ticks(10_000))
    }
    fn quiet(&self, _now: u64) -> bool {
        false
    }
    /// Where an interrupt handler that cannot borrow this device has to write to
    /// acknowledge one receive queue: the available ring's flags, its
    /// `used_event`, and the used ring's `idx`. `None` means the device
    /// acknowledges its interrupts some other way (a register read, for instance)
    /// and the stack's poll is enough. Default `None`, so a device that predates
    /// this changes not at all.
    fn signal_addrs(&self, _queue: usize) -> Option<(usize, usize, usize)> {
        None
    }
    fn speed(&self) -> Option<mii::Link> {
        None
    }
    /// Whether the device carries IP packets rather than Ethernet frames. A layer-3
    /// device sees no MAC header, no ARP and no neighbour discovery, and the stack
    /// sends it the packet the routing table and the filter have already agreed to.
    /// One call per registration; the answer is kept in the interface's row.
    fn layer3(&self) -> bool {
        false
    }
}

/// Why a socket's join or leave did not take, in the terms the socket layer has to answer with.
/// One datagram on its way to a group, with the port it came from and the two wishes of the
/// socket that sent it: how far it may go, and whether the sockets of this machine read it back.
struct Group<'a> {
    sport: u16,
    dport: u16,
    hops: u8,
    mc: udp::Mc,
    data: &'a [u8],
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum McError {
    /// The address is not a group that can be listened to.
    Group,
    /// No interface was found for the request: the address names no interface of ours, or the
    /// number names nothing at all.
    NoIface,
    /// The socket does not hold that group on that interface, so there is nothing to leave.
    NotMember,
    /// The socket or the interface has no room left for another group.
    Full,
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

#[derive(Clone, PartialEq, Debug)]
pub struct Manual {
    pub ip: Ip,
    pub prefix: u8,
    pub gateway: Option<Ip>,
    pub dns: Vec<Ip>,
}

impl Manual {
    pub fn check(&self) -> Result<(), &'static str> {
        if !(1..=32).contains(&self.prefix) {
            return Err("the subnet mask is not valid");
        }
        if self.ip == [0; 4] || self.ip[0] == 127 || self.ip[0] >= 224 {
            return Err("that IP address can't be used on a network");
        }
        if self.prefix < 31 && (self.ip == broadcast_of(self.ip, self.prefix) || self.ip == network_of(self.ip, self.prefix)) {
            return Err("the IP address is the subnet's network or broadcast address");
        }
        if let Some(g) = self.gateway {
            if !in_subnet(g, self.ip, self.prefix) {
                return Err("the router is not on the same subnet as the IP address");
            }
            if g == self.ip {
                return Err("the router can't have the same address as this computer");
            }
        }
        if self.dns.len() > 3 {
            return Err("give at most three DNS servers");
        }
        Ok(())
    }
}

fn network_of(ip: Ip, prefix: u8) -> Ip {
    let mask = if prefix == 0 { 0 } else { u32::MAX << (32 - prefix as u32) };
    (u32::from_be_bytes(ip) & mask).to_be_bytes()
}

#[derive(Clone)]
pub struct Addr6 {
    pub ip: Ip6,
    pub prefix: u8,
    pub state: ipv6::State,
    pub auto: bool,
    pub preferred_s: Option<u64>,
    pub valid_s: Option<u64>,
}

#[derive(Clone)]
pub struct Info {
    pub index: u32,
    pub name: String,
    pub mac: Mac,
    pub up: bool,
    /// Layer-3 interface (a tunnel): no carrier, no MAC, an MTU of its own.
    pub l3: bool,
    pub mtu: u16,
    /// The prefixes the owner routed through this interface, in the order they came.
    pub routes4: Vec<(Ip, u8)>,
    pub routes6: Vec<(Ip6, u8)>,
    /// The static routes of `ip route add` on a physical interface, each with the next
    /// hop it named. Empty on every interface nobody configured, and on tunnels.
    pub static4: Vec<(Ip, u8, Ip)>,
    /// Whether this row is a tunnel of `/dev/net/tun`, for the display that names it.
    pub tun: bool,
    pub addr: Option<(Ip, u8)>,
    pub gateway: Option<Ip>,
    pub dns: Vec<Ip>,
    pub dhcp: &'static str,
    pub lease_left_s: Option<u64>,
    pub manual: Option<Manual>,
    pub stats: Stats,
    pub speed: Option<mii::Link>,
    pub addrs6: Vec<Addr6>,
    pub routers6: Vec<(Ip6, Option<u64>)>,
    pub prefixes6: Vec<(Ip6, u8, Option<u64>)>,
    pub dns6: Vec<Ip6>,
    pub hops6: u8,
}

#[derive(Clone, Copy)]
pub struct Echo {
    pub from: Ip6,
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
    /// A tunnel row: IP packets both ways, and no link to watch.
    l3: bool,
    mtu: u16,
    routes4: Vec<(Ip, u8)>,
    routes6: Vec<(Ip6, u8)>,
    /// The `ip route add` rows of a physical link: prefix, length, next hop.
    static4: Vec<(Ip, u8, Ip)>,
    tun: Option<tun::State>,
    addr: Option<(Ip, u8)>,
    gateway: Option<Ip>,
    dns: Vec<Ip>,
    dhcp: dhcp::Client,
    manual: Option<Manual>,
    arp: Vec<Arp>,
    waiting: VecDeque<(Ip, Vec<u8>)>,
    txq: VecDeque<Vec<u8>>,
    tx_since: u64,
    stats: Stats,
    v6: ipv6::V6,
    /// The groups listened to here and the timers of their reports.
    pub(crate) mcast: mcast::Mcast,
}

impl Iface {
    /// The interface a tunnel device stands on: no ARP table, no queue of frames, no
    /// DHCP client worth having, and the owner's state where a card has a carrier.
    fn tunnel(dev: tun::TunDev, state: tun::State) -> Iface {
        Iface {
            dev: Box::new(dev),
            mac: [0; 6],
            up: false,
            l3: true,
            mtu: state.mtu,
            routes4: Vec::new(),
            routes6: Vec::new(),
            static4: Vec::new(),
            tun: Some(state),
            addr: None,
            gateway: None,
            dns: Vec::new(),
            dhcp: dhcp::Client::new(),
            manual: None,
            arp: Vec::new(),
            waiting: VecDeque::new(),
            txq: VecDeque::new(),
            tx_since: 0,
            stats: Stats::default(),
            v6: ipv6::V6::new(),
            mcast: mcast::Mcast::new(),
        }
    }

    /// What the owner of a tunnel asked for, which is the carrier an l3 interface has.
    fn tun_want_up(&self) -> bool {
        self.tun.as_ref().is_some_and(|t| t.open && t.want_up)
    }

    fn use_manual(&mut self, m: &Manual) {
        self.forget();
        self.dhcp.stop();
        self.addr = Some((m.ip, m.prefix));
        self.gateway = m.gateway;
        self.dns = m.dns.clone();
    }

    fn forget(&mut self) {
        self.addr = None;
        self.mcast.down();
        self.gateway = None;
        self.dns.clear();
        self.arp.clear();
        self.stats.dropped += (self.waiting.len() + self.txq.len()) as u64;
        self.waiting.clear();
        self.txq.clear();
    }

    /// A tunnel row whose device let go: down, nameless, and empty of every
    /// address, route and join, yet the row stays. Its place in the list is
    /// the interface's number, and IPv6 scope ids and multicast joins are
    /// numbers; only the next tunnel may wear the place again. Unlike a
    /// physical link resting, a dead tunnel keeps nothing: it has no owner
    /// left to give anything back to.
    fn tunnel_dead(&mut self) {
        self.forget();
        self.tun = None;
        self.up = false;
        self.static4.clear();
        self.routes4.clear();
        self.routes6.clear();
        self.v6 = ipv6::V6::new();
        self.mtu = 0;
        self.dev = alloc::boxed::Box::new(tun::TunDev::new(""));
    }

    /// Whether this row is a tunnel place waiting for its next tunnel.
    fn tun_dead(&self) -> bool {
        self.l3 && self.tun.is_none()
    }

    fn send_backlog(&mut self, now: u64) {
        while let Some(frame) = self.txq.front() {
            if self.dev.transmit(frame) {
                self.stats.tx_packets += 1;
                self.stats.tx_bytes += frame.len() as u64;
                self.txq.pop_front();
                self.tx_since = now;
            } else if now.saturating_sub(self.tx_since) > timer::us_to_ticks(TX_STUCK_US) {
                self.txq.pop_front();
                self.stats.dropped += 1;
                self.tx_since = now;
            } else {
                return;
            }
        }
    }

    fn lookup(&self, ip: Ip) -> Option<Mac> {
        self.arp.iter().find(|e| e.ip == ip).and_then(|e| e.mac)
    }
}

struct RawSock {
    id: u32,
    v6: bool,
    ping: bool,
    ident: u16,
    filter: [u32; 8],
    queue: VecDeque<Packet>,
    ttl: u8,
}

struct Stack {
    ifaces: Vec<Iface>,
    tcp: tcp::Table,
    udp: udp::Ports,
    raws: Vec<RawSock>,
    next_raw: u32,
    echoes: VecDeque<Echo>,
    ip_id: u16,
    /// How many socket memberships the whole stack holds, which is the test that
    /// keeps the multicast walk off a machine that has none.
    members: u16,
    seed: u64,
    backlog: bool,
    busy_until: u64,
    due: u64,
    seen: u64,
}

struct Net(SpinLock<Stack>);

struct Held<'a>(SpinGuard<'a, Stack>);

struct Look<'a>(SpinGuard<'a, Stack>);

impl Net {
    fn lock(&self) -> Held<'_> {
        Held(self.0.lock())
    }

    fn read(&self) -> Look<'_> {
        Look(self.0.lock())
    }

    fn try_read(&self) -> Option<Look<'_>> {
        self.0.try_lock().map(Look)
    }
}

impl core::ops::Deref for Held<'_> {
    type Target = Stack;
    fn deref(&self) -> &Stack {
        &self.0
    }
}

impl core::ops::DerefMut for Held<'_> {
    fn deref_mut(&mut self) -> &mut Stack {
        &mut self.0
    }
}

impl Drop for Held<'_> {
    fn drop(&mut self) {
        TOUCHED.fetch_add(1, Ordering::Relaxed);
    }
}

impl core::ops::Deref for Look<'_> {
    type Target = Stack;
    fn deref(&self) -> &Stack {
        &self.0
    }
}

static NET: Net = Net(SpinLock::new(Stack::new()));
static TOUCHED: AtomicU64 = AtomicU64::new(0);
/// Wyse only: how many socket callers are parked inside `step` right now.
/// The 1 ms busy cadence is owned by a parked waiter, not by the last API
/// call (see `Stack::next_wake`); nothing on the other boards reads it.
#[cfg(feature = "wyse")]
static WAITERS: AtomicUsize = AtomicUsize::new(0);
static LAP: [AtomicU64; 9] = [const { AtomicU64::new(0) }; 9];
const LAP_TURNS: usize = 0;
const LAP_QUIET: usize = 1;
const LAP_FULL: usize = 2;
const LAP_TOUCHED: usize = 3;
const LAP_DUE: usize = 4;
const LAP_DEVICE: usize = 5;
const LAP_LOCKED: usize = 6;
const LAP_FRAMES: usize = 7;
const LAP_FULL_TICKS: usize = 8;
static RESOLV_RETRY: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

fn lap_add(k: usize, n: u64) {
    LAP[k].fetch_add(n, Ordering::Relaxed);
}

pub fn lap_counts() -> [u64; 9] {
    let mut c = LAP.each_ref().map(|c| c.load(Ordering::Relaxed));
    c[LAP_TURNS] = c[LAP_QUIET] + c[LAP_FULL] + c[LAP_LOCKED];
    c[LAP_FULL_TICKS] = timer::ticks_to_us(c[LAP_FULL_TICKS]);
    c
}
static MANUAL: SpinLock<Vec<(String, Manual)>> = SpinLock::new(Vec::new());
const CONFIG_FILE: &str = "network.conf";
static COUNT: AtomicUsize = AtomicUsize::new(0);
static EVENTS: AtomicU64 = AtomicU64::new(0);

pub fn events() -> u64 {
    EVENTS.load(Ordering::Relaxed)
}

fn happened() {
    EVENTS.fetch_add(1, Ordering::Relaxed);
}

pub fn register(dev: Box<dyn Device>) {
    let manual = MANUAL.lock().iter().find(|(n, _)| n == dev.name()).map(|(_, m)| m.clone());
    let mut s = NET.lock();
    let mac = dev.mac();
    s.seed ^= u64::from_be_bytes([0, 0, mac[0], mac[1], mac[2], mac[3], mac[4], mac[5]]).rotate_left(17) ^ timer::now();
    let l3 = dev.layer3();
    s.ifaces.push(Iface {
        dev,
        mac,
        up: false,
        l3,
        mtu: 1500,
        routes4: Vec::new(),
        routes6: Vec::new(),
        static4: Vec::new(),
        tun: None,
        addr: None,
        gateway: None,
        dns: Vec::new(),
        dhcp: dhcp::Client::new(),
        manual,
        arp: Vec::new(),
        waiting: VecDeque::new(),
        txq: VecDeque::new(),
        tx_since: 0,
        stats: Stats::default(),
        v6: ipv6::V6::new(),
        mcast: mcast::Mcast::new(),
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
        let s = NET.read();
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

/// Bring up the PCI Ethernet controllers and their interrupts. Stage 5 step 1,
/// called from `devices::init` after `pci::init` has mapped every BAR: the
/// drivers attach, program their vectors, and register themselves here, and the
/// stack then runs entirely from the run loop's `poll`.
///
/// It does not wait for an address, unlike `init` on the Pi: that loop delays a
/// millisecond at a time on core 0 until DHCP answers, which is a synchronous
/// wait on the core the plan says must not carry any. A wyse boot leaves the
/// lease to `poll`, which is where the DHCP timers live anyway, and prints its
/// line when the answer arrives.
#[cfg(feature = "wyse")]
pub fn init_pci() {
    let start = timer::now();
    let virtio = virtio_pci::attach_all();
    let rtl = rtl8111::pci::attach_all();
    let cards = virtio + rtl;
    crate::println!(
        "net: {cards} PCI controller(s) attached, {virtio} virtio, {rtl} RTL8111, {} us",
        timer::ticks_to_us(timer::now().saturating_sub(start))
    );
    if cards == 0 {
        crate::println!("net: no PCI Ethernet controller came up");
    }
    // Say out loud why the Realtek is not among them, because on a board where it
    // should be, silence and a refusal read the same: an absent chip is a wrong
    // cable or a wrong machine, and a present-but-unusable one is a driver bug with
    // a reason already on the line above. The virtio count is not annotated the
    // same way - on these machines its absence is the expected answer, since the
    // Wyse has a Realtek on board and QEMU is where virtio runs.
    if rtl == 0 {
        let seen = rtl8111::pci::present();
        if seen == 0 {
            let others = rtl8111::pci::other_ethernet();
            let who = if others.is_empty() {
                "no Ethernet function of any kind".to_string()
            } else {
                alloc::format!(
                    "Ethernet function(s) present: {}",
                    others
                        .iter()
                        .map(|(v, d)| alloc::format!("{v:04x}:{d:04x}"))
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            };
            crate::println!(
                "net: no RTL8111 on PCI: no function 10ec:8168 among {} device(s) scanned, {who}",
                crate::pci::table().len()
            );
        } else {
            crate::println!("net: {seen} RTL8111 on PCI, none usable: see the reason above");
        }
    }
}

pub fn poll(now: u64) {
    let mut names = None;
    match NET.0.try_lock() {
        Some(mut s) => {
            if (s.poll(now) || RESOLV_RETRY.load(Ordering::Relaxed)) && COUNT.load(Ordering::Relaxed) != 0 {
                names = s.resolv();
            }
        }
        None => lap_add(LAP_LOCKED, 1),
    }
    if COUNT.load(Ordering::Relaxed) == 0 {
        return;
    }
    if let Some((sign, text)) = names {
        let saved = crate::ramfs::put_etc("resolv.conf", &text);
        if saved {
            RESOLV.store(sign, Ordering::Relaxed);
        }
        RESOLV_RETRY.store(!saved, Ordering::Relaxed);
    }
    sntp::tick(now);
    crate::netfs::poll(now);
}

static RESOLV: AtomicU64 = AtomicU64::new(0);

pub fn has_address() -> bool {
    NET.try_read().is_some_and(|s| s.ifaces.iter().any(|f| f.addr.is_some()))
}

/// The interface a multicast request names, for a socket that may not have a port to hang it on
/// yet: the answer is the number the stack keeps groups by, and the error is the one the family of
/// the request asks for (RFC 3493 §4.1, §5.1 of RFC 3493 §5.1 and §5.3).
pub fn mc_index(six: bool, want: u32, addr: Ip) -> Result<u32, McError> {
    NET.lock().mc_want(six, want, addr)
}

/// Whether an address is a group a socket may ask to listen to, which the socket layer has to know
/// before it remembers anything, so that a bad address costs `EINVAL` and nothing else (RFC 1112
/// §4, RFC 4291 §2.7, RFC 3493 §4.1).
pub fn mc_joinable(g: &Ip6) -> bool {
    mcast::joinable(g)
}

/// The clock the multicast state counts on: microseconds. Every number the RFCs give is in
/// seconds, minutes or tenths of a second, and the state keeps its deadlines in that unit; the
/// stack's own clock is a free-running counter, so the two are translated at the two places they
/// meet — here when the state is asked what time it is, and in `mcast`'s `wake_ticks` when its
/// deadline arms the stack's timer (RFC 3376 §8.2, §8.12, RFC 3810 §9.2, §9.12).
pub fn mcast_now() -> u64 {
    timer::ticks_to_us(timer::now())
}

/// A deadline the multicast state gave in microseconds, on the clock the stack's timers run on. A
/// deadline of none is no wakeup at all, so an interface with nothing owed costs the stack one
/// comparison and never wakes it (RFC 3376 §8.2, RFC 3810 §9.2).
fn mc_deadline(m: &mcast::Mcast) -> u64 {
    let w = m.wake();
    if w == u64::MAX {
        return u64::MAX;
    }
    timer::now() + timer::us_to_ticks(w.saturating_sub(m.base()).max(1))
}

/// The interfaces of one family that are up and have an address, by the numbers the socket
/// options take, for a program that wants the same group on all of them. A machine with Ethernet
/// and Wi-Fi in use at once has two, and a service that looks for peers has to ask on both.
pub fn mc_links(six: bool) -> Vec<u32> {
    let s = NET.read();
    let has = |f: &Iface| if six { f.v6.ready() } else { f.addr.is_some() };
    s.ifaces.iter().enumerate().filter(|(_, f)| f.up && has(f)).map(|(i, _)| i as u32 + 1).collect()
}

pub fn next_wake(now: u64) -> u64 {
    match NET.try_read() {
        Some(s) => s.next_wake(now),
        None => now.saturating_add(timer::us_to_ticks(BUSY_POLL_US)),
    }
}

pub fn link_text(l: &mii::Link) -> String {
    alloc::format!("{} Mb/s, {} duplex", l.mbps, if l.full { "full" } else { "half" })
}

pub fn interfaces() -> Vec<Info> {
    let now = timer::now();
    let s = NET.read();
    s.ranked()
        .map(|k| (k, &s.ifaces[k]))
        .filter(|(_, f)| !f.tun_dead())
        .map(|(k, f)| Info {
            index: k as u32 + 1,
            name: f.dev.name().to_string(),
            mac: f.mac,
            up: f.up,
            l3: f.l3,
            mtu: f.mtu,
            routes4: f.routes4.clone(),
            routes6: f.routes6.clone(),
            static4: f.static4.clone(),
            tun: f.tun.is_some(),
            addr: f.addr,
            gateway: f.gateway,
            dns: f.dns.clone(),
            dhcp: if f.manual.is_some() { "manual" } else { f.dhcp.phase.name() },
            lease_left_s: (f.manual.is_none() && f.addr.is_some() && f.dhcp.expiry != u64::MAX)
                .then(|| timer::ticks_to_us(f.dhcp.expiry.saturating_sub(now)) / 1_000_000),
            manual: f.manual.clone(),
            stats: f.stats,
            speed: if f.up { f.dev.speed() } else { None },
            addrs6: f
                .v6
                .addrs
                .iter()
                .map(|a| Addr6 { ip: a.ip, prefix: a.prefix, state: a.state, auto: a.auto, preferred_s: ipv6::left(now, a.preferred), valid_s: ipv6::left(now, a.valid) })
                .collect(),
            routers6: f.v6.routers.iter().map(|r| (r.0, ipv6::left(now, r.1))).collect(),
            prefixes6: f.v6.prefixes.iter().map(|p| (p.0, p.1, ipv6::left(now, p.2))).collect(),
            dns6: f.v6.dns.iter().map(|d| d.0).collect(),
            hops6: f.v6.hops,
        })
        .collect()
}

pub fn tcp_listening(port: u16) -> bool {
    NET.read().tcp.listens(port)
}

pub fn index_of(name: &str) -> Option<u32> {
    let s = NET.read();
    s.ifaces.iter().position(|f| f.dev.name() == name).map(|k| k as u32 + 1)
}

pub fn wired(name: &str) -> bool {
    name.starts_with("eth")
}

pub fn free_name() -> &'static str {
    const NAMES: [&str; 4] = ["eth0", "eth1", "eth2", "eth3"];
    let s = NET.read();
    NAMES.iter().copied().find(|n| !s.ifaces.iter().any(|f| f.dev.name() == *n)).unwrap_or("eth9")
}

pub fn pick_mac(found: Option<Mac>, board: bool, port: u8) -> (Mac, &'static str) {
    #[cfg(feature = "wyse")]
    let _ = (board, port);
    if let Some(m) = found.filter(hwaddr::usable) {
        return (m, "from the adapter");
    }
    // The firmware MAC and the serial-derived address come from the Pi
    // mailbox; the Wyse has no mailbox service, so only the adapter's own
    // address (or the fixed fallback) is available here.
    #[cfg(not(feature = "wyse"))]
    if board && let Some(m) = crate::mailbox::board_mac() {
        return (m, "from the firmware");
    }
    #[cfg(not(feature = "wyse"))]
    match crate::mailbox::board_serial().and_then(|s| hwaddr::from_serial(s, port)) {
        Some(m) => (m, "made from the board serial"),
        None => (hwaddr::FALLBACK, "fixed"),
    }
    #[cfg(feature = "wyse")]
    (hwaddr::FALLBACK, "fixed")
}

pub fn valid_name(name: &str) -> bool {
    !name.is_empty() && name.len() <= 15 && name.bytes().all(|b| b.is_ascii_alphanumeric())
}

/// How many `ip route add` rows one interface may hold. A route is a decision somebody
/// asked for by name, and no honest configuration asks for thirty.
const STATIC_ROUTE_MAX: usize = 32;

/// `ip route add DEST[/LEN] via GW dev NAME`: a route of a physical link, kept for as
/// long as the link lives. This is how a full tunnel keeps its own way out: the peer's
/// address with a `/32` through the gateway the machine had before the tunnel came.
/// An existing prefix is replaced, which is what `change` and `replace` mean here too.
pub fn add_static_route(name: &str, net: Ip, prefix: u8, gw: Ip) -> Result<(), &'static str> {
    add_static_route_on(&mut NET.lock(), name, net, prefix, gw)
}

/// The body of [`add_static_route`] for a caller that already holds the stack lock,
/// which is how a tunnel's own `TUNSETCONF phyroute` line reaches it without asking
/// for a lock it is holding.
fn add_static_route_on(s: &mut Stack, name: &str, net: Ip, prefix: u8, gw: Ip) -> Result<(), &'static str> {
    let i = s.ifaces.iter().position(|f| f.dev.name() == name).ok_or("no such interface")?;
    if s.ifaces[i].l3 {
        return Err("a tunnel's routes belong to its owner");
    }
    let list = &mut s.ifaces[i].static4;
    let want = (net, prefix, gw);
    if let Some(x) = list.iter_mut().find(|x| x.0 == net && x.1 == prefix) {
        *x = want;
    } else {
        if list.len() >= STATIC_ROUTE_MAX {
            return Err("no room for another route");
        }
        list.push(want);
    }
    happened();
    Ok(())
}

/// `ip route del DEST[/LEN] dev NAME`, answered by prefix alone: a route was named by
/// where it goes, and one row per prefix is all the table holds.
pub fn del_static_route(name: &str, net: Ip, prefix: u8) -> Result<(), &'static str> {
    del_static_route_on(&mut NET.lock(), name, net, prefix)
}

/// The body of [`del_static_route`] for a caller that holds the stack lock.
fn del_static_route_on(s: &mut Stack, name: &str, net: Ip, prefix: u8) -> Result<(), &'static str> {
    let i = s.ifaces.iter().position(|f| f.dev.name() == name).ok_or("no such interface")?;
    let list = &mut s.ifaces[i].static4;
    let had = list.len();
    list.retain(|x| !(x.0 == net && x.1 == prefix));
    if list.len() == had {
        return Err("no such route");
    }
    happened();
    Ok(())
}

pub fn configure(name: &str, manual: Option<Manual>, save: bool) -> Result<bool, String> {
    if !valid_name(name) {
        return Err(alloc::format!("{name}: not a network device name"));
    }
    if let Some(m) = &manual {
        m.check().map_err(String::from)?;
    }
    {
        let mut t = MANUAL.lock();
        t.retain(|(n, _)| n != name);
        if let Some(m) = &manual {
            t.push((name.to_string(), m.clone()));
        }
    }
    let now = timer::now();
    let mut s = NET.lock();
    let xid = s.rand();
    if let Some(i) = s.ifaces.iter().position(|f| f.dev.name() == name) {
        let f = &mut s.ifaces[i];
        let changed = f.manual != manual;
        f.manual = manual.clone();
        if f.up && changed {
            match &manual {
                Some(m) => {
                    f.use_manual(m);
                    let ip = m.ip;
                    s.arp_request(i, ip);
                }
                None => {
                    f.forget();
                    f.dhcp.start(now, xid);
                }
            }
        }
    }
    drop(s);
    happened();
    match &manual {
        Some(m) => crate::println!("net: {name} uses a manual address {}/{}", show(m.ip), m.prefix),
        None => crate::println!("net: {name} uses DHCP"),
    }
    Ok(save && save_config())
}

fn save_config() -> bool {
    let mut text = String::from("# Bramble network settings\n");
    for (name, m) in MANUAL.lock().iter() {
        text += &alloc::format!("\n[{name}]\naddress={}/{}\n", show(m.ip), m.prefix);
        if let Some(g) = m.gateway {
            text += &alloc::format!("gateway={}\n", show(g));
        }
        if !m.dns.is_empty() {
            text += &alloc::format!("dns={}\n", m.dns.iter().map(|d| show(*d)).collect::<Vec<_>>().join(","));
        }
    }
    let saved = crate::vfs::with(|v| v.can_save() && v.save(CONFIG_FILE, text.as_bytes()).is_ok()).unwrap_or(false);
    if saved {
        crate::println!("net: saved {CONFIG_FILE}");
    }
    saved
}

pub fn parse_config(text: &str) -> Vec<(String, Manual)> {
    let mut out: Vec<(String, Option<Manual>)> = Vec::new();
    for line in text.lines().map(str::trim) {
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            if valid_name(name) {
                out.push((name.to_string(), None));
            }
            continue;
        }
        let Some((key, value)) = line.split_once('=') else { continue };
        let Some((_, m)) = out.last_mut() else { continue };
        let value = value.trim();
        match key.trim() {
            "address" => {
                *m = parse_cidr(value).map(|(ip, prefix)| Manual { ip, prefix, gateway: None, dns: Vec::new() });
            }
            "gateway" => {
                if let Some(m) = m {
                    m.gateway = parse_ip(value);
                }
            }
            "dns" => {
                if let Some(m) = m {
                    m.dns = value.split([',', ' ']).filter_map(parse_ip).collect();
                }
            }
            _ => {}
        }
    }
    out.into_iter().filter_map(|(n, m)| m.filter(|m| m.check().is_ok()).map(|m| (n, m))).collect()
}

pub fn parse_cidr(s: &str) -> Option<(Ip, u8)> {
    match s.split_once('/') {
        Some((ip, p)) => Some((parse_ip(ip)?, p.parse().ok().filter(|p| (1..=32).contains(p))?)),
        None => Some((parse_ip(s)?, 24)),
    }
}

pub fn mask_prefix(mask: Ip) -> Option<u8> {
    let v = u32::from_be_bytes(mask);
    let p = v.leading_ones();
    (v.checked_shl(p).unwrap_or(0) == 0 && p > 0).then_some(p as u8)
}

pub fn load_config() {
    let Some(data) = crate::vfs::with(|v| v.load_saved(CONFIG_FILE, |d| core::str::from_utf8(d).is_ok())).flatten() else { return };
    for (name, m) in parse_config(core::str::from_utf8(&data).unwrap_or("")) {
        let _ = configure(&name, Some(m), false);
    }
}

pub fn dns_servers() -> Vec<Ip> {
    let s = NET.read();
    let mut v: Vec<Ip> = Vec::new();
    for ip in s.dns_ranked().filter(|f| f.up && f.addr.is_some()).flat_map(|f| f.dns.iter()) {
        if !v.contains(ip) {
            v.push(*ip);
        }
    }
    v
}

pub fn show(ip: Ip) -> String {
    alloc::format!("{}.{}.{}.{}", ip[0], ip[1], ip[2], ip[3])
}

pub fn show_any(a: Ip6) -> String {
    match ipv6::v4(&a) {
        Some(ip) => show(ip),
        None => ipv6::show(a),
    }
}

pub fn show_scoped(a: Ip6, scope: u32) -> String {
    if scope != 0 && ipv6::link_scope(&a) { alloc::format!("{}%{scope}", ipv6::show(a)) } else { show_any(a) }
}

pub fn parse_any(s: &str) -> Option<(Ip6, u32)> {
    if let Some(ip) = parse_ip(s) {
        return Some((ipv6::mapped(ip), 0));
    }
    let (addr, scope) = match s.split_once('%') {
        Some((a, z)) => (a, Some(z)),
        None => (s, None),
    };
    let ip = ipv6::parse(addr)?;
    let scope = match scope {
        None => 0,
        Some(z) if !z.is_empty() && z.bytes().all(|b| b.is_ascii_digit()) => z.parse().ok()?,
        Some(z) => index_of(z)?,
    };
    Some((ip, scope))
}

pub fn name_servers() -> Vec<(Ip6, u32)> {
    NET.read().name_servers()
}

pub fn source_for(dst: Ip6, scope: u32) -> Option<Ip6> {
    NET.read().source(dst, scope).ok()
}

pub fn is_local(ip: Ip6) -> bool {
    NET.read().local(&ip)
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
    crate::random::u32()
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

pub fn ping6(dst: Ip6, scope: u32, id: u16, seq: u16, size: usize) -> Result<(), Error> {
    if let Some(ip) = ipv6::v4(&dst) {
        return ping(ip, id, seq, size);
    }
    let mut s = NET.lock();
    let now = timer::now();
    s.busy_until = now + timer::us_to_ticks(BUSY_US);
    let mut m = alloc::vec![0u8; 8 + size];
    m[0] = 128;
    m[4..6].copy_from_slice(&id.to_be_bytes());
    m[6..8].copy_from_slice(&seq.to_be_bytes());
    for (i, b) in m[8..].iter_mut().enumerate() {
        *b = 0x10u8.wrapping_add(i as u8);
    }
    s.send6(None, &dst, scope, 58, |src| ipv6::finish(src, &dst, m), now).map(|_| ())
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
    #[cfg(feature = "wyse")]
    WAITERS.fetch_add(1, Ordering::Relaxed);
    let r = if wait(next_wake(now).min(deadline)) {
        Err(Error::Interrupted)
    } else {
        Ok(())
    };
    #[cfg(feature = "wyse")]
    WAITERS.fetch_sub(1, Ordering::Relaxed);
    r
}

/// An open UDP socket: its port and its number.
pub struct Udp(u16, u64);

impl Udp {
    pub fn open() -> Result<Self, Error> {
        Self::bind_on((None, 0, false), (true, false))
    }

    pub fn open6(v6only: bool) -> Result<Self, Error> {
        Self::bind_on((None, 0, false), (!v6only, true))
    }

    pub fn send(&self, dst: Ip, port: u16, data: &[u8]) -> Result<(), Error> {
        self.send_as(None, (ipv6::mapped(dst), 0, port), data)
    }

    pub fn send6(&self, dst: Ip6, scope: u32, port: u16, data: &[u8]) -> Result<(), Error> {
        self.send_as(None, (dst, scope, port), data)
    }

    /// Send from one of this machine's own addresses (IP_PKTINFO, IPV6_PKTINFO): `NotFound` when
    /// `from` is not one.
    pub fn send_as(&self, from: Option<Ip6>, (dst, scope, port): (Ip6, u32, u16), data: &[u8]) -> Result<(), Error> {
        let mut s = NET.lock();
        let now = timer::now();
        s.busy_until = now + timer::us_to_ticks(BUSY_US);
        if from.is_some_and(|ip| !s.local(&ip)) {
            return Err(Error::NotFound);
        }
        // The socket's own wishes, read from the port while its handle is being looked at: the
        // send path takes no second lock to be told options that were stored here when they were
        // set (RFC 3493 §5.2 of RFC 3493 §5.1 and §5.3).
        let (ttl, group_ttl, mc) = s.udp.get(self.1).map_or((0, None, udp::Mc::NONE), |u| (u.ttl, u.group_ttl, u.mc()));
        let sport = self.0;
        let Some(ip) = ipv6::v4(&dst) else {
            if ipv6::multicast(&dst) {
                let want = if mc.if_index != 0 { mc.if_index } else { scope };
                return s.send6_mc(from, &dst, want, Group { sport, dport: port, hops: group_ttl.unwrap_or(1), mc, data }, now);
            }
            return s.send6_hops(from, &dst, scope, (17, Some(ttl).filter(|&t| t != 0)), |src| wire::udp6(src, &dst, sport, port, data), now).map(|_| ());
        };
        if wire::multicast(ip) {
            return s.send4_mc(ip, Group { sport, dport: port, hops: group_ttl.unwrap_or(1), mc, data }, now);
        }
        let src = match from.and_then(|a| ipv6::v4(&a)) {
            Some(src) => src,
            None => s.source4(ip)?,
        };
        let u = wire::udp(src, ip, sport, port, data);
        s.send_ip_ttl(Some(src), ip, 17, &u, if ttl == 0 { DEFAULT_TTL } else { ttl }, now)
    }

    pub fn recv(&self) -> Option<Datagram> {
        let mut s = NET.lock();
        s.busy_until = timer::now() + timer::us_to_ticks(BUSY_US);
        let q = &mut s.udp.get_mut(self.1)?.queue;
        while let Some(p) = q.pop_front() {
            if let Some(ip) = ipv6::v4(&p.from) {
                return Some((ip, p.port, p.data));
            }
        }
        None
    }

    pub fn recv6(&self) -> Option<Packet> {
        let mut s = NET.lock();
        s.busy_until = timer::now() + timer::us_to_ticks(BUSY_US);
        s.udp.get_mut(self.1)?.queue.pop_front()
    }

    pub fn bind(port: u16) -> Result<Self, Error> {
        Self::bind_on((None, port, false), (true, false))
    }

    /// `share` is SO_REUSEADDR: sockets that all have it may stand on one port.
    pub fn bind_on((addr, port, share): (Option<Ip6>, u16, bool), families: (bool, bool)) -> Result<Self, Error> {
        let mut s = NET.lock();
        let rnd = s.rand();
        s.udp.open(port, udp::Want { addr, families, share }, 0, rnd).map(|(port, id)| Udp(port, id))
    }

    /// The time to live of what goes to one address (0 for the stack's own), and to a group.
    pub fn set_ttl(&self, ttl: u8, group: u8) {
        if let Some(u) = NET.lock().udp.get_mut(self.1) {
            (u.ttl, u.group_ttl) = (ttl, Some(group));
        }
    }

    pub fn refused(&self, peer: Ip, port: u16, take: bool) -> bool {
        NET.lock().udp.get_mut(self.1).is_some_and(|u| u.refused_by((peer, port), take))
    }

    pub fn quick(&self, peer: Option<(Ip, u16)>) -> Option<UdpRef> {
        Some(UdpRef(self.1, peer))
    }

    pub fn port(&self) -> u16 {
        self.0
    }

    pub fn peek(&self) -> Option<Datagram> {
        let p = self.peek6()?;
        ipv6::v4(&p.from).map(|ip| (ip, p.port, p.data))
    }

    pub fn peek6(&self) -> Option<Packet> {
        NET.read().udp.get(self.1)?.queue.front().cloned()
    }

    pub fn source_for(dst: Ip) -> Option<Ip> {
        NET.read().source4(dst).ok()
    }

    /// Listen to a group of either family, on the interface the request names by number or by
    /// address, or on the one the default route would use. The socket and the interface each keep
    /// a reference, so a second socket asking for the same group costs a count and says nothing on
    /// the wire (RFC 1112 §7.2, RFC 3678 §4.1, RFC 3493 §4.1, §5.1).
    pub fn join(&self, group: Ip6, ifindex: u32, addr: Ip) -> Result<(), McError> {
        let link = NET.lock().mc_want(ipv6::v4(&group).is_none(), ifindex, addr)?;
        self.join_on(Join { group, link })
    }

    /// The same in the other direction: the group is off the socket's list at once, and off the
    /// interface's, and therefore off the wire, only when the last holder lets go.
    pub fn leave(&self, group: Ip6, ifindex: u32, addr: Ip) -> Result<(), McError> {
        let want = NET.lock().mc_want(ipv6::v4(&group).is_none(), ifindex, addr)?;
        self.leave_on(Join { group, link: want })
    }

    /// A join of a group already held on the interface is taken quietly, and the interface tells
    /// the link once (RFC 3376 §8.1). Held by the socket whether or not it is the one to say so.
    pub fn join_on(&self, j: Join) -> Result<(), McError> {
        let mut s = NET.lock();
        if !mcast::joinable(&j.group) {
            return Err(McError::Group);
        }
        if !s.mc_usable(j.link) {
            return Err(McError::NoIface);
        }
        if s.mc_holds(self.1, &j) {
            return Ok(());
        }
        if !s.udp.hold(self.1, j) {
            return Err(McError::Full);
        }
        let (now, rnd) = (mcast_now(), s.rand());
        match s.ifaces[j.link as usize - 1].mcast.join(&j.group, now, rnd) {
            Ok(()) => Ok(()),
            Err(w) => {
                // The socket's list and the interface's are one fact, so a join the interface
                // refused has to come off the socket's as well.
                s.udp.leave(self.1, j);
                Err(mc_why(w))
            }
        }
    }

    /// Let go of one group-and-interface pair this socket holds. The last holder's leave puts the
    /// goodbye on the wire, and a socket that did not hold it is told so (RFC 3678 §4.1, §5.1,
    /// RFC 3376 §8.1).
    pub fn leave_on(&self, j: Join) -> Result<(), McError> {
        let mut s = NET.lock();
        if !s.udp.leave(self.1, j) {
            return Err(McError::NotMember);
        }
        s.mc_release(j.link as usize - 1, &j.group);
        Ok(())
    }

    /// What this socket listens to, by group and interface, in the order the joins came in, for
    /// `getsockopt(McastOpt::Memberships)`.
    pub fn memberships(&self) -> Vec<Join> {
        NET.read().udp.get(self.1).map(|u| u.joined.clone()).unwrap_or_default()
    }

    /// Whether this socket listens to a group, on any interface.
    pub fn joined(&self, group: Ip6) -> bool {
        NET.read().udp.get(self.1).is_some_and(|u| u.joined.iter().any(|j| j.group == group))
    }

    /// Whether this socket listens to a group on one named interface, which is what lets a program
    /// that asks for a group on every interface find out which ones it is missing.
    pub fn joined_on(&self, group: Ip6, ifindex: u32) -> bool {
        NET.read().udp.get(self.1).is_some_and(|u| u.joined.iter().any(|j| j.group == group && j.link == ifindex))
    }

    /// What this socket does with a datagram to a group: which of our interfaces it leaves by, and
    /// whether the sockets of this machine see what it sends. A socket that has no port yet
    /// remembers the answer and applies it when it comes to have one. False when the interface
    /// named is not one of ours (RFC 3493 §5.1, §5.3 of RFC 3493 §5.1 and §5.3).
    pub fn set_mc(&self, six: bool, ifindex: u32, addr: Ip, loop_: bool) -> bool {
        let mut s = NET.lock();
        if s.mc_want(six, ifindex, addr).is_err() {
            return false;
        }
        s.mc_tune(self.1, ifindex, addr, loop_);
        true
    }
}

/// Why a join failed, in the codes the socket layer gives back.
fn mc_why(w: mcast::Why) -> McError {
    match w {
        mcast::Why::Full => McError::Full,
        mcast::Why::Group => McError::Group,
        mcast::Why::NoIface => McError::NoIface,
        mcast::Why::NotMember => McError::NotMember,
    }
}

impl Drop for Udp {
    fn drop(&mut self) {
        // What the socket listened to goes with it, and the last one holding a group says so on
        // the way out (RFC 3678 §4.1, §5.1). The port and the interface lists move together, in
        // one turn of the lock, so a group cannot be off the socket's list and still on the
        // interface's while another thread looks.
        let mut s = NET.lock();
        let joins = s.udp.close(self.1);
        s.mc_closed(joins);
    }
}

pub struct Raw(u32);

impl Raw {
    pub fn open(v6: bool, ping: bool) -> Result<Self, Error> {
        let mut s = NET.lock();
        if s.raws.len() >= RAW_SOCKETS {
            return Err(Error::Busy);
        }
        s.next_raw = s.next_raw.wrapping_add(1);
        let id = s.next_raw;
        let ident = if ping { s.free_ident(v6) } else { 0 };
        s.raws.push(RawSock { id, v6, ping, ident, filter: [0; 8], queue: VecDeque::new(), ttl: DEFAULT_TTL });
        Ok(Raw(id))
    }

    fn with<R>(&self, f: impl FnOnce(&mut RawSock) -> R) -> Option<R> {
        NET.lock().raws.iter_mut().find(|r| r.id == self.0).map(f)
    }

    pub fn bind(&self, ident: u16) -> Result<(), Error> {
        let mut s = NET.lock();
        let Some(me) = s.raws.iter().find(|r| r.id == self.0) else { return Err(Error::Closed) };
        let v6 = me.v6;
        if ident == 0 || !me.ping {
            return Ok(());
        }
        if s.raws.iter().any(|r| r.id != self.0 && r.ping && r.v6 == v6 && r.ident == ident) {
            return Err(Error::Busy);
        }
        if let Some(r) = s.raws.iter_mut().find(|r| r.id == self.0) {
            r.ident = ident;
        }
        Ok(())
    }

    pub fn ident(&self) -> u16 {
        self.with(|r| r.ident).unwrap_or(0)
    }

    pub fn filter(&self) -> [u32; 8] {
        self.with(|r| r.filter).unwrap_or([0; 8])
    }

    pub fn set_filter(&self, filter: [u32; 8]) {
        self.with(|r| r.filter = filter);
    }

    pub fn set_ttl(&self, ttl: u8) {
        self.with(|r| r.ttl = if ttl == 0 { DEFAULT_TTL } else { ttl });
    }

    pub fn send(&self, dst: Ip6, scope: u32, data: &[u8]) -> Result<(), Error> {
        let mut s = NET.lock();
        let now = timer::now();
        s.busy_until = now + timer::us_to_ticks(BUSY_US);
        let Some((v6, ping, ident, ttl)) = s.raws.iter().find(|r| r.id == self.0).map(|r| (r.v6, r.ping, r.ident, r.ttl)) else { return Err(Error::Closed) };
        let mut m = data.to_vec();
        if ping && m.len() >= 8 {
            m[4..6].copy_from_slice(&ident.to_be_bytes());
        }
        match (v6, ipv6::v4(&dst)) {
            (false, Some(ip)) => {
                if ping && m.len() >= 4 {
                    m[2..4].copy_from_slice(&[0, 0]);
                    let c = wire::checksum(&m);
                    m[2..4].copy_from_slice(&c.to_be_bytes());
                }
                s.send_ip_ttl(None, ip, 1, &m, ttl, now)
            }
            (true, None) if m.len() >= 4 => s.send6(None, &dst, scope, 58, |src| ipv6::finish(src, &dst, m), now).map(|_| ()),
            (true, None) => Err(Error::Closed),
            _ => Err(Error::Unreachable),
        }
    }

    pub fn recv(&self) -> Option<Packet> {
        let mut s = NET.lock();
        s.busy_until = timer::now() + timer::us_to_ticks(BUSY_US);
        s.raws.iter_mut().find(|r| r.id == self.0)?.queue.pop_front()
    }

    pub fn peek(&self) -> Option<Packet> {
        NET.read().raws.iter().find(|r| r.id == self.0)?.queue.front().cloned()
    }
}

impl Drop for Raw {
    fn drop(&mut self) {
        NET.lock().raws.retain(|r| r.id != self.0);
    }
}

pub use tcp::{Care as TcpCare, Info as TcpInfo, Recv, State as TcpState};

pub struct Tcp(tcp::Handle);

impl Tcp {
    pub fn connect(ip: Ip, port: u16, timeout_us: u64, wait: Wait) -> Result<Self, Error> {
        Self::dial((ipv6::mapped(ip), 0), port, false, timeout_us, wait)
    }

    pub fn connect6(ip: Ip6, scope: u32, port: u16, timeout_us: u64, wait: Wait) -> Result<Self, Error> {
        Self::dial((ip, scope), port, false, timeout_us, wait)
    }

    pub fn connect_reserved(ip: Ip, port: u16, timeout_us: u64, wait: Wait) -> Result<Self, Error> {
        Self::dial((ipv6::mapped(ip), 0), port, true, timeout_us, wait)
    }

    fn dial((ip, scope): (Ip6, u32), port: u16, reserved: bool, timeout_us: u64, wait: Wait) -> Result<Self, Error> {
        let deadline = timer::deadline_us(timeout_us);
        let h = {
            let mut s = NET.lock();
            let now = timer::now();
            let src = s.source(ip, scope)?;
            let rnd = s.rand();
            let h = if reserved { s.tcp.connect_reserved(src, ip, port, now, rnd)? } else { s.tcp.connect(src, ip, port, now, rnd)? };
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
        Self::start6(ipv6::mapped(ip), 0, port, None)
    }

    /// `from` is the address and port the socket is bound to, when it is.
    pub fn start6(ip: Ip6, scope: u32, port: u16, from: Option<(Option<Ip6>, u16)>) -> Result<Self, Error> {
        let mut s = NET.lock();
        let now = timer::now();
        let src = match from {
            Some((Some(addr), _)) => addr,
            _ => s.source(ip, scope)?,
        };
        let rnd = s.rand();
        let h = match from {
            Some((_, lport)) if lport != 0 => s.tcp.connect_at(src, lport, ip, port, now, rnd)?,
            _ => s.tcp.connect(src, ip, port, now, rnd)?,
        };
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

    pub fn quick(&self) -> TcpRef {
        TcpRef(self.0)
    }

    pub fn try_peek(&self, max: usize) -> Result<Recv, Error> {
        NET.read().tcp.peek(self.0, max)
    }

    pub fn shutdown(&self) {
        self.with(|s, now| s.tcp.close(self.0, now));
    }

    pub fn ends(&self) -> Option<((Ip, u16), (Ip, u16))> {
        let ((l, lp), (r, rp)) = self.ends6()?;
        Some(((ipv6::v4(&l).unwrap_or([0; 4]), lp), (ipv6::v4(&r).unwrap_or([0; 4]), rp)))
    }

    pub fn ends6(&self) -> Option<((Ip6, u16), (Ip6, u16))> {
        NET.read().tcp.ends(self.0)
    }

    pub fn readable(&self) -> bool {
        NET.read().tcp.readable(self.0)
    }

    /// The most one segment of the connection carries.
    pub fn mss(&self) -> Option<usize> {
        NET.read().tcp.mss(self.0)
    }

    pub fn care(&self, care: tcp::Care) {
        self.with(|s, now| s.tcp.care(self.0, care, now));
    }

    /// Whether the peer has taken everything that was sent, or never will.
    pub fn settled(&self) -> bool {
        NET.read().tcp.settled(self.0)
    }

    pub fn info(&self) -> Option<TcpInfo> {
        NET.read().tcp.info(self.0)
    }

    pub fn queued(&self) -> usize {
        NET.read().tcp.queued(self.0)
    }

    pub fn writable(&self) -> bool {
        NET.read().tcp.writable(self.0)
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

#[derive(Clone, Copy)]
pub struct TcpRef(tcp::Handle);

#[derive(Clone, Copy)]
pub struct UdpRef(u64, Option<(Ip, u16)>);

impl UdpRef {
    pub fn poll(&self) -> Option<(bool, bool, bool)> {
        let mut s = NET.lock();
        let u = s.udp.get_mut(self.0)?;
        let readable = !u.queue.is_empty() || self.1.is_some_and(|p| u.refused_by(p, false));
        Some((readable, true, false))
    }
}

impl TcpRef {
    pub fn recv_with(&self, max: usize, copy: impl FnOnce(&[u8], &[u8]) -> bool) -> Option<usize> {
        let mut s = NET.lock();
        let n = s.tcp.recv_with(self.0, max, copy)?;
        s.busy_until = timer::now() + timer::us_to_ticks(BUSY_US);
        Some(n)
    }

    pub fn poll(&self) -> Option<(bool, bool, bool)> {
        NET.read().tcp.poll(self.0)
    }
}

#[derive(Clone, Copy)]
pub struct ListenRef(u32);

impl ListenRef {
    pub fn pending(&self) -> Option<bool> {
        NET.read().tcp.waiting(self.0)
    }
}

/// Hold a port for a TCP socket that has bound and neither listens nor connects yet, so that a
/// second bind of the same address and port is refused (Busy, EADDRINUSE to bind(2)). Port 0 asks
/// for a free one. Answers the port and the number of the hold, which `tcp_unhold` lets go of.
pub fn tcp_hold(at: (Option<Ip6>, u16), families: (bool, bool), reuse: bool) -> Result<(u16, u32), Error> {
    let mut s = NET.lock();
    let rnd = s.rand();
    s.tcp.hold(at, families, reuse, rnd)
}

pub fn tcp_unhold(hold: u32) {
    NET.lock().tcp.unhold(hold);
}

/// A port that takes connections: the port and the number of the listener.
pub struct Listener(u16, u32);

impl Listener {
    pub fn bind(port: u16, backlog: usize) -> Result<Self, Error> {
        Self::bind6((None, port), backlog, (true, false), 0)
    }

    /// `hold` is the socket's own hold on the port (`tcp_hold`), or 0.
    pub fn bind6(at: (Option<Ip6>, u16), backlog: usize, families: (bool, bool), hold: u32) -> Result<Self, Error> {
        let bound = {
            let mut s = NET.lock();
            let rnd = s.rand();
            s.tcp.listen(at, backlog, rnd, families, hold).map(|(port, id)| Listener(port, id))
        };
        if bound.is_ok() {
            pf::follow_sshd();
        }
        bound
    }

    pub fn port(&self) -> u16 {
        self.0
    }

    pub fn quick(&self) -> Option<ListenRef> {
        Some(ListenRef(self.1))
    }

    pub fn accept(&self) -> Option<Tcp> {
        NET.lock().tcp.accept(self.1).map(Tcp)
    }

    pub fn pending(&self) -> bool {
        NET.read().tcp.waiting(self.1) == Some(true)
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        let mut s = NET.lock();
        let now = timer::now();
        s.tcp.unlisten(self.1, now);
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
            udp: udp::Ports::new(),
            raws: Vec::new(),
            next_raw: 0,
            echoes: VecDeque::new(),
            ip_id: 0,
            members: 0,
            seed: 0x2545_F491_4F6C_DD1D,
            backlog: false,
            busy_until: 0,
            due: 0,
            seen: 0,
        }
    }

    fn rand(&mut self) -> u32 {
        crate::random::u32()
    }

    fn busy_why(&self, now: u64) -> Option<usize> {
        if TOUCHED.load(Ordering::Relaxed) != self.seen {
            return Some(LAP_TOUCHED);
        }
        if now >= self.due {
            return Some(LAP_DUE);
        }
        if self.ifaces.iter().any(|f| if f.l3 { f.tun_want_up() != f.up } else { f.dev.link_up() != f.up || !f.dev.quiet(now) }) {
            return Some(LAP_DEVICE);
        }
        None
    }

    fn poll(&mut self, now: u64) -> bool {
        let Some(why) = self.busy_why(now) else {
            lap_add(LAP_QUIET, 1);
            return false;
        };
        lap_add(LAP_FULL, 1);
        lap_add(why, 1);
        self.backlog = false;
        let mut frames = 0;
        for i in 0..self.ifaces.len() {
            if self.ifaces[i].l3 {
                // A tunnel has no carrier to watch, no queue to drain and no advertisements
                // to time: one comparison of what the owner wants against what the interface
                // is, and the lap moves on.
                self.tun_link(i);
                continue;
            }
            self.link(i, now);
            self.ifaces[i].send_backlog(now);
            let mut budget = RX_BUDGET;
            while let Some(frame) = self.ifaces[i].dev.receive() {
                self.input(i, &frame, now);
                frames += 1;
                budget -= 1;
                if budget == 0 {
                    self.backlog = true;
                    break;
                }
            }
            // The driver's own turn. It is not only bookkeeping: a transmit
            // ring is reclaimed here, and a card that fills its ring in one
            // burst stops accepting frames the moment the driver runs out of
            // descriptors it has not been allowed to take back. It goes after
            // `receive`, so the driver re-arms with the buffers it just
            // consumed rather than the ones it had a moment ago.
            // Close whatever this pass put on the wire - the backlog drained
            // above, and any ACK or reply the input pass owed - before the driver
            // is asked for its next turn, so a batch never waits a whole tick for
            // a doorbell that was rung two lines earlier.
            self.ifaces[i].dev.kick();
            self.ifaces[i].dev.poll(now);
            if self.ifaces[i].up && self.ifaces[i].dhcp.deadline().is_some_and(|t| now >= t) {
                let xid = self.rand();
                let f = &mut self.ifaces[i];
                let (event, send) = f.dhcp.tick(now, f.mac, xid);
                self.dhcp_result(i, event, send, now);
            }
            if self.ifaces[i].up {
                self.arp_tick(i, now);
                self.v6_tick(i, now);
                self.mc_tick(i);
            }
        }
        if self.tcp.tick(now) {
            happened();
        }
        self.flush(now);
        for i in 0..self.ifaces.len() {
            self.ifaces[i].dev.kick();
        }
        self.due = self.timers_due(now);
        self.seen = TOUCHED.load(Ordering::Relaxed);
        lap_add(LAP_FRAMES, frames);
        lap_add(LAP_FULL_TICKS, timer::now().saturating_sub(now));
        true
    }

    fn timers_due(&self, now: u64) -> u64 {
        if self.backlog || !self.tcp.out.is_empty() {
            return now;
        }
        let mut due = u64::MAX;
        let (retry, ttl) = (timer::us_to_ticks(ARP_RETRY_US), timer::us_to_ticks(ARP_TTL_US));
        for f in &self.ifaces {
            if !f.txq.is_empty() {
                due = due.min(now + timer::us_to_ticks(TX_RETRY_US));
            }
            if let Some(t) = f.dhcp.deadline() {
                due = due.min(t);
            }
            if f.up {
                for e in &f.arp {
                    due = due.min(e.at + if e.mac.is_some() { ttl } else { retry });
                }
                due = due.min(f.v6.wake());
                if !f.mcast.idle() {
                    due = due.min(mc_deadline(&f.mcast));
                }
            }
        }
        if let Some(t) = self.tcp.next_wake() {
            due = due.min(t);
        }
        due
    }

    fn next_wake(&self, now: u64) -> u64 {
        let mut wake = if TOUCHED.load(Ordering::Relaxed) == self.seen { self.due } else { self.timers_due(now) };
        for f in &self.ifaces {
            wake = wake.min(f.dev.next_wake(now));
        }
        #[cfg(feature = "wyse")]
        // Wyse: the 1 ms busy cadence runs only while a socket caller is
        // parked in `step`. Idle API calls (SNTP tick, mDNS browse, DHCP)
        // still re-arm `busy_until`, but with nobody parked the traffic
        // arrives by interrupt and is drained on the wake the interrupt
        // causes, so the stack's real deadline owns core 0 instead.
        if WAITERS.load(Ordering::Relaxed) > 0 && now < self.busy_until && !self.ifaces.is_empty() {
            wake = wake.min(now + timer::us_to_ticks(BUSY_POLL_US));
        }
        #[cfg(not(feature = "wyse"))]
        if now < self.busy_until && !self.ifaces.is_empty() {
            wake = wake.min(now + timer::us_to_ticks(BUSY_POLL_US));
        }
        wake.max(now)
    }

    /// The interface a join names or a send leaves from: the one the socket was given, the one
    /// whose address it was given, or the one the stack prefers for the family. `want` is the
    /// number an application sees, one-based, as `interfaces()` and `index_of()` give it
    /// (RFC 3678 §4.1, §5.1, RFC 3493 §5.1 and §5.3).
    /// The interface a multicast request names: by index, by IPv4 address, or by nothing at all,
    /// in which case it is the one the default route uses (RFC 3493 §4.1, §5.1 of RFC 3493 §5.1 and §5.3). An index
    /// or an address that names no interface of that family is the error the call asks for, and
    /// the family is what decides which of the two it is.
    fn mc_want(&self, six: bool, want: u32, addr: Ip) -> Result<u32, McError> {
        if want != 0 {
            // Named by index, which is checked exactly as a name is: the interface has to be one of
            // ours, up, and able to answer for the family of the socket that named it (RFC 3493
            // §5.1's EADDRNOTAVAIL, RFC 3493 §5.1's ENODEV, and the same rule the send path applies).
            return if self.mc_ready(want, six) { Ok(want) } else { Err(McError::NoIface) };
        }
        if addr != [0; 4] {
            return match self.ifaces.iter().position(|f| f.addr.is_some_and(|(ip, _)| ip == addr)) {
                Some(i) => Ok(i as u32 + 1),
                None => Err(McError::NoIface),
            };
        }
        // Nothing named: the first interface the routing table would use that has an address of
        // the family, which for a machine with a default route is the interface that has it.
        let has = |f: &Iface| if six { f.v6.ready() } else { f.addr.is_some() };
        match self.ifaces.iter().position(|f| f.up && has(f)) {
            Some(i) => Ok(i as u32 + 1),
            None => Err(McError::NoIface),
        }
    }

    /// Whether a group may be claimed on the interface with this index: it has to be one of ours,
    /// and it has to be up. Whether it has an address of the family to answer from is a later
    /// question, and the answer waits rather than being lost, so that an interface whose address
    /// arrives a second later is not a group we forgot about (RFC 3590 §3).
    fn mc_usable(&self, link: u32) -> bool {
        // Whether a group may be *held*: the interface has to be there and up. Whether it can
        // answer for the family yet is the next question, and the answer to a query waits rather
        // than being lost, so that an interface whose address arrives a second later is not a group
        // we forgot about (RFC 3590 §3).
        self.ifaces.get(link as usize - 1).is_some_and(|f| f.up)
    }

    /// Whether an interface named by a socket could carry anything for that family: ours, up, and
    /// with an address of the family to answer from. The join, the leave and the send all ask this
    /// one question, so that a group cannot be held on an interface the datagrams could never leave
    /// by (RFC 3493 §5.1 of RFC 3493 §5.1 and §5.3).
    fn mc_ready(&self, link: u32, six: bool) -> bool {
        self.ifaces.get(link as usize - 1).is_some_and(|f| f.up && if six { f.v6.ready() } else { f.addr.is_some() })
    }

    /// Where a socket's datagrams to a group go, and whether its own machine sees them, on the
    /// port if it has one. A socket that has no port yet keeps the answer itself, because the
    /// order every program that sets these options expects is before the bind (RFC 3493 §5.1).
    fn mc_tune(&mut self, id: u64, ifindex: u32, addr: Ip, loop_: bool) {
        if let Some(u) = self.udp.get_mut(id) {
            u.mc_if = ifindex;
            u.mc_addr = addr;
            u.loop_mc = loop_;
        }
    }

    /// Whether a socket already holds this group on this interface.
    fn mc_holds(&self, id: u64, j: &Join) -> bool {
        self.udp.holds(id, *j)
    }

    /// A socket let go of one group on one interface. Whether that is the last holder is not
    /// something the interface's own list can say, because the list says what the interface listens
    /// to and the sockets say what is wanted: the port table is asked, under the same lock the
    /// socket's own reference was just taken off, and only a group no socket wants any more comes
    /// off the interface and earns a goodbye (RFC 3376 §8.1, RFC 3678 §5.1).
    fn mc_release(&mut self, i: usize, group: &Ip6) {
        let held = self.udp.holds_group(i as u32 + 1, group);
        let _ = self.ifaces[i].mcast.release(group, mcast_now(), held);
    }

    /// Everything a socket held when it closed (RFC 3678 §4.1, §5.1).
    fn mc_closed(&mut self, joins: Vec<Join>) {
        for j in joins {
            self.mc_release(j.link as usize - 1, &j.group);
        }
    }

    /// The join of a group this socket has just begun to hold, which is the one place the
    /// interface's own list is touched. A group another socket already holds costs a comparison
    /// and says nothing on the wire (RFC 3376 §8.1, §4.2.16).
    pub(crate) fn mc_hold(&mut self, j: &Join) -> Result<(), McError> {
        if !self.mc_usable(j.link) {
            return Err(McError::NoIface);
        }
        let (now, rnd) = (mcast_now(), self.rand());
        self.ifaces[j.link as usize - 1].mcast.join(&j.group, now, rnd).map_err(mc_why)
    }

    /// The interface came up and every group still held has to be claimed again, because a router
    /// that has not heard from us for a while may have forgotten, and because the address the
    /// report comes from may only now exist (RFC 3376 §5.1, §8.1).
    fn mc_come_up(&mut self, i: usize) {
        // The groups to claim are read from the port table and not from the interface's own list,
        // which an interface that was torn down and rebuilt has good reason to have forgotten: the
        // list is a copy of what the sockets want, and the sockets are the original. Joining one
        // that is already there costs a comparison and says nothing on the wire (RFC 3376 §8.1), so
        // this is cheap for the interface that never went away (RFC 3678 §5.1, RFC 3810 §9.1).
        let link = i as u32 + 1;
        for j in self.udp.joins_on(link) {
            let rnd = self.rand();
            let _ = self.ifaces[i].mcast.join(&j.group, mcast_now(), rnd);
        }
        if self.ifaces[i].mcast.has_groups() {
            self.ifaces[i].mcast.up(mcast_now());
        }
    }

    /// The multicast timer of an interface fired.
    fn mc_tick(&mut self, i: usize) {
        if self.ifaces[i].mcast.idle() {
            return;
        }
        let src = mcast::Src { v4: self.ifaces[i].addr.map(|(ip, _)| ip), ll: self.ifaces[i].v6.usable_ll() };

        let talk = self.ifaces[i].mcast.tick(mcast_now(), src);
        for t in talk {
            self.mc_say(i, t);
        }
    }

    /// Put a message the multicast state owes onto the wire. The source is the interface's own
    /// address of that family, the hop count is one, and the Router Alert option is on everything
    /// the versions ask it to be on (RFC 2113 §4, RFC 3376 §9.1, RFC 3810 §7.1).
    fn mc_say(&mut self, i: usize, t: mcast::Talk) {
        match t {
            mcast::Talk::Four { dst, alert, msg, .. } => {
                let Some(src) = self.ifaces[i].addr.map(|(ip, _)| ip) else { return };
                let id = self.next_id();
                let frame = mcast::packet4(src, dst, id, alert, &msg);
                let mac = mcast::group_mac(&ipv6::mapped(dst));
                self.transmit(i, mac, 0x0800, &frame);
            }
            mcast::Talk::Six { dst, alert, msg } => {
                let Some(src) = self.ifaces[i].v6.usable_ll() else { return };
                let frame = mcast::packet6(&src, &dst, alert, &msg);
                self.transmit(i, ipv6::multicast_mac(&dst), 0x86DD, &frame);
            }
        }
    }

    fn resolv(&self) -> Option<(u64, String)> {
        let servers = self.name_servers();
        let mut sign = 0xcbf2_9ce4_8422_2325u64;
        for (ip, scope) in &servers {
            for b in ip.iter().chain(&scope.to_be_bytes()) {
                sign = (sign ^ *b as u64).wrapping_mul(0x100_0000_01b3);
            }
        }
        if RESOLV.load(Ordering::Relaxed) == sign {
            return None;
        }
        Some((sign, servers.iter().map(|(ip, scope)| alloc::format!("nameserver {}\n", show_scoped(*ip, *scope))).collect()))
    }

    fn link(&mut self, i: usize, now: u64) {
        let f = &mut self.ifaces[i];
        f.dev.poll(now);
        let up = f.dev.link_up();
        if up == f.up {
            return;
        }
        let xid = self.rand();
        let f = &mut self.ifaces[i];
        f.up = up;
        f.forget();
        if up {
            f.mac = f.dev.mac();
            match f.manual.clone() {
                Some(m) => {
                    f.use_manual(&m);
                    self.arp_request(i, m.ip);
                }
                None => f.dhcp.start(now, xid),
            }
            self.v6_up(i, now);
            self.mc_come_up(i);
        } else {
            f.dhcp.stop();
            self.v6_down(i);
            self.ifaces[i].mcast.down();
        }
        happened();
    }

    fn dhcp_result(&mut self, i: usize, event: dhcp::Event, send: Option<dhcp::Send>, now: u64) {
        let f = &mut self.ifaces[i];
        match event {
            dhcp::Event::Bound(l) => {
                let again = f.addr == Some((l.ip, l.prefix));
                if !again {
                    f.forget();
                }
                f.addr = Some((l.ip, l.prefix));
                f.gateway = l.gateway.filter(|g| in_subnet(*g, l.ip, l.prefix));
                f.dns = l.dns;
                // The lease line. Without it an address appears in the interface
                // table and nowhere else, and "did DHCP work" on a serial console
                // during a bring-up has to have an answer. Printed on a new lease
                // and on a renewal that changed something, not on every renew.
                if !again {
                    let dns = f.dns.first().copied().map(show).unwrap_or(String::from("none"));
                    crate::println!(
                        "net: {} leased {}/{} via {} dns {}",
                        f.dev.name(),
                        show(l.ip),
                        l.prefix,
                        f.gateway.map(show).unwrap_or(String::from("none")),
                        dns
                    );
                    self.mc_come_up(i);
                }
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
        // Kernel log only: a retry every few seconds on a cable with no server
        // scrolled the login prompt off the real Wyse's screen (14 Dec), and
        // nothing waits for a lease. `dmesg` keeps the whole exchange.
        crate::console::log_line(&alloc::format!("dhcp: {} sent a {kind} ({})", self.ifaces[i].dev.name(), self.ifaces[i].dhcp.phase.name()));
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

    fn preferred(&self) -> impl Iterator<Item = &Iface> {
        self.ranked().map(|i| &self.ifaces[i])
    }

    fn ranked(&self) -> impl Iterator<Item = usize> + '_ {
        route::ranked(self.ifaces.len(), |i| wired(self.ifaces[i].dev.name()))
    }

    fn route(&self, dst: Ip) -> Result<(usize, Ip, Ip), Error> {
        self.route_from(None, dst)
    }

    fn source(&self, dst: Ip6, scope: u32) -> Result<Ip6, Error> {
        match ipv6::v4(&dst) {
            Some(ip) => self.source4(ip).map(ipv6::mapped),
            None if self.local(&dst) => Ok(dst),
            None => self.route6(None, &dst, scope).map(|r| r.2),
        }
    }

    fn source4(&self, dst: Ip) -> Result<Ip, Error> {
        match dst {
            [127, ..] => Ok(LOOPBACK),
            _ if self.local(&ipv6::mapped(dst)) => Ok(dst),
            _ => self.route(dst).map(|r| r.2),
        }
    }

    fn local(&self, dst: &Ip6) -> bool {
        match ipv6::v4(dst) {
            Some(ip) => ip[0] == 127 || self.ifaces.iter().any(|f| f.addr.is_some_and(|(a, _)| a == ip)),
            None => *dst == ipv6::LOOPBACK || self.ifaces.iter().any(|f| f.v6.owns(dst)),
        }
    }

    fn loop4(&mut self, (src, dst): (Ip, Ip), proto: u8, payload: &[u8], now: u64) {
        match proto {
            1 => {
                let id = self.next_id();
                let whole = wire::ipv4(src, dst, 1, id, payload);
                self.icmp_input(0, (src, dst), 64, payload, &whole, now);
            }
            6 => self.loop_tcp(ipv6::mapped(src), ipv6::mapped(dst), payload, now),
            17 => self.loop_udp((ipv6::mapped(src), ipv6::mapped(dst)), payload),
            _ => {}
        }
    }

    fn loop_tcp(&mut self, src: Ip6, dst: Ip6, seg: &[u8], now: u64) {
        let rnd = self.rand();
        self.tcp.input(src, dst, seg, now, rnd);
        happened();
    }

    fn loop_udp(&mut self, (from, to): (Ip6, Ip6), u: &[u8]) {
        if u.len() >= 8
            && !self.udp_deliver((to, be16(u, 2)), false, Packet { from, port: be16(u, 0), scope: 0, hops: 64, data: u[8..].to_vec(), to, link: 0, tos: 0 })
            && let Some(ip) = ipv6::v4(&from)
        {
            self.udp_refused((from, be16(u, 0)), (ip, be16(u, 2)));
        }
    }

    fn udp_refused(&mut self, from: (Ip6, u16), peer: (Ip, u16)) {
        if self.udp.refused(from, peer) {
            happened();
        }
    }

    /// Interfaces in DNS order: a tunnel first, because the configuration that brought it
    /// up named the resolver it wants used while it is up, and the physical links after it
    /// in the ordinary rank.
    fn dns_ranked(&self) -> impl Iterator<Item = &Iface> + '_ {
        let l3 = self.ifaces.iter().filter(|f| f.l3 && f.tun.is_some());
        let rest = self.ranked().map(move |i| &self.ifaces[i]).filter(|f| !f.l3);
        l3.chain(rest)
    }

    /// Does a tunnel own the whole world: a written default for either
    /// family. When it does, its servers are the only ones to ask, because
    /// every other answer would leave by the interface that traffic has
    /// just been routed away from.
    fn tunnel_owns_default(&self) -> bool {
        self.ifaces.iter().any(|f| {
            f.l3 && f.tun.is_some() && f.up
                && (f.routes4.iter().any(|(_, len)| *len == 0) || f.routes6.iter().any(|(_, len)| *len == 0))
        })
    }

    fn name_servers(&self) -> Vec<(Ip6, u32)> {
        let mut v: Vec<(Ip6, u32)> = Vec::new();
        if self.tunnel_owns_default() {
            for f in self.ifaces.iter().filter(|f| {
                f.l3 && f.tun.is_some() && f.up && f.addr.is_some()
                    && (f.routes4.iter().any(|(_, len)| *len == 0) || f.routes6.iter().any(|(_, len)| *len == 0))
            }) {
                for ip in f.dns.iter().map(|i| (ipv6::mapped(*i), 0)).chain(f.v6.dns.iter().map(|(i, s)| (*i, *s as u32))) {
                    if !v.contains(&ip) {
                        v.push(ip);
                    }
                }
            }
            if !v.is_empty() {
                return v;
            }
        }
        for ip in self.dns_ranked().filter(|f| f.up && f.addr.is_some()).flat_map(|f| f.dns.iter()) {
            let s = (ipv6::mapped(*ip), 0);
            if !v.contains(&s) {
                v.push(s);
            }
        }
        for s in self.v6_dns() {
            if !v.contains(&s) {
                v.push(s);
            }
        }
        v
    }

    fn free_ident(&mut self, v6: bool) -> u16 {
        loop {
            let id = (self.rand() % 65535) as u16 + 1;
            if !self.raws.iter().any(|r| r.ping && r.v6 == v6 && r.ident == id) {
                return id;
            }
        }
    }

    fn echo_in(&mut self, from: Ip6, (id, seq): (u16, u16), ttl: u8, len: usize, now: u64) {
        if self.echoes.len() >= ECHO_QUEUE {
            self.echoes.pop_front();
        }
        self.echoes.push_back(Echo { from, id, seq, ttl, len, at: now });
    }

    fn raw_in(&mut self, v6: bool, got: Packet, icmp: &[u8]) {
        let reply = if v6 { 129 } else { 0 };
        let mut woke = false;
        for r in self.raws.iter_mut().filter(|r| r.v6 == v6) {
            let data = if r.ping {
                if icmp.len() < 8 || icmp[0] != reply || be16(icmp, 4) != r.ident {
                    continue;
                }
                icmp.to_vec()
            } else {
                let kind = icmp[0];
                if r.filter[kind as usize >> 5] & (1 << (kind & 31)) != 0 {
                    continue;
                }
                got.data.clone()
            };
            if r.queue.len() >= RAW_QUEUE {
                r.queue.pop_front();
            }
            r.queue.push_back(Packet { data, ..got.clone() });
            woke = true;
        }
        if woke {
            happened();
        }
    }

    fn udp_deliver(&mut self, to: (Ip6, u16), many: bool, got: Packet) -> bool {
        let taken = self.udp.deliver(to, many, got);
        if taken {
            happened();
        }
        taken
    }

    fn route_from(&self, src: Option<Ip>, dst: Ip) -> Result<(usize, Ip, Ip), Error> {
        let link = |i: usize| {
            let f = &self.ifaces[i];
            route::Link {
                wired: wired(f.dev.name()),
                up: f.up,
                addr: f.addr,
                gateway: f.gateway,
                routes: if f.l3 { &f.routes4 } else { &[] },
                static_routes: &f.static4,
                l3: f.l3,
            }
        };
        match route::choose(self.ifaces.len(), link, src, dst) {
            Some(r) => Ok(r),
            None if self.ifaces.iter().any(|f| f.addr.is_some()) => Err(Error::Unreachable),
            None => Err(Error::NoNetwork),
        }
    }

    fn send_ip(&mut self, src: Option<Ip>, dst: Ip, proto: u8, payload: &[u8], now: u64) -> Result<(), Error> {
        self.send_ip_ttl(src, dst, proto, payload, DEFAULT_TTL, now)
    }

    fn send_ip_ttl(&mut self, src: Option<Ip>, dst: Ip, proto: u8, payload: &[u8], ttl: u8, now: u64) -> Result<(), Error> {
        if self.local(&ipv6::mapped(dst)) {
            let from = match src {
                Some(ip) => ip,
                None => self.source4(dst)?,
            };
            self.loop4((from, dst), proto, payload, now);
            return Ok(());
        }
        let (i, hop, ip) = self.route_from(src, dst)?;
        self.fw_out4(i, (ip, dst), proto, payload)?;
        let id = self.next_id();
        let packet = wire::ipv4_ttl(ip, dst, proto, id, ttl, payload);
        if self.ifaces[i].l3 {
            self.tun_send(i, &packet);
        } else {
            self.send_to(i, hop, packet, now);
        }
        Ok(())
    }

    /// Send one datagram to a group. It goes out of the interface the socket chose, or of the one
    /// the default route uses with no choice made, and never through a router: a group's own
    /// Ethernet address is the destination, and the routing table has no next hop for it (RFC 1112
    /// §6.4, RFC 2464 §7). The default of one hop is RFC 3493 §5.2 with RFC 3376 §4.1's own TTL of
    /// one, and the copy back into the sockets of this machine is RFC 3493 §5.3 for IPv6, on unless
    /// a socket turns it off.
    fn send4_mc(&mut self, group: Ip, what: Group<'_>, now: u64) -> Result<(), Error> {
        let Group { sport, dport, hops, mc, data } = what;
        let i = self.mc_out(false, mc.if_index, mc.addr, Some(&ipv6::mapped(group)))?;
        let Some((src, _)) = self.ifaces[i].addr else { return Err(Error::NoNetwork) };
        if hops == 0 {
            // With no hop to make it stays on this machine, and the sockets here are all there is.
            self.mc_loop(i, (ipv6::mapped(src), ipv6::mapped(group)), (sport, dport), data, mc.loop_);
            return Ok(());
        }
        let u = wire::udp(src, group, sport, dport, data);
        self.fw_out4(i, (src, group), 17, &u)?;
        let id = self.next_id();
        let packet = wire::ipv4_ttl(src, group, 17, id, hops, &u);
        self.transmit(i, wire::multicast_mac(group), 0x0800, &packet);
        self.mc_loop(i, (ipv6::mapped(src), ipv6::mapped(group)), (sport, dport), data, mc.loop_);
        let _ = now;
        Ok(())
    }

    /// The same for a group of the other family. The datagram goes to the group's own Ethernet
    /// address, which `route6` already knows for a group of this link; what the socket names is
    /// the interface, and with nothing named the one the routing table would use.
    fn send6_mc(&mut self, from: Option<Ip6>, dst: &Ip6, want: u32, what: Group<'_>, now: u64) -> Result<(), Error> {
        let Group { sport, dport, hops, mc, data } = what;
        let i = self.mc_out(true, want, [0; 4], Some(dst))?;
        let loop_ = mc.loop_;
        let src = self.send6_hops(from, dst, i as u32 + 1, (17, Some(hops)), |src| wire::udp6(src, dst, sport, dport, data), now)?;
        self.mc_loop(i, (src, *dst), (sport, dport), data, loop_);
        Ok(())
    }

    /// The interface a datagram to a group leaves by: the one the socket named, by index or by
    /// address, or the one the default route uses. An interface that is named and not there is the
    /// error the call expects, and an interface that is up with no address of the family cannot
    /// carry anything.
    fn mc_out(&self, six: bool, want: u32, addr: Ip, to: Option<&Ip6>) -> Result<usize, Error> {
        if want != 0 {
            let i = want as usize - 1;
            return match self.ifaces.get(i) {
                Some(f) if f.up && (!six || f.v6.ready()) => Ok(i),
                _ => Err(Error::NotFound),
            };
        }
        if !six && addr != [0; 4] {
            return match self.ifaces.iter().position(|f| f.up && f.addr.is_some_and(|(ip, _)| ip == addr)) {
                Some(i) => Ok(i),
                None => Err(Error::NotFound),
            };
        }
        let has = |f: &Iface| if six { f.v6.ready() } else { f.addr.is_some() };
        let ready = |i: usize| self.ifaces.get(i).is_some_and(|f| f.up && has(f));
        // Nothing named: the interface the routing table would take this group to, which with no
        // multicast route in it is the one the default route uses (RFC 3493 §5.2, IPv4 PARTICULARS
        // of IP_MULTICAST_IF). Only its interface is taken from the route, never its next hop.
        if let Some(g) = to {
            let by_route = match ipv6::v4(g) {
                Some(ip) => self.route_from(None, ip).ok().map(|(i, _, _)| i),
                None => self.route6(None, g, 0).ok().map(|(i, _, _)| i),
            };
            if let Some(i) = by_route.filter(|i| ready(*i)) {
                return Ok(i);
            }
        }
        match self.ifaces.iter().position(|f| f.up && has(f)) {
            Some(i) => Ok(i),
            None => Err(Error::NoNetwork),
        }
    }

    /// The copy a multicast send owes the sockets of this machine. It is delivered as though it
    /// had come in on the interface the datagram left by, which is what makes the group rule of
    /// `Ports::deliver` the one test that decides who sees it. A send whose hop limit is none is
    /// carried by this copy and by nothing else (RFC 3678 §4.1, RFC 3493 §5.3).
    fn mc_loop(&mut self, i: usize, (from, to): (Ip6, Ip6), (sport, dport): (u16, u16), data: &[u8], loop_: bool) {
        // The copy back is the sending socket's to refuse, and what it refuses is the copy and not
        // the delivery: with the switch off there is no datagram arriving anywhere, because the one
        // that went out did not come in, which is what the switch is for on a machine that is both
        // speaker and listener (RFC 3493 §5.3, RFC 3493 §5.1, the same switch in both families).
        if !loop_ {
            return;
        }
        let got = Packet { from, port: sport, scope: 0, hops: 1, data: data.to_vec(), to, link: i as u32 + 1, tos: 0 };
        if self.udp.deliver((to, dport), true, got) {
            happened();
        }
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
        let now = timer::now();
        f.send_backlog(now);
        if f.txq.is_empty() && f.dev.transmit(&frame) {
            f.stats.tx_packets += 1;
            f.stats.tx_bytes += frame.len() as u64;
        } else if f.up && f.txq.len() < TX_BACKLOG {
            if f.txq.is_empty() {
                f.tx_since = now;
            }
            f.txq.push_back(frame);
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
        if frame.len() < 14 || (frame[0..6] != f.mac && frame[0..6] != BROADCAST && !mcast::group_frame(&frame[0..6])) {
            return;
        }
        match be16(frame, 12) {
            0x0806 => self.arp_input(i, &frame[14..], now),
            0x0800 => self.ip_input(i, &frame[14..], now),
            0x86DD => {
                let smac = [frame[6], frame[7], frame[8], frame[9], frame[10], frame[11]];
                self.ip6_input(i, smac, &frame[14..], now);
            }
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
        if src[0] == 127 {
            return;
        }
        let body = &p[ihl..total];
        let local = self.ifaces[i].addr;
        let (group, igmp) = (wire::multicast(dst), proto == 2);
        let ours = match local {
            Some((ip, prefix)) => dst == ip || dst == [255; 4] || dst == broadcast_of(ip, prefix) || igmp || (group && self.listens4(i, dst)),
            None => proto == 17 || (igmp && self.ifaces[i].up),
        };
        if !ours || !self.fw_in4(i, &p[..total], now) {
            return;
        }
        match proto {
            1 if local.is_some_and(|(ip, _)| dst == ip) => self.icmp_input(i as u32 + 1, (src, dst), ttl, body, &p[..total], now),
            6 if local.is_some_and(|(ip, _)| dst == ip) => {
                let rnd = self.rand();
                self.tcp.input(ipv6::mapped(src), ipv6::mapped(dst), body, now, rnd);
                happened();
            }
            17 => self.udp_input(i, (src, dst), (ttl, p[1]), body, now),
            2 => {
                self.igmp_in(i, (src, dst), ttl, ihl, p)
            }
            _ => {}
        }
    }

    /// Whether this interface listens to a group, which is the test the address filter makes
    /// before it lets a datagram for a group through (RFC 1112 §7.2, RFC 4541 §2.1.2). The count
    /// is looked at first so that an interface with none costs one comparison.
    fn listens4(&self, i: usize, dst: Ip) -> bool {
        let f = &self.ifaces[i];
        // Every host listens to the all-systems address whether or not a socket asked, and a host
        // that has joined nothing still has to hear a query to know there is a querier (RFC 1112
        // §3.2.1, RFC 2236 §2, §6). Nothing else gets through that is not a group this interface is
        // a member of, so that no address is let in on every interface by a rule of the filter (RFC
        // 4541 §2.1.2).
        dst == mcast::ALL_SYSTEMS || f.mcast.member(&ipv6::mapped(dst))
    }

    /// An IGMP message. Every check it has to stand is made in `mcast::hear4`, which is where
    /// those checks are tested; what is left here is to let the interface answer a query or to
    /// note that somebody else has already reported a group.
    fn igmp_in(&mut self, i: usize, (src, dst): (Ip, Ip), ttl: u8, ihl: usize, p: &[u8]) {
        // Whether this came from this interface's own address, which is the one thing that stops a
        // report speaking for us (RFC 2236 §5, and the checks themselves in `mcast::hear4`).
        let own = self.ifaces[i].addr.is_some_and(|(ip, _)| ip == src);
        let Some(heard) = mcast::hear4(ttl, dst, mcast::router_alert4(&p[..ihl]), src, own, &p[ihl..]) else {
            return;
        };
        match heard {
            mcast::In::Query(q) => {
                let rnd = self.rand();
                self.ifaces[i].mcast.query(&q, mcast_now(), rnd);
            }
            mcast::In::Heard(v) if !own => {
                for g in v {
                    self.ifaces[i].mcast.reported(&g);
                }
            }
            mcast::In::Heard(_) => {}
        }
    }

    fn icmp_input(&mut self, link: u32, (src, dst): (Ip, Ip), ttl: u8, m: &[u8], whole: &[u8], now: u64) {
        if m.len() < 8 || wire::checksum(m) != 0 {
            return;
        }
        self.raw_in(false, Packet { from: ipv6::mapped(src), port: 0, scope: 0, hops: ttl, data: whole.to_vec(), to: ipv6::mapped(dst), link, tos: whole[1] }, m);
        match m[0] {
            8 => {
                let mut r = m.to_vec();
                r[0] = 0;
                r[2..4].copy_from_slice(&[0, 0]);
                let c = wire::checksum(&r);
                r[2..4].copy_from_slice(&c.to_be_bytes());
                let _ = self.send_ip(Some(dst), src, 1, &r, now);
            }
            0 => self.echo_in(ipv6::mapped(src), (be16(m, 4), be16(m, 6)), ttl, m.len(), now),
            3 if m[1] != 4 && m.len() >= 28 && m[8] >> 4 == 4 && m[17] == 6 => {
                let inner = &m[8..];
                let ihl = (inner[0] & 15) as usize * 4;
                if inner.len() >= ihl + 4 {
                    let e = if matches!(m[1], 2 | 3) { Error::Refused } else { Error::Unreachable };
                    let local = (ipv6::mapped(ip_at(inner, 12)), be16(inner, ihl));
                    let remote = (ipv6::mapped(ip_at(inner, 16)), be16(inner, ihl + 2));
                    if self.tcp.unreachable(local, remote, e) {
                        happened();
                    }
                }
            }
            3 if m[1] == 3 && m.len() >= 28 && m[8] >> 4 == 4 && m[17] == 17 => {
                let inner = &m[8..];
                let ihl = (inner[0] & 15) as usize * 4;
                if inner.len() >= ihl + 4 {
                    self.udp_refused((ipv6::mapped(ip_at(inner, 12)), be16(inner, ihl)), (ip_at(inner, 16), be16(inner, ihl + 2)));
                }
            }
            _ => {}
        }
    }

    fn udp_input(&mut self, i: usize, (src, dst): (Ip, Ip), (hops, tos): (u8, u8), u: &[u8], now: u64) {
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
                crate::console::log_line(&alloc::format!("dhcp: {} received {kind}", f.dev.name()));
                let (event, send) = f.dhcp.input(now, f.mac, &u[8..]);
                self.dhcp_result(i, event, send, now);
            }
            return;
        }
        if self.ifaces[i].addr.is_none() {
            return;
        }
        let many = wire::multicast(dst) || dst == [255; 4] || self.ifaces[i].addr.is_some_and(|(ip, p)| dst == broadcast_of(ip, p));
        self.udp_deliver((ipv6::mapped(dst), dport), many, Packet { from: ipv6::mapped(src), port: sport, scope: 0, hops, data: u[8..].to_vec(), to: ipv6::mapped(dst), link: i as u32 + 1, tos });
    }

    fn flush(&mut self, now: u64) {
        for _ in 0..LOOP_ROUNDS {
            self.tcp.send_owed();
            if self.tcp.out.is_empty() {
                return;
            }
            for (src, dst, seg) in core::mem::take(&mut self.tcp.out) {
                let _ = match (ipv6::v4(&src), ipv6::v4(&dst)) {
                    (Some(src), Some(dst)) => self.send_ip(Some(src), dst, 6, &seg, now),
                    _ => self.send6(Some(src), &dst, 0, 6, |_| seg, now).map(|_| ()),
                };
            }
        }
    }
}
