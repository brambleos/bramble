//! Being a member of a multicast group, for one network interface.
//!
//! A host that listens to a multicast address has to say so on the wire, or the last switch and
//! the router on the link will not send the frames to it, and has to stop saying so when the last
//! socket that asked for it goes away. That is the whole of this file: who listens to which group
//! on which interface, the messages that tell the link about it, and the timers behind those
//! messages.
//!
//! There is one `Mcast` per interface, and it holds only what the standards make the host hold.
//! The sockets that asked are remembered by the UDP layer (`udp::Udp::joined`, capped at
//! `PER_SOCKET`), because which socket holds which group is what a `close()` has to walk and
//! `getsockopt` has to answer, and the interface's list has to know when it runs empty. The two
//! lists are kept in step by `udp::Ports::close` and `Stack::mc_closed`.
//!
//! The state here is small and fixed: no heap allocation, no vector that grows. An interface that
//! no socket has asked anything about holds no group, runs no timer and sends nothing at all.
//!
//! # Which version of the protocol
//!
//! RFC 3376 §7.2.1 and RFC 3810 §8.2.1: a host has no version of its own. It speaks its newest
//! form (IGMPv3, MLDv2) unless the timer of an older querier is running, and those timers are set
//! only by hearing a query of that older version, and are not cleared by hearing a newer one. So
//! a host with nothing heard sends a version 3 Report on joining, and a host speaking to a router
//! that only knows version 2 sends version 2 reports, with a Leave when it is done.
//!
//! # What a querier's age costs us
//!
//! The one number worth arguing about is how long to wait for the querier's next query before
//! assuming there is none. RFC 3376 §8.12 and RFC 3810 §9.12 make it Older Version Querier
//! Present, which is Robustness Variable times Query Interval plus the Max Response Time of the
//! query that set it: two times one hundred and twenty-five seconds plus ten makes two hundred
//! and sixty seconds. It is not the Multiplier's name for a timer we set when we hear a query;
//! it is how long we keep answering a querier we stopped hearing from, and a querier that
//! restarts and lands one query in our first second does not get to be believed for that long.
//! The one exception the text does allow us is a `Version` field read out of a query (RFC 3376
//! §8.12), and we honour one when it is present.
//!
//! # Sources
//!
//! We keep none. RFC 3376 §3.1, RFC 3810 §3.1: a host that does not use source filters reports
//! INCLUDE with no source, or EXCLUDE with no source, which stands for every source. Everything
//! in this file is that one shape of state, and the socket options that ask for more say so with
//! `ENOPROTOOPT`, and the queries that carry sources are still answered, for the sources do not
//! change what a host without filters has to say (RFC 3376 §8.3, last paragraph: a filter-mode
//! query of an empty filter list is answered with the current-state record).

use alloc::vec;
use alloc::vec::Vec;
use core::mem::size_of;

use super::ipv6;
use super::Ip;
use super::Ip6;

/// Groups an interface will hold at once. The list is fixed so a socket cannot grow kernel
/// memory by joining, and the number is above what a host running a handful of services needs.
pub const GROUPS: usize = 48;
/// Group-and-interface pairs one socket may hold. `getsockopt(McastOpt::Memberships)` reports
/// them in the order they were taken, and the join that does not fit is the one refused.
pub const PER_SOCKET: usize = 20;

/// 224.0.0.1: every host on the link. It is listened to without asking (RFC 1112 §3.2.1) and
/// never reported, and datagrams to it reach a socket with no join (RFC 2236 §6).
pub const ALL_SYSTEMS: Ip = [224, 0, 0, 1];
/// 224.0.0.2, the routers of the link, and the destination of a version 2 Leave (RFC 2236 §3).
pub const ALL_ROUTERS4: Ip = [224, 0, 0, 2];
/// 224.0.0.22, the destination of a version 3 Report (RFC 3376 §4.2.14).
pub const ALL_MCAST_ROUTERS: Ip = [224, 0, 0, 22];
/// ff02::1, the IPv6 all-nodes address: listened to without asking, and never reported.
pub const ALL_NODES6: Ip6 = [0xff, 0x02, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1];
/// ff02::2, the IPv6 all-routers address, and the destination of an MLDv1 Done (RFC 2710 §7).
pub const ALL_ROUTERS6: Ip6 = [0xff, 0x02, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 2];
/// ff02::16, the destination of an MLDv2 Report (RFC 3810 §9.3).
pub const MLD_ROUTERS6: Ip6 = [0xff, 0x02, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x16];

/// IGMP message types (RFC 1112 §4, RFC 2236 §1, RFC 3376 §4.1.13).
pub const IGMP_QUERY: u8 = 0x11;
pub const IGMP_V1_REPORT: u8 = 0x12;
pub const IGMP_V2_REPORT: u8 = 0x16;
pub const IGMP_V2_LEAVE: u8 = 0x17;
pub const IGMP_V3_REPORT: u8 = 0x22;
/// MLD message types, which are ICMPv6 types (RFC 2710 §4.10, RFC 3810 §4.10).
pub const MLD_QUERY: u8 = 130;
pub const MLD_V1_REPORT: u8 = 131;
pub const MLD_V1_DONE: u8 = 132;
pub const MLD_V2_REPORT: u8 = 143;
/// The six record types, which the two families number the same: RFC 3376 §4.2.12 lists them for
/// IGMPv3 and RFC 3810 §5.2.12 for MLDv2, both with MODE_IS_INCLUDE at 1 and BLOCK_OLD_SOURCES at
/// 6, and neither with any seventh value. There is no "delete" record either; the two documents
/// reach the same end by a change to include over no sources, which is what `leave4` and `leave6`
/// send, RFC 3376 §3's `IPMulticastListen(..., INCLUDE, {})` given form (RFC 3376 §5.1, RFC 3810
/// §5.2.14, §9.3).
pub const REC_MODE_IS_IN: u8 = 1;
pub const REC_MODE_IS_EX: u8 = 2;
pub const REC_TO_IN: u8 = 3;
pub const REC_TO_EX: u8 = 4;
pub const REC_ALLOW_NEW: u8 = 5;
pub const REC_BLOCK_OLD: u8 = 6;


/// The router-side timers of RFC 3376 §8 and RFC 3810 §9, as a host needs them. The Unsolicited
/// Report Interval of RFC 3376 §8.11 and RFC 3810 §9.11 is a router-side value and never seen on
/// the wire; RFC 4541 §2.1.2, which has to pick one for a listener, uses two seconds, and so do
/// we for the retransmission of a report we send ourselves.
const ROBUST: u64 = 2;
/// The Query Interval of RFC 3376 §8.2 and RFC 3810 §9.2, which is also what a query that names
/// no interval in its QQIC octet, or has no room to name one at all, is taken to have said
/// (§4.1.7, §5.1.9). The default is applied where the number is read, so nothing downstream has to
/// know which queries had the field and which did not.
const QUERY_INTERVAL: u64 = 125_000_000;
/// One Query Response Interval (RFC 3376 §8.3, RFC 2710 §4), of a query that did not say one.
const MAX_RESPONSE_DEFAULT: u64 = 10_000_000;
/// How long to hold a report that cannot be sent yet for want of an address of its family
/// (RFC 3590 §3). See `Mcast::RETRY`.
const RETRY: u64 = 1_000_000;
const REPEAT: u64 = 2_000_000;
/// Never wait longer than this to answer a query, whatever the querier asked for. Not a number
/// from the standards: RFC 3376 §4.1.1 will encode three thousand one hundred and seventy-four
/// seconds, and a host that waits an hour for a router is not answering a query any more.
const MAX_SPREAD: u64 = 12_800_000;
/// A deadline that means "nothing is owed", which is also what the stack reads as "no wakeup". It
/// is the largest instant there is, so every comparison here and every subtraction the stack makes
/// against it is safe.
const NONE: u64 = u64::MAX;

/// The things that can go wrong with a request to join or leave.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Why {
    /// The address is not a multicast group, or the interface is not one we could use.
    Group,
    /// No interface answers to that index or address.
    NoIface,
    /// The socket did not hold that group on that interface.
    NotMember,
    /// The list of groups is full.
    Full,
}

/// A query that came in, in either family, in the form the state machine works with.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Query {
    /// Which version the querier speaks: 1, 2 or 3.
    pub version: u8,
    /// The group asked about, `None` for a general query (RFC 3376 §4.1.11).
    pub group: Option<Ip6>,
    /// How long a listener has to answer. Zero means answer now (RFC 3376 §4.1.1, RFC 2710 §4).
    pub max_us: u64,
    /// The S flag of RFC 3376 §4.1.5 and RFC 3810 §5.1.7, read and paid no attention to: it asks
    /// *routers* to skip the timer updates they make on hearing a query, and RFC 3376 §4.1.5 says
    /// plain that it does not reach the host-side processing of a host that is itself a member. A
    /// host that stayed quiet when it saw the bit would lose its traffic, because the querier's
    /// own group record would time out.
    pub suppress: bool,
    /// The Querier's Query Interval, in microseconds, and always a real interval: the reader has
    /// already answered for a code of zero and for a query shape with no field to hold one, with the
    /// default of RFC 3376 §8.2 and RFC 3810 §9.2 (the coding of §4.1.7 and §5.1.9 counts seconds,
    /// not the tenths of the response delay).
    pub qi: u64,
    /// The Querier's Robustness Variable, from the low three bits of the same octet as the S flag
    /// (RFC 3376 §4.1.6, RFC 3810 §5.1.8), and never zero: a query that named none, and a query with
    /// no field to name it in, both arrive with the default of RFC 3376 §8.1 and RFC 3810 §9.1.
    pub robust: u8,
    /// Whether the query named sources. A host with no filters answers the same either way, and
    /// the flag exists because the tests ask which form a query came in as (RFC 3376 §8.3).
    pub sources: bool,
}

/// What a message from the network said.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum In {
    /// A query: the interface has to answer, spreading its answer over the time given.
    Query(Query),
    /// A Report from another host of a version that suppresses, carrying the group it named,
    /// which is the only group whose pending report is cancelled (RFC 2236 §6, RFC 2710 §4,
    /// RFC 3376 §7.2.2, RFC 3810 §8.2.2).
    Heard(Vec<Ip6>),
}

