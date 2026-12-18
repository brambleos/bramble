//! The open UDP sockets: which ports they hold, and which of them a packet is for.
//!
//! A socket is known by its number and not by its port, because two may stand on one port: on
//! different addresses, one for IPv4 and one for IPv6, or both with SO_REUSEADDR.

use super::{Error, Ip, Ip6, Packet, ipv6, mcast};
use alloc::collections::VecDeque;
use alloc::vec::Vec;

/// One group a socket listens to, with the interface the join named. A join made with no
/// interface has it filled in by the stack, which is what the delivery rule and the
/// multicast route both need (RFC 3678 §4.1, RFC 3493 §5.3).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Join {
    pub group: Ip6,
    pub link: u32,
}

pub const SOCKETS: usize = 64;
const QUEUE: usize = 16;

/// What a socket does with a datagram to a group: where it goes, and whether the sockets of this
/// machine see it too (RFC 3493 §5.1, §5.3; the IPv4 option has no document of its own).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Mc {
    pub if_index: u32,
    pub addr: Ip,
    pub loop_: bool,
}

impl Mc {
    /// The shape every socket starts in: the stack's own interface for the family, one hop, and
    /// this machine's sockets included (RFC 3493 §5.2, §5.3; the IPv4 option has none).
    pub const NONE: Mc = Mc { if_index: 0, addr: [0; 4], loop_: true };
}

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
    /// The groups this socket listens to, which a datagram for a group has to be one of
    /// (RFC 3678 §4.1, RFC 1112 §7.2). The limit is the socket's, not the interface's.
    pub joined: Vec<Join>,
    /// Whether what this socket sends to a group comes back to it (RFC 3493 §5.3,
    /// RFC 3493 §5.4), and where it leaves from and how far (RFC 3493 §5.1-§5.2).
    pub loop_mc: bool,
    pub mc_if: u32,
    pub mc_addr: Ip,
}

impl Port {
    pub fn refused_by(&mut self, peer: (Ip, u16), take: bool) -> bool {
        let hit = self.refused == Some(peer);
        if take || self.refused.is_some_and(|r| r != peer) {
            self.refused = None;
        }
        hit
    }

    /// The next datagram waiting for this socket, and the address and port it came to.
    pub fn recv(&mut self) -> Option<Packet> {
        self.queue.pop_front()
    }

    fn takes(&self, to: &Ip6, port: u16, v4: bool) -> bool {
        self.port == port && self.addr.is_none_or(|a| a == *to) && if v4 { self.v4 } else { self.v6 }
    }

    /// Whether this socket listens to `g` on the interface a datagram came in on. Port and
    /// address are not enough for a group: RFC 4541 §2.1.2 makes a snooping switch forward
    /// group data only to the ports that asked for it, and the same rule at the socket is what stops a
    /// datagram for one group reaching a socket that never joined it.
    /// What the socket does with a datagram to a group.
    pub fn mc(&self) -> Mc {
        Mc { if_index: self.mc_if, addr: self.mc_addr, loop_: self.loop_mc }
    }

    pub fn holds(&self, g: &Ip6, link: u32) -> bool {
        self.joined.iter().any(|j| &j.group == g && j.link == link)
    }

    /// Remember a join, or say the socket already holds it. The limit is fixed so a program
    /// cannot grow the list past what the interface can answer for.
    pub fn hold(&mut self, j: Join) -> bool {
        if self.joined.contains(&j) {
            return true;
        }
        if self.joined.len() >= mcast::PER_SOCKET {
            return false;
        }
        self.joined.push(j);
        true
    }

    /// Forget one join. False when the socket did not hold that group on that interface, which
    /// is what leaving a group it never joined, or leaving it through another interface, costs.
    pub fn unhold(&mut self, j: Join) -> bool {
        match self.joined.iter().position(|x| *x == j) {
            Some(i) => {
                self.joined.remove(i);
                true
            }
            None => false,
        }
    }

