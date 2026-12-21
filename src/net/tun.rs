//! A layer-3 tunnel interface: `/dev/net/tun` as the public Linux user interface asks for it,
//! and the queue that ties one to the IP stack.
//!
//! The device is an `Iface` of the stack like any other, with three differences written down
//! here rather than hidden: it carries IP packets and not Ethernet frames (no ARP, no
//! neighbour discovery, so `Iface::l3` says so and the send and receive paths take the short
//! road), it has no carrier of its own (it is up when its owner says `up` and the owning
//! descriptor is open, and gone the moment that descriptor closes), and its addresses, routes
//! and MTU come from the owner instead of from DHCP or a router advertisement.
//!
//! Cost when no tunnel exists: nothing runs. Every hook is a branch on `Iface::l3` beside a
//! loop that already walks by interface count, and the interface list carries no tunnel row
//! until someone opens the file. A blocked reader waits on a wake key, not polling: the
//! stack rings that key for every packet it queues.

use alloc::collections::VecDeque;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};

use super::{Device, Iface, Ip, Ip6, Stack};
use crate::syscall;
use crate::timer;

/// Queues are bounded by count and by bytes, and what does not fit is dropped and counted.
const RX_MAX: usize = 256;
const RX_BYTES_MAX: usize = 1 << 20;
/// One packet of any kind is no bigger than this, from either side.
pub const PACKET_MAX: usize = 65_535;
/// How many tunnels one machine may hold at once, living or queued for reuse.
pub const MAX_TUN: usize = 8;
pub const MTU_DEFAULT: u16 = 1420;
const MTU_MIN: u16 = 128;
const MTU_MAX: u16 = 65_535;
/// Routes and addresses a single owner may install. AllowedIPs lists in practice hold a
/// handful; a configuration that wants more than this is refused at the word that overflows.
pub const ROUTE_MAX: usize = 64;
const ADDR_MAX: usize = 8;
const DNS_MAX: usize = 3;

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

/// What a tunnel looks like to the stack, kept under the stack's own lock so that a send
/// reaching the queue and a read taking it off cannot be half-done from either side.
pub struct State {
    /// The interface's name, kept beside the state so the owner can be told what it
    /// holds without the stack's list being walked for it.
    pub name: String,
    /// IP packets the stack has sent, waiting to be read. Bounded by `RX_MAX` and
    /// `RX_BYTES_MAX`; overflow drops the new packet and counts it.
    pub rx: VecDeque<Vec<u8>>,
    pub rx_bytes: usize,
    /// Names this tunnel for as long as the slot lives; a descriptor carries the token.
    pub ifid: u64,
    pub generation: u32,
    /// The process that made the tunnel. The interface goes when its descriptor goes.
    pub pid: u64,
    /// `up` as the owner asked for it, which is what the interface becomes while the
    /// descriptor is open.
    pub want_up: bool,
    /// Whether the owning descriptor is open. Close it and the interface dies, packets
    /// and all.
    pub open: bool,
    pub mtu: u16,
    pub addr4: Option<(Ip, u8)>,
    pub addrs6: Vec<(Ip6, u8)>,
    pub routes4: Vec<(Ip, u8)>,
    pub routes6: Vec<(Ip6, u8)>,
    pub dns: Vec<Ip>,
    pub dns6: Vec<Ip6>,
    /// What the queue had to drop for want of room, kept beside the interface's own counts.
    pub drops: u64,
    /// The host routes this tunnel asked the physical interface to keep around it
    /// (`phyroute`), each with the next hop of the row it found there when it took
    /// the place, if any. The tunnel owns its rows: it takes them back when the
    /// interface dies, so a daemon that crashes leaves no road through a dead
    /// default — and it gives back what `ip route add` had written before.
    pub phy: Vec<(String, Ip, u8, Ip, Option<Ip>)>,
}

/// The smallest MTU among the tunnels that are up, kept as a single number so that the
/// one reader that needs it at connection setup (the TCP MSS) costs an atomic load and
/// not a lap of the interface table. 1500 while no tunnel exists.
static MIN_L3_MTU: core::sync::atomic::AtomicU16 = core::sync::atomic::AtomicU16::new(1500);