/// A message this interface owes the wire, with where it goes and what it costs to send.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Talk {
    Four { dst: Ip, ttl: u8, alert: bool, msg: Vec<u8> },
    Six { dst: Ip6, alert: bool, msg: Vec<u8> },
}

/// The address of a query's querier is the source address of the packet, and a version 2 query
/// has to come from a unicast address on the link, so it is not carried separately. The all-systems
/// destination of a general query is what makes it general (RFC 3376 §4.1.12).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Src {
    /// Our IPv4 address on the interface, if it has one.
    pub v4: Option<Ip>,
    /// Our link-local IPv6 address, if it has one.
    pub ll: Option<Ip6>,
}

impl Src {
    pub fn is_empty(&self) -> bool {
        self.v4.is_none() && self.ll.is_none()
    }
}

// --------------------------------------------------------------------- addresses, and their names

/// 224.0.0.0/4, the class D block, of which the all-zeros group is not one (RFC 1112 §4).
pub fn group4(g: Ip) -> bool {
    (224..=239).contains(&g[0]) && g != [224, 0, 0, 0]
}

/// ff00::/8 with a scope that is not zero and without the two flag bits this host cannot make
/// sense of: the reserved bit, which RFC 4291 §2.7 says must be zero, and the P bit, whose
/// unicast-based groups have no filter entry shape and no frame address of their own. A transient
/// group is an ordinary one (RFC 2710 §5 says an address of scope 0 is not one a node may join).
/// Interface-local scope is allowed here, because a program may legitimately join ff01::1; it is
/// `reportable` that says whether we are ever allowed to talk about the group.
pub fn group6(g: &Ip6) -> bool {
    g[0] == 0xff && (g[1] & 0x0f) != 0 && g[1] & 0xa0 == 0
}

/// Whether an address of either family is a group a socket may join.
pub fn joinable(g: &Ip6) -> bool {
    match ipv6::v4(g) {
        Some(a) => group4(a),
        None => group6(g),
    }
}

/// Whether we may ever tell the link that we listen to this group. Never for the all-systems and
/// all-nodes addresses (RFC 2236 §6, RFC 3810 §6.1), nor for anything of a scope under link
/// (RFC 2710 §5), nor for the address an MLDv2 report itself goes to. All-routers is not on this
/// list: RFC 3810 §6 leaves it to be reported like any other link-local group.
pub fn reportable(g: &Ip6) -> bool {
    match ipv6::v4(g) {
        Some(a) => group4(a) && a != ALL_SYSTEMS,
        None => group6(g) && (g[1] & 0x0f) >= 2 && *g != ALL_NODES6 && *g != MLD_ROUTERS6,
    }
}

pub const MDNS: Ip = [224, 0, 0, 251];
pub const SSDP: Ip = [239, 255, 255, 250];

/// The groups a host is a member of before any socket asks for one, so that a datagram coming to
/// one of them reaches a socket that merely bound the port. RFC 1112 §3.2.1 and RFC 4291 §2.8 are
/// the two places this is said, and there are exactly four addresses: the all-systems address of the
/// one family, the all-nodes address of the other, the two that the discovery protocols of RFC 6762
/// §3 and RFC 2024 §8 have to reach before a name or a proxy is looked up, and the solicited-node
/// address of §4291 §2.7.1, which is not one address but every address a node might be spoken to by
/// and so is computed here rather than listed. Nothing else is in it, and in particular all-routers
/// is not, that being a group a router joins and a host does not (RFC 4291 §2.8).
pub fn permanent(g: &Ip6) -> bool {
    if *g == ALL_NODES6 {
        return true;
    }
    if let Some(a) = ipv6::v4(g) {
        a == ALL_SYSTEMS || a == MDNS || a == SSDP
    } else {
        // ff02:1:ffXX:XX, the solicited-node address of a node that has no address of its own
        [0xff, 0x02, 0x01, 0, 0, 0, 0, 0, 0, 0, 0, 0xff, g[12], g[13], g[14], g[15]] == *g
    }
}

/// Whether an address is a group, either family. One name for the question, the same one the socket
/// layer and the input paths ask.
pub fn group(g: &Ip6) -> bool {
    joinable(g)
}

/// An address out of the middle of a message.
fn at16(g: &[u8]) -> Ip6 {
    let mut a = [0u8; 16];
    a.copy_from_slice(&g[..16]);
    a
}

// -------------------------------------------------------------------------------- the messages in

/// The checksum of an IGMP message: the one's complement of the sum of the message, with the
/// checksum field zero, over the message alone and not over a pseudo-header (RFC 1112 §4).
pub fn igmp_sum(msg: &[u8]) -> u16 {
    let mut sum: u32 = 0;
    let mut i = 0;
    while i + 1 < msg.len() {
        sum += u32::from(u16::from_be_bytes([msg[i], msg[i + 1]]));
        i += 2;
    }
    if i < msg.len() {
        sum += u32::from(msg[i]) << 8;
    }
    while sum > 0xffff {
        sum = (sum & 0xffff) + (sum >> 16);
    }
    !(sum as u16)
}

/// An IGMP message that passed the checks. Anything that fails them is dropped whole: a message
/// with a bad length, a bad checksum or a group address that is not one is not multicast traffic,
/// and a host that reacts to it is answering a question nobody asked (RFC 3376 §4, §4.1).
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Igmp {
    Query(Query),
    /// One record per group, of the type it carried (RFC 3376 §4.2.3).
    /// The version of the message that carried them, for the suppression rules read it.
    Reports(u8, Vec<Record<Ip>>),
    /// Version 2's Leave Group, which names the group and no source (RFC 2236 §3).
    Leave(Ip),
}

/// A record of a version 3 report, or the shape of a version 1 or 2 one with no sources.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Record<A> {
    pub kind: u8,
    pub group: A,
    /// How many sources the record named. A host with no filters does not care which, only
    /// whether the record claims membership of something (RFC 3376 §4.2.12, §4.2.13).
    pub sources: u16,
}

impl<A> Record<A> {
    /// Whether the record says the group is finished with: a change to INCLUDE over no source
    /// left to hear from (RFC 3376 §4.2.12, §4.2.13, §8.4; RFC 3810 §6.1). An INCLUDE record
    /// naming sources, by contrast, is a claim of membership of those sources.
    pub fn leaving(&self) -> bool {
        self.kind == REC_TO_IN && self.sources == 0
    }
}

/// Read an IGMP message. The caller has checked the protocol number, the length against the IP
/// header, and the TTL and router-alert of the datagram it came in (RFC 2236 §2, RFC 3376 §9.1).
pub fn read_igmp(p: &[u8]) -> Option<Igmp> {
    let t = *p.first()?;
    match t {
        IGMP_QUERY => {
            if p.len() < size_of::<Ip>() + 4 {
                return None;
            }
            checksum(p)?;
            let g: Ip = p[4..8].try_into().unwrap();
            // A general query names no group; a group-specific one names a group (RFC 3376
            // §4.1.11). Anything else in that field is not a query we will act on.
            if g != [0; 4] && !group4(g) {
                return None;
            }
            let (version, max_us, sources, qi, suppress, robust) = match p.len() {
                // The eight-byte query of RFC 2236 §4 has no room to name an interval or a
                // robustness, so both are the defaults of §8.1, §8.2 and §9.1, spoken for here and
                // nowhere else.
                8 => (if p[1] == 0 { 1 } else { 2 }, if p[1] == 0 { MAX_RESPONSE_DEFAULT } else { tenths(u64::from(p[1])) }, false, QUERY_INTERVAL, false, ROBUST as u8),
                12..=usize::MAX => {
                    // RFC 3376 §4.1.8: twelve bytes of fixed header and four per source named,
                    // with anything after the last source passed over as the sender's own data
                    // (§4.1.10). The length is a floor, never an equality.
                    let n = u16::from_be_bytes([p[10], p[11]]) as usize;
                    if p.len() < 12 + n.checked_mul(4)? {
                        return None;
                    }
                    // The octet at nine is the Querier's Query Interval Code (RFC 3376 §4.1.7)
                    // and the one at eight carries the robustness in its low three bits (§4.1.6)
                    // with the suppression flag above them (§4.1.5) and four reserved bits over
                    // that (§4.1.4), which are ignored. Older shapes have no room for any of it.
                    (3, code(p[1]), n > 0, qqic(p[9]), p[8] & 0x08 != 0, robust_of(p[8]))
                }
                _ => return None,
            };
            Some(Igmp::Query(Query { version, group: if g == [0; 4] { None } else { Some(ipv6::mapped(g)) }, max_us, qi, suppress, robust, sources }))
        }
        IGMP_V1_REPORT | IGMP_V2_REPORT => {
            if p.len() != 8 || checksum(p).is_none() {
                return None;
            }
            let g: Ip = p[4..8].try_into().unwrap();
            if !reportable4(g) {
                return None;
            }
            Some(Igmp::Reports(if t == IGMP_V1_REPORT { 1 } else { 2 }, vec![Record { kind: REC_TO_EX, group: g, sources: 0 }]))
        }
        IGMP_V2_LEAVE => {
            if p.len() != 8 || checksum(p).is_none() {
                return None;
            }
            let g: Ip = p[4..8].try_into().unwrap();
            if !group4(g) {
                return None;
            }
            Some(Igmp::Leave(g))
        }
        IGMP_V3_REPORT => {
            // RFC 3376 §4.2: eight bytes, then the records, each of eight bytes plus four per
            // source plus the auxiliary data its own length counts in words (§4.2.4, §4.2.10).
            // A querier is not obliged to pad, and a report from a host that put anything after
            // the sources is not a report to throw away.
            if p.len() < 8 || checksum(p).is_none() {
                return None;
            }
            let n = u16::from_be_bytes([p[6], p[7]]) as usize;
            let mut out = Vec::new();
            let mut at = 8;
            for _ in 0..n {
                if at + 8 > p.len() {
                    return None;
                }
                let kind = p[at];
                if !matches!(kind, REC_MODE_IS_IN | REC_MODE_IS_EX | REC_TO_IN | REC_TO_EX | REC_ALLOW_NEW | REC_BLOCK_OLD) {
                    return None;
                }
                let aux = p[at + 1] as usize;
                let src = u16::from_be_bytes([p[at + 2], p[at + 3]]) as usize;
                let mut g = [0; 4];
                g.copy_from_slice(&p[at + 4..at + 8]);
                if !reportable4(g) {
                    return None;
                }
                out.push(Record { kind, group: g, sources: src as u16 });
                let step = src.checked_mul(4)?.checked_add(aux.checked_mul(4)?)?.checked_add(8)?;
                at = at.checked_add(step)?;
            }
            Some(Igmp::Reports(3, out))
        }
        _ => None,
    }
}

