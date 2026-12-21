use alloc::collections::VecDeque;
use alloc::string::String;
use alloc::vec::Vec;

use super::mcast as mld;
use super::wire::{self, be16, be32};
use super::{Error, Ip, Mac, Packet, Stack, happened};
use crate::timer;

pub type Ip6 = [u8; 16];

pub const UNSPECIFIED: Ip6 = [0; 16];
pub const LOOPBACK: Ip6 = [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1];
const ALL_NODES: Ip6 = [0xFF, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1];
const ALL_ROUTERS: Ip6 = [0xFF, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 2];
const MLD_ROUTERS: Ip6 = [0xFF, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x16];
const LINK_PREFIX: Ip6 = [0xFE, 0x80, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];

const DAD_PROBES: u8 = 1;
const DAD_US: u64 = 1_000_000;
const RS_TRIES: u8 = 3;
const RS_US: u64 = 4_000_000;
const REPORTS: u8 = 2;
const REPORT_US: u64 = 1_000_000;
const NEIGH_ENTRIES: usize = 32;
const NEIGH_WAITING: usize = 16;
const NEIGH_TTL_US: u64 = 300_000_000;
const NEIGH_RETRY_US: u64 = 1_000_000;
const NEIGH_TRIES: u8 = 3;
const ERROR_GAP_US: u64 = 20_000;
const TWO_HOURS_US: u64 = 7_200_000_000;
const MAX_ADDRS: usize = 8;
const MAX_ROUTERS: usize = 4;
const MAX_PREFIXES: usize = 8;
const MAX_DNS: usize = 3;
const MIN_MTU: usize = 1280;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum State {
    Tentative,
    Preferred,
    Deprecated,
    Duplicate,
}

impl State {
    pub fn usable(self) -> bool {
        matches!(self, State::Preferred | State::Deprecated)
    }

    pub fn name(self) -> &'static str {
        match self {
            State::Tentative => "tentative",
            State::Preferred => "preferred",
            State::Deprecated => "deprecated",
            State::Duplicate => "dadfailed",
        }
    }
}

#[derive(Clone)]
pub struct Addr {
    pub ip: Ip6,
    pub prefix: u8,
    pub state: State,
    pub auto: bool,
    pub preferred: u64,
    pub valid: u64,
    pub(crate) probes: u8,
    pub(crate) at: u64,
}

struct Neigh {
    ip: Ip6,
    mac: Option<Mac>,
    at: u64,
    tries: u8,
}

pub struct V6 {
    pub addrs: Vec<Addr>,
    pub routers: Vec<(Ip6, u64)>,
    pub prefixes: Vec<(Ip6, u8, u64)>,
    pub dns: Vec<(Ip6, u64)>,
    pub hops: u8,
    pub mtu: u16,
    neigh: Vec<Neigh>,
    waiting: VecDeque<(Ip6, Vec<u8>)>,
    rs_left: u8,
    rs_at: u64,
    reports: u8,
    report_at: u64,
    quiet: u64,
}

fn us(v: u64) -> u64 {
    timer::us_to_ticks(v)
}

fn expiry(now: u64, secs: u32) -> u64 {
    if secs == u32::MAX { u64::MAX } else { now.saturating_add(us(secs as u64 * 1_000_000)) }
}

pub fn left(now: u64, until: u64) -> Option<u64> {
    (until != u64::MAX).then(|| timer::ticks_to_us(until.saturating_sub(now)) / 1_000_000)
}

pub fn at16(b: &[u8], at: usize) -> Ip6 {
    let mut a = [0u8; 16];
    a.copy_from_slice(&b[at..at + 16]);
    a
}

pub fn mapped(ip: Ip) -> Ip6 {
    let mut a = [0u8; 16];
    a[10] = 0xFF;
    a[11] = 0xFF;
    a[12..].copy_from_slice(&ip);
    a
}

pub fn v4(a: &Ip6) -> Option<Ip> {
    (a[..10] == [0; 10] && a[10] == 0xFF && a[11] == 0xFF).then(|| [a[12], a[13], a[14], a[15]])
}

pub fn mask_addr(a: &Ip6, prefix: u8) -> Ip6 {
    let mut out = *a;
    let full = (prefix / 8).min(16) as usize;
    for b in out.iter_mut().skip(full) {
        *b = 0;
    }
    if full < 16 && prefix % 8 != 0 {
        out[full] &= 0xFF << (8 - prefix % 8);
    }
    out
}

pub fn link_local(a: &Ip6) -> bool {
    a[0] == 0xFE && a[1] & 0xC0 == 0x80
}

pub fn multicast(a: &Ip6) -> bool {
    a[0] == 0xFF
}

pub fn link_scope(a: &Ip6) -> bool {
    link_local(a) || (multicast(a) && a[1] & 0x0F <= 2)
}

pub fn scope_name(a: &Ip6) -> &'static str {
    if *a == LOOPBACK {
        "host"
    } else if link_local(a) {
        "link"
    } else if a[0] == 0xFE && a[1] & 0xC0 == 0xC0 {
        "site"
    } else {
        "global"
    }
}

fn solicited(a: &Ip6) -> Ip6 {
    [0xFF, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0xFF, a[13], a[14], a[15]]
}

pub(super) fn multicast_mac(a: &Ip6) -> Mac {
    [0x33, 0x33, a[12], a[13], a[14], a[15]]
}


fn eui64(mac: Mac) -> [u8; 8] {
    [mac[0] ^ 2, mac[1], mac[2], 0xFF, 0xFE, mac[3], mac[4], mac[5]]
}

