use alloc::string::String;
use alloc::vec::Vec;

use super::wire::{be16, be32, ip_at};
use super::{Error, Ip, Udp, Wait, dns_servers, parse_ip, step};
use crate::sync::SpinLock;
use crate::timer;

const TRY_US: u64 = 2_000_000;
const ROUNDS: usize = 2;
const CACHE: usize = 16;
const MAX_TTL_S: u32 = 3600;

static CACHED: SpinLock<Vec<(String, Ip, u64)>> = SpinLock::new(Vec::new());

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
    if !valid(name) {
        return Err(Error::BadName);
    }
    let key = name.trim_end_matches('.').to_ascii_lowercase();
    let now = timer::now();
    {
        let mut c = CACHED.lock();
        c.retain(|e| e.2 > now);
        if let Some(e) = c.iter().find(|e| e.0 == key) {
            return Ok(e.1);
        }
    }
    let servers = dns_servers();
    if servers.is_empty() {
        return Err(Error::NoNetwork);
    }
    let sock = Udp::open()?;
    let mut last = Error::TimedOut;
    for _ in 0..ROUNDS {
        for &server in &servers {
            let id = super::random() as u16;
            sock.send(server, 53, &query(&key, id))?;
            let deadline = timer::deadline_us(TRY_US);
            'server: loop {
                while let Some((src, port, data)) = sock.recv() {
                    if src != server || port != 53 {
                        continue;
                    }
                    match answer(&data, id) {
                        Some(Ok((ip, ttl))) => {
                            let mut c = CACHED.lock();
                            if c.len() >= CACHE {
                                c.remove(0);
                            }
                            let ttl = timer::us_to_ticks(ttl.min(MAX_TTL_S) as u64 * 1_000_000);
                            c.push((key, ip, timer::now() + ttl));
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
    let mut q = Vec::with_capacity(18 + name.len());
    q.extend_from_slice(&id.to_be_bytes());
    q.extend_from_slice(&[1, 0, 0, 1, 0, 0, 0, 0, 0, 0]);
    for label in name.split('.') {
        q.push(label.len() as u8);
        q.extend_from_slice(label.as_bytes());
    }
    q.extend_from_slice(&[0, 0, 1, 0, 1]);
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

pub(super) fn answer(p: &[u8], id: u16) -> Option<Result<(Ip, u32), Error>> {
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
        if kind == 1 && class == 1 && len == 4 {
            return Some(Ok((ip_at(data, 0), ttl)));
        }
        i += len;
    }
    Some(Err(Error::NotFound))
}