fn reportable4(g: Ip) -> bool {
    reportable(&ipv6::mapped(g))
}

/// The checksum of a message: recomputed over the bytes with the field itself zero, and compared
/// with what the sender wrote (RFC 1112 §4). A sum of zero is sent as all-ones, since zero means
/// "no checksum", and both are believed.
fn checksum(msg: &[u8]) -> Option<()> {
    if msg.len() < 4 {
        return None;
    }
    let mut v = msg.to_vec();
    v[2] = 0;
    v[3] = 0;
    let want = u16::from_be_bytes([msg[2], msg[3]]);
    let got = igmp_sum(&v);
    if got == want || (want == 0xffff && got == 0) {
        Some(())
    } else {
        None
    }
}

/// An MLD message that passed the checks of RFC 3810 §6, either version. The caller has already
/// checked the hop limit, the Router Alert, the source address and the checksum (RFC 3810 §7.1,
/// §6.2, RFC 2710 §3.7).
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Mld {
    Query(Query),
    /// One record per group (RFC 3810 §5.2.1), with the version of the message that carried them.
    /// A version 1 report carries one group and no source, which is a current-state exclude of
    /// everything.
    Reports(u8, Vec<Record<Ip6>>),
    /// A version 1 Done, naming the group it is the end of (RFC 2710 §4, §6.1).
    Done(Ip6),
}

pub fn read_mld(p: &[u8], dst: &Ip6) -> Option<Mld> {
    let t = *p.first()?;
    match t {
        MLD_QUERY => {
            if p.len() < 24 {
                return None;
            }
            let mut g = [0u8; 16];
            g.copy_from_slice(&p[8..24]);
            let general = g == [0; 16];
            if !general && !group6(&g) {
                return None;
            }
            // RFC 2710 §8, RFC 3810 §6.2: a general query comes to the all-nodes address and a
            // group-specific one to the group it asks about. ff02::16 is the destination of a
            // version 2 Report and never of a query.
            if *dst != ALL_NODES6 && !(!general && dst == &g) {
                return None;
            }
            // A v1 query is 24 bytes; anything longer is the v2 format, and RFC 3810 §6.2 does
            // not allow a v1 message to carry the extra fields of a v2 one.
            if p.len() > 24 && p.len() < 28 {
                return None;
            }
            let (version, max_us, sources, qi, suppress, robust) = if p.len() == 24 {
                // Nor has the version 1 query of RFC 2710 §3.3 room for either number, so the
                // defaults of §9.1 and §9.2 answer for it.
                (1, mcd(p[4], p[5]), false, QUERY_INTERVAL, false, ROBUST as u8)
            } else {
                // RFC 3810 §5.1: twenty-eight bytes and sixteen per source, with data allowed
                // after the last of them (§5.1.12) and the four reserved bits of the octet at 24
                // ignored (§5.1.4).
                let n = u16::from_be_bytes([p[26], p[27]]) as usize;
                if p.len() < 28 + n.checked_mul(16)? {
                    return None;
                }
                // The response delay of a version 2 query is the same sixteen bits of §5.1.3 the
                // version 1 query has, only now they may hold the floating form of §5.1.3; the
                // interval code and the robustness are the octets at 25 and 24 (§5.1.9, §5.1.8),
                // and the flag at 24 is for routers (§5.1.7).
                (2, mcode(p[4], p[5]), n > 0, qqic(p[25]), p[24] & 0x08 != 0, robust_of(p[24]))
            };
            Some(Mld::Query(Query { version, group: if general { None } else { Some(g) }, max_us, qi, suppress, robust, sources }))
        }
        MLD_V1_REPORT => {
            if p.len() != 24 || !ip6_mld1_ok(&p[8..24], dst) {
                return None;
            }
            let mut g = [0u8; 16];
            g.copy_from_slice(&p[8..24]);
            Some(Mld::Reports(1, vec![Record { kind: REC_TO_EX, group: g, sources: 0 }]))
        }
        MLD_V1_DONE => {
            if p.len() != 24 || !group6(&at16(&p[8..24])) || dst != &ALL_ROUTERS6 {
                return None;
            }
            let mut g = [0u8; 16];
            g.copy_from_slice(&p[8..24]);
            Some(Mld::Done(g))
        }
        MLD_V2_REPORT => {
            if p.len() < 8 || dst != &MLD_ROUTERS6 {
                return None;
            }
            // RFC 3810 §5.2.1: four bytes of header and then the records. Each record is one byte
            // of type, one of auxiliary length in four-byte words, two of source count, and then
            // the address (§5.2.4), so the count is at the record's second byte and the address
            // begins at its fourth.
            let n = u16::from_be_bytes([p[6], p[7]]) as usize;
            let mut out = Vec::new();
            let mut at = 8;
            for _ in 0..n {
                if at + 4 > p.len() {
                    return None;
                }
                let kind = p[at];
                if !matches!(kind, REC_MODE_IS_IN | REC_MODE_IS_EX | REC_TO_IN | REC_TO_EX | REC_ALLOW_NEW | REC_BLOCK_OLD) {
                    return None;
                }
                let aux = p[at + 1] as usize;
                let src = u16::from_be_bytes([p[at + 2], p[at + 3]]) as usize;
                if at + 4 + 16 > p.len() {
                    return None;
                }
                let mut g = [0u8; 16];
                g.copy_from_slice(&p[at + 4..at + 20]);
                if !reportable(&g) {
                    return None;
                }
                out.push(Record { kind, group: g, sources: src as u16 });
                let step = src.checked_mul(16)?.checked_add(aux.checked_mul(4)?)?.checked_add(20)?;
                at = at.checked_add(step)?;
            }
            Some(Mld::Reports(2, out))
        }
        _ => None,
    }
}

/// A version 1 report is addressed to the group it reports (RFC 2710 §4, §7), names a group of
/// at least link scope (RFC 3810 §6.1), and is malformed if the destination is the all-nodes
/// address (RFC 3810 §5.1.3).
fn ip6_mld1_ok(g: &[u8], dst: &Ip6) -> bool {
    *dst != ALL_NODES6 && group6(&at16(g)) && reportable(&at16(g))
}

/// RFC 3376 §4.1.1, with the same figure in RFC 3810 §5.1.5: under 128 the value counts tenths of
/// a second; at or above it the top bit marks the floating form and the number is
/// (mantissa | 0x10) << (exponent + 3) tenths. A zero code means zero: the delay is not "no
/// Whether an IPv4 header carries the Router Alert option, its first byte the one at the offset
/// the header's own length names. RFC 2113 §2.1: the type is 148, the length 4, and the two-octet
/// value 0, which means "the router shall examine this packet"; §2.2 says a value that is not
/// recognised is silently ignored, and the values 1 to 65535 are reserved, so a header that
/// repeats the option with a value of one on it carries no alert at all. RFC 3376 §9.1 and
/// RFC 2236 §2 make the option mandatory on the queries a host is to answer, and RFC 3810 §7.1
/// does the same for MLD, which is where `hear4` and `hear6` come to need this.
pub fn router_alert4(h: &[u8]) -> bool {
    let mut at = 20;
    while at + 2 <= h.len() {
        match h[at] {
            // End of options (RFC 791 §4.2) and no alert before it.
            0 => return false,
            // Pad1 has no length of its own (RFC 791 §4.2).
            1 => at += 1,
            148 if h[at + 1] == 4 => return at + 4 <= h.len() && h[at + 2..at + 4] == [0, 0],
            // Any other option, walked over by the length it names; a length under two is a
            // broken option and is treated as the end rather than as a way to spin.
            _ => at += h[at + 1].max(2) as usize,
        }
    }
    false
}

/// The Max Resp Code of a query as a delay of microseconds. RFC 3376 §4.1.1, with the same figure
/// for the Querier's Query Interval Code in RFC 3376 §4.1.8 and RFC 3810 §5.1.5: under 128 the
/// octet counts tenths of a second outright; at or above it the top bit marks the floating form,
/// the next three are the exponent and the last four the mantissa, and the number is
/// (mant | 0x10) << (exp + 3) tenths — 12.8 s for 0x80, the first of the form, and 1536 s for the
/// largest, 0xfe. A code of zero is a delay of zero, which is a query that wants an answer now.
pub fn code(c: u8) -> u64 {
    // Below 128 the code counts tenths outright; from 128 the byte is `1 | exp | mant` and the
    // time is `(mant | 0x10) << (exp + 3)` tenths, which puts the first value of the floating form
    // at 12.8 s and the largest, 0xfe, at 1536 s (RFC 3376 §4.1.1, the same figure in RFC 3810
    // §5.1.5 for the Querier's Query Interval Code).
    tenths(if c < 128 {
        c as u64
    } else {
        (u64::from(c & 0xf) | 16) << ((u64::from(c >> 4 & 7) + 3) as u32)
    })
}

/// RFC 2710 §3.4: the Maximum Response Delay of a version 1 MLD query is sixteen bits counting
/// milliseconds. The comparable field of an IGMP query counts tenths of a second in eight bits
/// (RFC 3376 §4.1.1), and the two protocols are not alike for all that the messages look alike.
pub fn mcd(hi: u8, lo: u8) -> u64 {
    u64::from(u16::from_be_bytes([hi, lo])) * 1000
}

