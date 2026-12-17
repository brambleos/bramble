//! The open UDP sockets: which ports they hold, and which of them a packet is for.
//!
//! A socket is known by its number and not by its port, because two may stand on one port: on
//! different addresses, one for IPv4 and one for IPv6, or both with SO_REUSEADDR.

use super::{Error, Ip, Ip6, Packet, ipv6};
use alloc::collections::VecDeque;
use alloc::vec::Vec;

pub const SOCKETS: usize = 64;
const QUEUE: usize = 16;

pub struct Port {
    pub port: u16,
    pub id: u64,
    v4: bool,
    v6: bool,
    addr: Option<Ip6>,
    share: bool,
    pub queue: VecDeque<Packet>,
    /// The time to live of what it sends, 0 for the stack's own, and of what it sends to a group.
    pub ttl: u8,
    pub group_ttl: Option<u8>,
    refused: Option<(Ip, u16)>,
}

impl Port {
    pub fn refused_by(&mut self, peer: (Ip, u16), take: bool) -> bool {
        let hit = self.refused == Some(peer);
        if take || self.refused.is_some_and(|r| r != peer) {
            self.refused = None;
        }
        hit
    }

    fn takes(&self, to: &Ip6, port: u16, v4: bool) -> bool {
        self.port == port && self.addr.is_none_or(|a| a == *to) && if v4 { self.v4 } else { self.v6 }
    }
}

/// What a socket is bound with: the address (none for any), the families it speaks (IPv4, IPv6),
/// and SO_REUSEADDR.
#[derive(Clone, Copy)]
pub struct Want {
    pub addr: Option<Ip6>,
    pub families: (bool, bool),
    pub share: bool,
}

pub struct Ports {
    list: Vec<Port>,
    next_id: u64,
    next_port: u16,
}

impl Ports {
    pub const fn new() -> Self {
        Self { list: Vec::new(), next_id: 0, next_port: 0 }
    }

    /// Open a socket on a port, or on a free one for port 0. The same address twice, or an address
    /// and the wildcard, is refused unless both sockets asked to share.
    pub fn open(&mut self, port: u16, want: Want, ttl: u8, rnd: u32) -> Result<(u16, u64), Error> {
        if self.list.len() >= SOCKETS {
            return Err(Error::Busy);
        }
        let (v4, v6) = want.families;
        let port = if port == 0 {
            self.free_port(rnd)
        } else if self.list.iter().any(|u| u.port == port && (u.v4 && v4 || u.v6 && v6) && super::tcp::overlaps(u.addr, want.addr) && !(u.share && want.share)) {
            return Err(Error::Busy);
        } else {
            port
        };
        self.next_id += 1;
        self.list.push(Port { port, id: self.next_id, v4, v6, addr: want.addr, share: want.share, queue: VecDeque::new(), ttl, group_ttl: None, refused: None });
        Ok((port, self.next_id))
    }

    fn free_port(&mut self, rnd: u32) -> u16 {
        let mut port = if self.next_port < 49152 { 49152 + (rnd % 16384) as u16 } else { self.next_port };
        while self.list.iter().any(|u| u.port == port) {
            port = if port == u16::MAX { 49152 } else { port + 1 };
        }
        self.next_port = port.wrapping_add(1);
        port
    }

    pub fn close(&mut self, id: u64) {
        self.list.retain(|u| u.id != id);
    }

    pub fn get(&self, id: u64) -> Option<&Port> {
        self.list.iter().find(|u| u.id == id)
    }

    pub fn get_mut(&mut self, id: u64) -> Option<&mut Port> {
        self.list.iter_mut().find(|u| u.id == id)
    }

    /// Whether a packet to this address and port has a socket waiting for it.
    pub fn accepts(&self, to: &Ip6, port: u16, v4: bool) -> bool {
        self.list.iter().any(|u| u.takes(to, port, v4))
    }

    /// Queue a packet for the socket it is meant for; false when there is none. Of two that share
    /// a port, the one bound to the address itself goes before one bound to any, and the last one
    /// bound before the others. A packet for a group (`many`) goes to all of them.
    pub fn deliver(&mut self, (to, port): (Ip6, u16), many: bool, got: Packet) -> bool {
        let v4 = ipv6::v4(&got.from).is_some();
        let Some(best) = self.list.iter().enumerate().filter(|(_, u)| u.takes(&to, port, v4)).max_by_key(|(_, u)| u.addr.is_some()).map(|(i, _)| i) else { return false };
        if many {
            for (_, u) in self.list.iter_mut().enumerate().filter(|(i, u)| *i != best && u.takes(&to, port, v4)) {
                queue(u, got.clone());
            }
        }
        queue(&mut self.list[best], got);
        true
    }

    /// Nobody listens on `peer`, says the answer to a packet that left from this address and port.
    pub fn refused(&mut self, (from, port): (Ip6, u16), peer: (Ip, u16)) -> bool {
        let mut any = false;
        for u in self.list.iter_mut().filter(|u| u.takes(&from, port, true)) {
            u.refused = Some(peer);
            any = true;
        }
        any
    }
}

fn queue(u: &mut Port, got: Packet) {
    if u.queue.len() >= QUEUE {
        u.queue.pop_front();
    }
    u.queue.push_back(got);
}