fn refresh_min(s: &Stack) {
    let m = s.ifaces.iter().filter(|f| f.l3 && f.up).map(|f| f.mtu).min().unwrap_or(1500);
    MIN_L3_MTU.store(m, Ordering::Relaxed);
}

impl State {
    fn new(name: &str, ifid: u64) -> State {
        State {
            name: name.to_string(),
            rx: VecDeque::new(),
            rx_bytes: 0,
            ifid,
            generation: 0,
            pid: 0,
            want_up: false,
            open: true,
            mtu: MTU_DEFAULT,
            addr4: None,
            addrs6: Vec::new(),
            routes4: Vec::new(),
            routes6: Vec::new(),
            dns: Vec::new(),
            dns6: Vec::new(),
            drops: 0,
            phy: Vec::new(),
        }
    }
}

/// The `Device` of a tunnel: a name and the answer that says the rows below it speak IP.
/// Everything else the trait asks is empty because the stack asks an l3 interface nothing:
/// it is polled for nothing, and the wake it owes is the owner's read.
pub struct TunDev {
    name: String,
}

impl TunDev {
    pub fn new(name: &str) -> TunDev {
        TunDev { name: name.to_string() }
    }
}

impl Device for TunDev {
    fn name(&self) -> &str {
        &self.name
    }

    fn mac(&self) -> [u8; 6] {
        [0; 6]
    }

    fn link_up(&self) -> bool {
        false
    }

    fn transmit(&mut self, _frame: &[u8]) -> bool {
        false
    }

    fn receive(&mut self) -> Option<Vec<u8>> {
        None
    }

    fn poll(&mut self, _now: u64) {}

    fn next_wake(&self, _now: u64) -> u64 {
        u64::MAX
    }

    fn quiet(&self, _now: u64) -> bool {
        true
    }
}

fn token(ifid: u64, generation: u32) -> u64 {
    (ifid << 32) | generation as u64
}

fn split(token: u64) -> (u64, u32) {
    (token >> 32, token as u32)
}

/// The wake key of one tunnel, for a poller parked on its descriptor.
pub fn key(token: u64) -> usize {
    0x7d00_0000_0000_0000 | token as usize
}

fn same_name(name: &str) -> bool {
    !name.is_empty() && name.len() <= 15 && name.bytes().all(|b| b.is_ascii_alphanumeric())
}

impl Stack {
    fn tun_slot(&self, token: u64) -> Option<usize> {
        let (ifid, g) = split(token);
        self.ifaces.iter().position(|f| f.tun.as_ref().is_some_and(|t| t.ifid == ifid && t.generation == g))
    }

    /// The one place an `Iface` grows a tunnel row. A dead tunnel row keeps its
    /// place in the list — the place is the interface's number — so the next
    /// tunnel wears an empty one if there is one, and only when there is none
    /// does the list grow. Returns the slot and the token.
    fn tun_new(&mut self, name: &str, pid: u64) -> Option<(usize, u64)> {
        if self.ifaces.iter().any(|f| f.tun.is_some() && f.dev.name() == name) {
            return None;
        }
        if self.ifaces.iter().filter(|f| f.tun.is_some()).count() >= MAX_TUN {
            return None;
        }
        let ifid = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let state = State::new(name, ifid);
        let mtu = state.mtu;
        let slot = match self.ifaces.iter().position(|f| f.l3 && f.tun.is_none()) {
            Some(i) => {
                let f = &mut self.ifaces[i];
                f.dev = alloc::boxed::Box::new(TunDev::new(name));
                f.tun = Some(state);
                f.up = false;
                f.mtu = mtu;
                i
            }
            None => {
                self.ifaces.push(Iface::tunnel(TunDev::new(name), state));
                self.ifaces.len() - 1
            }
        };
        self.ifaces[slot].tun.as_mut()?.pid = pid;
        super::COUNT.store(self.ifaces.len(), Ordering::Release);
        Some((slot, token(ifid, 0)))
    }

