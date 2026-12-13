use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU16, AtomicU64, Ordering};

use super::ipv6::{self, at16};
use super::wire::{self, be16, be32, ip_at};
use super::{Error, Ip, Ip6, NET, Stack, happened};
use crate::sync::SpinLock;
use crate::{println, timer};

pub mod rules;
pub mod settings;
pub mod state;

pub use rules::{FIREWALL_ANCHOR, ParseError};
pub use settings::{DEFAULT_CONF, Firewall};
use rules::{Action, Dir, Policy};
use state::{Counted, Filter, Inner, Pkt, Verdict};

pub const ETC_CONF: &str = "/etc/pf.conf";
const CONF_FILE: &str = "pf.conf";
const FW_FILE: &str = "firewall.conf";
const SSHD_PORT_FILE: &str = "/root/.dropbear/port";
const LOG_PER_SECOND: u64 = 20;
const RETURNS_PER_SECOND: u64 = 100;
const ICMP6_QUOTE: usize = 1232;

static PF: SpinLock<Option<Filter>> = SpinLock::new(None);
static FW: SpinLock<Option<Firewall>> = SpinLock::new(None);
static ANCHOR_TEXT: SpinLock<String> = SpinLock::new(String::new());
static ON: AtomicBool = AtomicBool::new(false);
static STEALTH: AtomicBool = AtomicBool::new(false);
static SKIP: AtomicBool = AtomicBool::new(false);
static LOG_AT: AtomicU64 = AtomicU64::new(0);
static LOG_N: AtomicU64 = AtomicU64::new(0);
static RET_AT: AtomicU64 = AtomicU64::new(0);
static RET_N: AtomicU64 = AtomicU64::new(0);
static SSHD_SEEN: AtomicU16 = AtomicU16::new(settings::SSHD_PORT);

fn now_ms() -> u64 {
    timer::ticks_to_us(timer::now()) / 1000
}

fn with<R>(f: impl FnOnce(&mut Filter) -> R) -> R {
    let mut g = PF.lock();
    f(g.get_or_insert_with(Filter::new))
}

pub fn enabled() -> bool {
    ON.load(Ordering::Relaxed)
}

pub fn stealth() -> bool {
    STEALTH.load(Ordering::Relaxed)
}

pub fn firewall() -> Firewall {
    let fw = FW.lock().clone().unwrap_or_default();
    refresh_anchor(&fw);
    fw
}

fn sync_flags() {
    let on = with(|f| f.enabled);
    let quiet = FW.lock().as_ref().is_some_and(|f| f.stealth);
    ON.store(on, Ordering::Relaxed);
    STEALTH.store(on && quiet, Ordering::Relaxed);
    happened();
}

fn budget(at: &AtomicU64, n: &AtomicU64, max: u64) -> bool {
    let sec = now_ms() / 1000;
    if at.swap(sec, Ordering::Relaxed) != sec {
        n.store(0, Ordering::Relaxed);
    }
    n.fetch_add(1, Ordering::Relaxed) < max
}

fn note(text: &str) {
    if budget(&LOG_AT, &LOG_N, LOG_PER_SECOND) {
        crate::console::log_line(&format!("pf: {text}"));
    }
}

fn saved(name: &str) -> Option<String> {
    let data = crate::vfs::with(|v| v.load_saved(name, |d| core::str::from_utf8(d).is_ok())).flatten()?;
    String::from_utf8(data).ok()
}

fn save(name: &str, text: &str) -> bool {
    crate::vfs::with(|v| v.can_save() && v.save(name, text.as_bytes()).is_ok()).unwrap_or(false)
}

pub fn can_save() -> bool {
    crate::vfs::with(|v| v.can_save()).unwrap_or(false)
}

pub fn sshd_port() -> u16 {
    let Some(data) = crate::vfs::with(|v| v.resolve(crate::vfs::ROOT, SSHD_PORT_FILE).and_then(|id| v.read(id)).ok()) else {
        return SSHD_SEEN.load(Ordering::Relaxed);
    };
    let port = data.and_then(|d| core::str::from_utf8(&d).ok().and_then(|t| t.trim().parse().ok())).filter(|p| *p > 0).unwrap_or(settings::SSHD_PORT);
    SSHD_SEEN.store(port, Ordering::Relaxed);
    port
}