/// The Querier's Query Interval Code of a query as an interval of microseconds. The coding is the
/// one of the response delay, `1 | exp | mant` above 127 giving (mant | 0x10) << (exp + 3), but
/// the unit is *seconds* here where the response delay counts tenths (RFC 3376 §4.1.7, RFC 3810
/// §5.1.9), so where 0x80 of a response code is twelve point eight seconds, 0x80 of an interval
/// code is a hundred and twenty-eight, and 0xfe of either is a fifteen-six-hundred. A code of zero means the querier gave no
/// interval, and the reader falls back on the default of RFC 3376 §8.2 and RFC 3810 §9.2, a
/// hundred and twenty-five seconds.
/// The Querier's Robustness Variable a query carries in the low three bits of an octet (RFC 3376
/// §4.1.6, RFC 3810 §5.1.8), or the default of RFC 3376 §8.1 and RFC 3810 §9.1 when it named none.
/// Applied by both families' readers, so that nobody downstream has to ask whether the number came
/// from the querier or from the standard, and so that no credit can ever be computed on a zero.
fn robust_of(v: u8) -> u8 {
    match v & 7 {
        0 => ROBUST as u8,
        n => n,
    }
}

pub fn qqic(c: u8) -> u64 {
    if c == 0 {
        QUERY_INTERVAL
    } else if c < 128 {
        u64::from(c) * 1_000_000
    } else {
        ((u64::from(c & 0xf) | 16) << ((c >> 4 & 7) + 3) as u32) * 1_000_000
    }
}

/// The Maximum Response Code of a version 2 MLD query, sixteen bits that count *milliseconds*
/// outright below 32768 and above it are `1 | exp(3) | mant(12)` for a delay of
/// (mant | 0x1000) << (exp + 3) milliseconds (RFC 3810 §5.1.3). A version 1 query has the same
/// sixteen bits with no floating form at all (RFC 2710 §4), which is what `mcd` reads.
pub fn mcode(hi: u8, lo: u8) -> u64 {
    let c = u16::from_be_bytes([hi, lo]);
    if c < 32768 {
        u64::from(c) * 1000
    } else {
        ((u64::from(c & 0xfff) | 4096) << (((c >> 12 & 7) + 3) as u32)) * 1000
    }
}

/// The low three bits of the reserved byte of a version 3 query, which is the Querier's
/// Robustness Variable (RFC 3376 §4.1.6, RFC 3810 §5.1.8), and the four above it, of which the
/// suppression flag is the lowest (RFC 3376 §4.1.5, RFC 3810 §5.1.7).
pub fn qrv(v: u8) -> (u8, bool, u8) {
    (v & 7, v & 8 != 0, v >> 4)
}

fn tenths(t: u64) -> u64 {
    t * 100_000
}

// ------------------------------------------------------------------------- the state of one interface

/// One group this interface listens to, and what is owed for it.
#[derive(Clone, Copy)]
struct Group {
    /// The address. IPv4 groups are held as `::ffff:a.b.c.d`.
    g: Ip6,
    /// Set while a report is owed: an unsolicited one for a join, or the answer to a
    /// group-specific query. `Mcast::gen4`/`gen6` hold the answer to a general query.
    answer: bool,
    /// Whether the report owed is the answer to a query, which carries the state the group is in,
    /// or the change of state that a join is (RFC 3376 §5.1, §5.2, RFC 3810 §9.2, §9.3).
    state: bool,
    /// When `answer` is due, or `NONE`.
    timer: u64,
    /// Set while the one repeat of a report we sent ourselves is owed (RFC 3376 §5.1,
    /// RFC 3810 §9.2).
    again: bool,
    /// When that repeat is due, or `NONE`.
    repeat: u64,
    /// Whether another host reported this group first, which in the versions that suppress is the
    /// reason for us to keep quiet about it, for as long as the query now pending lasts. A report from
    /// elsewhere silences a group for one Query Response Interval, and it is the next query that
    /// ends that, not the next report of ours (RFC 2236 §6, RFC 2710 §4).
    quiet: bool,
    /// The last report of this group we heard came from another host, which is what makes a version
    /// 1 or version 2 goodbye a packet the querier does not need: it has been told by somebody that
    /// a listener is there (RFC 2236 §6, RFC 2710 §7, RFC 3810 §6.2). An answer of our own takes it
    /// back; a query leaves it alone.
    heard_last: bool,
    /// Whether this interface has ever told the link about this group, which is the whole of the
    /// other half of the goodbye's test: a claim never made wants no unsaying, and a link that came
    /// up between the claim and the leaving has not been told either (RFC 2236 §3, RFC 3376 §5.1).
    claimed: bool,
}

impl Group {
    fn new(g: Ip6) -> Group {
        Group { g, answer: false, state: false, timer: NONE, again: false, repeat: NONE, quiet: false, heard_last: false, claimed: false }
    }

    /// Whether we are ever allowed to tell the link about this group.
    fn speak(&self) -> bool {
        reportable(&self.g)
    }

    /// Whether this group may be named in the answer to a general query now pending: it is a group
    /// we are allowed to speak of, and no other host has answered for it since the query arrived
    /// (RFC 2236 §6, RFC 2710 §4). Whether an answer is owed at all is the pending query's own
    /// business, not the group's: a general query is answered by one message over the whole list.
    fn answer_now(&self) -> bool {
        self.speak() && !self.quiet
    }

    /// Whether the group has been claimed on the wire, which decides whether unsaying it is worth
    /// a packet: a report never sent needs no goodbye, and neither does a group another host has
    /// claimed for us, in the versions where a goodbye is a question and not a statement
    /// (RFC 2236 §6, RFC 2710 §7, RFC 3810 §6.2).
    fn spoken(&self) -> bool {
        self.claimed && !self.heard_last
    }
}

/// An answer owed to a general query, in one of the two families. The groups are read from the
/// list at the moment of sending, so a join taken after the query is in the answer as it should
/// be (RFC 3376 §5.2). `at` is the moment we answer, drawn at random from the delay of whichever
/// query arrived first; a second query while one is owed brings the moment earlier rather than
/// starting a second answer (RFC 3376 §5.2 rule 1, §8.3).
#[derive(Clone, Copy)]
struct Answer {
    at: u64,
}

/// A goodbye owed, and whether we were the ones who said we were listening.
#[derive(Clone, Copy)]
struct Bye {
    g: Ip6,
    ours: bool,
}

/// The groups of one interface, what the querier of its link is believed to speak, and the timers
/// that follows from.
///
/// The state is small and fixed: `join` fails with `Why::Full` past `GROUPS`, and no message of
/// any kind is built before the list is looked at. An interface no socket has asked about holds
/// nothing, so it runs nothing: `idle` is what keeps it out of the stack's timer list.
pub struct Mcast {
    groups: Vec<Group>,
    /// When the credit of a version 1 and of a version 2 querier run out (RFC 3376 §7.2.1, §8.12,
    /// RFC 3810 §8.2.1, §9.12). Zero means no credit running. The two are independent, and the
    /// older of the two that is running is the version we speak, whichever querier was heard last.
    old1: u64,
    old2: u64,
    /// The one credit of the other family, whose newest form has no credit to run out of.
    old1_6: u64,
    /// When the four-listening-routers group was taken up, for the sixty seconds of RFC 3376 §8.7.
    routers: u64,
    /// The moment the state was last looked at, so that `wake` can name a goodbye.
    now: u64,
    gen4: Option<Answer>,
    gen6: Option<Answer>,
    bye: Vec<Bye>,
}

impl Default for Mcast {
    fn default() -> Self {
        Mcast::new()
    }
}

impl Mcast {
    pub fn new() -> Mcast {
        Mcast {
            groups: Vec::new(),
            old1: 0,
            old2: 0,
            old1_6: 0,
            routers: 0,
            now: 0,
            gen4: None,
            gen6: None,
            bye: Vec::new(),
        }
    }

    /// The groups held here, for `getsockopt(McastOpt::Memberships)`.
    pub fn held(&self) -> Vec<Ip6> {
        self.groups.iter().map(|e| e.g).collect()
    }

    /// Whether this interface listens to the group, which is what makes the frames for it worth
    /// letting in at all (RFC 1112 §3.2.1, RFC 4541 §2.1.2).
    pub fn member(&self, g: &Ip6) -> bool {
        self.groups.iter().any(|e| &e.g == g)
    }

    /// How many groups are held here.
    pub fn count(&self) -> usize {
        self.groups.len()
    }

    /// Whether the family is currently answering to a querier older than itself, which is the one
    /// thing the credit of RFC 3376 §8.12 and RFC 3810 §9.12 is for, and the first thing a test of
    /// it looks at. A link that went down takes the credit with it (RFC 3376 §8.1).
    pub fn answers(&self, six: bool) -> bool {
        let now = self.now;
        if six {
            self.old1_6 != 0 && now < self.old1_6
        } else {
            (self.old1 != 0 && now < self.old1) || (self.old2 != 0 && now < self.old2)
        }
    }

    /// Whether nothing at all is owed here, which is how the stack keeps an interface out of its
    /// timer list. A group that is listened to and has nothing left to say about it is idle: the
    /// state is a filter entry, and a filter entry runs no timer.
    pub fn idle(&self) -> bool {
        self.wake() == NONE
    }

    /// Whether any group at all is held here, which the interface asks when it comes back up and
    /// has to decide whether the groups it still holds have to be claimed again.
    pub fn has_groups(&self) -> bool {
        !self.groups.is_empty()
    }

    /// The reading of the microsecond clock this state last worked on, which is what a deadline
    /// from `wake` is measured against. The stack counts a free-running counter instead, so it
    /// needs both to arm a timer from a deadline (RFC 3376 §8.2, RFC 3810 §9.2).
    pub fn base(&self) -> u64 {
        self.now
    }

    /// The next moment something has to happen here, in microseconds, or `NONE`. The stack folds
    /// this into its own list of wakeups, so an interface with nothing owed never wakes anybody.
    pub fn wake(&self) -> u64 {
        let mut w = NONE;
        if !self.bye.is_empty() {
            w = self.now;
        }
        for e in &self.groups {
            if e.speak() {
                if e.answer {
                    w = w.min(e.timer);
                }
                if e.again {
                    w = w.min(e.repeat);
                }
            }
        }
        if let Some(a) = self.gen4 {
            w = w.min(a.at);
        }
        if let Some(a) = self.gen6 {
            w = w.min(a.at);
        }
        // The credits for an older querier are timers too, and the one thing they are for is the
        // moment they run out: a host that never woke to find the version 2 querier gone would go
        // on answering version 2 queries for ever, in a form the version 3 querier on the link
        // cannot read (RFC 3376 §7.2.1, §8.12, RFC 3810 §8.2.1, §9.12).
        for until in [self.old1, self.old2, self.old1_6] {
            if until != 0 {
                w = w.min(until);
            }
        }
        w
    }

