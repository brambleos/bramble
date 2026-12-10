use alloc::string::String;
use alloc::vec::Vec;

use super::wire::{be16, be32};
use super::{Error, Ip, Ip6, Udp, Wait, ipv6, name_servers, parse_ip, step};
use crate::sync::SpinLock;
use crate::timer;

const TRY_US: u64 = 2_000_000;
const ROUNDS: usize = 2;
const CACHE: usize = 16;
const MAX_TTL_S: u32 = 3600;
pub const A: u16 = 1;
pub const AAAA: u16 = 28;

static CACHED: SpinLock<Vec<(String, u16, Ip6, u64)>> = SpinLock::new(Vec::new());

fn valid(name: &str) -> bool {
    let name = name.strip_suffix('.').unwrap_or(name);
    !name.is_empty()
        && name.len() <= 253
        && name.split('.').all(|l| !l.is_empty() && l.len() <= 63 && l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'))
}

pub fn resolve(name: &str, wait: Wait) -> Result<Ip, Error> {
    if let Some(ip) = parse_ip(name) {
        return Ok(ip);
    }
    lookup(name, A, wait).map(|a| ipv6::v4(&a).unwrap_or([0; 4]))
}

pub fn resolve6(name: &str, wait: Wait) -> Result<Ip6, Error> {
    if let Some(ip) = ipv6::parse(name) {
        return Ok(ip);
    }
    lookup(name, AAAA, wait)
}

pub fn lookup(name: &str, kind: u16, wait: Wait) -> Result<Ip6, Error> {
    if !valid(name) {
        return Err(Error::BadName);
    }
    let key = name.trim_end_matches('.').to_ascii_lowercase();
    let now = timer::now();
    {
        let mut c = CACHED.lock();
        c.retain(|e| e.3 > now);
        if let Some(e) = c.iter().find(|e| e.0 == key && e.1 == kind) {
            return Ok(e.2);
        }
    }
    let servers = name_servers();
    if servers.is_empty() {
        return Err(Error::NoNetwork);
    }
    let sock = Udp::open6(false)?;
    let mut last = Error::TimedOut;
    for _ in 0..ROUNDS {
        for &(server, scope) in &servers {
            let id = super::random() as u16;
            if let Err(e) = sock.send6(server, scope, 53, &query_kind(&key, id, kind)) {
                last = e;
                continue;
            }
            let deadline = timer::deadline_us(TRY_US);
            'server: loop {
                while let Some(p) = sock.recv6() {
                    if p.from != server || p.port != 53 {
                        continue;
                    }
                    match answer_kind(&p.data, id, kind) {
                        Some(Ok((ip, ttl))) => {
                            let mut c = CACHED.lock();
                            if c.len() >= CACHE {
                                c.remove(0);
                            }
                            let ttl = timer::us_to_ticks(ttl.min(MAX_TTL_S) as u64 * 1_000_000);
                            c.push((key, kind, ip, timer::now() + ttl));
                            return Ok(ip);
                        }
                        Some(Err(Error::NotFound)) => return Err(Error::NotFound),
                        Some(Err(e)) => {
                            last = e;
                            break 'server;
                        }
                        None => {}
                    }
                }
                match step(wait, deadline) {
                    Err(Error::TimedOut) => break,
                    r => r?,
                }
            }
        }
    }
    Err(last)
}

pub(super) fn query(name: &str, id: u16) -> Vec<u8> {
    query_kind(name, id, A)
}

pub(super) fn answer(p: &[u8], id: u16) -> Option<Result<(Ip, u32), Error>> {
    answer_kind(p, id, A).map(|r| r.map(|(a, ttl)| (ipv6::v4(&a).unwrap_or([0; 4]), ttl)))
}

fn query_kind(name: &str, id: u16, kind: u16) -> Vec<u8> {
    let mut q = Vec::with_capacity(18 + name.len());
    q.extend_from_slice(&id.to_be_bytes());
    q.extend_from_slice(&[1, 0, 0, 1, 0, 0, 0, 0, 0, 0]);
    for label in name.split('.') {
        q.push(label.len() as u8);
        q.extend_from_slice(label.as_bytes());
    }
    q.push(0);
    q.extend_from_slice(&kind.to_be_bytes());
    q.extend_from_slice(&[0, 1]);
    q
}

fn skip_name(p: &[u8], mut i: usize) -> Option<usize> {
    loop {
        let len = *p.get(i)? as usize;
        match len {
            0 => return Some(i + 1),
            l if l & 0xC0 == 0xC0 => return Some(i + 2),
            l if l < 64 => i += 1 + l,
            _ => return None,
        }
    }
}

fn answer_kind(p: &[u8], id: u16, want: u16) -> Option<Result<(Ip6, u32), Error>> {
    if p.len() < 12 || be16(p, 0) != id || p[2] & 0x80 == 0 {
        return None;
    }
    match p[3] & 15 {
        0 => {}
        3 => return Some(Err(Error::NotFound)),
        _ => return Some(Err(Error::NoAnswer)),
    }
    let (qd, an) = (be16(p, 4), be16(p, 6));
    let mut i = 12;
    for _ in 0..qd {
        i = skip_name(p, i)? + 4;
    }
    for _ in 0..an {
        i = skip_name(p, i)?;
        let rec = p.get(i..i + 10)?;
        let (kind, class, ttl, len) = (be16(rec, 0), be16(rec, 2), be32(rec, 4), be16(rec, 8) as usize);
        i += 10;
        let data = p.get(i..i + len)?;
        if kind == want && class == 1 {
            match (kind, len) {
                (A, 4) => return Some(Ok((ipv6::mapped([data[0], data[1], data[2], data[3]]), ttl))),
                (AAAA, 16) => return Some(Ok((ipv6::at16(data, 0), ttl))),
                _ => {}
            }
        }
        i += len;
    }
    Some(Err(Error::NotFound))
}
