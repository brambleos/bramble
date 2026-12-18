//! Who may bind a port, and who gets what comes in on it.

use crate::net::ipv6::mapped;
use crate::net::tcp::{Care, Handle, Recv, State, Table};
use crate::net::udp::{Ports, Want};
use crate::net::{Error, Ip6, Packet};

const V4: (bool, bool) = (true, false);
const V6: (bool, bool) = (false, true);
const BOTH: (bool, bool) = (true, true);

fn one() -> Ip6 {
    mapped([127, 0, 0, 1])
}

fn two() -> Ip6 {
    mapped([127, 0, 0, 2])
}

/// Connect to a port of the same table and take the connection: both ends stand in it then.
fn join(t: &mut Table, listener: u32, to: Ip6, port: u16, now: &mut u64) -> (Handle, Handle) {
    let c = t.connect(one(), to, port, *now, 77).unwrap();
    settle(t, now);
    (c, t.accept(listener).expect("the listener has it"))
}

fn settle(t: &mut Table, now: &mut u64) {
    for _ in 0..20 {
        t.send_owed();
        for (src, dst, seg) in core::mem::take(&mut t.out) {
            t.input(src, dst, &seg, *now, 5);
        }
        *now += 100;
    }
}

#[test]
fn an_address_and_port_are_held_once() {
    let mut t = Table::new();
    let (port, a) = t.hold((Some(one()), 8000), V4, false, 1).unwrap();
    assert_eq!(port, 8000);
    assert_eq!(t.hold((Some(one()), 8000), V4, false, 1), Err(Error::Busy));
    assert_eq!(t.hold((Some(one()), 8000), V4, true, 1), Err(Error::Busy), "SO_REUSEADDR does not excuse a socket that has it");
    assert_eq!(t.hold((None, 8000), V4, false, 1), Err(Error::Busy));
    assert!(t.hold((Some(two()), 8000), V4, false, 1).is_ok());
    t.unhold(a);
    assert!(t.hold((Some(one()), 8000), V4, false, 1).is_ok());
}

#[test]
fn the_two_families_have_a_port_each() {
    let mut t = Table::new();
    let (_, a) = t.hold((None, 80), V4, false, 1).unwrap();
    let (_, b) = t.hold((None, 80), V6, false, 1).expect("[::]:80 with IPV6_V6ONLY beside 0.0.0.0:80");
    assert!(t.listen((None, 80), 4, 1, V4, a).is_ok());
    assert!(t.listen((None, 80), 4, 1, V6, b).is_ok());
    assert_eq!(t.hold((None, 80), BOTH, false, 1), Err(Error::Busy));
}

#[test]
fn a_listener_takes_over_its_own_hold_only() {
    let mut t = Table::new();
    let (_, a) = t.hold((None, 8000), V4, false, 1).unwrap();
    assert_eq!(t.listen((None, 8000), 4, 1, V4, 0), Err(Error::Busy), "another program holds it");
    let (_, l) = t.listen((None, 8000), 4, 1, V4, a).unwrap();
    assert_eq!(t.hold((None, 8000), V4, true, 1), Err(Error::Busy));
    t.unlisten(l, 0);
    assert!(t.hold((None, 8000), V4, false, 1).is_ok(), "and nothing is left of the hold");
}

#[test]
fn a_port_asked_for_with_zero_is_held_too() {
    let mut t = Table::new();
    let (port, _) = t.hold((None, 0), V4, false, 9).unwrap();
    assert_eq!(t.hold((None, port), V4, true, 1), Err(Error::Busy));
    assert_ne!(t.hold((None, 0), V4, false, 9).unwrap().0, port);
}

#[test]
fn two_addresses_on_one_port_each_get_their_own_connections() {
    let mut t = Table::new();
    let mut now = 0;
    let (_, a) = t.listen((Some(one()), 8000), 4, 1, V4, 0).unwrap();
    let (_, b) = t.listen((Some(two()), 8000), 4, 1, V4, 0).expect("another address");
    join(&mut t, b, two(), 8000, &mut now);
    assert!(t.accept(a).is_none());
    join(&mut t, a, one(), 8000, &mut now);
    t.unlisten(a, now);
    join(&mut t, b, two(), 8000, &mut now);
}

#[test]
fn a_server_that_starts_again_finds_its_old_connections() {
    let mut t = Table::new();
    let mut now = 0;
    let (_, l) = t.listen((None, 8000), 4, 1, V4, 0).unwrap();
    let (_, _open) = join(&mut t, l, one(), 8000, &mut now);
    t.unlisten(l, now);
    assert_eq!(t.hold((None, 8000), V4, false, 1), Err(Error::Busy), "a client is still connected");
    let (_, a) = t.hold((None, 8000), V4, true, 1).expect("SO_REUSEADDR");
    assert!(t.listen((None, 8000), 4, 1, V4, a).is_ok());
}