    /// Take a join. The group is listened to from the moment a socket asks; the report is for the
    /// router and the switch, not a permission slip, and a datagram that arrives in the meantime
    /// is ours (RFC 1112 §3.2.1, RFC 3376 §5.1, RFC 3810 §6.1).
    pub fn join(&mut self, g: &Ip6, now: u64, rnd: u32) -> Result<(), Why> {
        self.now = now;
        if !joinable(g) {
            return Err(Why::Group);
        }
        if self.member(g) {
            return Ok(()); // a second socket, or the same socket twice (RFC 3376 §8.1)
        }
        if self.groups.len() >= GROUPS {
            return Err(Why::Full);
        }
        let mut e = Group::new(*g);
        if e.speak() {
            let v = self.version(g, now);
            // RFC 3376 §5.1, RFC 3810 §9.2, RFC 2236 §3, RFC 2710 §5: a report of a change of
            // state goes out at once, and is then repeated once at a random point inside the
            // Unsolicited Report Interval. The delay drawn from a query belongs to the answer to
            // a query, which is the other thing that puts a report on the wire.
            e.answer = true;
            e.state = false;
            e.timer = now;
            // Both modern forms repeat the report of a join; the older ones, which have no
            // unsolicited report at all, do not (RFC 3376 §5.1, RFC 3810 §9.2).
            e.again = v >= if ipv6::v4(g).is_some() { 3 } else { 2 };
            e.repeat = now + core::cmp::max(1, spread(rnd, REPEAT));
        }
        self.groups.push(e);
        if *g == ipv6::mapped(ALL_MCAST_ROUTERS) {
            self.routers = now;
        }
        Ok(())
    }

    /// A socket let go of a group, and `held` says whether a socket on this interface still wants
    /// it. While one does, nothing changes at all: the interface goes on listening, and nothing goes
    /// on the wire, because a reference is not a membership and the standards have no rule that a
    /// group is unsaid while someone still holds it (RFC 3376 §8.1's "listened to as long as at
    /// least one socket has it", RFC 3678 §5.1, which drops a source list and not the group).
    pub fn release(&mut self, g: &Ip6, now: u64, held: bool) -> Result<(), Why> {
        if held {
            return if self.member(g) { Ok(()) } else { Err(Why::NotMember) };
        }
        self.drop(g, now)
    }

    /// The last holder is gone: the group comes off the list and the goodbye goes out on the next
    /// tick, in the form the querier is believed to speak, and in the versions that ask permission,
    /// only if no other host has been heard for it (RFC 2236 §3, §6, RFC 3376 §5.1, RFC 3810 §6.1,
    /// RFC 2710 §6).
    fn drop(&mut self, g: &Ip6, now: u64) -> Result<(), Why> {
        self.now = now;
        let at = self.groups.iter().position(|e| &e.g == g).ok_or(Why::NotMember)?;
        let e = self.groups.remove(at);
        if e.speak() && e.spoken() {
            self.bye.push(Bye { g: e.g, ours: e.spoken() && !e.heard_last });
        }
        if *g == ipv6::mapped(ALL_MCAST_ROUTERS) {
            self.routers = 0;
        }
        Ok(())
    }

    /// Forget every group, because the interface went away. Nothing is said on the wire for a link
    /// that is gone, and the querier has its own timers for the case.
    pub fn down(&mut self) {
        // The groups stay: they belong to the sockets that joined them, and those are still open
        // across a carrier that is yanked and a lease that has to be asked for again. What goes is
        // everything that was owed to a link that is no longer there to hear it, and everything the
        // link's own behaviour had taught us about it (RFC 3376 §8.1, §8.12, RFC 3810 §9.1, §9.12).
        self.bye.clear();
        self.gen4 = None;
        self.gen6 = None;
        self.old1 = 0;
        self.old2 = 0;
        self.old1_6 = 0;
        for e in &mut self.groups {
            e.answer = false;
            e.timer = NONE;
            e.again = false;
            e.repeat = NONE;
            e.quiet = false;
            e.claimed = false;
        }
    }

    /// The interface came back up. Every group still held has to be claimed again, since a router
    /// that has not heard from us for a while may have forgotten us, and a querier that is still
    /// there will ask (RFC 3376 §5.1, §8.1).
    pub fn up(&mut self, now: u64) {
        self.now = now;
        for e in &mut self.groups {
            e.answer = e.speak();
            e.state = false;
            e.timer = if e.answer { now } else { NONE };
            e.again = false;
            e.quiet = false;
            e.heard_last = false;
        }
        // The claim of a group goes out in the form its own family's querier speaks, so each
        // family is asked again through its own slot.
        if self.four() {
            self.gen4 = Some(Answer { at: now });
        }
        if self.six() {
            self.gen6 = Some(Answer { at: now });
        }
    }

    /// Whether any speakable group of the IPv4 family is held here.
    fn four(&self) -> bool {
        self.groups.iter().any(|e| e.speak() && ipv6::v4(&e.g).is_some())
    }

    /// Whether any speakable group of the IPv6 family is held here.
    fn six(&self) -> bool {
        self.groups.iter().any(|e| e.speak() && ipv6::v4(&e.g).is_none())
    }

    /// The version of the protocol to use for one group, which is the version the querier of the
    /// link speaks while it is believed to be there (RFC 3376 §7.2.1, RFC 3810 §8.2.1).
    pub fn version(&self, g: &Ip6, now: u64) -> u8 {
        if ipv6::v4(g).is_some() {
            self.version4(now)
        } else {
            self.version6(now)
        }
    }

    /// RFC 3376 §7.2.1: version 3 while no older querier is believed present; version 2 while the
    /// credit for one runs; version 1 while the credit for a version 1 querier runs.
    pub fn version4(&self, now: u64) -> u8 {
        if self.old1 != 0 && now < self.old1 {
            1
        } else if self.old2 != 0 && now < self.old2 {
            2
        } else {
            3
        }
    }

    /// RFC 3810 §8.2.1, with one credit for the link: version 2 unless the credit for a version 1
    /// querier runs.
    pub fn version6(&self, now: u64) -> u8 {
        if self.old1_6 != 0 && now < self.old1_6 {
            1
        } else {
            2
        }
    }

    /// When the credit for an older querier of the given family runs out, 0 for none: what the
    /// stack compares a restart of the querier against (RFC 3376 §8.12, §9.9, RFC 3810 §9.12).
    pub fn older(&self, six: bool) -> u64 {
        if six {
            self.old1_6
        } else {
            core::cmp::max(self.old1, self.old2)
        }
    }

    /// The moment the four-listening-routers group was taken up, for the sixty seconds of
    /// RFC 3376 §8.7.
    pub fn routers_at(&self) -> u64 {
        self.routers
    }

    /// A query came in and was checked by `hear4`. The interface owes an answer.
    pub fn query(&mut self, q: &Query, at: u64, rnd: u32) {
        self.heard(q, at, rnd, false)
    }

    /// The same for the IPv6 family.
    pub fn query6(&mut self, q: &Query, at: u64, rnd: u32) {
        self.heard(q, at, rnd, true)
    }

    /// The rules of RFC 3376 §7.2.1 and §8.15 with RFC 3810 §8.2.1 and §9.13, for both families at
    /// once. The version of the querier is what decides the form of an answer, and the credit for
    /// an older one is set only by that older querier's own queries: a version 2 general query
    /// (RFC 3376 §7.2.1 names the general form for version 2, whose group-specific queries a
    /// version 3 host must not read as evidence of a version 2 querier), and any version 1 query,
    /// version 1 having no group-specific form at all (RFC 1112 §4). A query of a newer version
    /// does not clear a credit that is running.
    fn heard(&mut self, q: &Query, now: u64, rnd: u32, six: bool) {
        self.now = now;
        let probe = if six { ALL_NODES6 } else { ipv6::mapped(ALL_SYSTEMS) };
        let before = self.version(&probe, now);
        let credit = if six {
            q.version == 1
        } else {
            q.version == 1 || (q.version == 2 && q.group.is_none())
        };
        // The credit's length is the older querier's own arithmetic: its robustness, default two
        // (§4.1.6, §5.1.8, §8.1, §9.1), times the query interval of the query just heard, default a
        // hundred and twenty-five seconds (§4.1.7, §5.1.9, §8.2, §9.2), plus one whole query
        // response interval of ten seconds (§8.3, §9.3) — which is the 260 seconds of RFC 3376
        // §8.12 and RFC 3810 §9.12 at the defaults, and shorter or longer as the querier's own
        // query says. A version 1 querier has neither field to say either number with (RFC 1112 §4,
        // RFC 2710 §4), so it gets the defaults.
        if credit {
            // The length of the credit is the older querier's own arithmetic: its robustness times
            // its query interval, plus one query response interval, which is what RFC 3376 §8.12
            // says in those words and RFC 3810 §9.12 copies. All three numbers are already what the
            // querier did not say they are, so nothing here repeats a default.
            let until = now + q.credit();
            if six {
                self.old1_6 = until;
            } else if q.version == 1 {
                self.old1 = until;
            } else {
                self.old2 = until;
            }
        }
        // A host that changes compatibility mode cancels every timer of the version it is leaving
        // (RFC 3376 §7.2.1, RFC 3810 §8.2.1).
        if before != self.version(&probe, now) {
            self.cancel();
        }
        match q.group {
            None => {
                // A general query: the whole list, in one message, somewhere inside the delay.
                let due = delay_at(now, rnd, q);
                let slot = if six { &mut self.gen6 } else { &mut self.gen4 };
                *slot = Some(match *slot {
                    // One is already owed: the two queries are answered together at the earlier of
                    // the two moments, both having asked in time (RFC 3376 §5.2 rule 1, §8.3).
                    Some(old) => Answer { at: old.at.min(due) },
                    None => Answer { at: due },
                });
                // A query of this family is also what ends the silence its last one bought: the
                // suppression of RFC 2236 §6 and RFC 2710 §4 lasts one response interval of *that*
                // query and nothing carries over to the next.
                for e in &mut self.groups {
                    if ipv6::v4(&e.g).is_none() == six {
                        e.quiet = false;
                    }
                }
            }
            Some(g) => {
                // A group-specific query, which is answered only by the group it names and only if
                // a general answer is not already owed sooner for it (RFC 3376 §5.2 rule 2, §8.3,
                // and the versions that do not know the rule do not have the problem).
                if let Some(e) = self.groups.iter_mut().find(|e| e.g == g && e.speak() && !e.quiet) {
                    // A query asks what we are in, which is a question asked again after any
                    // silence another host's report bought for us (RFC 3376 §5.2, RFC 2236 §6).
                    e.answer = true;
                    e.state = true;
                    e.quiet = false;
                    e.timer = delay_at(now, rnd, q);
                }
            }
        }
    }