    /// The tunnel's descriptor is gone: the interface, its address, its routes and everything
    /// still queued on it. The row goes dead where it stands — the numbers of the rows behind
    /// it are kept, because IPv6 scope ids and multicast joins hold them — unless it is the
    /// last, in which case the list shrinks. The next poll lap sees nothing of this turn and
    /// counts nothing that is not there.
    fn tun_kill(&mut self, token: u64) {
        let Some(i) = self.tun_slot(token) else { return };
        let f = &mut self.ifaces[i];
        let gone = f.tun.take();
        let gone_phy: Vec<(alloc::string::String, Ip, u8, Option<Ip>)> = gone.as_ref().map_or(Vec::new(), |t| t.phy.iter().map(|(d, n, p, _, sav)| (d.clone(), *n, *p, *sav)).collect());
        f.stats.dropped += gone.map_or(0, |t| t.rx.len() as u64);
        f.tunnel_dead();
        if i + 1 == self.ifaces.len() {
            self.ifaces.pop();
        }
        for (dev, net, prefix, saved) in &gone_phy {
            // The exception route lives on the physical interface, so it outlives
            // the tunnel row unless this turn takes it back — and whatever was
            // under it comes back with it.
            let _ = super::del_static_route_on(self, dev, *net, *prefix);
            if let Some(gw) = saved {
                let _ = super::add_static_route_on(self, dev, *net, *prefix, *gw);
            }
        }
        super::COUNT.store(self.ifaces.len(), Ordering::Release);
        refresh_min(self);
        super::happened();
    }

    /// Whether the interface and what the owner wants of it have come apart, the only test the
    /// poll lap makes for a tunnel (there is no carrier to watch).
    pub(super) fn tun_link(&mut self, i: usize) -> bool {
        let want = self.ifaces[i].tun.as_ref().is_some_and(|t| t.open && t.want_up);
        if want == self.ifaces[i].up {
            return false;
        }
        if want {
            self.tun_up(i);
        } else {
            self.tun_down(i);
        }
        true
    }

    /// Apply the owner's setting: address, routes, MTU and the addresses of the other family.
    /// Nothing goes on the wire: there is no ARP to ask and no advertisement to wait for.
    fn tun_up(&mut self, i: usize) {
        let f = &mut self.ifaces[i];
        let Some(t) = f.tun.as_ref() else { return };
        let (mtu, addr4) = (t.mtu, t.addr4);
        let (dns, routes4, routes6, addrs6, dns6) = (t.dns.clone(), t.routes4.clone(), t.routes6.clone(), t.addrs6.clone(), t.dns6.clone());
        f.up = true;
        f.forget();
        f.mtu = mtu;
        f.addr = addr4;
        // No gateway on a tunnel: its prefixes are the routes, and its own packets
        // still leave by whatever physical interface held the default before.
        f.gateway = None;
        f.dns = dns;
        f.routes4 = routes4;
        f.routes6 = routes6;
        for (ip, prefix) in addrs6 {
            f.v6.addrs.push(super::ipv6::Addr { ip, prefix, state: super::ipv6::State::Preferred, auto: false, preferred: u64::MAX, valid: u64::MAX, probes: 0, at: u64::MAX });
        }
        f.v6.dns = dns6.iter().map(|d| (*d, u64::MAX)).collect();
        f.v6.mtu = mtu.max(1280);
        refresh_min(self);
        super::happened();
    }

    fn tun_down(&mut self, i: usize) {
        let f = &mut self.ifaces[i];
        f.up = false;
        f.stats.dropped += f.tun.as_ref().map_or(0, |t| t.rx.len() as u64);
        if let Some(t) = f.tun.as_mut() {
            t.rx.clear();
            t.rx_bytes = 0;
        }
        f.forget();
        refresh_min(self);
        super::happened();
    }

