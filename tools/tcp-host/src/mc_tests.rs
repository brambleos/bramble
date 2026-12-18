//! The multicast state of one interface: what a join costs, what a query brings, what a leave
//! says, and which socket is allowed to see what arrives. The bytes of the messages themselves are
//! in `mc_wire`, written out by hand from the RFC figures; what is checked here is the machine
//! those bytes drive.

use crate::net::mcast::*;

/// The deadline that means nothing is owed, which `Mcast::wake` answers with when the interface
/// is idle.
const NONE: u64 = u64::MAX;
use crate::net::udp::{Join, Mc, Ports, Want};
use crate::net::{Ip, Ip6, Packet};

const LL: Ip6 = [0xfe, 0x80, 0, 0, 0, 0, 0, 0, 0x0a, 0x5e, 0xff, 0xfe, 0, 0, 0, 1];
const HERE: Src = Src { v4: Some([10, 0, 0, 2]), ll: Some(LL) };
const NO_V6: Src = Src { v4: Some([10, 0, 0, 2]), ll: None };
const V4: (bool, bool) = (true, false);

fn g4(a: u8, b: u8) -> Ip6 {
    crate::net::ipv6::mapped([239, a, b, 3])
}

fn g6(b: u8) -> Ip6 {
    [0xff, 0x1e, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, b]
}

fn msg(t: &Talk) -> Vec<u8> {
    match t {
        Talk::Four { msg, .. } | Talk::Six { msg, .. } => msg.clone(),
    }
}

fn alert(t: &Talk) -> bool {
    match t {
        Talk::Four { alert, .. } | Talk::Six { alert, .. } => *alert,
    }
}

fn dst4(t: &Talk) -> Ip {
    match t {
        Talk::Four { dst, .. } => *dst,
        o => panic!("not IPv4: {o:?}"),
    }
}

fn dst6(t: &Talk) -> Ip6 {
    match t {
        Talk::Six { dst, .. } => *dst,
        o => panic!("not IPv6: {o:?}"),
    }
}

fn want(addr: Option<Ip6>, families: (bool, bool)) -> Want {
    Want { addr, families, share: false }
}

fn dgram(to: Ip6, link: u32, what: u8) -> Packet {
    Packet { from: crate::net::ipv6::mapped([10, 0, 0, 9]), port: 5000, scope: 0, hops: 1, data: vec![what], to, link, tos: 0 }
}

/// A state with one group joined on interface 1, its report taken off the wire and its repeat of
/// it given up: what is left is a group that is listened to and owes nothing.
fn one(g: Ip6, now: u64) -> Mcast {
    let mut m = Mcast::new();
    m.join(&g, now, 0).unwrap();
    let _ = m.tick(now, HERE);
    let _ = m.tick(now + 2_000_001, HERE);
    m
}

// -------------------------------------------------------------------- the frames and the groups

#[test]
fn a_group_takes_the_frame_it_maps_to() {
    // RFC 1112 §6.4: 01-00-5E with the low 23 bits of the group, the 24th bit of the address gone;
    // RFC 2464 §7: 33:33 with the low 32 bits.
    assert_eq!(group_mac(&crate::net::ipv6::mapped([224, 0, 0, 1])), [1, 0, 0x5e, 0, 0, 1]);
    assert_eq!(group_mac(&crate::net::ipv6::mapped([239, 1, 2, 3])), [1, 0, 0x5e, 1, 2, 3]);
    assert_eq!(group_mac(&crate::net::ipv6::mapped([232, 0, 0, 1])), group_mac(&crate::net::ipv6::mapped([224, 0, 0, 1])), "the 24th bit is gone on the way");
    assert_eq!(group_mac(&g6(4)), [0x33, 0x33, 0, 0, 0, 4], "the low 32 bits of the address");
    assert_eq!(group_mac(&ALL_NODES6), [0x33, 0x33, 0, 0, 0, 1]);
    assert!(group_frame(&[0x01, 0x00, 0x5e, 0, 0, 1]));
    assert!(group_frame(&[0x33, 0x33, 0xff, 0x1e, 0, 4]));
    assert!(!group_frame(&[0x0a, 0x5e, 0, 0, 0, 2]), "a frame to one machine is not one of these");
}

#[test]
fn only_an_address_to_listen_to_is_a_group() {
    // RFC 1112 §4, RFC 4291 §2.7, RFC 3493 §4.1: the tests that decide whether a join is a group at
    // all, and which of them we are ever allowed to speak about.
    assert!(joinable(&crate::net::ipv6::mapped([232, 1, 2, 3])));
    assert!(joinable(&g6(9)));
    assert!(joinable(&crate::net::ipv6::mapped(ALL_SYSTEMS)), "224.0.0.1, which every host listens to");
    assert!(joinable(&ALL_NODES6), "ff02::1, the same in the other family");
    assert!(joinable(&[0xff, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 2]), "ff01::2, of interface-local scope");
    assert!(!joinable(&crate::net::ipv6::mapped([224, 0, 0, 0])), "the all-zero group is not one");
    assert!(!joinable(&[0xff, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 2]), "nor a group of scope zero");
    assert!(!joinable(&[0xff, 0x32, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 2]), "nor a source-based group");
    assert!(!joinable(&crate::net::ipv6::mapped([10, 0, 0, 1])), "and a unicast address is not a join");
    assert!(!reportable(&crate::net::ipv6::mapped(ALL_SYSTEMS)), "of which no host is ever told (RFC 2236 §6)");
    assert!(!reportable(&ALL_NODES6), "the same in the other family (RFC 3810 §6.1)");
    assert!(!reportable(&[0xff, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 2]), "nor of anything below link scope (RFC 2710 §5)");
    assert!(reportable(&ALL_ROUTERS6), "all-routers is a group like any other");
    assert!(permanent(&crate::net::ipv6::mapped(ALL_SYSTEMS)) && permanent(&ALL_NODES6), "and these reach a socket with no join at all");
}