pub fn follow_sshd() {
    firewall();
}

pub fn blocks_tcp_in(port: u16) -> bool {
    if !enabled() {
        return false;
    }
    follow_sshd();
    let (iface, ip) = super::interfaces().into_iter().find_map(|i| i.addr.map(|(a, _)| (i.name, a))).unwrap_or_else(|| (String::from("eth0"), [0; 4]));
    let dst = ipv6::mapped(ip);
    let p = Pkt { dir: Dir::In, iface: &iface, v6: false, src: ipv6::mapped([192, 0, 2, 1]), dst, proto: 6, sport: 49152, dport: port, flags: rules::SYN, icmp: None, len: 44, inner: None };
    let mine = |a: &Ip6| *a == dst;
    with(|f| !passes(f, &p, &mine))
}

fn passes(f: &Filter, p: &Pkt, mine: &dyn Fn(&Ip6) -> bool) -> bool {
    if f.options.skip.iter().any(|s| s == p.iface) {
        return true;
    }
    let mut pass = true;
    for c in &f.main {
        let list: &[Counted] = match &c.rule.anchor {
            Some(_) if c.rule.dir.is_some_and(|d| d != p.dir) => continue,
            Some(name) => f.anchors.iter().find(|a| &a.name == name).map_or(&[], |a| &a.rules),
            None => core::slice::from_ref(c),
        };
        for r in list.iter().filter(|r| state::matches(&r.rule, p, mine)) {
            pass = r.rule.action != Action::Block;
            if r.rule.quick {
                return pass;
            }
        }
    }
    pass
}

fn refresh_anchor(fw: &Firewall) {
    let text = fw.anchor(sshd_port());
    let mut last = ANCHOR_TEXT.lock();
    if *last == text {
        return;
    }
    let rules = rules::parse(&text).map(|s| s.rules).unwrap_or_default();
    with(|f| f.load_anchor(FIREWALL_ANCHOR, rules));
    *last = text;
}

pub fn load_config() {
    let fw = saved(FW_FILE).map(|t| Firewall::parse(&t)).unwrap_or_default();
    let text = saved(CONF_FILE).unwrap_or_else(|| DEFAULT_CONF.to_string());
    crate::ramfs::put_etc("pf.conf", &text);
    let set = match rules::parse(&text) {
        Ok(s) => s,
        Err(e) => {
            println!("pf: {ETC_CONF}:{}: {}; using the built-in rules", e.line, e.text);
            rules::parse(DEFAULT_CONF).unwrap_or_default()
        }
    };
    let count = set.rules.len();
    with(|f| f.load(set));
    *FW.lock() = Some(fw.clone());
    refresh_anchor(&fw);
    if fw.enabled {
        start();
        println!("pf: enabled with {count} rules from {ETC_CONF}{}", if fw.stealth { ", stealth mode" } else { "" });
    }
}

fn start() -> bool {
    let conns = NET.read().tcp.connections();
    let now = now_ms();
    let changed = with(|f| {
        let changed = f.enable(now);
        if changed {
            for (local, remote, out) in conns {
                f.adopt(local, remote, out, now);
            }
        }
        changed
    });
    sync_flags();
    changed
}

fn keep(change: impl FnOnce(&mut Firewall)) -> bool {
    let text = {
        let mut g = FW.lock();
        let fw = g.get_or_insert_with(Firewall::default);
        change(fw);
        fw.text()
    };
    save(FW_FILE, &text)
}

pub fn enable() -> bool {
    refresh_anchor(&firewall());
    let changed = start();
    keep(|f| f.enabled = true);
    changed
}

pub fn disable() -> bool {
    let changed = with(|f| f.disable());
    keep(|f| f.enabled = false);
    sync_flags();
    changed
}

pub fn set_firewall(new: Firewall) -> bool {
    let on = new.enabled;
    let saved = keep(|f| *f = new.clone());
    refresh_anchor(&new);
    if on {
        start();
    } else {
        with(|f| f.disable());
    }
    sync_flags();
    saved
}

