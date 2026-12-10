use alloc::vec::Vec;

use super::{Ip, Ip6};

pub fn be16(b: &[u8], at: usize) -> u16 {
    u16::from_be_bytes([b[at], b[at + 1]])
}

pub fn be32(b: &[u8], at: usize) -> u32 {
    u32::from_be_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

pub fn ip_at(b: &[u8], at: usize) -> Ip {
    [b[at], b[at + 1], b[at + 2], b[at + 3]]
}

pub fn sum(data: &[u8], mut acc: u32) -> u32 {
    let (pairs, rest) = data.as_chunks::<2>();
    for c in pairs {
        acc += u16::from_be_bytes(*c) as u32;
    }
    if let [last] = rest {
        acc += (*last as u32) << 8;
    }
    acc
}

pub fn fold(mut acc: u32) -> u16 {
    while acc >> 16 != 0 {
        acc = (acc & 0xFFFF) + (acc >> 16);
    }
    !(acc as u16)
}

pub fn checksum(data: &[u8]) -> u16 {
    fold(sum(data, 0))
}

pub fn pseudo(src: Ip, dst: Ip, proto: u8, len: usize) -> u32 {
    let mut acc = sum(&src, 0);
    acc = sum(&dst, acc);
    acc + proto as u32 + len as u32
}

pub fn transport_checksum(src: Ip, dst: Ip, proto: u8, segment: &[u8]) -> u16 {
    fold(sum(segment, pseudo(src, dst, proto, segment.len())))
}

pub fn pseudo6(src: &Ip6, dst: &Ip6, proto: u8, len: usize) -> u32 {
    let mut acc = sum(src, 0);
    acc = sum(dst, acc);
    acc + (len >> 16) as u32 + (len & 0xFFFF) as u32 + proto as u32
}

pub fn checksum6(src: &Ip6, dst: &Ip6, proto: u8, data: &[u8]) -> u16 {
    fold(sum(data, pseudo6(src, dst, proto, data.len())))
}

pub fn seg_checksum(src: &Ip6, dst: &Ip6, proto: u8, data: &[u8]) -> u16 {
    match (super::ipv6::v4(src), super::ipv6::v4(dst)) {
        (Some(s), Some(d)) => transport_checksum(s, d, proto, data),
        _ => checksum6(src, dst, proto, data),
    }
}

pub fn ipv6(src: &Ip6, dst: &Ip6, next: u8, hops: u8, payload: &[u8]) -> Vec<u8> {
    let mut p = Vec::with_capacity(40 + payload.len());
    p.extend_from_slice(&[0x60, 0, 0, 0]);
    p.extend_from_slice(&(payload.len() as u16).to_be_bytes());
    p.extend_from_slice(&[next, hops]);
    p.extend_from_slice(src);
    p.extend_from_slice(dst);
    p.extend_from_slice(payload);
    p
}

pub fn udp6(src: &Ip6, dst: &Ip6, sport: u16, dport: u16, data: &[u8]) -> Vec<u8> {
    let len = 8 + data.len();
    let mut u = Vec::with_capacity(len);
    u.extend_from_slice(&sport.to_be_bytes());
    u.extend_from_slice(&dport.to_be_bytes());
    u.extend_from_slice(&(len as u16).to_be_bytes());
    u.extend_from_slice(&[0, 0]);
    u.extend_from_slice(data);
    let c = match checksum6(src, dst, 17, &u) {
        0 => 0xFFFF,
        c => c,
    };
    u[6..8].copy_from_slice(&c.to_be_bytes());
    u
}

pub fn ipv4(src: Ip, dst: Ip, proto: u8, id: u16, payload: &[u8]) -> Vec<u8> {
    ipv4_ttl(src, dst, proto, id, 64, payload)
}

pub fn ipv4_ttl(src: Ip, dst: Ip, proto: u8, id: u16, ttl: u8, payload: &[u8]) -> Vec<u8> {
    let total = 20 + payload.len();
    let mut p = Vec::with_capacity(total);
    p.extend_from_slice(&[0x45, 0]);
    p.extend_from_slice(&(total as u16).to_be_bytes());
    p.extend_from_slice(&id.to_be_bytes());
    p.extend_from_slice(&[0x40, 0, ttl, proto, 0, 0]);
    p.extend_from_slice(&src);
    p.extend_from_slice(&dst);
    let c = checksum(&p[..20]);
    p[10..12].copy_from_slice(&c.to_be_bytes());
    p.extend_from_slice(payload);
    p
}

pub fn udp(src: Ip, dst: Ip, sport: u16, dport: u16, data: &[u8]) -> Vec<u8> {
    let len = 8 + data.len();
    let mut u = Vec::with_capacity(len);
    u.extend_from_slice(&sport.to_be_bytes());
    u.extend_from_slice(&dport.to_be_bytes());
    u.extend_from_slice(&(len as u16).to_be_bytes());
    u.extend_from_slice(&[0, 0]);
    u.extend_from_slice(data);
    let c = match transport_checksum(src, dst, 17, &u) {
        0 => 0xFFFF,
        c => c,
    };
    u[6..8].copy_from_slice(&c.to_be_bytes());
    u
}

pub fn multicast(ip: Ip) -> bool {
    ip[0] & 0xF0 == 0xE0
}

pub fn multicast_mac(ip: Ip) -> [u8; 6] {
    [0x01, 0x00, 0x5E, ip[1] & 0x7F, ip[2], ip[3]]
}

pub fn in_subnet(a: Ip, b: Ip, prefix: u8) -> bool {
    let mask = mask(prefix);
    u32::from_be_bytes(a) & mask == u32::from_be_bytes(b) & mask
}

pub fn mask(prefix: u8) -> u32 {
    if prefix == 0 { 0 } else { u32::MAX << (32 - prefix.min(32) as u32) }
}

pub fn broadcast_of(ip: Ip, prefix: u8) -> Ip {
    (u32::from_be_bytes(ip) | !mask(prefix)).to_be_bytes()
}