// --------------------------------------------------------------------------------- the state machine

#[test]
fn a_first_join_reports_once_and_repeats_it_once() {
    // RFC 3376 §5.1, RFC 3810 §9.2: a report sent for a change of state is retransmitted once, at
    // a random point inside the Unsolicited Report Interval, and not again.
    let mut m = Mcast::new();
    m.join(&g4(1, 2), 10, 1).unwrap();
    let out = m.tick(10, HERE);
    assert_eq!(out.len(), 1, "the join is reported once");
    let first = msg(&out[0]);
    assert_eq!((first[0], first[7]), (IGMP_V3_REPORT, 1), "in the form of a querier nobody has heard of yet: version 3, one record (RFC 3376 §7.2.1)");
    assert_eq!(dst4(&out[0]), ALL_MCAST_ROUTERS, "to the version 3 routers (RFC 3376 §4.2.14)");
    assert!(alert(&out[0]), "with the Router Alert on it (RFC 2113, RFC 3376 §9.1 for the sender's side)");
    assert!(!m.idle(), "and the repeat is owed");
    let out = m.tick(3_000_010, HERE);
    assert_eq!(out.len(), 1, "repeated");
    assert_eq!(msg(&out[0]), first);
    assert!(m.idle(), "and that is all of it");
    assert!(m.tick(9_000_000, HERE).is_empty());
    assert_eq!(m.wake(), u64::MAX, "with nothing left to wake for (nothing on the wire, nothing in a timer)");
}

#[test]
fn a_group_joined_twice_is_listened_to_once() {
    // RFC 3376 §8.1: a join of a group already listened to is not an error and says nothing.
    let mut m = Mcast::new();
    m.join(&g4(1, 2), 10, 0).unwrap();
    m.tick(10, HERE);
    m.tick(2_000_011, HERE); // the report of the join and its repeat, out of the way
    m.join(&g4(1, 2), 3_000_000, 0).unwrap();
    assert_eq!(m.count(), 1, "one group");
    assert!(m.idle(), "and nothing at all owed for it");
    assert!(m.tick(3_000_001, HERE).is_empty(), "the second socket is not a reason to speak");
}

#[test]
fn a_join_is_listened_to_before_it_is_reported() {
    // The report is for the router; the socket asked to hear the group, so the frames for it are
    // let in from that moment, not one tick later (RFC 1112 §3.2.1).
    let mut m = Mcast::new();
    m.join(&g6(4), 10, 0).unwrap();
    assert!(m.member(&g6(4)), "listened to at once");
    assert_eq!(m.tick(10, HERE).len(), 1, "and spoken of on the same turn");
}

#[test]
fn a_group_is_left_only_by_the_one_that_reported_it() {
    // RFC 2236 §6, RFC 3376 §5.1, RFC 3810 §6.1: a goodbye is owed for a group we claimed.
    let mut m = Mcast::new();
    m.join(&g4(1, 2), 10, 0).unwrap();
    assert_eq!(m.tick(10, HERE).len(), 1);
    let _ = m.release(&g4(1, 2), 20, false).unwrap();
    let out = m.tick(20, HERE);
    assert_eq!(out.len(), 1, "the last one holding it says so");
    assert_eq!(msg(&out[0])[0], IGMP_V3_REPORT, "in the record of a group with nothing left to hear from (RFC 3376 §3.1, §5.1)");
    assert_eq!(dst4(&out[0]), ALL_MCAST_ROUTERS);
    assert_eq!(m.release(&g4(1, 2), 30, false), Err(Why::NotMember), "and it is gone from the list");

    // A group joined and dropped within one tick was never claimed, so nothing is unsaid.
    let mut m = Mcast::new();
    m.join(&g4(5, 6), 10, 0).unwrap();
    let _ = m.release(&g4(5, 6), 10, false).unwrap();
    assert!(m.tick(10, HERE).is_empty(), "nothing was ever said, so nothing needs unsaying");

    // The same in the other family, where the goodbye of version 2 is the record of an empty
    // include and version 1 has a message of its own (RFC 3810 §6.1, RFC 2710 §6).
    let mut m = one(g6(4), 10);
    let _ = m.release(&g6(4), 20, false).unwrap();
    let out = m.tick(20, HERE);
    assert_eq!(msg(&out[0])[0], MLD_V2_REPORT);
    assert_eq!(dst6(&out[0]), MLD_ROUTERS6);
    assert_eq!(msg(&out[0])[8], REC_TO_IN, "a change to include over no source is the end of the group");
}