    /// One packet the stack owes the tunnel: after routing and the filter, in place of a frame.
    /// The queue is bounded twice over, and a packet that fits neither bound is dropped and
    /// counted rather than growing anything.
    pub(super) fn tun_send(&mut self, i: usize, packet: &[u8]) {
        let f = &mut self.ifaces[i];
        let Some(t) = f.tun.as_mut() else { return };
        if !f.up || !t.open {
            f.stats.dropped += 1;
            t.drops += 1;
            return;
        }
        // A packet wider than the interface is a bug in the sender's own
        // clamp, and the answer to it is the counter `netstat -i` reads back.
        // Dropping it in silence is what turned a wrong MSS into a connection
        // that hung at the same byte for four minutes and looked like a
        // traffic-analysis problem from the outside.
        if packet.len() > t.mtu as usize {
            f.stats.dropped += 1;
            t.drops += 1;
            return;
        }
        if t.rx.len() >= RX_MAX || t.rx_bytes + packet.len() > RX_BYTES_MAX {
            f.stats.dropped += 1;
            t.drops += 1;
            return;
        }
        let len = packet.len();
        t.rx.push_back(packet.to_vec());
        t.rx_bytes += len;
        f.stats.tx_packets += 1;
        f.stats.tx_bytes += len as u64;
        // One stir per packet, whoever is listening on the other end of
        // it. A reader parked in `read` and a reader parked in `poll`
        // both take the same wake; nothing that is owed a packet may
        // sleep through its arrival, and a queue that is already full is
        // exactly when the reader on the other end must be woken hardest.
        wake_reader(token(t.ifid, t.generation));
    }

    /// One packet the owner wrote, straight into the input path of the interface it belongs to,
    /// on the calling core and under the lock the rest of the input path already runs under.
    fn tun_input(&mut self, i: usize, packet: &[u8], now: u64) {
        let f = &mut self.ifaces[i];
        f.stats.rx_packets += 1;
        f.stats.rx_bytes += packet.len() as u64;
        match packet.first().map(|b| b >> 4) {
            Some(4) if packet.len() >= 20 => self.ip_input(i, packet, now),
            Some(6) if packet.len() >= 40 => {
                let smac = f.mac;
                self.ip6_input(i, smac, packet, now);
            }
            _ => {}
        }
    }
}

/// Waking a parked reader is the shell's business; the net layer keeps no pointer into it and
/// names this hook once, the same way the stack lets `resolv.conf` be written by the RAM disk.
fn wake_reader(token: u64) {
    crate::shell::files::stir(key(token));
}

/// The kernel's half of `open("/dev/net/tun")` for a caller that may make a tunnel. The name
/// comes with `TUNSETIFF`, so opening the file itself makes nothing: this is what that ioctl
/// calls. `Err(EBUSY)` when the name is taken, `Err(ENOSPC)` at `MAX_TUN`.
pub fn attach(name: &str, pid: u64) -> Result<u64, i32> {
    if !same_name(name) {
        return Err(syscall::EINVAL as i32);
    }
    let mut s = super::NET.lock();
    match s.tun_new(name, pid) {
        Some((_, token)) => {
            super::happened();
            Ok(token)
        }
        None if s.ifaces.iter().any(|f| f.tun.is_some() && f.dev.name() == name) => Err(syscall::EBUSY as i32),
        None => Err(syscall::ENOSPC as i32),
    }
}

/// The last descriptor for a tunnel closed. The interface is gone with it.
pub fn close(token: u64) {
    super::NET.lock().tun_kill(token);
}

/// The name and flags a `TUNGETIFF` answers with.
pub fn iface(token: u64) -> Option<(String, u16)> {
    let s = super::NET.read();
    let i = s.tun_slot(token)?;
    let f = &s.ifaces[i];
    f.tun.as_ref()?;
    Some((f.dev.name().to_string(), if f.up { 0x1001 } else { 0x0001 }))
}

/// What `poll` says about one descriptor. A closed tunnel reads end-of-file so a parked
/// reader cannot sleep through its own death.
pub fn poll_state(token: u64) -> (bool, bool, bool) {
    let s = super::NET.read();
    match s.tun_slot(token).and_then(|i| s.ifaces[i].tun.as_ref()) {
        None => (true, false, true),
        Some(t) => (!t.rx.is_empty(), s.tun_slot(token).is_some_and(|i| s.ifaces[i].up), false),
    }
}

/// One packet for the owner to read. `None` with a live tunnel means nothing was queued.
pub fn read(token: u64, max: usize) -> Option<Vec<u8>> {
    let mut s = super::NET.lock();
    let i = s.tun_slot(token)?;
    let t = s.ifaces[i].tun.as_mut()?;
    let packet = t.rx.pop_front()?;
    t.rx_bytes -= packet.len();
    // No counting here: this is traffic the machine SENT out through the
    // interface, and the way out already counted it. A read is not a receipt.
    Some(if packet.len() > max { packet[..max].to_vec() } else { packet })
}

