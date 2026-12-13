use alloc::format;
use alloc::string::{String, ToString};

use super::wire::be32;
use super::{Error, Ip, Udp, Wait, dns, dns_servers, parse_ip, random, show, step};
use crate::sync::SpinLock;
use crate::{clock, println, timer};

pub const DEFAULT_SERVER: &str = "pool.ntp.org";
const PORT: u16 = 123;
const TRY_US: u64 = 3_000_000;
const TRIES: u8 = 3;
const RETRY_US: u64 = 300_000_000;
const RESYNC_US: u64 = 6 * 3600 * 1_000_000;
const NTP_TO_UNIX: u64 = 2_208_988_800;

enum Phase {
    Idle(u64),
    Resolve { sock: Udp, dns: Ip, id: u16, until: u64, tries: u8 },
    Ask { sock: Udp, ip: Ip, port: u16, cookie: [u8; 8], until: u64, tries: u8 },
}

struct State {
    phase: Phase,
    server: String,
    auto: bool,
    last: Option<String>,
    failed: bool,
}

static STATE: SpinLock<State> = SpinLock::new(State {
    phase: Phase::Idle(0),
    server: String::new(),
    auto: !cfg!(feature = "qemu-exit"),
    last: None,
    failed: false,
});

fn split(server: &str) -> (&str, u16) {
    match server.rsplit_once(':') {
        Some((host, port)) if !host.is_empty() => (host, port.parse().unwrap_or(PORT)),
        _ => (server, PORT),
    }
}

fn request(cookie: &[u8; 8]) -> [u8; 48] {
    let mut p = [0u8; 48];
    p[0] = 0x23;
    p[40..48].copy_from_slice(cookie);
    p
}

fn reply(p: &[u8], cookie: &[u8; 8]) -> Option<u64> {
    if p.len() < 48 || p[0] & 7 != 4 || p[0] >> 6 == 3 || !(1..=15).contains(&p[1]) || p[24..32] != cookie[..] {
        return None;
    }
    let mut secs = be32(p, 40) as u64;
    if secs == 0 {
        return None;
    }
    if secs < 0x8000_0000 {
        secs += 1 << 32;
    }
    let unix = secs.checked_sub(NTP_TO_UNIX)?;
    let built: u64 = env!("BRAMBLE_BUILD_EPOCH").parse().unwrap_or(0);
    (unix >= built.saturating_sub(86_400)).then_some(unix)
}

fn cookie() -> [u8; 8] {
    let a = random().to_be_bytes();
    let b = random().to_be_bytes();
    [a[0], a[1], a[2], a[3], b[0], b[1], b[2], b[3]]
}

fn apply(unix: u64, server: &str) -> i64 {
    let before = clock::now();
    clock::set(unix);
    let shift = unix as i64 - before as i64;
    println!("time: set from {server} ({shift:+} s)");
    shift
}

fn online() -> bool {
    super::has_address()
}

pub fn set_auto(on: bool) {
    let mut s = STATE.lock();
    s.auto = on;
    if on {
        s.phase = Phase::Idle(0);
    }
}

pub fn last() -> Option<String> {
    STATE.lock().last.clone()
}

