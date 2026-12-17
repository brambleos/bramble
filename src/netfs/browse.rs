use alloc::string::String;
use alloc::vec::Vec;

use super::link::Wait;
use super::mdns::{Cache, Ip, PORT, SERVICES, Server, T_A, T_PTR, parse, query};
use crate::net::{MDNS_GROUP, Udp};
use crate::sync::SpinLock;
use crate::timer;

const ACTIVE_US: u64 = 300_000_000;
const FIRST_GAP_US: u64 = 1_000_000;
const MAX_GAP_US: u64 = 60_000_000;
const FOLLOW_US: u64 = 250_000;
const BROWSE_LEAST_US: u64 = 1_000_000;
const BROWSE_US: u64 = 2_000_000;
const RESOLVE_US: u64 = 2_000_000;

struct State {
    sock: Option<Udp>,
    cache: Cache,
    active_until: u64,
    next: u64,
    gap: u64,
    follow: u64,
    want: Vec<String>,
}

static STATE: SpinLock<Option<State>> = SpinLock::new(None);

fn secs() -> u64 {
    timer::ticks_to_us(timer::now()) / 1_000_000
}

fn open() -> Option<Udp> {
    Udp::bind_on((None, PORT, true), (true, false)).or_else(|_| Udp::open()).ok()
}

fn activate(st: &mut Option<State>, now: u64) {
    let until = now + timer::us_to_ticks(ACTIVE_US);
    match st {
        Some(s) => {
            if s.sock.is_none() {
                s.sock = open();
            }
            s.active_until = until;
        }
        None => {
            *st = Some(State { sock: open(), cache: Cache::default(), active_until: until, next: now, gap: FIRST_GAP_US, follow: now, want: Vec::new() });
        }
    }
}

pub fn tick(now: u64) {
    let Some(mut g) = STATE.try_lock() else { return };
    let Some(s) = g.as_mut() else { return };
    if now >= s.active_until {
        s.sock = None;
        return;
    }
    let Some(sock) = s.sock.as_ref() else { return };
    let t = secs();
    while let Some((_, _, data)) = sock.recv() {
        if let Some(recs) = parse(&data) {
            s.cache.add(&recs, t);
        }
    }
    s.cache.expire(t);
    let unicast = sock.port() != PORT;
    if now >= s.next {
        let qs: Vec<(&str, u16)> = SERVICES.iter().map(|(_, n)| (*n, T_PTR)).collect();
        let _ = sock.send(MDNS_GROUP, PORT, &query(&qs, s.gap == FIRST_GAP_US || unicast));
        s.next = now + timer::us_to_ticks(s.gap);
        s.gap = (s.gap * 3).min(MAX_GAP_US);
    }
    if now >= s.follow {
        let mut miss = s.cache.missing();
        for h in &s.want {
            if s.cache.address(h).is_none() {
                miss.push((h.clone(), T_A));
            }
        }
        if !miss.is_empty() {
            let qs: Vec<(&str, u16)> = miss.iter().take(8).map(|(n, k)| (n.as_str(), *k)).collect();
            let _ = sock.send(MDNS_GROUP, PORT, &query(&qs, true));
        }
        s.follow = now + timer::us_to_ticks(FOLLOW_US);
    }
}

fn settle(w: Wait, least_us: u64, us: u64, done: impl Fn(&Cache) -> bool) {
    let least = timer::deadline_us(least_us);
    let end = timer::deadline_us(us);
    while timer::now() < end {
        tick(timer::now());
        if timer::now() >= least && STATE.lock().as_ref().is_some_and(|s| done(&s.cache)) {
            return;
        }
        if w(end.min(timer::now() + timer::us_to_ticks(50_000))) {
            return;
        }
    }
}

pub fn wake() -> bool {
    let mut g = STATE.lock();
    let now = timer::now();
    let was = g.as_ref().is_some_and(|s| s.sock.is_some() && now < s.active_until);
    activate(&mut g, now);
    if !was && let Some(s) = g.as_mut() {
        s.next = now;
        s.gap = FIRST_GAP_US;
    }
    !was
}

pub fn browse(w: Wait) -> Vec<Server> {
    if wake() {
        settle(w, BROWSE_LEAST_US, BROWSE_US, |c| !c.servers().is_empty() && c.missing().is_empty());
    }
    cached()
}

pub fn cached() -> Vec<Server> {
    STATE.lock().as_ref().map(|s| s.cache.servers()).unwrap_or_default()
}

pub fn resolve(host: &str, w: Wait) -> Option<Ip> {
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    {
        let mut g = STATE.lock();
        let now = timer::now();
        activate(&mut g, now);
        let s = g.as_mut()?;
        if let Some(ip) = s.cache.address(&host) {
            return Some(ip);
        }
        if !s.want.contains(&host) {
            s.want.push(host.clone());
        }
        s.follow = now;
    }
    settle(w, 0, RESOLVE_US, |c| c.address(&host).is_some());
    let mut g = STATE.lock();
    let s = g.as_mut()?;
    s.want.retain(|h| *h != host);
    s.cache.address(&host)
}

pub fn active() -> bool {
    STATE.lock().as_ref().is_some_and(|s| s.sock.is_some() && timer::now() < s.active_until)
}