#[test]
fn an_older_querier_is_answered_in_its_own_form() {
    // RFC 3376 §7.2.1, §7.2.3, RFC 3810 §8.2.1, §8.2.3: while the credit for an older querier runs,
    // the reports are of that older form, and with them the Leave.
    let mut m = Mcast::new();
    m.query(&Query::at(2, 10_000_000), 5, 0);
    assert_eq!(m.version4(6), 2);
    m.join(&g4(1, 2), 10, 0).unwrap();
    let out = m.tick(20, HERE);
    assert_eq!(msg(&out[0])[0], IGMP_V2_REPORT, "the answer to a version 2 query (RFC 2236 §3)");
    assert_eq!(dst4(&out[0]), [239, 1, 2, 3], "to the group itself, so the other listeners hear it (RFC 2236 §9)");
    assert!(alert(&out[0]), "and the option stays on what we send (RFC 2113)");
    let _ = m.release(&g4(1, 2), 30, false).unwrap();
    let out = m.tick(30, HERE);
    assert_eq!(msg(&out[0])[0], IGMP_V2_LEAVE);
    assert_eq!(dst4(&out[0]), ALL_ROUTERS4, "the version 2 Leave goes to the routers (RFC 2236 §3)");

    let mut m = Mcast::new();
    m.query(&Query::at(1, 10_000_000), 5, 0);
    m.join(&g4(1, 2), 10, 0).unwrap();
    let out = m.tick(20, HERE);
    assert_eq!(msg(&out[0])[0], IGMP_V1_REPORT, "a version 1 querier is answered with a version 1 report (RFC 1112 §4)");
    assert!(!alert(&out[0]), "and the message we send back carries no option either, which is what a version 1 router expects");
    let _ = m.release(&g4(1, 2), 30, false).unwrap();
    assert!(m.tick(30, HERE).is_empty(), "version 1 has no Leave, and no record to say it with");

    let mut m = Mcast::new();
    m.query6(&Query::at(1, 10_000_000), 5, 0);
    m.join(&g6(4), 10, 0).unwrap();
    let out = m.tick(20, HERE);
    assert_eq!(msg(&out[0])[0], MLD_V1_REPORT);
    assert_eq!(dst6(&out[0]), g6(4), "a version 1 report goes to the group (RFC 2710 §7)");
    let _ = m.release(&g6(4), 30, false).unwrap();
    let out = m.tick(30, HERE);
    assert_eq!(msg(&out[0])[0], MLD_V1_DONE, "and the end of it has a message of its own (RFC 2710 §6)");
    assert_eq!(dst6(&out[0]), ALL_ROUTERS6);
}

#[test]
fn a_query_delays_the_answer_and_decides_its_form() {
    // RFC 2236 §3, RFC 3376 §5.2: a query with a delay in it is answered somewhere inside it, and
    // in the querier's own form.
    for v in [1u8, 2, 3] {
        let mut m = one(g4(1, 2), 10);
        m.query(&Query::at(v, 1_000_000), 100, 0);
        assert!(m.tick(100, HERE).is_empty(), "not at the moment the query arrived, version {v}");
        let out = m.tick(101, HERE);
        assert_eq!(out.len(), 1, "and one answer inside the delay, version {v}");
        assert_eq!(
            msg(&out[0])[0],
            match v {
                1 => IGMP_V1_REPORT,
                2 => IGMP_V2_REPORT,
                _ => IGMP_V3_REPORT
            },
            "in the form of the querier that asked (RFC 3376 §7.2.1, RFC 3810 §8.2.1)"
        );
        // The answer is out. What is left owing depends on the querier: a version 3 query takes no
        // credit and the interface goes back to costing nothing, and an older one is believed for as
        // long as it asked to be, which is a timer the stack has to be woken for (RFC 3376 §8.12,
        // RFC 3810 §9.12) — a host that never woke for it would stay in the older form for ever.
        if v == 3 {
            assert!(m.idle(), "one answer to one version 3 query, and nothing after it");
        } else {
            assert_eq!(m.wake(), 100 + 2 * 125_000_000 + 1_000_000, "and then the credit, out of the querier's own interval and its own delay");
        }
    }
}

#[test]
fn every_group_is_reported_to_a_querier_that_can_carry_them() {
    // RFC 3376 §5.2 rule 1 and RFC 3810 §8.2 rule 1: the answer to a general query is one message
    // with the whole list, wherever the version has room for it.
    let mut m = Mcast::new();
    for b in [1u8, 2, 3] {
        m.join(&g4(b, b), 10, 0).unwrap();
        m.tick(10, HERE);
        m.tick(2_000_010, HERE); // the join reports and their repeats, out of the way
    }
    m.query(&Query::at(3, 0), 20, 0);
    let out = m.tick(20, HERE);
    assert_eq!(out.len(), 1, "one message for three groups");
    let b = msg(&out[0]);
    assert_eq!(&b[6..8], &[0, 3], "the count in the header");
    for (i, g) in [(8usize, g4(1, 1)), (16, g4(2, 2)), (24, g4(3, 3))] {
        assert_eq!(&b[i..i + 4], &[2, 0, 0, 0], "record {g:?}: the answer to a query names the state the group is in, which for a host with no filters is MODE_IS_EXCLUDE over no sources, the second value of RFC 3376 §4.2.12's list (with RFC 3810 §5.2.12 agreeing)");
        assert_eq!(&b[i + 4..i + 8], &crate::net::ipv6::v4(&g).unwrap()[..]);
    }
    assert_eq!(b.len(), 32, "and nothing after the last record");

    // A version 2 querier gets one group, because its message has room for one (RFC 2236 §3).
    let mut m = Mcast::new();
    m.query(&Query::at(2, 0), 5, 0);
    for b in [4u8, 5, 6] {
        m.join(&g4(b, b), 10, 0).unwrap();
    }
    let out = m.tick(10, HERE);
    assert_eq!(out.len(), 3, "a version 2 message has room for one group, so three groups are three answers (RFC 2236 §3)");
    assert!(out.iter().all(|t| msg(t)[0] == IGMP_V2_REPORT));
    assert_eq!(dst4(&out[0]), [239, 4, 4, 3], "each to its own group, so the other listeners hear it (RFC 2236 §9)");
    assert_eq!(dst4(&out[2]), [239, 6, 6, 3]);
}