fn with_id(prefix: &Ip6, mac: Mac) -> Ip6 {
    let mut a = *prefix;
    a[8..].copy_from_slice(&eui64(mac));
    a
}

fn common(a: &Ip6, b: &Ip6) -> u32 {
    let x = u128::from_be_bytes(*a) ^ u128::from_be_bytes(*b);
    x.leading_zeros()
}

pub fn same_prefix(a: &Ip6, b: &Ip6, len: u8) -> bool {
    common(a, b) >= len.min(128) as u32
}

fn masked(a: &Ip6, len: u8) -> Ip6 {
    let mask = if len == 0 { 0 } else { u128::MAX << (128 - len.min(128) as u32) };
    (u128::from_be_bytes(*a) & mask).to_be_bytes()
}

pub fn show(a: Ip6) -> String {
    if let Some(ip) = v4(&a) {
        return alloc::format!("::ffff:{}", super::show(ip));
    }
    let g: Vec<u16> = a.as_chunks::<2>().0.iter().map(|c| u16::from_be_bytes(*c)).collect();
    let (mut best, mut run) = ((0, 0), (0, 0));
    for (k, &v) in g.iter().enumerate() {
        if v == 0 {
            if run.1 == 0 {
                run.0 = k;
            }
            run.1 += 1;
            if run.1 > best.1 {
                best = run;
            }
        } else {
            run.1 = 0;
        }
    }
    let hex = |s: &[u16]| s.iter().map(|v| alloc::format!("{v:x}")).collect::<Vec<_>>().join(":");
    if best.1 < 2 {
        return hex(&g);
    }
    alloc::format!("{}::{}", hex(&g[..best.0]), hex(&g[best.0 + best.1..]))
}

fn groups(part: &str, last: bool) -> Option<Vec<u16>> {
    let pieces: Vec<&str> = part.split(':').collect();
    let mut v = Vec::new();
    for (k, p) in pieces.iter().enumerate() {
        if last && k + 1 == pieces.len() && p.contains('.') {
            let ip = super::parse_ip(p)?;
            v.push(u16::from_be_bytes([ip[0], ip[1]]));
            v.push(u16::from_be_bytes([ip[2], ip[3]]));
        } else {
            if p.is_empty() || p.len() > 4 || !p.bytes().all(|b| b.is_ascii_hexdigit()) {
                return None;
            }
            v.push(u16::from_str_radix(p, 16).ok()?);
        }
    }
    Some(v)
}

pub fn parse(s: &str) -> Option<Ip6> {
    if s.len() < 2 || s.len() > 45 {
        return None;
    }
    let (head, tail) = match s.find("::") {
        Some(k) => (&s[..k], Some(&s[k + 2..])),
        None => (s, None),
    };
    if tail.is_some_and(|t| t.contains("::")) {
        return None;
    }
    let h = if head.is_empty() { Vec::new() } else { groups(head, tail.is_none())? };
    let t = match tail {
        Some(t) if !t.is_empty() => groups(t, true)?,
        _ => Vec::new(),
    };
    if (tail.is_none() && h.len() != 8) || (tail.is_some() && h.len() + t.len() > 7) {
        return None;
    }
    let mut g = [0u16; 8];
    g[..h.len()].copy_from_slice(&h);
    g[8 - t.len()..].copy_from_slice(&t);
    let mut a = [0u8; 16];
    for (k, v) in g.iter().enumerate() {
        a[2 * k..2 * k + 2].copy_from_slice(&v.to_be_bytes());
    }
    Some(a)
}

fn option(m: &[u8], mut off: usize, kind: u8) -> Option<Mac> {
    while off + 2 <= m.len() {
        let len = m[off + 1] as usize * 8;
        if len == 0 || off + len > m.len() {
            return None;
        }
        if m[off] == kind && len >= 8 {
            return Some([m[off + 2], m[off + 3], m[off + 4], m[off + 5], m[off + 6], m[off + 7]]);
        }
        off += len;
    }
    None
}

fn headers(mut next: u8, body: &[u8]) -> Option<(u8, usize, usize)> {
    let (mut off, mut ptr) = (0usize, 6usize);
    for _ in 0..8 {
        match next {
            0 | 43 | 60 => {
                let h = body.get(off..off + 4)?;
                if next == 43 && h[3] != 0 {
                    return None;
                }
                ptr = 40 + off;
                next = h[0];
                off += (h[1] as usize + 1) * 8;
                if off > body.len() {
                    return None;
                }
            }
            44 | 59 => return None,
            _ => return Some((next, off, ptr)),
        }
    }
    None
}

pub(super) fn finish(src: &Ip6, dst: &Ip6, mut m: Vec<u8>) -> Vec<u8> {
    m[2..4].copy_from_slice(&[0, 0]);
    let c = wire::checksum6(src, dst, 58, &m);
    m[2..4].copy_from_slice(&c.to_be_bytes());
    m
}

pub fn scope_of(a: &Ip6, i: usize) -> u32 {
    if link_scope(a) { i as u32 + 1 } else { 0 }
}

impl V6 {
    pub const fn new() -> Self {
        Self {
            addrs: Vec::new(),
            routers: Vec::new(),
            prefixes: Vec::new(),
            dns: Vec::new(),
            hops: 64,
            mtu: 1500,
            neigh: Vec::new(),
            waiting: VecDeque::new(),
            rs_left: 0,
            rs_at: u64::MAX,
            reports: 0,
            report_at: u64::MAX,
            quiet: 0,
        }
    }

    fn reset(&mut self) -> u64 {
        let dropped = self.waiting.len() as u64;
        *self = Self::new();
        dropped
    }

