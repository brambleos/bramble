use alloc::vec::Vec;

use super::Ip;
use super::wire::{be32, ip_at};
use crate::timer;

const MAGIC: [u8; 4] = [99, 130, 83, 99];
const DISCOVER: u8 = 1;
const OFFER: u8 = 2;
const REQUEST: u8 = 3;
const ACK: u8 = 5;
const NAK: u8 = 6;
const MAX_BACKOFF_S: u64 = 16;
const REQUEST_TRIES: u32 = 4;

#[derive(Clone, Copy, PartialEq)]
pub enum Phase {
    Off,
    Selecting,
    Requesting,
    Bound,
    Renewing,
    Rebinding,
}

impl Phase {
    pub fn name(self) -> &'static str {
        match self {
            Phase::Off => "off",
            Phase::Selecting => "looking for a DHCP server",
            Phase::Requesting => "requesting an address",
            Phase::Bound => "bound",
            Phase::Renewing => "renewing",
            Phase::Rebinding => "rebinding",
        }
    }
}

pub struct Lease {
    pub ip: Ip,
    pub prefix: u8,
    pub gateway: Option<Ip>,
    pub dns: Vec<Ip>,
}

pub enum Event {
    None,
    Bound(Lease),
    Lost,
}

pub struct Send {
    pub data: Vec<u8>,
    pub src: Ip,
    pub dst: Ip,
}

pub struct Client {
    pub phase: Phase,
    xid: u32,
    next_send: u64,
    tries: u32,
    offered: Ip,
    server: Ip,
    current: Ip,
    t1: u64,
    t2: u64,
    pub expiry: u64,
}

fn secs(s: u64) -> u64 {
    timer::us_to_ticks(s.saturating_mul(1_000_000))
}

impl Client {
    pub const fn new() -> Self {
        Self { phase: Phase::Off, xid: 0, next_send: 0, tries: 0, offered: [0; 4], server: [0; 4], current: [0; 4], t1: 0, t2: 0, expiry: 0 }
    }

    pub fn start(&mut self, now: u64, xid: u32) {
        self.phase = Phase::Selecting;
        self.xid = xid;
        self.tries = 0;
        self.next_send = now;
        self.current = [0; 4];
    }

    pub fn stop(&mut self) {
        self.phase = Phase::Off;
    }

    pub fn deadline(&self) -> Option<u64> {
        match self.phase {
            Phase::Off => None,
            Phase::Bound => Some(self.t1),
            _ => Some(self.next_send),
        }
    }

    fn backoff(&mut self, now: u64) {
        let wait = (2u64 << self.tries.min(3)).min(MAX_BACKOFF_S);
        self.tries += 1;
        self.next_send = now + secs(wait);
    }

    pub fn tick(&mut self, now: u64, mac: [u8; 6], xid: u32) -> (Event, Option<Send>) {
        let mut event = Event::None;
        match self.phase {
            Phase::Off => return (event, None),
            Phase::Bound if now >= self.t1 => {
                self.phase = Phase::Renewing;
                self.tries = 0;
                self.next_send = now;
            }
            Phase::Renewing if now >= self.t2 => {
                self.phase = Phase::Rebinding;
                self.tries = 0;
                self.next_send = now;
            }
            Phase::Renewing | Phase::Rebinding if now >= self.expiry => {
                event = Event::Lost;
                self.start(now, xid);
            }
            _ => {}
        }
        if self.phase == Phase::Bound || now < self.next_send {
            return (event, None);
        }
        let send = match self.phase {
            Phase::Selecting => {
                self.backoff(now);
                Send { data: message(DISCOVER, self.xid, mac, [0; 4], None, None), src: [0; 4], dst: [255; 4] }
            }
            Phase::Requesting => {
                if self.tries >= REQUEST_TRIES {
                    self.start(now, xid);
                    return (event, None);
                }
                self.backoff(now);
                Send {
                    data: message(REQUEST, self.xid, mac, [0; 4], Some(self.offered), Some(self.server)),
                    src: [0; 4],
                    dst: [255; 4],
                }
            }
            Phase::Renewing | Phase::Rebinding => {
                let unicast = self.phase == Phase::Renewing;
                self.backoff(now);
                self.next_send = self.next_send.min(if unicast { self.t2 } else { self.expiry });
                Send {
                    data: message(REQUEST, self.xid, mac, self.current, None, None),
                    src: self.current,
                    dst: if unicast { self.server } else { [255; 4] },
                }
            }
            _ => return (event, None),
        };
        (event, Some(send))
    }