#[test]
fn the_state_repeated_after_a_join_cannot_be_reordered_after_a_general_query() {
    // RFC 3376 §7.2.1, RFC 3810 §8.2.1: changing compatibility mode cancels the timers of the
    // version being left, which is the repeat of a report owed under it.
    let mut m = Mcast::new();
    m.join(&g4(1, 2), 10, 0).unwrap();
    assert_eq!(m.tick(10, HERE).len(), 1);
    m.query(&Query::at(2, 10_000_000), 11, 0);
    assert_eq!(m.tick(12, HERE).len(), 1, "the repeat the version 3 report owed is called back, and only the answer to the query goes out (RFC 3376 §7.2.1)");
    assert_eq!(m.wake(), 11 + 2 * 125_000_000 + 10_000_000, "and nothing is owed but the credit the querier asked for");
    assert_eq!(m.tick(20_000_012, HERE).len(), 0, "and so nothing goes out twice");
}

#[test]
fn a_query_for_a_group_nobody_wants_asks_nothing() {
    let mut m = one(g4(1, 2), 10);
    m.query(&Query { version: 3, group: Some(g4(7, 7)), max_us: 0, ..Query::at(3, 0) }, 20, 0);
    assert!(m.tick(20, HERE).is_empty(), "the group asked about is not ours");
    m.query(&Query { version: 3, group: Some(g4(1, 2)), max_us: 0, ..Query::at(3, 0) }, 20, 0);
    let out = m.tick(20, HERE);
    assert_eq!(out.len(), 1, "ours is answered, at once, the query having asked for no delay");
    assert_eq!(dst4(&out[0]), ALL_MCAST_ROUTERS, "a version 3 answer goes to the version 3 routers (RFC 3376 §4.2.14)");
}

#[test]
fn an_interface_with_nothing_to_send_waits_and_the_other_family_does_not() {
    // RFC 3590 §3: a datagram with no source address of its family cannot be sent. The report waits
    // rather than being dropped, and the waiting is the family's own business.
    let mut m = Mcast::new();
    m.join(&g6(4), 10, 0).unwrap();
    let out = m.tick(10, NO_V6);
    assert!(out.is_empty(), "there is no address of that family to come from");
    assert!(!m.idle(), "but the report is still owed");
    let out = m.tick(1_010_011, HERE);
    assert_eq!(out.len(), 2, "and it goes as soon as the address is there, with the repeat that waited for it too");
    assert!(out.iter().all(|t| matches!(t, Talk::Six { .. })));
}

#[test]
fn a_full_group_list_refuses_a_join_and_keeps_what_it_had() {
    let mut m = Mcast::new();
    for b in 1..=48u8 {
        m.join(&g6(b), 10, 0).unwrap();
    }
    assert_eq!(m.count(), GROUPS);
    assert_eq!(m.join(&g6(200), 11, 0), Err(Why::Full));
    assert_eq!(m.count(), GROUPS, "the list it refused is the list it had");
    let _ = m.release(&g6(3), 12, false).unwrap();
    assert_eq!(m.join(&g6(200), 12, 0), Ok(()), "and a place made by letting one go is enough");
    assert_eq!(m.count(), GROUPS, "the list is full again");
}

#[test]
fn the_state_of_one_interface_says_nothing_for_another() {
    let mut a = Mcast::new();
    let mut b = Mcast::new();
    a.join(&g6(4), 10, 0).unwrap();
    b.join(&g6(4), 10, 0).unwrap();
    assert_eq!(a.tick(10, HERE).len(), 1);
    assert_eq!(b.tick(10, HERE).len(), 1);
    assert_eq!(b.release(&g6(4), 20, false), Ok(()));
    assert!(a.member(&g6(4)), "the other interface still holds it");
}

#[test]
fn the_state_of_an_interface_goes_when_the_interface_does() {
    // RFC 3376 §8.1, §8.12, RFC 3810 §9.1, §9.12: no message is worth sending to a link that is
    // gone, and everything the querier was told about us there is worth nothing. The groups are not
    // part of that, because the sockets that asked for them are still open and still want them
    // (RFC 3678 §5.1 has no rule that a link going away cancels a listen, and no application that
    // pulled a cable expects to have to join again).
    let mut m = one(g4(1, 2), 10);
    m.query(&Query::at(2, 10_000_000), 20, 0);
    m.down();
    assert_eq!(m.count(), 1, "the group is still listened to");
    assert!(m.member(&g4(1, 2)));
    assert_eq!(m.wake(), NONE, "and it owes nothing to a link with no carrier");
    assert!(!m.answers(false), "no credit for a querier that cannot be there any more");
    assert_eq!(m.version4(30), 3, "and the family is back to the newest version it speaks by itself");
    assert_eq!(m.tick(40, HERE).len(), 0, "nothing is said for a link that is not there");
}