pub fn check_rules(text: &str) -> Result<usize, ParseError> {
    rules::parse(text).map(|s| s.rules.len())
}

pub fn load_rules(text: &str, anchor: Option<&str>) -> Result<usize, ParseError> {
    let set = rules::parse(text)?;
    let n = set.rules.len();
    match anchor {
        Some(name) => {
            with(|f| f.load_anchor(name, set.rules));
            if name == FIREWALL_ANCHOR {
                ANCHOR_TEXT.lock().clear();
            }
        }
        None => with(|f| f.load(set)),
    }
    Ok(n)
}

pub fn keep_boot_rules(text: &str) -> bool {
    crate::ramfs::put_etc("pf.conf", text);
    save(CONF_FILE, text)
}

pub fn rules_text(verbose: u8, anchor: Option<&str>) -> Option<Vec<String>> {
    with(|f| match anchor {
        Some(a) => f.anchor_text(a, verbose),
        None => Some(f.rules_text(verbose)),
    })
}

pub fn states_text(verbose: bool) -> Vec<String> {
    let now = now_ms();
    with(|f| f.states_text(now, verbose))
}

pub fn info_text() -> Vec<String> {
    let now = now_ms();
    with(|f| f.info_text(now))
}

pub fn timeouts_text() -> Vec<String> {
    with(|f| f.timeouts_text())
}

pub fn options_text() -> Vec<String> {
    with(|f| rules::options_text(&f.options))
}

pub fn flush_rules(anchor: Option<&str>) {
    with(|f| match anchor {
        Some(a) => f.load_anchor(a, Vec::new()),
        None => f.clear_rules(),
    });
    if anchor == Some(FIREWALL_ANCHOR) {
        ANCHOR_TEXT.lock().clear();
    }
}

pub fn flush_states() -> usize {
    with(|f| f.flush_states())
}

pub fn zero() {
    with(|f| f.reset_counters());
}

pub fn state_limit() -> u32 {
    with(|f| f.options.states)
}

pub fn anchors() -> Vec<String> {
    with(|f| f.anchors.iter().map(|a| format!("  {}", a.name)).collect())
}

pub fn summary() -> (usize, u64) {
    with(|f| {
        let c = &f.counters.packets;
        (f.state_count(), c[0][0][1] + c[0][1][1])
    })
}

fn ports(proto: u8, v6: bool, t: &[u8]) -> Option<(u16, u16)> {
    match proto {
        6 | 17 if t.len() >= 4 => Some((be16(t, 0), be16(t, 2))),
        1 | 58 if proto == state::icmp_proto(v6) && t.len() >= 8 && matches!(t[0], 0 | 8 | 128 | 129) => Some((be16(t, 4), be16(t, 4))),
        6 | 17 | 1 | 58 => None,
        _ => Some((0, 0)),
    }
}

fn inner(v6: bool, b: &[u8]) -> Option<Inner> {
    if !v6 {
        if b.len() < 20 || b[0] >> 4 != 4 {
            return None;
        }
        let ihl = (b[0] & 15) as usize * 4;
        let proto = b[9];
        let (sport, dport) = ports(proto, false, b.get(ihl..)?)?;
        return Some(Inner { src: ipv6::mapped(ip_at(b, 12)), dst: ipv6::mapped(ip_at(b, 16)), proto, sport, dport });
    }
    if b.len() < 40 || b[0] >> 4 != 6 {
        return None;
    }
    let proto = b[6];
    let (sport, dport) = ports(proto, true, &b[40..])?;
    Some(Inner { src: at16(b, 8), dst: at16(b, 24), proto, sport, dport })
}