pub fn tick(now: u64) {
    let Some(mut s) = STATE.try_lock() else { return };
    if !s.auto {
        return;
    }
    if let Phase::Idle(at) = s.phase
        && (now < at || !online())
    {
        return;
    }
    let server = if s.server.is_empty() { DEFAULT_SERVER.to_string() } else { s.server.clone() };
    let phase = core::mem::replace(&mut s.phase, Phase::Idle(u64::MAX));
    s.phase = match phase {
        Phase::Idle(_) => start(&server, now),
        Phase::Resolve { sock, dns: server_ip, id, until, tries } => {
            let mut found = None;
            while let Some((src, port, data)) = sock.recv() {
                if src != server_ip || port != 53 {
                    continue;
                }
                if let Some(r) = dns::answer(&data, id) {
                    found = Some(r.ok().map(|a| a.0));
                    break;
                }
            }
            match found {
                Some(Some(ip)) => match ask(sock, ip, split(&server).1, now) {
                    Some(p) => p,
                    None => failed(&mut s, &server, now),
                },
                Some(None) => failed(&mut s, &server, now),
                None if now < until => Phase::Resolve { sock, dns: server_ip, id, until, tries },
                None if tries + 1 < TRIES => {
                    let id = random() as u16;
                    let (host, _) = split(&server);
                    let _ = sock.send(server_ip, 53, &dns::query(host, id));
                    Phase::Resolve { sock, dns: server_ip, id, until: now + timer::us_to_ticks(TRY_US), tries: tries + 1 }
                }
                None => failed(&mut s, &server, now),
            }
        }
        Phase::Ask { sock, ip, port, cookie, until, tries } => {
            let mut got = None;
            while let Some((src, from, data)) = sock.recv() {
                if src == ip && from == port && let Some(t) = reply(&data, &cookie) {
                    got = Some(t);
                    break;
                }
            }
            match got {
                Some(t) => {
                    apply(t, &server);
                    s.last = Some(format!("{server} ({})", show(ip)));
                    s.failed = false;
                    Phase::Idle(now.saturating_add(timer::us_to_ticks(RESYNC_US)))
                }
                None if now < until => Phase::Ask { sock, ip, port, cookie, until, tries },
                None if tries + 1 < TRIES => {
                    let cookie = self::cookie();
                    let _ = sock.send(ip, port, &request(&cookie));
                    Phase::Ask { sock, ip, port, cookie, until: now + timer::us_to_ticks(TRY_US), tries: tries + 1 }
                }
                None => failed(&mut s, &server, now),
            }
        }
    };
}

fn failed(s: &mut State, server: &str, now: u64) -> Phase {
    if !s.failed {
        println!("time: could not reach {server}; trying again in 5 minutes");
    }
    s.failed = true;
    Phase::Idle(now.saturating_add(timer::us_to_ticks(RETRY_US)))
}

fn start(server: &str, now: u64) -> Phase {
    let (host, port) = split(server);
    let retry = Phase::Idle(now.saturating_add(timer::us_to_ticks(RETRY_US)));
    if let Some(ip) = parse_ip(host) {
        return Udp::open().ok().and_then(|sock| ask(sock, ip, port, now)).unwrap_or(retry);
    }
    let (Some(&dns), Ok(sock)) = (dns_servers().first(), Udp::open()) else { return retry };
    let id = random() as u16;
    if sock.send(dns, 53, &dns::query(&host.to_ascii_lowercase(), id)).is_err() {
        return retry;
    }
    Phase::Resolve { sock, dns, id, until: now + timer::us_to_ticks(TRY_US), tries: 0 }
}

fn ask(sock: Udp, ip: Ip, port: u16, now: u64) -> Option<Phase> {
    let cookie = cookie();
    sock.send(ip, port, &request(&cookie)).ok()?;
    Some(Phase::Ask { sock, ip, port, cookie, until: now + timer::us_to_ticks(TRY_US), tries: 0 })
}

pub fn sync(server: &str, wait: Wait) -> Result<(u64, i64, Ip), Error> {
    let (host, port) = split(server);
    let ip = dns::resolve(host, wait)?;
    let sock = Udp::open()?;
    for _ in 0..TRIES {
        let cookie = cookie();
        sock.send(ip, port, &request(&cookie))?;
        let deadline = timer::deadline_us(TRY_US);
        loop {
            if let Some(t) = core::iter::from_fn(|| sock.recv()).find_map(|(src, from, data)| (src == ip && from == port).then(|| reply(&data, &cookie)).flatten()) {
                let shift = apply(t, server);
                let mut s = STATE.lock();
                s.last = Some(format!("{server} ({})", show(ip)));
                s.failed = false;
                return Ok((t, shift, ip));
            }
            match step(wait, deadline) {
                Err(Error::TimedOut) => break,
                r => r?,
            }
        }
    }
    Err(Error::TimedOut)
}