#[test]
fn an_interface_that_comes_back_claims_everything_again() {
    // RFC 3376 §5.1, §8.1, RFC 3810 §9.1: the querier's own timers may have run out while the link
    // was down, and an address may have arrived in the meantime, so the whole list is claimed again
    // on coming up. Which groups to claim is asked of the port table by the stack, and the state
    // does not care whether it was emptied by a rebuild or was kept across a bounce (RFC 3678 §5.1,
    // RFC 3590 §3).
    let mut m = one(g4(1, 2), 10);
    m.down();
    m.join(&g4(1, 2), 20, 0).unwrap();
    m.up(30);
    let out = m.tick(30, HERE);
    assert_eq!(out.len(), 1, "the group is claimed again on the interface coming up");
    assert_eq!(msg(&out[0])[0], IGMP_V3_REPORT);
}

#[test]
fn an_idle_interface_owes_no_wakeup_at_all() {
    // The whole reason the state is per interface: with no groups there is nothing to wake for, and
    // the stack keeps the interface out of its timer list.
    let m = Mcast::new();
    assert!(m.idle());
    assert_eq!(m.wake(), u64::MAX);
    let mut m = Mcast::new();
    m.join(&crate::net::ipv6::mapped(ALL_SYSTEMS), 10, 0).unwrap();
    assert!(m.idle(), "a group we may never report is listened to and is silent (RFC 2236 §6)");
    assert_eq!(m.count(), 1, "and is still in the filter");
}

// ------------------------------------------------------------------------------------ the socket side

#[test]
fn a_socket_holds_a_few_groups_and_no_more() {
    let mut p = Ports::new();
    let id = p.open(5353, want(None, V4), 0, 0).unwrap().1;
    let u = p.get_mut(id).unwrap();
    assert_eq!(u.mc(), Mc { if_index: 0, addr: [0; 4], loop_: true }, "the shape every socket starts in (RFC 3493 §5.2, §5.3)");
    assert!(u.hold(Join { group: g6(4), link: 1 }));
    assert!(u.hold(Join { group: g6(4), link: 2 }), "the same group elsewhere is a second reference");
    assert!(u.hold(Join { group: g6(4), link: 1 }), "and the same pair twice is not an error (RFC 3376 §8.1)");
    assert_eq!(u.leaves().len(), 2, "held twice on one interface is still one reference");
    assert!(u.holds(&g6(4), 1));
    for b in 2..=PER_SOCKET as u8 {
        assert!(u.hold(Join { group: g6(b), link: 1 }), "group {b}");
    }
    assert!(!u.hold(Join { group: g6(200), link: 1 }), "and the ceiling is the socket's own");
    assert!(u.unhold(Join { group: g6(4), link: 1 }));
    assert!(!u.holds(&g6(4), 1), "one let go is one gone");
}

#[test]
fn a_group_datagram_only_reaches_a_socket_that_joined_it_there() {
    // RFC 4541 §2.1.2: the group rule is a filter, not a hint, and the interface it came in on is
    // part of the pair a socket holds.
    let mut p = Ports::new();
    let id = p.open(5353, want(None, V4), 0, 0).unwrap().1;
    p.get_mut(id).unwrap().hold(Join { group: g6(4), link: 1 });
    assert!(p.deliver((g6(4), 5353), true, dgram(g6(4), 1, 7)), "joined there");
    assert!(!p.deliver((g6(4), 5353), true, dgram(g6(4), 2, 8)), "not joined on the interface it came in on");
    assert!(!p.deliver((g6(9), 5353), true, dgram(g6(9), 1, 9)), "never joined at all");
    assert_eq!(p.get_mut(id).unwrap().recv().unwrap().data, vec![7]);
    assert!(p.get_mut(id).unwrap().recv().is_none(), "the packet that came in on the other interface was not queued for it");
}

#[test]
fn a_unjoined_socket_hears_the_groups_every_host_is_in() {
    // RFC 1112 §3.2.1, RFC 4291 §2.7.1: all-systems and all-nodes are listened to without asking, so
    // a datagram to them is for a socket that merely bound the port (RFC 3810 §6.1, RFC 2236 §6).
    let mut p = Ports::new();
    let _id = p.open(5353, want(None, V4), 0, 0).unwrap().1;
    assert!(p.deliver((crate::net::ipv6::mapped(ALL_SYSTEMS), 5353), true, dgram(crate::net::ipv6::mapped(ALL_SYSTEMS), 1, 7)), "224.0.0.1 needs no join");
    assert!(p.deliver((ALL_NODES6, 5353), true, dgram(ALL_NODES6, 1, 7)), "nor does ff02::1");
    assert!(!p.accepts(&g6(4), 5353, false, 1), "but any other group does");
    assert!(p.accepts(&crate::net::ipv6::mapped(ALL_SYSTEMS), 5353, true, 1));
}

#[test]
fn a_leave_only_lets_go_of_what_the_socket_holds() {
    // RFC 3678 §5.1: leaving a group the socket does not hold is an error, and the interface number
    // is part of what it holds.
    let mut p = Ports::new();
    let id = p.open(5353, want(None, V4), 0, 0).unwrap().1;
    p.get_mut(id).unwrap().hold(Join { group: g6(4), link: 1 });
    assert!(!p.get_mut(id).unwrap().unhold(Join { group: g6(4), link: 2 }), "joined elsewhere");
    assert!(!p.get_mut(id).unwrap().unhold(Join { group: g6(9), link: 1 }), "never joined");
    assert!(p.get_mut(id).unwrap().unhold(Join { group: g6(4), link: 1 }));
}