#[allow(clippy::too_many_arguments)]
fn describe<'a>(dir: Dir, iface: &'a str, v6: bool, (src, dst): (Ip6, Ip6), proto: u8, body: &[u8], len: usize) -> Option<Pkt<'a>> {
    let mut p = Pkt { dir, iface, v6, src, dst, proto, sport: 0, dport: 0, flags: 0, icmp: None, len: len as u32, inner: None };
    match proto {
        6 => {
            if body.len() < 20 {
                return None;
            }
            (p.sport, p.dport, p.flags) = (be16(body, 0), be16(body, 2), body[13]);
        }
        17 => {
            if body.len() < 8 {
                return None;
            }
            (p.sport, p.dport) = (be16(body, 0), be16(body, 2));
        }
        1 | 58 if proto == state::icmp_proto(v6) => {
            if body.len() < 4 {
                return None;
            }
            p.icmp = Some((body[0], body[1]));
            if p.echo() {
                if body.len() < 8 {
                    return None;
                }
                (p.sport, p.dport) = (be16(body, 4), be16(body, 4));
            } else if p.error() {
                p.inner = body.get(8..).and_then(|b| inner(v6, b));
            }
        }
        _ => {}
    }
    Some(p)
}

fn rst(from: &Ip6, to: &Ip6, seg: &[u8]) -> Vec<u8> {
    let (sport, dport, seq, ack, flags) = (be16(seg, 0), be16(seg, 2), be32(seg, 4), be32(seg, 8), seg[13]);
    let off = ((seg[12] >> 4) as usize * 4).clamp(20, seg.len());
    let len = (seg.len() - off) as u32 + u32::from(flags & rules::SYN != 0) + u32::from(flags & rules::FIN != 0);
    let mut r = alloc::vec![0u8; 20];
    r[0..2].copy_from_slice(&dport.to_be_bytes());
    r[2..4].copy_from_slice(&sport.to_be_bytes());
    if flags & rules::ACK != 0 {
        r[4..8].copy_from_slice(&ack.to_be_bytes());
        r[13] = rules::RST;
    } else {
        r[8..12].copy_from_slice(&seq.wrapping_add(len).to_be_bytes());
        r[13] = rules::RST | rules::ACK;
    }
    r[12] = 5 << 4;
    let c = wire::seg_checksum(from, to, 6, &r);
    r[16..18].copy_from_slice(&c.to_be_bytes());
    r
}

struct Seen {
    verdict: Verdict,
    essential: bool,
    flags: u8,
    sport: u16,
    dport: u16,
    echo_request: bool,
}