    pub(super) fn usable_ll(&self) -> Option<Ip6> {
        self.addrs.iter().find(|a| a.state.usable() && link_local(&a.ip)).map(|a| a.ip)
    }

    pub fn owns(&self, ip: &Ip6) -> bool {
        self.addrs.iter().any(|a| a.ip == *ip && a.state.usable())
    }

    /// Whether the interface has an address of this family that a report or a datagram could
    /// come from (RFC 3590 §3).
    pub(super) fn ready(&self) -> bool {
        self.addrs.iter().any(|a| a.state.usable())
    }

    pub fn global(&self) -> bool {
        self.addrs.iter().any(|a| a.state.usable() && !link_local(&a.ip))
    }

    fn source(&self, dst: &Ip6) -> Option<Ip6> {
        if link_scope(dst) {
            return self.usable_ll();
        }
        self.addrs.iter().filter(|a| a.state.usable() && !link_local(&a.ip)).max_by_key(|a| (a.state == State::Preferred, common(&a.ip, dst))).map(|a| a.ip)
    }

    fn on_link(&self, dst: &Ip6) -> bool {
        self.prefixes.iter().any(|(p, len, _)| same_prefix(p, dst, *len))
    }

    fn wants(&self, dst: &Ip6) -> bool {
        *dst == ALL_NODES || self.addrs.iter().any(|a| solicited(&a.ip) == *dst)
    }

    fn lookup(&self, ip: &Ip6) -> Option<Mac> {
        self.neigh.iter().find(|e| e.ip == *ip).and_then(|e| e.mac)
    }

    pub fn wake(&self) -> u64 {
        let mut w = u64::MAX;
        if self.rs_left > 0 {
            w = w.min(self.rs_at);
        }
        if self.reports > 0 {
            w = w.min(self.report_at);
        }
        for a in &self.addrs {
            if a.state == State::Tentative {
                w = w.min(a.at);
            }
            w = w.min(a.valid);
            if a.state == State::Preferred {
                w = w.min(a.preferred);
            }
        }
        for e in self.neigh.iter().filter(|e| e.mac.is_none()) {
            w = w.min(e.at + us(NEIGH_RETRY_US));
        }
        for t in self.routers.iter().map(|r| r.1).chain(self.prefixes.iter().map(|p| p.2)).chain(self.dns.iter().map(|d| d.1)) {
            w = w.min(t);
        }
        w
    }

    fn learn(&mut self, ip: Ip6, mac: Mac, now: u64, create: bool) -> bool {
        match self.neigh.iter_mut().find(|e| e.ip == ip) {
            Some(e) => {
                e.mac = Some(mac);
                e.at = now;
                e.tries = 0;
            }
            None if create => {
                if self.neigh.len() >= NEIGH_ENTRIES {
                    let oldest = self.neigh.iter().enumerate().min_by_key(|(_, e)| e.at).map_or(0, |(k, _)| k);
                    self.neigh.swap_remove(oldest);
                }
                self.neigh.push(Neigh { ip, mac: Some(mac), at: now, tries: 0 });
            }
            None => return false,
        }
        true
    }
}

impl Stack {
    pub(super) fn v6_up(&mut self, i: usize, now: u64) {
        let f = &mut self.ifaces[i];
        f.stats.dropped += f.v6.reset();
        let ip = with_id(&LINK_PREFIX, f.mac);
        f.v6.rs_left = RS_TRIES;
        self.v6_add(i, ip, 64, false, (u32::MAX, u32::MAX), now);
    }

    pub(super) fn v6_down(&mut self, i: usize) {
        let f = &mut self.ifaces[i];
        f.stats.dropped += f.v6.reset();
    }

    fn v6_add(&mut self, i: usize, ip: Ip6, prefix: u8, auto: bool, (valid, preferred): (u32, u32), now: u64) {
        let delay = us(self.rand() as u64 % 100_000);
        let v6 = &mut self.ifaces[i].v6;
        if v6.addrs.len() >= MAX_ADDRS || v6.addrs.iter().any(|a| a.ip == ip) {
            return;
        }
        v6.addrs.push(Addr { ip, prefix, state: State::Tentative, auto, preferred: expiry(now, preferred), valid: expiry(now, valid), probes: DAD_PROBES, at: now + delay });
        v6.reports = REPORTS;
        v6.report_at = now;
    }

    pub(super) fn v6_tick(&mut self, i: usize, now: u64) {
        if self.ifaces[i].v6.reports > 0 && now >= self.ifaces[i].v6.report_at {
            let v6 = &mut self.ifaces[i].v6;
            v6.reports -= 1;
            v6.report_at = if v6.reports > 0 { now + us(REPORT_US) } else { u64::MAX };
            self.mld_report(i, 4, now);
        }
        for k in 0..self.ifaces[i].v6.addrs.len() {
            let a = &mut self.ifaces[i].v6.addrs[k];
            if a.state != State::Tentative || now < a.at {
                continue;
            }
            if a.probes > 0 {
                a.probes -= 1;
                a.at = now + us(DAD_US);
                let target = a.ip;
                self.ns_send(i, target, true, now);
                continue;
            }
            a.state = if now < a.preferred { State::Preferred } else { State::Deprecated };
            let (ip, prefix, auto) = (a.ip, a.prefix, a.auto);
            if auto {
                crate::println!("net: {} inet6 {}/{prefix}", self.ifaces[i].dev.name(), show(ip));
            } else if self.ifaces[i].v6.rs_left > 0 {
                self.ifaces[i].v6.rs_at = now;
            }
            happened();
        }
        let v6 = &mut self.ifaces[i].v6;
        let before = (v6.addrs.len(), v6.routers.len(), v6.prefixes.len(), v6.dns.len());
        v6.addrs.retain(|a| now < a.valid);
        for a in v6.addrs.iter_mut().filter(|a| a.state == State::Preferred && now >= a.preferred) {
            a.state = State::Deprecated;
        }
        v6.routers.retain(|r| now < r.1);
        v6.prefixes.retain(|p| now < p.2);
        v6.dns.retain(|d| now < d.1);
        if before != (v6.addrs.len(), v6.routers.len(), v6.prefixes.len(), v6.dns.len()) {
            happened();
        }
        if v6.rs_left > 0 && now >= v6.rs_at {
            v6.rs_left -= 1;
            v6.rs_at = if v6.rs_left > 0 { now + us(RS_US) } else { u64::MAX };
            self.rs_send(i, now);
        }
        self.neigh_tick(i, now);
    }