#[test]
fn a_close_takes_every_group_with_it() {
    let mut p = Ports::new();
    let id = p.open(5353, want(None, V4), 0, 0).unwrap().1;
    let u = p.get_mut(id).unwrap();
    u.hold(Join { group: g6(4), link: 1 });
    u.hold(Join { group: g6(9), link: 1 });
    let gone = p.close(id);
    assert_eq!(gone.len(), 2, "for the interface to let go of");
    assert_eq!(p.close(id).len(), 0, "and a second close of the same socket says nothing");
}

#[test]
fn a_join_on_either_side_of_a_bound_address_still_delivers() {
    // A socket bound to one address takes the group for that address; the group rule and the address
    // rule are both stood (RFC 3678 §4.1, §5.1).
    let mut p = Ports::new();
    let id = p.open(5353, want(Some(crate::net::ipv6::mapped([10, 0, 0, 2])), V4), 0, 0).unwrap().1;
    p.get_mut(id).unwrap().hold(Join { group: g6(4), link: 1 });
    assert!(!p.deliver((g6(4), 5353), true, dgram(g6(4), 1, 7)), "a socket bound to one address of its own does not take what comes to a group");
    let id = p.open(5353, want(Some(g6(4)), V4), 0, 0).unwrap().1;
    p.get_mut(id).unwrap().hold(Join { group: g6(4), link: 1 });
    assert!(p.deliver((g6(4), 5353), true, dgram(g6(4), 1, 7)), "bound to the group itself, it does");
    assert_eq!(p.get_mut(id).unwrap().recv().unwrap().data, vec![7]);
}

#[test]
fn what_a_socket_says_about_its_own_sending_is_kept() {
    let mut p = Ports::new();
    let id = p.open(5353, want(None, V4), 0, 0).unwrap().1;
    let u = p.get_mut(id).unwrap();
    u.mc_if = 2;
    u.mc_addr = [10, 0, 0, 2];
    u.loop_mc = false;
    assert_eq!(u.mc(), Mc { if_index: 2, addr: [10, 0, 0, 2], loop_: false }, "RFC 3493 §5.1, §5.3");
}

#[test]
fn what_the_loop_switch_refuses_is_the_arrival_and_not_a_name_on_it() {
    // RFC 3493 §5.3, and the same switch in RFC 3493 §5.1: `IP_MULTICAST_LOOP` is a sending socket's wish
    // about the copy of its own send, and what it refuses is the copy entire. There is no second
    // list of who may hear a datagram that never arrived, so the port table has one delivery rule
    // for group traffic and the switch lives in the send path that decides whether to call it
    // (RFC 4541 §2.1.2). What is checked here is that one rule, which is the only thing left for the
    // port list to know about; that the switch keeps the whole copy away from every socket of the
    // group, the sender included, is on the wire, where a send with the switch off is answered by
    // nobody reading anything.
    let mut p = Ports::new();
    let shared = Want { addr: None, families: V4, share: true };
    let a = p.open(5353, shared, 0, 0).unwrap().1;
    let b = p.open(5353, shared, 0, 0).unwrap().1;
    let out = p.open(5353, shared, 0, 0).unwrap().1;
    for id in [a, b] {
        p.get_mut(id).unwrap().hold(Join { group: g6(4), link: 1 });
    }
    assert!(p.deliver((g6(4), 5353), true, dgram(g6(4), 1, 10)), "the copy of a send goes in as an arrival would");
    assert_eq!(p.get_mut(a).unwrap().recv().unwrap().data, vec![10], "to the socket that sent it, the switch being on");
    assert_eq!(p.get_mut(b).unwrap().recv().unwrap().data, vec![10], "and to the other socket of the group");
    assert!(p.get_mut(out).unwrap().recv().is_none(), "and not to the one of the same port that never joined (RFC 4541 §2.1.2)");
}

/// RFC 3376 §4.1.5: the S flag of a query asks *routers* to skip the timer updates they make on
/// hearing it, and says in the same breath that it does not touch the host-side processing of a
/// host that has listeners of its own. A host that took it as its own silence stops being believed
/// by the querier, whose record of the group times out and whose traffic then stops arriving, so
/// the reading matters more than the saving.
#[test]
fn a_query_that_asks_for_silence_is_answered_by_a_host_the_same() {
    // A group listened to, its join said and its repeat of it given up, so that the only message
    // the machine can be asked for is the answer to what comes next.
    let mut m = one(g4(1, 2), 10);
    // A general query of version 3 that asks for suppression and gives itself a long interval, so
    // that a host which read the flag as its own cue would stay quiet for the whole of it.
    m.query(
        &Query { version: 3, group: None, max_us: 0, qi: 10_000_000, suppress: true, robust: 2, sources: false },
        20,
        0,
    );
    let out = m.tick(20, HERE);
    assert_eq!(out.len(), 1, "the answer goes out; only the flag was different (RFC 3376 §4.1.5)");
    assert_eq!(msg(&out[0])[0], IGMP_V3_REPORT, "in the form of the querier heard (RFC 3376 §7.2.1)");
    assert_eq!(m.tick(21, HERE).len(), 0, "once, as an answer is owed once");
}