    /// The groups of this socket on one interface, for the interface to release when the
    /// socket closes.
    pub fn leaves(&self) -> Vec<Join> {
        self.joined.clone()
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
    /// Begin to listen to a group for a socket: false when the socket has no room left for it, and
    /// true when it holds it, whether it already did or only now. The interface's own count is a
    /// separate step, for the stack to take with the same lock (`Stack::mc_hold`), so that the two
    /// lists cannot part company halfway (RFC 3678 §4.1, RFC 1112 §7.2).
    pub fn hold(&mut self, id: u64, j: Join) -> bool {
        match self.get_mut(id) {
            Some(u) => u.hold(j),
            None => false,
        }
    }

    /// Stop listening to one group-and-interface pair. False when the socket did not hold it,
    /// which is the EADDRNOTAVAIL of a drop of a group never joined or joined elsewhere.
    pub fn leave(&mut self, id: u64, j: Join) -> bool {
        match self.get_mut(id) {
            Some(u) => u.unhold(j),
            None => false,
        }
    }

    /// Whether a socket holds a group on an interface, which is the test a datagram to a group has
    /// to stand (RFC 4541 §2.1.2).
    pub fn holds(&self, id: u64, j: Join) -> bool {
        self.get(id).is_some_and(|u| u.holds(&j.group, j.link))
    }

    /// Whether any socket at all holds this group on this interface. A socket letting go of a group
    /// is one reference gone and not the end of the listening, and only the port table knows whether
    /// another is left (RFC 3376 §8.1, RFC 3678 §5.1).
    pub fn holds_group(&self, link: u32, g: &Ip6) -> bool {
        self.list.iter().any(|u| u.holds(g, link))
    }

    /// Every group any socket holds on this interface, once each, in the order the joins came in,
    /// for the claiming that an interface coming up has to make (RFC 3376 §5.1, RFC 3810 §9.1).
    pub fn joins_on(&self, link: u32) -> Vec<Join> {
        let mut out: Vec<Join> = Vec::new();
        for u in &self.list {
            for j in u.joined.iter().filter(|j| j.link == link) {
                if !out.contains(j) {
                    out.push(*j);
                }
            }
        }
        out
    }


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
        self.list.push(Port { port, id: self.next_id, v4, v6, addr: want.addr, share: want.share, queue: VecDeque::new(), ttl, group_ttl: None, refused: None, joined: Vec::new(), loop_mc: true, mc_if: 0, mc_addr: [0; 4] });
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

    /// Close a socket and hand back the groups it held, so the interfaces can release them
    /// too. A socket that closes never leaves a group behind (RFC 3678 §4.1, §5.1).
    pub fn close(&mut self, id: u64) -> Vec<Join> {
        let out = self.get(id).map(|u| u.leaves()).unwrap_or_default();
        self.list.retain(|u| u.id != id);
        out
    }

    pub fn get(&self, id: u64) -> Option<&Port> {
        self.list.iter().find(|u| u.id == id)
    }

    pub fn get_mut(&mut self, id: u64) -> Option<&mut Port> {
        self.list.iter_mut().find(|u| u.id == id)
    }

    /// Every open socket, for the interface tables to be rebuilt from what they hold.
    pub fn iter(&self) -> impl Iterator<Item = &Port> + '_ {
        self.list.iter()
    }

    /// Whether a packet to this address and port has a socket waiting for it. For a group
    /// the socket has to listen to that group on that interface, as in `deliver`.
    pub fn accepts(&self, to: &Ip6, port: u16, v4: bool, link: u32) -> bool {
        self.list.iter().any(|u| u.takes(to, port, v4) && (!mcast::group(to) || mcast::permanent(to) || u.holds(to, link)))
    }

    /// Hand a datagram to the socket or sockets it is meant for; false when there is none. Of two
    /// that share a port, the one bound to the address itself goes before one bound to any, and the
    /// last one bound before the others. A packet for a group (`many`) goes to every socket that
    /// listens to that group on the interface it came in on, and to none that does not, which is
    /// the same rule the copy of a send back into this machine's own sockets is decided by, there
    /// being no other difference between the two (RFC 4541 §2.1.2, RFC 3493 §5.3).
    pub fn deliver(&mut self, (to, port): (Ip6, u16), many: bool, got: Packet) -> bool {
        let (v4, link) = (ipv6::v4(&got.from).is_some(), got.link);
        let needs = mcast::group(&to) && !mcast::permanent(&to);
        let takes = |u: &Port| u.takes(&to, port, v4) && (!needs || u.holds(&to, link));
        let Some(best) = self.list.iter().enumerate().filter(|(_, u)| takes(u)).max_by_key(|(_, u)| u.addr.is_some()).map(|(i, _)| i) else { return false };
        if many {
            for (_, u) in self.list.iter_mut().enumerate().filter(|(i, u)| *i != best && takes(u)) {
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