    /// Every timer back to nothing, for a change of compatibility mode (RFC 3376 §7.2.1,
    /// RFC 3810 §8.2.1).
    fn cancel(&mut self) {
        self.gen4 = None;
        self.gen6 = None;
        for e in &mut self.groups {
            e.answer = false;
            e.timer = NONE;
            e.again = false;
            e.repeat = NONE;
        }
    }

    /// A Report from another host, of a version that suppresses, naming one group: the answer we
    /// owe for that group is no longer owed (RFC 2236 §6, RFC 2710 §4). Nothing else changes, and
    /// no version above 2 suppresses anything at all (RFC 3376 §7.2.2, RFC 3810 §8.2.2).
    pub fn reported(&mut self, g: &Ip6) {
        if let Some(e) = self.groups.iter_mut().find(|e| e.g == *g) {
            e.answer = false;
            e.timer = NONE;
            e.quiet = true;
            e.heard_last = true;
        }
    }

    /// The messages owed now, and the timers moved on. `src` is what the interface can send from,
    /// and a report whose family has no address to come from waits a second and is not lost
    /// (RFC 3590 §3); the wait belongs to that family alone.
    pub fn tick(&mut self, now: u64, src: Src) -> Vec<Talk> {
        self.now = now;
        let mut out = Vec::new();
        // The goodbyes first: a group that is gone from the list would otherwise never be unsaid.
        for b in core::mem::take(&mut self.bye) {
            let v = self.version(&b.g, now);
            let modern = if ipv6::v4(&b.g).is_some() { v == 3 } else { v == 2 };
            if modern || b.ours {
                out.extend(talk_leave(&b.g, &src, v));
            }
        }
        // The one repeat of a report we sent ourselves (RFC 3376 §5.1, RFC 3810 §9.2).
        for i in 0..self.groups.len() {
            if !self.groups[i].again || now < self.groups[i].repeat {
                continue;
            }
            let g = self.groups[i].g;
            let v = self.version(&g, now);
            let said = talk_reports(&[g], &src, v, false);
            if said.is_none() {
                // No address of that family to come from, so the repeat waits with the report it
                // repeats (RFC 3590 §3).
                self.groups[i].repeat = now + RETRY;
                continue;
            }
            self.groups[i].again = false;
            self.groups[i].repeat = NONE;
            self.groups[i].claimed = true;
            // The retransmission of a report we sent for a change of state, which is the same
            // message again and not the state of the group (RFC 3376 §5.1, RFC 3810 §9.2).
            out.push(said.unwrap());
        }
        // The answer to a general query, which takes the whole list of the family in one message
        // and so swallows any single-group answer owed for the same moment (RFC 3376 §5.2 rule 1,
        // RFC 3810 §8.2 rule 1).
        for six in [false, true] {
            let Some(a) = (if six { self.gen6 } else { self.gen4 }) else { continue };
            if now < a.at {
                continue;
            }
            // Every group of the family that another host has not reported for us: a report heard
            // from elsewhere stands for the group it named, and for that group we keep quiet
            // (RFC 2236 §6, RFC 2710 §4, and nothing of the kind in the versions above 2).
            let gs: Vec<Ip6> = self
                .groups
                .iter()
                .filter(|e| e.answer_now() && (ipv6::v4(&e.g).is_none() == six))
                .map(|e| e.g)
                .collect();
            if gs.is_empty() {
                if six {
                    self.gen6 = None
                } else {
                    self.gen4 = None
                }
                continue;
            }
            if (six && src.ll.is_none()) || (!six && src.v4.is_none()) {
                // Nothing of that family to come from. The answer waits, and only this family's
                // timer moves (RFC 3590 §3).
                let slot = if six { &mut self.gen6 } else { &mut self.gen4 };
                *slot = Some(Answer { at: now + RETRY });
                continue;
            }
            if six {
                self.gen6 = None
            } else {
                self.gen4 = None
            }
            for g in &gs {
                if let Some(e) = self.groups.iter_mut().find(|e| e.g == *g) {
                    e.answer = false;
                    e.timer = NONE;
                    e.claimed = true;
                }
            }
            // Our own answer now speaks for these groups, so the credit for the last report of one
            // of them is ours again and a goodbye for it would be ours to send. The silence is not
            // undone here — it ends with the next query (RFC 2236 §6).
            for e in &mut self.groups {
                if e.answer_now() {
                    e.heard_last = false;
                }
            }
            let v = self.version(&gs[0], now);
            {
                // The answer to a general query is never held back by what another host said: RFC
                // 3376 appendix A.2 took the suppression of host reports out of version 3, and the
                // versions below it cancel a pending answer group by group in `reported`, not here.
                // The newest forms carry the whole list in one message, the older ones have room
                // for one group apiece (RFC 3376 §5.2 rule 1, RFC 2236 §3, RFC 3810 §8.2).
                // The versions above 2 carry the whole list in one message; the older forms have
                // room for one group apiece (RFC 3376 §5.2 rule 1, RFC 2236 §3, RFC 3810 §8.2).
                if v >= 3 {
                    out.extend(talk_reports(&gs, &src, v, true));
                } else {
                    for g in &gs {
                        out.extend(talk_reports(&[*g], &src, v, true));
                    }
                }
            }
        }
        // The answer to a group-specific query, one message per group (RFC 3376 §5.2 rule 2). A
        // group the general answer above has just carried is not said twice.
        for i in 0..self.groups.len() {
            if !self.groups[i].answer || now < self.groups[i].timer {
                continue;
            }
            let g = self.groups[i].g;
            let state = self.groups[i].state;
            let v = self.version(&g, now);
            let said = talk_reports(&[g], &src, v, state);
            if said.is_none() {
                // No address of that family to come from, so the report cannot be made yet and is
                // not lost: it waits a second of its own (RFC 3590 §3).
                self.groups[i].timer = now + RETRY;
                continue;
            }
            self.groups[i].answer = false;
            self.groups[i].timer = NONE;
            // This is the turn the interface first told the link about the group, in the versions
            // that answer a query for one group at a time, and it is what makes a later goodbye
            // worth sending: a claim never made wants no unsaying (RFC 2236 §3, RFC 3376 §5.1).
            self.groups[i].claimed = true;
            // An answer owed for one group is said for that group whatever another host has said
            // in the versions above 2, where RFC 3376 appendix A.2 removed the suppression of host
            // reports; in the older ones a report heard from elsewhere has already taken the answer
            // away, in `reported` (RFC 2236 §4, RFC 2710 §7).
            out.extend(said);
        }
        out
    }

}

impl Query {
    /// The one place the delay a query asks for becomes an answer delay, in microseconds: the
    /// response interval of RFC 3376 §8.3 that the query carries, capped at what a host can usefully
    /// wait for. A code of zero was read as a version 1 query by §7.2.1 and came through with the
    /// ten seconds of RFC 2236 §4, so a query left with none is one a test wrote by hand, and is
    /// answered at once. Both arms of `Mcast::heard` take their spread from here.
    pub fn response(&self) -> u64 {
        self.max_us.min(MAX_SPREAD)
    }

    /// The credit an older querier is given from the moment it was heard: its own robustness times
    /// its own query interval, plus one query response interval, which is the arithmetic of
    /// RFC 3376 §8.12 and RFC 3810 §9.12. Where the query had no field to carry a response interval
    /// at all, the third number is the ten seconds of RFC 2236 §4 and RFC 2710 §4, which with the
    /// two defaults in the reader is the 260 seconds both documents name.
    pub fn credit(&self) -> u64 {
        let response = if self.max_us == 0 { MAX_RESPONSE_DEFAULT } else { self.response() };
        u64::from(self.robust) * self.qi + response
    }

    /// A general query of the given version and delay, with nothing else on it: what the tests
    /// hand in, and what a host's own state needs when it has no querier to answer.
    pub fn at(version: u8, max_us: u64) -> Query {
        Query { version, group: None, max_us, qi: QUERY_INTERVAL, suppress: false, robust: ROBUST as u8, sources: false }
    }
}

/// The moment to answer a query, drawn from `rnd`, which has to be a fresh random number and not a
/// constant: RFC 3376 §9.1 puts the cost of a querier's restart on whichever implementation cannot
/// spread. Both arms of `Mcast::heard` come through here, so a general query and a group-specific
/// one are delayed by the same arithmetic out of the same field of the message (RFC 3376 §4.1.1,
/// RFC 2236 §4, RFC 2710 §4). What the querier allowed is `Query::response`, and a delay of nothing
/// is answered at once; anything else gets at least one tick of spread, so that the moment we chose
/// is not already in the past.
fn delay_at(now: u64, rnd: u32, q: &Query) -> u64 {
    let cap = q.response();
    if cap == 0 {
        return now;
    }
    now + core::cmp::max(1, spread(rnd, cap))
}

/// A wait of at most `max_us` drawn from `rnd`, which must be a fresh random number from the stack
/// and not a constant: RFC 3376 §9.1 puts the cost of a querier's restart on whichever
/// implementation cannot spread, and a fixed offset makes every host on the link answer in the
/// same microsecond.
pub fn spread(rnd: u32, max_us: u64) -> u64 {
    if max_us == 0 {
        0
    } else {
        (rnd as u64) % (max_us + 1)
    }
}
// ---------------------------------------------------------------------- what goes out, and how