/// RFC 3376 §8.12 and RFC 3810 §9.12: the credit for an older querier is its robustness times the
/// query interval of the query that brought the credit, plus one query response interval. Both
/// numbers come out of the query's own octets (§4.1.6, §4.1.7, §5.1.8, §5.1.9), and at the
/// defaults — two, a hundred and twenty-five seconds, ten seconds — they make the 260 seconds that
/// the test of the same name in `mc_wire` checks.
#[test]
fn an_older_querier_is_believed_for_the_time_it_asked_for() {
    let mut m = Mcast::new();
    m.query(
        &Query { version: 2, group: None, max_us: 10_000_000, qi: 12_800_000, robust: 3, ..Query::at(2, 10_000_000) },
        100,
        0,
    );
    assert_eq!(m.version4(101), 2, "a version 2 querier is believed (RFC 3376 §7.2.1)");
    let ends = 100 + 3 * 12_800_000 + 10_000_000;
    assert_eq!(m.version4(ends - 1), 2, "three of robustness, its own 12.8 s interval, and ten seconds");
    assert_eq!(m.version4(ends + 1), 3, "and version 3 again the moment its own arithmetic runs out (§8.12)");

    // A querier that says nothing about either number gets the defaults, which is the 260 seconds.
    let mut m = Mcast::new();
    m.query(&Query { version: 2, group: None, max_us: 10_000_000, ..Query::at(2, 10_000_000) }, 100, 0);
    assert_eq!(m.version4(100 + 2 * 125_000_000 + 9_999_999), 2, "two times 125 plus 10 (§4.1.6, §4.1.7, §8.1-§8.3)");
    assert_eq!(m.version4(100 + 2 * 125_000_000 + 10_000_001), 3, "and no longer (§8.12)");
}


// ------------------------------------------------------------------------------------ the review

/// A version 2 general query with a delay of its own, and one with a group in it, and one with the
/// querier's own numbers: the four things `Mcast::query` is driven with in these rows.
fn v2query(us: u64) -> Query {
    Query { version: 2, group: None, max_us: us, qi: 125_000_000, suppress: false, robust: 2, sources: false }
}

/// A version 1 query, as the reader hands one over: it has no field for a response delay, so it
/// arrives with the ten seconds of RFC 2236 §4 and RFC 2710 §4 already in it, and no field for an
/// interval or a robustness either, which §8.1, §8.2, §9.1 and §9.2 answer for (point 3).
fn v1query(_us: u64) -> Query {
    Query { version: 1, group: None, max_us: 10_000_000, qi: 125_000_000, suppress: false, robust: 2, sources: false }
}

fn v2queryg(us: u64, g: Ip6) -> Query {
    let mut q = v2query(us);
    q.group = Some(g);
    q
}

#[test]
fn a_group_held_by_two_sockets_is_left_by_the_last_of_them_alone() {
    // Point 1 of the review: the interface's list says what is listened to and the port table says
    // what is wanted, and only the second of the two knows whether a socket letting go is the last.
    // Nothing goes on the wire and nothing comes off the list while any socket holds the group, and
    // the goodbye belongs to the last reference (RFC 3376 §8.1, §8.2, RFC 3678 §5.1, RFC 2236 §3).
    let mut u = Ports::new();
    let a = u.open(5001, want(None, V4), 0, 0).unwrap().1;
    let b = u.open(5002, want(None, V4), 0, 0).unwrap().1;
    let j = Join { group: g4(1, 2), link: 1 };
    for id in [a, b] {
        assert!(u.hold(id, j));
    }
    let mut m = Mcast::new();
    m.join(&j.group, 10, 0).unwrap();
    let _ = m.tick(11, HERE);
    assert_eq!(m.count(), 1, "the interface listens once, whatever the number of sockets");

    let gone = u.close(a);
    assert_eq!(gone, vec![j], "the socket hands over the one group it held");
    let held = u.holds_group(j.link, &j.group);
    assert!(held, "the other socket still holds it, which is the answer only the port table has");
    let _ = m.release(&j.group, 20, held).unwrap();
    assert!(m.member(&j.group), "so the interface goes on listening");
    let quiet = m.tick(21, HERE);
    assert!(quiet.is_empty(), "and the link is told nothing at all, least of all a goodbye: {quiet:?}");

    let gone = u.close(b);
    let held = u.holds_group(j.link, &gone[0].group);
    assert!(!held, "now the last reference is gone");
    let _ = m.release(&gone[0].group, 30, held).unwrap();
    assert!(!m.member(&j.group), "and the group with it");
    assert_eq!(m.tick(31, HERE).len(), 1, "which is the one moment a goodbye is owed (RFC 2236 §3, RFC 3376 §5.1, RFC 3810 §6.1)");
}