    pub fn input(&mut self, now: u64, mac: [u8; 6], p: &[u8]) -> (Event, Option<Send>) {
        let Some(reply) = parse(p, self.xid, mac) else { return (Event::None, None) };
        match (self.phase, reply.kind) {
            (Phase::Selecting, OFFER) => {
                self.offered = reply.yiaddr;
                self.server = reply.server.unwrap_or([255; 4]);
                self.phase = Phase::Requesting;
                self.tries = 0;
                self.next_send = now;
                self.tick(now, mac, self.xid)
            }
            (Phase::Requesting | Phase::Renewing | Phase::Rebinding, ACK) => {
                let lease_s = reply.lease.unwrap_or(3600);
                let infinite = lease_s == u32::MAX;
                let lease = secs(lease_s as u64);
                self.t1 = if infinite { u64::MAX } else { now + reply.t1.map_or(lease / 2, |t| secs(t as u64)) };
                self.t2 = if infinite { u64::MAX } else { now + reply.t2.map_or(lease / 8 * 7, |t| secs(t as u64)) };
                self.expiry = if infinite { u64::MAX } else { now + lease };
                if let Some(s) = reply.server {
                    self.server = s;
                }
                self.current = reply.yiaddr;
                self.phase = Phase::Bound;
                let prefix = reply.mask.map_or(24, |m| u32::from_be_bytes(m).leading_ones() as u8);
                (
                    Event::Bound(Lease { ip: reply.yiaddr, prefix, gateway: reply.router, dns: reply.dns }),
                    None,
                )
            }
            (Phase::Requesting | Phase::Renewing | Phase::Rebinding, NAK) => {
                let lost = self.phase != Phase::Requesting;
                self.start(now + secs(1), self.xid.wrapping_add(0x9E37_79B9));
                (if lost { Event::Lost } else { Event::None }, None)
            }
            _ => (Event::None, None),
        }
    }
}

pub fn kind_of(p: &[u8]) -> &'static str {
    let mut i = 240;
    while i + 2 < p.len() && p.get(236..240) == Some(&MAGIC[..]) {
        match p[i] {
            0 => i += 1,
            255 => break,
            53 => {
                return match p[i + 2] {
                    OFFER => "an offer",
                    ACK => "an acknowledgement",
                    NAK => "a refusal",
                    _ => "another message",
                };
            }
            _ => i += 2 + p[i + 1] as usize,
        }
    }
    "a reply without a type"
}

struct Reply {
    kind: u8,
    yiaddr: Ip,
    server: Option<Ip>,
    mask: Option<Ip>,
    router: Option<Ip>,
    dns: Vec<Ip>,
    lease: Option<u32>,
    t1: Option<u32>,
    t2: Option<u32>,
}

fn parse(p: &[u8], xid: u32, mac: [u8; 6]) -> Option<Reply> {
    if p.len() < 240 || p[0] != 2 || be32(p, 4) != xid || p[28..34] != mac || p[236..240] != MAGIC {
        return None;
    }
    let mut r = Reply {
        kind: 0,
        yiaddr: ip_at(p, 16),
        server: None,
        mask: None,
        router: None,
        dns: Vec::new(),
        lease: None,
        t1: None,
        t2: None,
    };
    let mut i = 240;
    while i < p.len() {
        let code = p[i];
        if code == 255 {
            break;
        }
        if code == 0 {
            i += 1;
            continue;
        }
        let len = *p.get(i + 1)? as usize;
        let v = p.get(i + 2..i + 2 + len)?;
        match (code, len) {
            (53, 1) => r.kind = v[0],
            (1, 4) => r.mask = Some(ip_at(v, 0)),
            (3, l) if l >= 4 => r.router = Some(ip_at(v, 0)),
            (6, l) if l >= 4 => r.dns = v.as_chunks::<4>().0.iter().take(3).copied().collect(),
            (51, 4) => r.lease = Some(be32(v, 0)),
            (54, 4) => r.server = Some(ip_at(v, 0)),
            (58, 4) => r.t1 = Some(be32(v, 0)),
            (59, 4) => r.t2 = Some(be32(v, 0)),
            _ => {}
        }
        i += 2 + len;
    }
    (r.kind != 0).then_some(r)
}

fn message(kind: u8, xid: u32, mac: [u8; 6], ciaddr: Ip, requested: Option<Ip>, server: Option<Ip>) -> Vec<u8> {
    let mut m = alloc::vec![0u8; 240];
    m[0] = 1;
    m[1] = 1;
    m[2] = 6;
    m[4..8].copy_from_slice(&xid.to_be_bytes());
    if ciaddr == [0; 4] {
        m[10] = 0x80;
    }
    m[12..16].copy_from_slice(&ciaddr);
    m[28..34].copy_from_slice(&mac);
    m[236..240].copy_from_slice(&MAGIC);
    m.extend_from_slice(&[53, 1, kind]);
    m.extend_from_slice(&[61, 7, 1]);
    m.extend_from_slice(&mac);
    m.extend_from_slice(&[12, 7]);
    m.extend_from_slice(b"bramble");
    m.extend_from_slice(&[55, 7, 1, 3, 6, 15, 51, 58, 59]);
    m.extend_from_slice(&[57, 2]);
    m.extend_from_slice(&1500u16.to_be_bytes());
    if let Some(ip) = requested {
        m.extend_from_slice(&[50, 4]);
        m.extend_from_slice(&ip);
    }
    if let Some(ip) = server {
        m.extend_from_slice(&[54, 4]);
        m.extend_from_slice(&ip);
    }
    m.push(255);
    if m.len() < 300 {
        m.resize(300, 0);
    }
    m
}