#[test]
fn a_bound_socket_connects_from_its_port() {
    let mut t = Table::new();
    let mut now = 0;
    let (_, l) = t.listen((None, 8000), 4, 1, V4, 0).unwrap();
    t.hold((Some(one()), 4321), V4, false, 1).unwrap();
    let c = t.connect_at(one(), 4321, one(), 8000, now, 1).unwrap();
    settle(&mut t, &mut now);
    assert_eq!(t.ends(c).unwrap().0, (one(), 4321));
    assert!(t.accept(l).is_some());
    assert_eq!(t.connect_at(one(), 4321, one(), 8000, now, 1).err(), Some(Error::Busy), "the same two ends twice");
}

fn want(addr: Option<Ip6>, families: (bool, bool), share: bool) -> Want {
    Want { addr, families, share }
}

fn packet(from: Ip6, what: u8) -> Packet {
    Packet { from, port: 9, scope: 0, hops: 0, data: vec![what], to: two(), link: 1, tos: 0 }
}

fn read(p: &mut Ports, id: u64) -> Option<u8> {
    p.get_mut(id).unwrap().queue.pop_front().map(|k| k.data[0])
}

#[test]
fn udp_sockets_share_a_port_when_both_ask() {
    let mut p = Ports::new();
    let (_, a) = p.open(5353, want(None, V4, true), 64, 1).unwrap();
    assert_eq!(p.open(5353, want(None, V4, false), 64, 1), Err(Error::Busy), "the second did not ask");
    let (_, b) = p.open(5353, want(None, V4, true), 64, 1).unwrap();
    assert!(p.open(5353, want(None, V6, false), 64, 1).is_ok(), "the other family");

    assert!(p.deliver((one(), 5353), false, packet(two(), 1)));
    assert_eq!((read(&mut p, a), read(&mut p, b)), (None, Some(1)), "one packet goes to one of them");

    // A datagram for a group reaches only the sockets that joined it on the interface it
    // came in on, which is the rule RFC 4541 §3 puts on a socket; see mc_tests for the
    // detail and udp_sockets_on_a_group for this one.
    // 224.0.0.251 is a group a host is in without being told (RFC 6762 §3), so a socket that bound
    // the mDNS port takes it; see `permanent` for the four addresses this is true of.
    assert!(p.deliver((mapped([224, 0, 0, 251]), 5353), true, packet(two(), 2)), "the group every host is in");
    assert_eq!((read(&mut p, a), read(&mut p, b)), (Some(2), Some(2)), "which is to say, to both of them");
    p.get_mut(a).unwrap().hold(crate::net::udp::Join { group: mapped([239, 1, 2, 3]), link: 1 });
    assert!(p.deliver((mapped([239, 1, 2, 3]), 5353), true, packet(two(), 3)), "a group of its own, joined");
    assert_eq!((read(&mut p, a), read(&mut p, b)), (Some(3), None), "an ordinary group reaches only the socket that joined it (RFC 4541 §3)");

    p.close(b);
    assert!(p.deliver((one(), 5353), false, packet(two(), 3)));
    assert_eq!(read(&mut p, a), Some(3), "closing one leaves the other");

    let mut p = Ports::new();
    p.open(5353, want(None, V4, false), 64, 1).unwrap();
    assert_eq!(p.open(5353, want(None, V4, true), 64, 1), Err(Error::Busy), "the first did not ask");
}

#[test]
fn udp_sockets_on_two_addresses_read_their_own() {
    let mut p = Ports::new();
    let (_, a) = p.open(700, want(Some(one()), V4, false), 64, 1).unwrap();
    let (_, b) = p.open(700, want(Some(two()), V4, false), 64, 1).unwrap();
    assert_eq!(p.open(700, want(None, V4, false), 64, 1), Err(Error::Busy));
    p.deliver((one(), 700), false, packet(one(), 1));
    p.deliver((two(), 700), false, packet(one(), 2));
    assert_eq!((read(&mut p, a), read(&mut p, b)), (Some(1), Some(2)));
    assert!(!p.deliver((mapped([127, 0, 0, 3]), 700), false, packet(one(), 3)));
}

#[test]
fn the_named_address_goes_before_any() {
    let mut p = Ports::new();
    let (_, named) = p.open(700, want(Some(one()), V4, true), 64, 1).unwrap();
    let (_, any) = p.open(700, want(None, V4, true), 64, 1).unwrap();
    p.deliver((one(), 700), false, packet(one(), 1));
    p.deliver((two(), 700), false, packet(one(), 2));
    assert_eq!((read(&mut p, named), read(&mut p, any)), (Some(1), Some(2)));
}

#[test]
fn free_udp_ports_run_round() {
    let mut p = Ports::new();
    p.open(49152, want(None, V4, false), 64, 1).unwrap();
    assert_eq!(p.open(0, want(None, V4, false), 64, 16383).unwrap().0, 65535);
    assert_eq!(p.open(0, want(None, V4, false), 64, 0).unwrap().0, 49153, "49152 is taken");
    for _ in 3..crate::net::udp::SOCKETS {
        p.open(0, want(None, V4, false), 64, 0).unwrap();
    }
    assert_eq!(p.open(0, want(None, V4, false), 64, 0), Err(Error::Busy));
}