#[test]
fn a_group_specific_query_is_delayed_exactly_as_a_general_one_is() {
    // Point 5 of the review, and RFC 3376 §4.1.1 with RFC 2236 §4 and RFC 2710 §4 behind it: what a
    // query asks for is one quantity whichever kind of query carries it, so one chooser has to
    // produce it. A code of zero answers at once and any other code gets a random wait out of the
    // interval named, for a group-specific query as much as for a general one.
    let mut a = one(g4(1, 2), 0);
    a.query(&v2queryg(3_600_000, g4(1, 2)), 10, 900_000);
    let first = a.tick(10, HERE);
    assert!(first.is_empty(), "a group-specific query is answered inside the delay, not at once: {:?}", first.iter().map(msg).collect::<Vec<_>>());
    assert_ne!(a.wake(), 10, "and the moment it was given is the querier's own, not a fixed one");
    let mut b = one(g4(1, 2), 0);
    b.query(&v2query(3_600_000), 10, 900_000);
    assert_eq!(a.wake(), b.wake(), "the same code drawn with the same number comes to the same moment in both kinds of query");
    assert_eq!(b.tick(3_600_011, HERE).len(), 1, "the general answer went at the moment it was given");
    assert_eq!(a.tick(3_600_011, HERE).len(), 1, "and so did the group-specific one");
}

#[test]
fn an_older_querier_is_credited_the_time_it_asked_for_and_not_a_constant() {
    // Point 3 of the review, RFC 3376 §8.12 and RFC 3810 §9.12: the robustness times the query
    // interval in the last query, plus one query response interval. At the defaults of §8.1, §8.2,
    // §9.1 and §9.2 that is two times a hundred and twenty-five seconds plus ten, which is 260
    // seconds; and a version 1 querier that has no field to say either number with is credited those
    // same defaults, so it too is 260 and never the ten seconds a plain response delay is.
    let mut m = one(g4(1, 2), 0);
    m.query(&v1query(0), 10, 0);
    m.tick(11, HERE);
    assert_eq!(m.wake(), 260_000_010, "the credit is 260 seconds at the defaults (RFC 2236 §4, RFC 3376 §8.1, §8.2, §8.12)");
    let mut m = one(g4(1, 2), 0);
    let q = Query { version: 2, group: None, max_us: 10_000_000, qi: 60_000_000, suppress: false, robust: 3, sources: false };
    m.query(&q, 20, 0);
    m.tick(10_000_021, HERE);
    assert_eq!(m.wake(), 3 * 60_000_000 + 10_000_000 + 20, "and three of robustness with a minute of interval is exactly that (RFC 3376 §4.1.6, §4.1.7, §8.12)");
}

#[test]
fn the_silence_one_report_buys_last_one_query_and_the_leave_rule_last_longer() {
    // Point 4 of the review, and RFC 2236 §6 with RFC 2710 §4 and RFC 3810 §6.2: another host's
    // report stands between us and the answer the pending query asked for, and that is one rule;
    // the same report is also what makes a version 1 or 2 goodbye unnecessary, and that is another,
    // which the next query does not undo.
    let mut m = one(g4(1, 2), 0);
    m.query(&v2query(10_000_000), 100, 500_000);
    m.reported(&g4(1, 2));
    assert!(m.tick(101, HERE).is_empty(), "the answer this query asked for is not sent (RFC 2236 §6)");
    assert_eq!(m.tick(20_000_101, HERE).len(), 0, "and nothing later either while that query is the pending one");
    let other = Query { version: 2, group: None, max_us: 10_000_000, qi: 30_000_000, suppress: false, robust: 2, sources: false };
    m.query(&other, 20_000_200, 500_000);
    let out = m.tick(30_000_201, HERE);
    assert_eq!(out.len(), 1, "the next query is answered: the silence was that query's and not forever");
    assert_eq!(msg(&out[0])[0], IGMP_V2_REPORT, "the answer takes the form the querier speaks (§8.1)");
    assert_eq!(&msg(&out[0])[4..8], &[239, 1, 2, 3], "and a version 2 report names its group and nothing else (RFC 2236 §4)");
    assert!(m.release(&g4(1, 2), 40_000_000, false).is_ok());
    let bye = m.tick(40_000_001, HERE);
    assert_eq!(bye.len(), 1, "the goodbye is the other rule, and an answer of our own has taken the group back off the other host, so it is ours to unsay");
    assert_eq!(msg(&bye[0])[0], IGMP_V2_LEAVE, "in the form the querier is believed to speak, which is version 2 and a Leave Group (RFC 2236 §2, §6)");
}

#[test]
fn a_link_lost_keeps_the_groups_and_loses_the_owings_of_that_link() {
    // Point 2 of the review: the sockets are still open across a carrier yanked and a lease asked
    // for again, so the groups are still wanted. What is worth nothing is what was owed to that link
    // and what the link had taught us about its querier (RFC 3376 §8.1, §8.12, RFC 3810 §9.1, §9.12).
    let mut m = one(g4(1, 2), 10);
    m.query(&v2query(10_000_000), 100, 3);
    assert_ne!(m.wake(), NONE, "an answer is owed");
    assert!(m.answers(false), "and a querier of an older version is being believed");
    m.down();
    assert_eq!(m.count(), 1, "the group is still listened to, the socket that joined it did not close");
    assert!(m.member(&g4(1, 2)));
    assert_eq!(m.wake(), NONE, "and it owes nothing to a link that is not there to hear it");
    assert!(!m.answers(false), "no credit for a querier that cannot be there any more");
    assert!(m.tick(1_000, HERE).is_empty(), "nothing is said for a link with no carrier");
    m.up(2_000);
    assert_ne!(m.wake(), NONE, "come back up and the whole list is claimed again (RFC 3376 §5.1, §8.1)");
    assert_eq!(m.tick(2_001, HERE).len(), 1, "in the form the querier is believed to speak now, which is our own");
}