/// One packet from the owner. The whole write is one packet, as on Linux. Returns the bytes
/// taken, or the errno the case asks for: `EIO` when the tunnel is not up, `EMSGSIZE` past the
/// MTU, `EINVAL` for something that is not an IP packet.
pub fn write(token: u64, packet: &[u8]) -> Result<usize, i32> {
    use syscall::{EINVAL, EIO, EMSGSIZE};
    if packet.len() > PACKET_MAX {
        return Err(EMSGSIZE as i32);
    }
    if packet.len() < 20 {
        return Err(EINVAL as i32);
    }
    let mut s = super::NET.lock();
    let i = s.tun_slot(token).ok_or(EIO as i32)?;
    if !s.ifaces[i].up {
        return Err(EIO as i32);
    }
    if packet.len() > s.ifaces[i].mtu as usize {
        return Err(EMSGSIZE as i32);
    }
    let now = timer::now();
    s.tun_input(i, packet, now);
    Ok(packet.len())
}

/// Does this token still name a live tunnel? For the descriptor's bookkeeping.
pub fn alive(token: u64) -> bool {
    super::NET.read().tun_slot(token).is_some()
}

/// `ioctl(TUNSETCONF)` with a text command, the settings a tunnel needs and that no netlink
/// of ours has to imitate to carry them: `up`, `down`, `mtu N`, `addr A/P`, `noaddr`,
/// `addr6 A/P`, `noaddr6 A`, `route P/LEN`, `delroute P/LEN`, `route6 P/LEN`,
/// `delroute6 P/LEN`, `dns A[,A...]`, `dns6 A[,...]`, `phyroute DEV A/P via G`,
/// `phydelroute DEV A/P` and `show`. Answers the line as applied, or the reason it
/// was not. `phyroute` is the exemption a full tunnel needs: a route through a
/// physical interface, which is what carries the tunnel's own encrypted packets;
/// it is the same table `ip route add` writes, reachable here because the owner of
/// a tunnel is the only program that can know its endpoint. A row it replaces is
/// kept and put back when the exemption goes away.
pub fn configure(token: u64, text: &str) -> Result<String, String> {
    let mut s = super::NET.lock();
    let i = s.tun_slot(token).ok_or("no such tunnel")?;
    let line = text.trim();
    let (verb, rest) = match line.split_once(char::is_whitespace) {
        Some((v, r)) => (v, r.trim()),
        None => (line, ""),
    };
    if matches!(verb, "up" | "down") {
        if let Some(t) = s.ifaces.get_mut(i).and_then(|f| f.tun.as_mut()) {
            t.want_up = verb == "up";
        }
        s.tun_link(i);
        return Ok(String::from(verb));
    }
    if verb == "show" {
        let t = s.ifaces[i].tun.as_ref().ok_or("no such tunnel")?;
        let mut out = alloc::format!("{}: {}", t.name, if s.ifaces[i].up { "up" } else { "down" });
        if let Some((ip, p)) = t.addr4 {
            out += &alloc::format!(" addr {}/{}", super::show(ip), p);
        }
        for (ip, p) in &t.addrs6 {
            out += &alloc::format!(" addr6 {}/{}", super::ipv6::show(*ip), p);
        }
        out += &alloc::format!(" mtu {}", t.mtu);
        if !t.dns.is_empty() {
            out += &alloc::format!(" dns {}", t.dns.iter().map(|d| super::show(*d)).collect::<alloc::vec::Vec<_>>().join(","));
        }
        if !t.routes4.is_empty() {
            out += &alloc::format!(" route {}", t.routes4.iter().map(|(n, p)| alloc::format!("{}/{}", super::show(*n), p)).collect::<alloc::vec::Vec<_>>().join(","));
        }
        if !t.routes6.is_empty() {
            out += &alloc::format!(" route6 {}", t.routes6.iter().map(|(n, p)| alloc::format!("{}/{}", super::ipv6::show(*n), p)).collect::<alloc::vec::Vec<_>>().join(","));
        }
        if !t.dns6.is_empty() {
            out += &alloc::format!(" dns6 {}", t.dns6.iter().map(|d| super::ipv6::show(*d)).collect::<alloc::vec::Vec<_>>().join(","));
        }
        for f in s.ifaces.iter() {
            if f.tun.is_none() && f.up && f.gateway.is_some() {
                out += &alloc::format!(" gateway {} dev {}", super::show(f.gateway.unwrap()), f.dev.name());
                break;
            }
        }
        return Ok(out);
    }
    if verb == "phyroute" || verb == "phydelroute" {
        let mut words = rest.split_whitespace();
        let (Some(dev), Some(dest), Some(via), Some(gw)) = (words.next(), words.next(), words.next(), words.next()) else {
            return Err(alloc::format!("{verb} DEV DEST/P VIA GW"));
        };
        if !matches!(via, "via") {
            return Err(alloc::format!("{verb}: expected via"));
        }
        let (net, prefix) = parse4(dest).ok_or(alloc::format!("{verb}: {dest}: not a prefix"))?;
        let gw = parse_ip4(gw).ok_or(alloc::format!("{verb}: {gw}: not an address"))?;
        // What is in the table before the change, and what this tunnel had
        // stashed there last time it took this place.
        let gw_before = s.ifaces.iter().find(|f| f.dev.name() == dev).and_then(|f| f.static4.iter().find(|(n, p, _)| *n == net && *p == prefix).map(|(_, _, g)| *g));
        let prior = s.ifaces[i].tun.as_ref().and_then(|t| t.phy.iter().find(|(d, n, p, _, _)| d == dev && *n == net && *p == prefix).map(|(_, _, _, _, sav)| *sav));
        let changed = if verb == "phydelroute" {
            super::del_static_route_on(&mut s, dev, net, prefix)
        } else {
            super::add_static_route_on(&mut s, dev, net, prefix, gw)
        };
        let mut restore: Option<Ip> = None;
        match changed {
            Ok(()) => {
                if let Some(t) = s.ifaces[i].tun.as_mut() {
                    t.phy.retain(|(d, n, p, _, _)| !(d == dev && *n == net && *p == prefix));
                    if verb == "phyroute" {
                        // The row under the exemption, once: what we stashed beats
                        // what we find now, and our own row is not worth keeping.
                        let saved = match (prior, gw_before) {
                            (Some(Some(sav)), _) => Some(sav),
                            (_, Some(g)) if g != gw => Some(g),
                            _ => None,
                        };
                        t.phy.push((alloc::string::String::from(dev), net, prefix, gw, saved));
                    } else {
                        restore = prior.flatten();
                    }
                }
                if let Some(gw0) = restore {
                    // put back what was there before the tunnel stepped over it
                    let _ = super::add_static_route_on(&mut s, dev, net, prefix, gw0);
                }
                return Ok(alloc::format!("{verb} {rest}"));
            }
            Err(e) => return Err(alloc::string::String::from(e)),
        }
    }
    let up = s.ifaces[i].up;
    let mut resync = false;
    let answer = {
        let t = s.ifaces[i].tun.as_mut().ok_or("no such tunnel")?;
        match verb {
            "mtu" => {
                let n: u16 = rest.parse().map_err(|_| "mtu wants a number")?;
                if !(MTU_MIN..=MTU_MAX).contains(&n) {
                    return Err(alloc::format!("mtu {n}: out of range {MTU_MIN} to {MTU_MAX}"));
                }
                t.mtu = n;
                resync = true;
                Ok(alloc::format!("mtu {n}"))
            }
            "addr" => {
                let v = parse4(rest).ok_or("addr wants A.B.C.D/P")?;
                t.addr4 = Some(v);
                resync = true;
                Ok(alloc::format!("addr {rest}"))
            }
            "noaddr" => {
                t.addr4 = None;
                resync = true;
                Ok(String::from("noaddr"))
            }
            "addr6" => {
                let v = parse6(rest).ok_or("addr6 wants ADDR/PREFIX")?;
                if !t.addrs6.contains(&v) {
                    if t.addrs6.len() >= ADDR_MAX {
                        return Err(alloc::format!("no room for another address, {ADDR_MAX} at most"));
                    }
                    t.addrs6.push(v);
                }
                resync = true;
                Ok(alloc::format!("addr6 {rest}"))
            }
            "noaddr6" => {
                let (ip, _) = parse6(rest).ok_or("noaddr6 wants ADDR")?;
                t.addrs6.retain(|(a, _)| *a != ip);
                resync = true;
                Ok(alloc::format!("noaddr6 {rest}"))
            }
            "route" | "delroute" => {
                let v = parse4(rest).ok_or("route wants A.B.C.D/LEN")?;
                if verb == "route" {
                    if !t.routes4.contains(&v) {
                        if t.routes4.len() >= ROUTE_MAX {
                            return Err(alloc::format!("no room for another route, {ROUTE_MAX} at most"));
                        }
                        t.routes4.push(v);
                    }
                } else {
                    t.routes4.retain(|r| *r != v);
                }
                resync = true;
                Ok(alloc::format!("{verb} {rest}"))
            }
            "route6" | "delroute6" => {
                let v = parse6(rest).ok_or("route6 wants ADDR/PREFIX")?;
                if verb == "route6" {
                    if !t.routes6.contains(&v) {
                        if t.routes6.len() >= ROUTE_MAX {
                            return Err(alloc::format!("no room for another route, {ROUTE_MAX} at most"));
                        }
                        t.routes6.push(v);
                    }
                } else {
                    t.routes6.retain(|r| *r != v);
                }
                resync = true;
                Ok(alloc::format!("{verb} {rest}"))
            }
            "dns" => {
                let v: Vec<Ip> = rest
                    .split([',', ' '])
                    .filter(|p| !p.is_empty())
                    .map(|p| parse_ip4(p).ok_or(alloc::format!("dns {p}: not an address")))
                    .collect::<Result<_, _>>()?;
                if v.len() > DNS_MAX {
                    return Err(alloc::format!("dns: {DNS_MAX} servers at most"));
                }
                t.dns = v;
                resync = true;
                Ok(alloc::format!("dns {rest}"))
            }
            "dns6" => {
                let v: Vec<Ip6> = rest
                    .split([',', ' '])
                    .filter(|p| !p.is_empty())
                    .map(|p| super::ipv6::parse(p).ok_or(alloc::format!("dns6 {p}: not an address")))
                    .collect::<Result<_, _>>()?;
                if v.len() > DNS_MAX {
                    return Err(alloc::format!("dns6: {DNS_MAX} servers at most"));
                }
                t.dns6 = v;
                resync = true;
                Ok(alloc::format!("dns6 {rest}"))
            }
            other => Err(alloc::format!("unknown command {other}")),
        }
    };
    if resync && up {
        s.tun_up(i);
    }
    answer
}