/// What a program asks of a connection with SO_KEEPALIVE, TCP_USER_TIMEOUT and SO_LINGER. Nothing
/// is fed back where the peer is to be silent.
const SEC: u64 = 1_000_000;

fn pair(care: Care) -> (Table, Handle, Handle, u64) {
    let (mut t, mut now) = (Table::new(), 0);
    let (_, l) = t.listen((None, 8000), 4, 1, V4, 0).unwrap();
    let (c, server) = join(&mut t, l, one(), 8000, &mut now);
    t.care(c, care, now);
    (t, c, server, now)
}

/// Let the time pass that the table asks for, as the network loop does, and answer how many
/// segments went out.
fn pass(t: &mut Table, now: &mut u64, until: u64) -> usize {
    let mut sent = 0;
    while let Some(at) = t.next_wake().filter(|&at| at <= until) {
        assert!(at >= *now || at == 0, "a wake in the past: {at} at {now}");
        *now = at.max(*now);
        t.tick(*now);
        sent += core::mem::take(&mut t.out).len();
        assert!(t.next_wake().is_none_or(|next| next > *now), "nothing came of the wake at {at}");
    }
    *now = until;
    sent
}

#[test]
fn a_silent_peer_is_probed_and_then_given_up() {
    let (mut t, c, server, start) = pair(Care { keep: true, idle: 10, every: 2, count: 3, ..Care::NONE });
    let mut now = start;
    t.care(server, Care { reset: true, ..Care::NONE }, now);
    t.release(server, now);
    t.out.clear();
    assert_eq!(pass(&mut t, &mut now, start + 10 * SEC - 1), 0, "quiet until the idle time is up");
    assert_eq!(pass(&mut t, &mut now, start + 15 * SEC), 3, "three probes, two seconds apart");
    assert!(t.state(c).is_ok());
    assert_eq!(pass(&mut t, &mut now, start + 60 * SEC), 1, "one reset, and nothing after it");
    assert!(matches!(t.state(c), Err(Error::TimedOut)));
    assert_eq!(t.next_wake(), None, "a dead connection asks for no more wakes");
}

#[test]
fn a_peer_that_answers_is_left_alone() {
    let (mut t, c, _server, mut now) = pair(Care { keep: true, idle: 10, every: 2, count: 3, ..Care::NONE });
    for _ in 0..50 {
        now = t.next_wake().unwrap();
        t.tick(now);
        assert_eq!(t.out.len(), 1, "one probe each time");
        settle(&mut t, &mut now);
    }
    assert!(matches!(t.state(c), Ok(State::Established)));
    assert!(now >= 500 * SEC, "ten seconds between them, not two");
}

#[test]
fn a_connection_that_asks_for_nothing_has_no_wakes() {
    let (t, ..) = pair(Care::NONE);
    assert_eq!(t.next_wake(), None);
}

#[test]
fn data_nobody_takes_ends_the_connection_in_time() {
    let (mut t, c, _server, start) = pair(Care { patience: 700, ..Care::NONE });
    let mut now = start;
    t.send(c, b"data", now).unwrap();
    t.out.clear();
    pass(&mut t, &mut now, start + 700_000 - 1);
    assert!(t.state(c).is_ok());
    pass(&mut t, &mut now, start + 700_000);
    assert!(matches!(t.state(c), Err(Error::TimedOut)));
    assert_eq!(pass(&mut t, &mut now, start + 100 * SEC), 0, "nothing is sent after the end");
}

#[test]
fn a_busy_connection_outlives_the_user_timeout() {
    let (mut t, c, server, mut now) = pair(Care { patience: 700, ..Care::NONE });
    let data = [7u8; 4000];
    let start = now;
    // There is something on its way at every moment of ten seconds.
    while now < start + 10 * SEC {
        t.send(c, &data, now).unwrap();
        now += 100_000;
        t.tick(now);
        settle(&mut t, &mut now);
        while matches!(t.recv(server, 65536), Ok(Recv::Data(_))) {}
        t.send(c, &data, now).unwrap();
    }
    assert!(t.state(c).is_ok());
}

#[test]
fn a_close_with_no_time_is_a_reset() {
    for (reset, left) in [(true, true), (false, false)] {
        let (mut t, c, server, now) = pair(Care { reset, ..Care::NONE });
        t.release(c, now);
        let last = t.out.last().unwrap().2[13];
        assert_eq!(last & 4 != 0, reset, "RST");
        assert_eq!(t.state(c).is_err(), left, "the connection is gone at once");
        let _ = server;
    }
}

#[test]
fn a_connection_is_settled_when_the_end_is_taken() {
    let (mut t, c, _server, mut now) = pair(Care::NONE);
    assert!(t.settled(c));
    t.send(c, b"hello", now).unwrap();
    assert!(!t.settled(c));
    t.close(c, now);
    settle(&mut t, &mut now);
    assert!(t.settled(c), "data and end are taken");
}