/// The Report or Reports for a list of groups, in the form the querier of the link is believed to
/// speak, to the address that form uses, or nothing if the interface has no address of that
/// family to come from. `current` marks the message as the answer to a query rather than a claim
/// of a new state, which is the only thing the two forms differ in (RFC 3376 §5.1, §5.2,
/// RFC 3810 §9.2, §9.3, RFC 2236 §3, RFC 2710 §4, §5).
fn talk_reports(gs: &[Ip6], src: &Src, version: u8, current: bool) -> Option<Talk> {
    let (four, six) = (ipv6::v4(&gs[0]).is_some(), ipv6::v4(&gs[0]).is_none());
    if four {
        let from = src.v4?;
        let gs: Vec<Ip> = gs.iter().filter_map(ipv6::v4).collect();
        let dst = if version == 3 { ALL_MCAST_ROUTERS } else { gs[0] };
        Some(Talk::Four { dst, ttl: 1, alert: version >= 2, msg: reports4(&gs, version, current, from) })
    } else if six {
        let from = src.ll?;
        Some(Talk::Six { dst: if version == 2 { MLD_ROUTERS6 } else { gs[0] }, alert: true, msg: reports6(&from, gs, version, current) })
    } else {
        None
    }
}

/// The end of a group. Version 2 of IGMP has a Leave Group message and version 3 has none, saying
/// the same with a record that names no source left to hear from; MLDv1 has a Done and MLDv2 says
/// the same thing as IGMPv3 does (RFC 2236 §3, §6, RFC 3376 §3.1, §5.1, RFC 2710 §6, RFC 3810 §6.1).
fn talk_leave(g: &Ip6, src: &Src, version: u8) -> Option<Talk> {
    match ipv6::v4(g) {
        Some(a) => {
            src.v4?;
            // A version 1 host has no message for the end of a group at all: RFC 1112 §7 does not
            // define one, and the routers of such a link time the group out themselves.
            if version < 2 {
                return None;
            }
            let (msg, dst) = leave4(a, version);
            Some(Talk::Four { dst, ttl: 1, alert: version >= 2, msg })
        }
        None => {
            let from = src.ll?;
            let (msg, dst) = leave6(&from, g, version);
            Some(Talk::Six { dst, alert: true, msg })
        }
    }
}

/// Fill in the checksum of an IGMP message, over the message alone with the field itself zero, and
/// never as zero, which the document reserves for "no checksum" (RFC 1112 §4).
fn seal(m: &mut [u8]) {
    m[2] = 0;
    m[3] = 0;
    let c = if igmp_sum(m) == 0 { 0xffffu16 } else { igmp_sum(m) }.to_be_bytes();
    m[2] = c[0];
    m[3] = c[1];
}

/// The same for an MLD message, whose checksum covers the IPv6 pseudo-header as well and so needs
/// the addresses it will travel between (RFC 2710 §4, RFC 3810 §5).
fn seal6(m: &mut [u8], src: &Ip6, dst: &Ip6) {
    let c = super::wire::checksum6(src, dst, 58, m).to_be_bytes();
    m[2] = c[0];
    m[3] = c[1];
}

/// An IGMP message for a list of groups, as Version 1 (RFC 1112 §4: eight bytes, the address, no
/// code), Version 2 (RFC 2236 §3: the same eight bytes with a delay code that a report does not
/// use) or Version 3 (RFC 3376 §4.2: eight bytes of header and one record per group, every record
/// claiming the whole group, which is what a host with no source filters has).
pub fn reports4(gs: &[Ip], version: u8, current: bool, _from: Ip) -> Vec<u8> {
    if version < 3 {
        let mut m = vec![if version == 1 { IGMP_V1_REPORT } else { IGMP_V2_REPORT }, 0, 0, 0];
        m.extend_from_slice(&gs[0]);
        seal(&mut m);
        return m;
    }
    let mut m = vec![IGMP_V3_REPORT, 0, 0, 0, 0, 0, (gs.len() >> 8) as u8, gs.len() as u8];
    for g in gs {
        // A group with no source in its record stands for every source, which is what a host with
        // no filter is claiming, whether as the state it is in or as the change to it (RFC 3376
        // §4.2.12, §5.1).
        m.extend_from_slice(&[if current { REC_MODE_IS_EX } else { REC_TO_EX }, 0, 0, 0]);
        m.extend_from_slice(g);
    }
    seal(&mut m);
    m
}

/// An IGMP Report for one group (RFC 3376 §4.2, RFC 2236 §3, RFC 1112 §4).
pub fn report4(g: Ip, version: u8, current: bool, from: Ip) -> Vec<u8> {
    reports4(&[g], version, current, from)
}

/// Where a Report of that version goes: the group itself for versions 1 and 2, so that the other
/// listeners hear it and can keep quiet, and the version 3 routers otherwise (RFC 2236 §9,
/// RFC 3376 §4.2.14).
pub fn report_dst4(g: Ip, version: u8) -> Ip {
    if version == 3 {
        ALL_MCAST_ROUTERS
    } else {
        g
    }
}

/// The message that says a group is finished with, and where it goes. A version 3 host has no
/// Leave, and sends a change to include over no source, which is the record of a group with
/// nothing left to hear from; version 2 has the Leave to the all-routers address (RFC 2236 §3,
/// RFC 3376 §3.1, §5.1, §8.1).
pub fn leave4(g: Ip, version: u8) -> (Vec<u8>, Ip) {
    if version == 3 {
        let mut m = vec![IGMP_V3_REPORT, 0, 0, 0, 0, 0, 0, 1, REC_TO_IN, 0, 0, 0];
        m.extend_from_slice(&g);
        seal(&mut m);
        (m, ALL_MCAST_ROUTERS)
    } else {
        let mut m = vec![IGMP_V2_LEAVE, 0, 0, 0];
        m.extend_from_slice(&g);
        seal(&mut m);
        (m, ALL_ROUTERS4)
    }
}

/// An MLD message for the list of groups, as version 1 (RFC 2710 §4: one report, one group, to the
/// group's own address) or version 2 (RFC 3810 §5.2, §9.3: one report, one record per group, to
/// ff02::16). The IPv6 all-nodes destination of a version 1 report is what the RFC asks for and
/// what a router's Listener History is about (RFC 3810 §6.1).
pub fn reports6(src: &Ip6, gs: &[Ip6], version: u8, current: bool) -> Vec<u8> {
    if version < 2 {
        let mut m = vec![MLD_V1_REPORT, 0, 0, 0, 0, 0, 0, 0];
        m.extend_from_slice(&gs[0]);
        seal6(&mut m, src, &gs[0]);
        return m;
    }
    // Eight bytes of header and twenty a record, with nothing behind the last of them: RFC 3810
    // §5.2.11 says a Report MUST NOT carry octets beyond the last Multicast Address Record, and
    // the four-byte auxiliary count some documents picture at the end is not in the format of
    // §5.2. A receiver that finds octets there still checks the checksum over them and ignores
    // them, which is what `read_mld` does.
    let mut m = vec![MLD_V2_REPORT, 0, 0, 0, 0, 0, (gs.len() >> 8) as u8, gs.len() as u8];
    for g in gs {
        // Type, no auxiliary words, no sources, and the group in the sixteen bytes the family
        // has: the record of a host that listens to the group and filters nothing (RFC 3810
        // §5.2.4, §5.2.12, §9.2, §9.3).
        m.extend_from_slice(&[if current { REC_MODE_IS_EX } else { REC_TO_EX }, 0, 0, 0]);
        m.extend_from_slice(g);
    }
    seal6(&mut m, src, &MLD_ROUTERS6);
    m
}

/// An MLDv1 Report, for one group (RFC 2710 §4, §7).
pub fn report6(src: &Ip6, g: &Ip6) -> Vec<u8> {
    let mut m = vec![MLD_V1_REPORT, 0, 0, 0, 0, 0, 0, 0];
    m.extend_from_slice(g);
    seal6(&mut m, src, g);
    m
}

/// An MLDv1 Done, to the all-routers address (RFC 2710 §4, §7).
pub fn done6(src: &Ip6, g: &Ip6) -> Vec<u8> {
    let mut m = vec![MLD_V1_DONE, 0, 0, 0, 0, 0, 0, 0];
    m.extend_from_slice(g);
    seal6(&mut m, src, &ALL_ROUTERS6);
    m
}

/// The goodbye for a group of either family, and its destination. MLDv1 has a Done; MLDv2 has no
/// such message and says the end of a group with a change to include over no source, which is the
/// record of a group whose filter is empty. A change to *exclude* over no sources would be the
/// opposite claim, that the host wants the group from every source, and is what a join says, so
/// this is not a message to get the wrong way round (RFC 3810 §5.2, §6.1, with the table of
/// RFC 3376 §5.1).
pub fn leave6(src: &Ip6, g: &Ip6, version: u8) -> (Vec<u8>, Ip6) {
    if version < 2 {
        (done6(src, g), ALL_ROUTERS6)
    } else {
        let mut m = vec![MLD_V2_REPORT, 0, 0, 0, 0, 0, 0, 1, REC_TO_IN, 0, 0, 0];
        m.extend_from_slice(g);
        seal6(&mut m, src, &MLD_ROUTERS6);
        (m, MLD_ROUTERS6)
    }
}

/// A query, to send as the querier of a link. The tests use this to drive the state machine, and
/// a router would use it for real; the module does not itself act as one, and the interface code
/// has to add the Router Alert option to whatever it sends (RFC 3376 §4.1, §9.1, RFC 3810 §5.1,
/// §7.1). The version 1 forms have no such thing (RFC 1112 §4).
pub fn query4(g: Option<Ip>, version: u8, max_us: u64) -> Vec<u8> {
    let mut m = vec![IGMP_QUERY, if version == 3 { qcode(max_us) } else if version == 2 { tenth(max_us) } else { 0 }, 0, 0];
    match g {
        Some(g) => m.extend_from_slice(&g),
        None => m.extend_from_slice(&[0; 4]),
    }
    if version == 3 {
        // RFC 3376 §4.1.4: the four reserved bits, the suppression flag, the three bits of the
        // Querier's Robustness Variable, the interval code, and no sources.
        m.extend_from_slice(&[ROBUST as u8, qcode(QUERY_INTERVAL), 0, 0]);
    }
    seal(&mut m);
    m
}