fn parse4(text: &str) -> Option<(Ip, u8)> {
    let (ip, len) = text.split_once('/')?;
    let len: u8 = len.parse().ok().filter(|p| *p <= 32)?;
    Some((parse_ip4(ip)?, len))
}

fn parse_ip4(text: &str) -> Option<Ip> {
    let mut ip = [0u8; 4];
    let mut parts = text.split('.');
    for b in ip.iter_mut() {
        let p = parts.next()?;
        if p.is_empty() || p.len() > 3 || !p.bytes().all(|c| c.is_ascii_digit()) {
            return None;
        }
        *b = p.parse().ok()?;
    }
    parts.next().is_none().then_some(ip)
}

fn parse6(text: &str) -> Option<(Ip6, u8)> {
    let (ip, len) = text.split_once('/')?;
    let len: u8 = len.parse().ok().filter(|p| *p <= 128)?;
    Some((super::ipv6::parse(ip)?, len))
}

/// How many tunnels the stack holds, which is the only test any per-lap loop makes for them.
pub fn count() -> usize {
    super::NET.read().ifaces.iter().filter(|f| f.l3).count()
}

/// The cap the TCP MSS bows to: the smallest MTU among the tunnels that are up. An
/// atomic load; 1500 with no tunnel, and no tunnel is what every machine without one
/// pays for this feature.
pub fn min_mtu() -> u16 {
    MIN_L3_MTU.load(Ordering::Relaxed)
}