    fn neigh_tick(&mut self, i: usize, now: u64) {
        let (retry, ttl) = (us(NEIGH_RETRY_US), us(NEIGH_TTL_US));
        let mut k = 0;
        while k < self.ifaces[i].v6.neigh.len() {
            let f = &mut self.ifaces[i];
            let e = &mut f.v6.neigh[k];
            match e.mac {
                Some(_) if now >= e.at + ttl => {
                    f.v6.neigh.swap_remove(k);
                    continue;
                }
                None if now >= e.at + retry && e.tries >= NEIGH_TRIES => {
                    let ip = e.ip;
                    f.v6.neigh.swap_remove(k);
                    let before = f.v6.waiting.len();
                    f.v6.waiting.retain(|w| w.0 != ip);
                    f.stats.dropped += (before - f.v6.waiting.len()) as u64;
                    continue;
                }
                None if now >= e.at + retry => {
                    e.tries += 1;
                    e.at = now;
                    let ip = e.ip;
                    self.ns_send(i, ip, false, now);
                }
                _ => {}
            }
            k += 1;
        }
    }

    pub(super) fn route6(&self, src: Option<Ip6>, dst: &Ip6, scope: u32) -> Result<(usize, Ip6, Ip6), Error> {
        let order: Vec<usize> = self.ranked().filter(|&i| self.ifaces[i].up && (scope == 0 || scope as usize == i + 1)).collect();
        // Every family takes the same look: the longest prefix wins, over the
        // tunnel routes, the physical on-link nets and a router default, and
        // at an equal length a tunnel goes before any physical answer. That
        // is what keeps a full AllowedIPs ::/0 from leaking the second family
        // out of the card while its owner waits.
        let mut via: Option<(u8, usize, Ip6, Ip6)> = None;
        let mut tun: Option<(u8, usize, Ip6, Ip6)> = None;
        let mut eth: Option<(u8, usize, Ip6, Ip6)> = None;
        for &i in &order {
            let f = &self.ifaces[i];
            let v6 = &f.v6;
            let from = match src {
                Some(s) if v6.owns(&s) && (!link_local(&s) || link_scope(dst)) => s,
                Some(_) => continue,
                None => match v6.source(dst) {
                    Some(s) => s,
                    None => continue,
                },
            };
            if f.l3 {
                // A tunnel answers for its own addresses and for the prefixes its owner
                // routed through it, and for nothing else: no group and no link-scope
                // address leaves by a point-to-point interface.
                if link_scope(dst) || multicast(dst) {
                    continue;
                }
                let mut hit = None;
                for (p, len) in &f.routes6 {
                    if same_prefix(p, dst, *len) && hit.is_none_or(|l: u8| *len >= l) {
                        hit = Some(*len);
                    }
                }
                for a in v6.addrs.iter().filter(|a| a.state.usable()) {
                    if a.prefix != 0 && same_prefix(&a.ip, dst, a.prefix) && hit.is_none_or(|l| a.prefix >= l) {
                        hit = Some(a.prefix);
                    }
                }
                if let Some(len) = hit
                    && tun.is_none_or(|(bl, _, _, _)| len >= bl)
                {
                    tun = Some((len, i, *dst, from));
                }
                continue;
            }
            // A group is reached on the link, whatever scope its address carries: a host with no
            // multicast route sends it out with the hop limit of one that stops it there
            // (RFC 3493 §5.2, RFC 3810 §5.1, RFC 4541 §2.1.2).
            if link_scope(dst) || multicast(dst) {
                return Ok((i, *dst, from));
            }
            let mut hit = None;
            for (p, len) in &f.routes6 {
                if same_prefix(p, dst, *len) && hit.is_none_or(|l: u8| *len >= l) {
                    hit = Some(*len);
                }
            }
            if v6.on_link(dst) {
                let len = v6.addrs.iter().filter(|a| a.state.usable() && same_prefix(&a.ip, dst, a.prefix)).map(|a| a.prefix).max();
                if let Some(len) = len
                    && hit.is_none_or(|l| len >= l)
                {
                    hit = Some(len);
                } else if hit.is_none() {
                    hit = Some(128);
                }
            }
            if let Some(len) = hit
                    && eth.is_none_or(|(bl, _, _, _)| len > bl)
            {
                eth = Some((len, i, *dst, from));
            }
            if via.is_none()
                && let Some(r) = v6.routers.first()
            {
                via = Some((0, i, r.0, from));
            }
        }
        if let Some((len, i, hop, from)) = tun
            && eth.is_none_or(|(el, _, _, _)| len >= el)
            && via.is_none_or(|(vl, _, _, _)| len >= vl)
        {
            return Ok((i, hop, from));
        }
        if let Some((_, i, hop, from)) = eth.or(via) {
            return Ok((i, hop, from));
        }
        if self.ifaces.iter().any(|f| f.up && f.v6.addrs.iter().any(|a| a.state.usable())) {
            Err(Error::Unreachable)
        } else {
            Err(Error::NoNetwork)
        }
    }