/// The same for the other family (RFC 2710 §3, RFC 3810 §5.1). An MLDv1 query carries its delay in
/// milliseconds; an MLDv2 one codes it, and codes the interval between its general queries too.
pub fn query6(g: Option<Ip6>, version: u8, max_us: u64) -> Vec<u8> {
    let mut m = vec![MLD_QUERY, 0, 0, 0];
    let d: u16 = if version == 1 { (max_us / 1000).min(u16::MAX as u64) as u16 } else { u16::from(qcode(max_us)) };
    m.extend_from_slice(&d.to_be_bytes());
    m.extend_from_slice(&[0, 0]);
    match g {
        Some(g) => m.extend_from_slice(&g),
        None => m.extend_from_slice(&[0; 16]),
    }
    if version == 2 {
        m.extend_from_slice(&[ROBUST as u8, qcode(QUERY_INTERVAL), 0, 0]);
    }
    seal6(&mut m, &ALL_NODES6, &g.unwrap_or(ALL_NODES6));
    m
}

/// The coded form of a delay or an interval, of the version 3 and MLDv2 shapes (RFC 3376 §4.1.1,
/// RFC 3810 §5.1.9): under 1280 tenths it is the tenths themselves, at or above it the top bit
/// marks the floating form and the value is (mant | 0x10) << (exp + 3) tenths.
fn qcode(us: u64) -> u8 {
    let t = us / 100_000;
    if t < 128 {
        t as u8
    } else {
        let mut best = (0u8, 0u64);
        for e in 1u8..=7 {
            for m in 0u8..=15 {
                let v = (u64::from(m) + 16) << (e + 3);
                if v <= t && v > best.1 {
                    best = (0x80 | (e << 4) | m, v);
                }
            }
        }
        best.0
    }
}

/// The tenths code of a version 2 query, which has no floating form and no zero, so the shortest
/// delay it can ask for is one tenth (RFC 2236 §2: code 0 means the default of ten seconds).
fn tenth(us: u64) -> u8 {
    (us / 100_000).clamp(1, 255) as u8
}

// ------------------------------------------------------------------ what comes in, and its checks

/// Everything about a datagram that carries an IGMP message: the hop count it came in with, the
/// destination address it came to, whether the router-alert option was on it, and the source,
/// which a version 2 query must not have taken from the all-systems address (RFC 2236 §2, §4,
/// RFC 3376 §4.1.12, §9.2).
pub fn hear4(ttl: u8, dst: Ip, alert: bool, from: Ip, own: bool, p: &[u8]) -> Option<In> {
    // RFC 2236 §2, RFC 3376 §4.2: a query has a hop limit of 1 and must be looked at for the
    // version of the querier before it is dropped for anything else about it. A Report is not
    // limited in hop count by the document, and the only limit we apply is that it came from the
    // link, which the check of the source address against the interface's own subnet does for us
    // where the interface has one.
    match read_igmp(p)? {
        Igmp::Query(q) => {
            if ttl != 1 {
                return None;
            }
            // RFC 3376 §9.1 and RFC 2236 §2: a router that speaks version 2 or 3 must put the
            // Router Alert option on its queries. A version 1 query has no such thing, the option
            // being younger than the protocol (RFC 1112 §4).
            if q.version >= 2 && !alert {
                return None;
            }
            // RFC 3376 §4.1.12, read with the address of RFC 1112 §4: a query with no group in it
            // is general and comes to all-systems; one that names a group comes to that group.
            if q.group.is_none() && dst != ALL_SYSTEMS {
                return None;
            }
            if q.group.is_some() && q.group != Some(ipv6::mapped(dst)) {
                return None;
            }
            Some(In::Query(q))
        }
        Igmp::Reports(v, rs) => {
            // Three things stand between a report and the silence it buys. Version 3 took the
            // suppression of host reports out altogether (RFC 3376 appendix A.2), so a version 3
            // report speaks for nothing here. A report whose source is an address no interface can
            // have — the unspecified one or a group — is not a host speaking, the address a report
            // comes from being its sender's own interface (RFC 3376 §4.2.1, RFC 2236 §2). And a
            // report of *this* interface, back from the loop or reflected by a bridge, is our own
            // voice: it is another host's report that suppresses (RFC 2236 §5), so ours leaves
            // what we owe untouched.
            if v >= 3 || own || from == [0; 4] || from[0] >= 224 {
                return Some(In::Heard(Vec::new()));
            }
            Some(In::Heard(rs.iter().filter(|r| !r.leaving()).map(|r| ipv6::mapped(r.group)).collect()))
        }
        Igmp::Leave(_) => None,
    }
}

/// The same for an ICMPv6 datagram carrying MLD: the hop limit, the router-alert option, the
/// source address and the destination (RFC 2710 §3.7, §4, RFC 3810 §5.1, §6.2, §7.1).
pub fn hear6(hop: u8, alert: bool, src: &Ip6, dst: &Ip6, own: bool, p: &[u8]) -> Option<In> {
    let m = read_mld(p, dst)?;
    // RFC 2710 §3.7, RFC 3810 §5.1, §6.2: the hop limit of 1, and the Router Alert option on every
    // MLD message, including the version 1 shapes, which are addressed to a multicast address and
    // so need the option to reach a router's own queue (RFC 3810 §7.1).
    if hop != 1 || !alert {
        return None;
    }
    // RFC 3810 §6.2: a query from an address that is not the link-local of the link it came over
    // is an error and is ignored. A report may come from anywhere on the link, and is a unicast.
    let query = matches!(m, Mld::Query(_));
    if query && !link_local(src) {
        return None;
    }
    if !query && joinable(src) {
        return None;
    }
    match m {
        Mld::Query(q) => Some(In::Query(q)),
        Mld::Reports(v, rs) => {
            // The same rules as IPv4, except that the unspecified source a report may carry while
            // the interface has no address of the family yet is lawful here (RFC 3810 §5.2.13) and
            // no reason to ignore the report (RFC 2710 §4, RFC 3376 appendix A.2).
            if v >= 2 || own {
                return Some(In::Heard(Vec::new()));
            }
            Some(In::Heard(rs.iter().filter(|r| !r.leaving()).map(|r| r.group).collect()))
        }
        // A Done is not a report, and RFC 2710 §6.1 is clear that it means the opposite of what a
        // report means; nobody's pending report is cancelled by it.
        Mld::Done(_) => Some(In::Heard(Vec::new())),
    }
}

/// FE80::/10, the only source a query may come from (RFC 4291 §2.5.9, RFC 3810 §6.2, and the
/// rule the interface code already applies to every IPv6 packet that is not a neighbour message).
pub fn link_local(a: &Ip6) -> bool {
    u16::from_be_bytes([a[0], a[1]]) & 0xffc0 == 0xfe80
}

// --------------------------------------------------------------- the frames a message travels in

/// The IPv4 header an IGMP message travels in: protocol 2, TTL 1, and the Router Alert option
/// when the version of the query asks for one, which makes the header twenty-four bytes (RFC 1112
/// §4, RFC 2113 §4, RFC 3376 §9.1). The checksum of the header and of the message are both the
/// one's complement of the same kind of sum, over the bytes of each.
pub fn packet4(src: Ip, dst: Ip, id: u16, alert: bool, msg: &[u8]) -> Vec<u8> {
    let ihl = if alert { 6u8 } else { 5u8 };
    let total = (usize::from(ihl) * 4 + msg.len()) as u16;
    let (tb, ib) = (total.to_be_bytes(), id.to_be_bytes());
    let mut p = vec![0x40 | ihl, 0, tb[0], tb[1], ib[0], ib[1], 0x40, 0, 1, 2, 0, 0];
    p.extend_from_slice(&src);
    p.extend_from_slice(&dst);
    if alert {
        // The Router Alert option asks a router to hand the message up instead of sending it on
        // (RFC 2113 §4). Type 148, length 4, and a value of zero, which is the only one defined;
        // nothing of ours belongs in it, and the header's checksum is not it.
        p.extend_from_slice(&[148, 4, 0, 0]);
    }
    // One sum over the whole header, option included, with the field itself zero (RFC 1112 §4).
    let h = super::wire::checksum(&p).to_be_bytes();
    p[10] = h[0];
    p[11] = h[1];
    p.extend_from_slice(msg);
    p
}

/// The IPv6 header an MLD message travels in, hop limit 1 and a hop-by-hop options header
/// carrying the Router Alert when asked for (RFC 2710 §3.7, RFC 2113 §3, RFC 3810 §5.1, §7.1).
/// The message's own checksum already covers the pseudo-header of these addresses (RFC 3810 §5).
pub fn packet6(src: &Ip6, dst: &Ip6, alert: bool, msg: &[u8]) -> Vec<u8> {
    if !alert {
        return super::wire::ipv6(src, dst, 58, 1, msg);
    }
    // A hop-by-hop options header of eight bytes in front of the message: ICMPv6 named as what
    // follows it, the header's length of zero meaning eight bytes, and the Router Alert option of
    // RFC 2711 §2.1 — the five low bits of the first byte carrying 5, the length 2, and the value
    // 0 meaning "an MLD message follows" — with two Pad1 bytes filling the header out. RFC 2710
    // §4, RFC 3810 §7.1 and §8.1 ask for the option; RFC 2460 §4.3 for its place, first after the
    // IPv6 header, which therefore names hop-by-hop and not ICMPv6.
    let mut body = Vec::with_capacity(8 + msg.len());
    body.extend_from_slice(&[58, 0, 5, 2, 0, 0, 1, 0]);
    body.extend_from_slice(msg);
    super::wire::ipv6(src, dst, 0, 1, &body)
}

/// The destination MAC of a group, either family: 01-00-5E with the low 23 bits of an IPv4 group
/// and the low 32 bits of an IPv6 one, the 24th bit of the address dropped on the way (RFC 1112
/// §6.4, RFC 2464 §7).
pub fn group_mac(g: &Ip6) -> [u8; 6] {
    match ipv6::v4(g) {
        Some(a) => [0x01, 0x00, 0x5e, a[1] & 0x7f, a[2], a[3]],
        None => [0x33, 0x33, g[12], g[13], g[14], g[15]],
    }
}

/// Whether a frame's destination is one of the two forms above or the broadcast address, which is
/// how an interface decides a frame is worth a look before it takes the header apart (RFC 1112
/// §6.4, RFC 2464 §7).
pub fn group_frame(dst: &[u8]) -> bool {
    dst.len() >= 4 && dst[0..3] == [0x01, 0x00, 0x5e][..] || dst.len() >= 2 && dst[0..2] == [0x33, 0x33][..]
}