impl Stack {
    fn owns_any(&self, a: &Ip6) -> bool {
        match ipv6::v4(a) {
            Some(ip) => self.ifaces.iter().any(|f| f.addr.is_some_and(|(x, _)| x == ip)),
            None => self.ifaces.iter().any(|f| f.v6.owns(a)),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn judge(&self, i: usize, dir: Dir, v6: bool, ends: (Ip6, Ip6), proto: u8, body: &[u8], len: usize) -> Option<Seen> {
        let name = self.ifaces[i].dev.name();
        let iface = if name.starts_with("lo") { "lo0" } else { name };
        let Some(p) = describe(dir, iface, v6, ends, proto, body, len) else {
            with(|f| f.counters.short += 1);
            return None;
        };
        let mine = |a: &Ip6| self.owns_any(a);
        let d = with(|f| f.check(&p, now_ms(), &mine));
        if let Some(l) = &d.log {
            note(l);
        }
        Some(Seen { verdict: d.verdict, essential: state::always(&p), flags: p.flags, sport: p.sport, dport: p.dport, echo_request: p.echo_request() })
    }

    pub(super) fn fw_in4(&mut self, i: usize, packet: &[u8], now: u64) -> bool {
        if !ON.load(Ordering::Relaxed) {
            return true;
        }
        let ihl = (packet[0] & 15) as usize * 4;
        let ends = (ipv6::mapped(ip_at(packet, 12)), ipv6::mapped(ip_at(packet, 16)));
        self.fw_in(i, false, ends, packet[9], &packet[ihl..], packet, now)
    }

    pub(super) fn fw_in6(&mut self, i: usize, ends: (Ip6, Ip6), next: u8, data: &[u8], packet: &[u8], now: u64) -> bool {
        if !ON.load(Ordering::Relaxed) {
            return true;
        }
        self.fw_in(i, true, ends, next, data, packet, now)
    }

    #[allow(clippy::too_many_arguments)]
    fn fw_in(&mut self, i: usize, v6: bool, (src, dst): (Ip6, Ip6), proto: u8, body: &[u8], packet: &[u8], now: u64) -> bool {
        let Some(s) = self.judge(i, Dir::In, v6, (src, dst), proto, body, packet.len()) else { return false };
        let quiet = STEALTH.load(Ordering::Relaxed);
        match s.verdict {
            Verdict::Block(policy) => {
                if policy == Policy::Return && !quiet && !state::group(&dst) && budget(&RET_AT, &RET_N, RETURNS_PER_SECOND) {
                    SKIP.store(true, Ordering::Relaxed);
                    self.fw_return(i, v6, (src, dst), proto, (s.flags, body), packet, now);
                    SKIP.store(false, Ordering::Relaxed);
                }
                false
            }
            Verdict::Pass if s.essential || !quiet => true,
            Verdict::Pass => match proto {
                _ if s.echo_request => false,
                6 => self.tcp.accepts((&dst, s.dport), (&src, s.sport)),
                17 => state::group(&dst) || self.udp.iter().any(|u| u.port == s.dport && if v6 { u.v6 } else { u.v4 }),
                1 | 58 => true,
                _ => !v6,
            },
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn fw_return(&mut self, i: usize, v6: bool, (src, dst): (Ip6, Ip6), proto: u8, (flags, body): (u8, &[u8]), packet: &[u8], now: u64) {
        match (proto, v6) {
            (6, _) if flags & rules::RST != 0 => {}
            (6, false) => {
                let seg = rst(&dst, &src, body);
                if let (Some(a), Some(b)) = (ipv6::v4(&dst), ipv6::v4(&src)) {
                    let _ = self.send_ip(Some(a), b, 6, &seg, now);
                }
            }
            (6, true) => {
                let seg = rst(&dst, &src, body);
                let _ = self.send6(Some(dst), &src, ipv6::scope_of(&src, i), 6, |_| seg, now);
            }
            (17, false) => {
                let ihl = (packet[0] & 15) as usize * 4;
                let mut m = alloc::vec![3, 3, 0, 0, 0, 0, 0, 0];
                m.extend_from_slice(&packet[..(ihl + 8).min(packet.len())]);
                let c = wire::checksum(&m);
                m[2..4].copy_from_slice(&c.to_be_bytes());
                if let (Some(a), Some(b)) = (ipv6::v4(&dst), ipv6::v4(&src)) {
                    let _ = self.send_ip(Some(a), b, 1, &m, now);
                }
            }
            (17, true) => {
                let mut m = alloc::vec![1, 4, 0, 0, 0, 0, 0, 0];
                m.extend_from_slice(&packet[..packet.len().min(ICMP6_QUOTE)]);
                let _ = self.send6(Some(dst), &src, ipv6::scope_of(&src, i), 58, |from| ipv6::finish(from, &src, m), now);
            }
            _ => {}
        }
    }

    pub(super) fn fw_out4(&mut self, i: usize, (src, dst): (Ip, Ip), proto: u8, payload: &[u8]) -> Result<(), Error> {
        if !ON.load(Ordering::Relaxed) || SKIP.load(Ordering::Relaxed) {
            return Ok(());
        }
        self.fw_out(i, false, (ipv6::mapped(src), ipv6::mapped(dst)), proto, payload, 20 + payload.len())
    }

    pub(super) fn fw_out6(&mut self, i: usize, (src, dst): (&Ip6, &Ip6), next: u8, payload: &[u8]) -> Result<(), Error> {
        if !ON.load(Ordering::Relaxed) || SKIP.load(Ordering::Relaxed) {
            return Ok(());
        }
        self.fw_out(i, true, (*src, *dst), next, payload, 40 + payload.len())
    }

    fn fw_out(&mut self, i: usize, v6: bool, (src, dst): (Ip6, Ip6), proto: u8, payload: &[u8], len: usize) -> Result<(), Error> {
        let Some(s) = self.judge(i, Dir::Out, v6, (src, dst), proto, payload, len) else { return Ok(()) };
        if s.verdict == Verdict::Pass {
            return Ok(());
        }
        if proto == 6 && s.flags & (rules::SYN | rules::ACK) == rules::SYN && self.tcp.unreachable((src, s.sport), (dst, s.dport), Error::Unreachable) {
            happened();
        }
        Err(Error::Unreachable)
    }
}