    pub(super) fn send6(&mut self, src: Option<Ip6>, dst: &Ip6, scope: u32, next: u8, build: impl FnOnce(&Ip6) -> Vec<u8>, now: u64) -> Result<Ip6, Error> {
        self.send6_hops(src, dst, scope, (next, None), build, now)
    }

    /// The same with a hop limit of the sender's own.
    pub(super) fn send6_hops(&mut self, src: Option<Ip6>, dst: &Ip6, scope: u32, (next, hops): (u8, Option<u8>), build: impl FnOnce(&Ip6) -> Vec<u8>, now: u64) -> Result<Ip6, Error> {
        if self.local(dst) {
            let from = src.unwrap_or(*dst);
            let payload = build(&from);
            self.loop6((from, *dst), next, &payload, now);
            return Ok(from);
        }
        let (i, hop, from) = self.route6(src, dst, scope)?;
        let payload = build(&from);
        self.fw_out6(i, (&from, dst), next, &payload)?;
        let hops = hops.unwrap_or(if multicast(dst) { 1 } else { self.ifaces[i].v6.hops });
        if hops != 0 {
            self.emit6(i, hop, (&from, dst), next, hops, &payload, now);
        }
        Ok(from)
    }

    fn loop6(&mut self, (src, dst): (Ip6, Ip6), next: u8, payload: &[u8], now: u64) {
        match next {
            6 => self.loop_tcp(src, dst, payload, now),
            17 => self.loop_udp((src, dst), payload),
            58 if payload.len() >= 8 && wire::checksum6(&src, &dst, 58, payload) == 0 => {
                self.raw_in(true, Packet { from: src, port: 0, scope: 0, hops: 64, data: payload.to_vec(), to: dst, link: 0, tos: 0 }, payload);
                match payload[0] {
                    128 => {
                        let mut r = payload.to_vec();
                        r[0] = 129;
                        let _ = self.send6(Some(dst), &src, 0, 58, |s| finish(s, &src, r), now);
                    }
                    129 => self.echo_in(src, (be16(payload, 4), be16(payload, 6)), 64, payload.len(), now),
                    _ => {}
                }
            }
            _ => {}
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn emit6(&mut self, i: usize, hop: Ip6, (src, dst): (&Ip6, &Ip6), next: u8, hops: u8, payload: &[u8], now: u64) {
        let packet = wire::ipv6(src, dst, next, hops, payload);
        if self.ifaces[i].l3 {
            self.tun_send(i, &packet);
            return;
        }
        if multicast(&hop) {
            self.transmit(i, multicast_mac(&hop), 0x86DD, &packet);
            return;
        }
        let f = &mut self.ifaces[i];
        if let Some(mac) = f.v6.lookup(&hop) {
            self.transmit(i, mac, 0x86DD, &packet);
            return;
        }
        if f.v6.waiting.len() >= NEIGH_WAITING {
            f.v6.waiting.pop_front();
            f.stats.dropped += 1;
        }
        f.v6.waiting.push_back((hop, packet));
        if f.v6.neigh.iter().any(|e| e.ip == hop) {
            return;
        }
        if f.v6.neigh.len() >= NEIGH_ENTRIES {
            let oldest = f.v6.neigh.iter().enumerate().min_by_key(|(_, e)| e.at).map_or(0, |(k, _)| k);
            f.v6.neigh.swap_remove(oldest);
        }
        f.v6.neigh.push(Neigh { ip: hop, mac: None, at: now, tries: 1 });
        self.ns_send(i, hop, false, now);
    }

    fn release(&mut self, i: usize, ip: &Ip6, mac: Mac) {
        let f = &mut self.ifaces[i];
        if !f.v6.waiting.iter().any(|w| w.0 == *ip) {
            return;
        }
        let (ready, rest): (VecDeque<_>, VecDeque<_>) = core::mem::take(&mut f.v6.waiting).into_iter().partition(|w| w.0 == *ip);
        f.v6.waiting = rest;
        for (_, packet) in ready {
            self.transmit(i, mac, 0x86DD, &packet);
        }
    }

    fn icmp6_link(&mut self, i: usize, (src, dst): (&Ip6, &Ip6), hops: u8, m: Vec<u8>, now: u64) {
        let m = finish(src, dst, m);
        self.emit6(i, *dst, (src, dst), 58, hops, &m, now);
    }

    fn ns_send(&mut self, i: usize, target: Ip6, dad: bool, now: u64) {
        let v6 = &self.ifaces[i].v6;
        let src = if dad { UNSPECIFIED } else { v6.source(&target).or_else(|| v6.usable_ll()).unwrap_or(UNSPECIFIED) };
        let mut m = alloc::vec![135, 0, 0, 0, 0, 0, 0, 0];
        m.extend_from_slice(&target);
        if src != UNSPECIFIED {
            m.extend_from_slice(&[1, 1]);
            m.extend_from_slice(&self.ifaces[i].mac);
        }
        self.icmp6_link(i, (&src, &solicited(&target)), 255, m, now);
    }

    fn na_send(&mut self, i: usize, target: Ip6, to: Ip6, mac: Option<Mac>, now: u64) {
        let solicited_flag = if multicast(&to) { 0 } else { 0x40 };
        let mut m = alloc::vec![136, 0, 0, 0, solicited_flag | 0x20, 0, 0, 0];
        m.extend_from_slice(&target);
        m.extend_from_slice(&[2, 1]);
        m.extend_from_slice(&self.ifaces[i].mac);
        let m = finish(&target, &to, m);
        match mac {
            Some(mac) if !multicast(&to) => {
                let packet = wire::ipv6(&target, &to, 58, 255, &m);
                self.transmit(i, mac, 0x86DD, &packet);
            }
            _ => self.emit6(i, to, (&target, &to), 58, 255, &m, now),
        }
    }

    fn rs_send(&mut self, i: usize, now: u64) {
        let src = self.ifaces[i].v6.usable_ll().unwrap_or(UNSPECIFIED);
        let mut m = alloc::vec![133, 0, 0, 0, 0, 0, 0, 0];
        if src != UNSPECIFIED {
            m.extend_from_slice(&[1, 1]);
            m.extend_from_slice(&self.ifaces[i].mac);
        }
        self.icmp6_link(i, (&src, &ALL_ROUTERS), 255, m, now);
    }

    fn mld_report(&mut self, i: usize, record: u8, now: u64) {
        let v6 = &self.ifaces[i].v6;
        let mut groups: Vec<Ip6> = Vec::new();
        for g in v6.addrs.iter().filter(|a| a.state != State::Duplicate).map(|a| solicited(&a.ip)) {
            if !groups.contains(&g) {
                groups.push(g);
            }
        }
        if groups.is_empty() {
            return;
        }
        let src = v6.usable_ll().unwrap_or(UNSPECIFIED);
        let mut m = alloc::vec![143, 0, 0, 0, 0, 0];
        m.extend_from_slice(&(groups.len() as u16).to_be_bytes());
        for g in &groups {
            m.extend_from_slice(&[record, 0, 0, 0]);
            m.extend_from_slice(g);
        }
        let m = finish(&src, &MLD_ROUTERS, m);
        let mut p = alloc::vec![58, 0, 5, 2, 0, 0, 1, 0];
        p.extend_from_slice(&m);
        self.emit6(i, MLD_ROUTERS, (&src, &MLD_ROUTERS), 0, 1, &p, now);
    }

    fn duplicate(&mut self, i: usize, ip: &Ip6) {
        let Some(a) = self.ifaces[i].v6.addrs.iter_mut().find(|a| a.ip == *ip) else { return };
        a.state = State::Duplicate;
        crate::println!("net: {} inet6 {} is already used by another computer", self.ifaces[i].dev.name(), show(*ip));
        happened();
    }

    pub(super) fn ip6_input(&mut self, i: usize, smac: Mac, p: &[u8], now: u64) {
        // The card's own source address is not ours to accept; a tunnel has
        // no medium and no such rule, for its owner writes packets that
        // carry this interface's own address as the frame source by right.
        let loops = smac == self.ifaces[i].mac && !self.ifaces[i].l3;
        if p.len() < 40 || p[0] >> 4 != 6 || loops || !self.ifaces[i].up {
            return;
        }
        let len = be16(p, 4) as usize;
        if 40 + len > p.len() {
            return;
        }
        let p = &p[..40 + len];
        let (src, dst, hops) = (at16(p, 8), at16(p, 24), p[7]);
        let v6 = &self.ifaces[i].v6;
        let joined = self.ifaces[i].mcast.count() != 0 && self.ifaces[i].mcast.member(&dst);
        if src == LOOPBACK || multicast(&src) || v4(&src).is_some() || !(v6.owns(&dst) || joined || (multicast(&dst) && v6.wants(&dst))) {
            return;
        }
        let Some((next, off, ptr)) = headers(p[6], &p[40..]) else { return };
        let data = &p[40 + off..];
        if !self.fw_in6(i, (src, dst), next, data, p, now) {
            return;
        }
        match next {
            58 => {
                // The Router Alert option in the Hop-by-Hop header is what makes a querier
                // look at an MLD message at all, and it has to be the first extension header
                // for us to look (RFC 2710 §3.7, RFC 3810 §5.1, §5.2, RFC 2113).
                // RFC 3810 §7.1 and RFC 2710 §6 ask for the Router Alert where RFC 2113 §4 says to
                // put it, in the Hop-by-Hop options header. The next-header value is what says the
                // header is there; the option itself may sit behind another one, so the header's
                // options are walked and both the type and the length of the one we want are checked
                // (RFC 2113 §2.1, §3, and RFC 2460 §4.3.1's Pad1, PadN and End).
                let alert = router_alert6(p);
                self.icmp6_input(i, (smac, alert), (src, dst), hops, data, now);
            }
            6 if !multicast(&dst) => {
                let rnd = self.rand();
                self.tcp.input(src, dst, data, now, rnd);
                happened();
            }
            17 => self.udp6_input(i, (src, dst), hops, data, p, now),
            _ if !multicast(&dst) => self.icmp6_error(i, (4, 1), ptr as u32, p, now),
            _ => {}
        }
    }

    fn udp6_input(&mut self, i: usize, (src, dst): (Ip6, Ip6), hops: u8, u: &[u8], packet: &[u8], now: u64) {
        if u.len() < 8 {
            return;
        }
        let len = be16(u, 4) as usize;
        if len < 8 || len > u.len() || be16(u, 6) == 0 || wire::checksum6(&src, &dst, 17, &u[..len]) != 0 {
            return;
        }
        let got = Packet { from: src, port: be16(u, 0), scope: scope_of(&src, i), hops, data: u[8..len].to_vec(), to: dst, link: i as u32 + 1, tos: packet[0] << 4 | packet[1] >> 4 };
        if !self.udp_deliver((dst, be16(u, 2)), multicast(&dst), got) && !multicast(&dst) {
            self.icmp6_error(i, (1, 4), 0, packet, now);
        }
    }

    fn icmp6_error(&mut self, i: usize, (kind, code): (u8, u8), param: u32, packet: &[u8], now: u64) {
        let (src, dst) = (at16(packet, 8), at16(packet, 24));
        if multicast(&dst) || src == UNSPECIFIED || multicast(&src) || now < self.ifaces[i].v6.quiet {
            return;
        }
        self.ifaces[i].v6.quiet = now + us(ERROR_GAP_US);
        let mut m = alloc::vec![kind, code, 0, 0];
        m.extend_from_slice(&param.to_be_bytes());
        m.extend_from_slice(&packet[..packet.len().min(MIN_MTU - 48)]);
        let _ = self.send6(Some(dst), &src, scope_of(&src, i), 58, |from| finish(from, &src, m), now);
    }

    fn icmp6_input(&mut self, i: usize, (smac, alert): (Mac, bool), (src, dst): (Ip6, Ip6), hops: u8, m: &[u8], now: u64) {
        if m.len() < 4 || wire::checksum6(&src, &dst, 58, m) != 0 {
            return;
        }
        let scope = scope_of(&src, i);
        self.raw_in(true, Packet { from: src, port: 0, scope, hops, data: m.to_vec(), to: dst, link: i as u32 + 1, tos: 0 }, m);
        match m[0] {
            128 if m.len() >= 8 => {
                let mut r = m.to_vec();
                r[0] = 129;
                let from = if multicast(&dst) { None } else { Some(dst) };
                let _ = self.send6(from, &src, scope, 58, |s| finish(s, &src, r), now);
            }
            129 if m.len() >= 8 => self.echo_in(src, (be16(m, 4), be16(m, 6)), hops, m.len(), now),
            130 | 131 | 132 | 143 => {
                // What a query or a report has to stand is checked in `mcast::hear6`, where those
                // checks are tested. A message that fails them is not acted on (RFC 2710 §4, §6,
                // RFC 3810 §6.2, §7).
                match mld::hear6(hops, alert, &src, &dst, self.ifaces[i].v6.owns(&src), m) {

                    Some(mld::In::Query(q)) => {
                        // The answer to a query goes out somewhere inside the delay it gave, at a
                        // moment drawn from ours, so that the hosts of a link do not all answer in
                        // the same microsecond (RFC 2710 §4, RFC 3810 §8.2, RFC 3376 §9.1).
                        let (rnd, delay) = (self.rand(), us(self.rand() as u64 % 500_000));
                        let f = &mut self.ifaces[i];
                        f.v6.reports = f.v6.reports.max(1);
                        f.v6.report_at = f.v6.report_at.min(now + delay);
                        f.mcast.query6(&q, crate::net::mcast_now(), rnd);
                    }
                    Some(mld::In::Heard(v)) => {
                        // A report of another host stands for the group it names, in the versions
                        // that suppress at all and for nothing else; which reports count as
                        // another host's is decided in `mld::hear6` (RFC 2710 §4, RFC 3810 §8.2.2).
                        let f = &mut self.ifaces[i];
                        for g in v {
                            f.mcast.reported(&g);
                        }
                    }
                    None => {}
                }
            }
            134 if hops == 255 && m[1] == 0 && link_local(&src) => self.ra_input(i, src, m, now),
            135 if hops == 255 && m[1] == 0 => self.ns_input(i, smac, (src, dst), m, now),
            136 if hops == 255 && m[1] == 0 => self.na_input(i, dst, m, now),
            1 if m.len() >= 48 + 8 && m[8 + 6] == 6 => {
                let inner = &m[8..];
                let e = if m[1] == 4 { Error::Refused } else { Error::Unreachable };
                if self.tcp.unreachable((at16(inner, 8), be16(inner, 40)), (at16(inner, 24), be16(inner, 42)), e) {
                    happened();
                }
            }
            _ => {}
        }
    }

    fn ns_input(&mut self, i: usize, smac: Mac, (src, dst): (Ip6, Ip6), m: &[u8], now: u64) {
        if m.len() < 24 {
            return;
        }
        let target = at16(m, 8);
        let slla = option(m, 24, 1);
        let dad = src == UNSPECIFIED;
        if multicast(&target) || (dad && (dst != solicited(&target) || slla.is_some())) {
            return;
        }
        let Some(state) = self.ifaces[i].v6.addrs.iter().find(|a| a.ip == target).map(|a| a.state) else { return };
        if state == State::Tentative && dad {
            self.duplicate(i, &target);
            return;
        }
        if !state.usable() {
            return;
        }
        if dad {
            self.na_send(i, target, ALL_NODES, None, now);
            return;
        }
        let mac = slla.unwrap_or(smac);
        if self.ifaces[i].v6.learn(src, mac, now, true) {
            self.release(i, &src, mac);
        }
        self.na_send(i, target, src, Some(mac), now);
    }

    fn na_input(&mut self, i: usize, dst: Ip6, m: &[u8], now: u64) {
        if m.len() < 24 {
            return;
        }
        let target = at16(m, 8);
        if multicast(&target) || (multicast(&dst) && m[4] & 0x40 != 0) {
            return;
        }
        if let Some(state) = self.ifaces[i].v6.addrs.iter().find(|a| a.ip == target).map(|a| a.state) {
            if state == State::Tentative {
                self.duplicate(i, &target);
            }
            return;
        }
        let Some(mac) = option(m, 24, 2) else { return };
        if self.ifaces[i].v6.learn(target, mac, now, false) {
            self.release(i, &target, mac);
        }
    }

    fn ra_input(&mut self, i: usize, src: Ip6, m: &[u8], now: u64) {
        if m.len() < 16 {
            return;
        }
        let lifetime = be16(m, 6) as u32;
        let v6 = &mut self.ifaces[i].v6;
        v6.rs_left = 0;
        v6.rs_at = u64::MAX;
        if m[4] != 0 {
            v6.hops = m[4];
        }
        v6.routers.retain(|r| r.0 != src);
        if lifetime > 0 && v6.routers.len() < MAX_ROUTERS {
            v6.routers.push((src, expiry(now, lifetime)));
        }
        let mut slaac = Vec::new();
        let mut router_mac = None;
        let mut off = 16;
        while off + 2 <= m.len() {
            let len = m[off + 1] as usize * 8;
            if len == 0 || off + len > m.len() {
                break;
            }
            let o = &m[off..off + len];
            off += len;
            match o[0] {
                1 if len >= 8 => router_mac = Some([o[2], o[3], o[4], o[5], o[6], o[7]]),
                3 if len == 32 => {
                    let (plen, flags, valid, preferred) = (o[2], o[3], be32(o, 4), be32(o, 8));
                    let prefix = masked(&at16(o, 16), plen);
                    if link_local(&prefix) || preferred > valid || plen > 128 {
                        continue;
                    }
                    if flags & 0x80 != 0 {
                        v6.prefixes.retain(|p| (p.0, p.1) != (prefix, plen));
                        if valid > 0 && v6.prefixes.len() < MAX_PREFIXES {
                            v6.prefixes.push((prefix, plen, expiry(now, valid)));
                        }
                    }
                    if flags & 0x40 != 0 && plen == 64 {
                        slaac.push((prefix, valid, preferred));
                    }
                }
                5 if len == 8 => {
                    let mtu = be32(o, 4) as usize;
                    if (MIN_MTU..=1500).contains(&mtu) {
                        v6.mtu = mtu as u16;
                    }
                }
                25 if len >= 24 => {
                    let life = be32(o, 4);
                    for a in o[8..].as_chunks::<16>().0 {
                        v6.dns.retain(|d| d.0 != *a);
                        if life > 0 && v6.dns.len() < MAX_DNS {
                            v6.dns.push((*a, expiry(now, life)));
                        }
                    }
                }
                _ => {}
            }
        }
        if let Some(mac) = router_mac
            && self.ifaces[i].v6.learn(src, mac, now, true)
        {
            self.release(i, &src, mac);
        }
        for (prefix, valid, preferred) in slaac {
            self.slaac(i, prefix, (valid, preferred), now);
        }
        happened();
    }

    fn slaac(&mut self, i: usize, prefix: Ip6, (valid, preferred): (u32, u32), now: u64) {
        let mac = self.ifaces[i].mac;
        let v6 = &mut self.ifaces[i].v6;
        if let Some(a) = v6.addrs.iter_mut().find(|a| a.auto && same_prefix(&a.ip, &prefix, 64)) {
            a.preferred = expiry(now, preferred);
            let remaining = a.valid.saturating_sub(now);
            let offered = expiry(now, valid).saturating_sub(now);
            if offered > us(TWO_HOURS_US) || offered > remaining {
                a.valid = expiry(now, valid);
            } else if remaining > us(TWO_HOURS_US) {
                a.valid = now + us(TWO_HOURS_US);
            }
            if a.state == State::Deprecated && now < a.preferred {
                a.state = State::Preferred;
            }
            return;
        }
        if valid == 0 {
            return;
        }
        self.v6_add(i, with_id(&prefix, mac), 64, true, (valid, preferred), now);
    }

    pub(super) fn v6_dns(&self) -> Vec<(Ip6, u32)> {
        let mut v = Vec::new();
        for i in self.ranked() {
            let f = &self.ifaces[i];
            if !f.up {
                continue;
            }
            for (d, _) in &f.v6.dns {
                let s = (*d, scope_of(d, i));
                if !v.contains(&s) {
                    v.push(s);
                }
            }
        }
        v
    }
}

/// The Router Alert in the Hop-by-Hop options header of an IPv6 datagram, which is RFC 2711 §3's
/// option: type 5, length 2, and a value of zero, RFC 2113 §2.2 having made the one value that means
/// "every router on the subnet, look at this" and 0x0001 the reserved one that means nobody. MLD
/// requires it of every message (RFC 2710 §6, RFC 3810 §7.1) and IGMP of the IPv4 datagrams that
/// need it (RFC 2113 §4), and RFC 2113 §4 is explicit that a datagram whose option is not understood
/// is forwarded and not attended to, which for us means not taken for a query at all. The option may
/// sit behind another one, so the header's options are walked (RFC 2460 §4.3.1's Pad1, PadN and End
/// of Options) instead of one fixed offset being trusted.
fn router_alert6(p: &[u8]) -> bool {
    if p.len() < 48 || p[6] != 0 {
        return false;
    }
    // The header is type, the length in 8-octet units over and above the first, then the options.
    let mut at = 40 + 2;
    let end = 40 + 8 * (usize::from(p[41]) + 1);
    let end = end.min(p.len());
    while at + 2 <= end {
        match p[at] {
            1 => at += 1,                             // Pad1, one octet long by §4.3.1
            0 => break,                              // End of Options
            5 => {
                if p[at + 1] == 2 && at + 5 <= end && p[at + 2] == 0 && p[at + 3] == 0 {
                    return true;
                }
                at += 2 + usize::from(p[at + 1]);
            }
            n => {
                let len = usize::from(p[at + 1]);
                if len == 0 && n != 0 {
                    break;                           // a zero length that is not End is a broken walk
                }
                at += 2 + len;
            }
        }
    }
    false
}
