//! The cost of one datagram, measured rather than asserted. Ignored, because it prints numbers
//! that belong to the machine it ran on instead of checking a rule: `cargo test --release
//! -- --ignored --nocapture`.
//!
//! Each row takes 200 samples of 20 datagrams, and the numbers are the median and the 99th
//! percentile of the per-datagram time over those samples. A single datagram is too short a thing
//! to put a clock around: the clock alone costs about what the work does.

use crate::net::udp::{Join, Ports, Want};
use crate::net::{Ip6, Packet};
use std::hint::black_box;
use std::time::Instant;

const SAMPLES: usize = 200;
const BATCH: usize = 20;

fn g(b: u8) -> Ip6 {
    let mut a = [0u8; 16];
    a[0] = 0xff;
    a[15] = b;
    a
}

fn dgram(from: Ip6, link: u32, byte: u8) -> Packet {
    Packet { from, port: 7, scope: 2, hops: 64, data: vec![byte; 64], to: from, link, tos: 0 }
}

fn report(label: &str, mut ns: Vec<u64>) {
    ns.sort();
    println!(
        "  {:<56} median {:>7} ns   p99 {:>7} ns",
        label,
        ns[SAMPLES / 2],
        ns[SAMPLES * 99 / 100]
    );
}

/// One row of the table: 200 samples of twenty datagrams, timed as a batch and divided.
fn measure(what: &str, mut one: impl FnMut(usize)) {
    let mut ns = Vec::with_capacity(SAMPLES);
    for _ in 0..SAMPLES {
        let t = Instant::now();
        for i in 0..BATCH {
            one(i);
        }
        ns.push(t.elapsed().as_nanos() as u64 / BATCH as u64);
    }
    report(what, ns);
}

#[test]
#[ignore]
fn one_datagram_through_the_port_table() {
    let any = Want { addr: None, families: (true, false), share: false };
    {
        // A unicast datagram arriving for one socket, nothing joined anywhere. This row is the
        // same program in both trees, which is what makes the two runs comparable.
        let mut p = Ports::new();
        let _id = p.open(5353, any.clone(), 0, 0).unwrap().1;
        measure("unicast in, no group joined", &mut |i| {
            let ok = p.deliver(black_box((g(1), 5353)), false, dgram(g(9), 1, i as u8));
            let _ = black_box(ok);
        });
    }
    {
        // The same datagram with the socket holding three groups, which is the whole of what the
        // multicast work adds to a datagram that has nothing to do with multicast.
        let mut p = Ports::new();
        let _id = p.open(5353, any.clone(), 0, 0).unwrap().1;
        joins(p.get_mut(_id).unwrap(), &[11, 12, 13]);
        measure("unicast in, three groups joined on the socket", &mut |i| {
            let ok = p.deliver(black_box((g(1), 5353)), false, dgram(g(9), 1, i as u8));
            let _ = black_box(ok);
        });
    }
    {
        // A group datagram a socket does listen to, which has to find the pair.
        let mut p = Ports::new();
        let _id = p.open(5353, any.clone(), 0, 0).unwrap().1;
        joins(p.get_mut(_id).unwrap(), &[4]);
        measure("group datagram in, the group joined", &mut |i| {
            let ok = p.deliver(black_box((g(4), 5353)), true, dgram(g(4), 1, i as u8));
            let _ = black_box(ok);
        });
    }
    {
        // A group datagram for a socket that never joined: the answer must be no, and the no must
        // not be slow. The socket is bound, which is the case that costs most to refuse.
        let mut p = Ports::new();
        let _id = p.open(5353, Want { addr: Some(g(1)), families: (true, false), share: false }, 0, 0).unwrap().1;
        measure("group datagram in, refused by the group rule", &mut |i| {
            let ok = p.deliver(black_box((g(4), 5353)), true, dgram(g(4), 1, i as u8));
            let _ = black_box(ok);
        });
    }
    {
        // A datagram read out of the queue, on the new tree's side of the line.
        let mut p = Ports::new();
        let _id = p.open(5353, any, 0, 0).unwrap().1;
        measure("and one datagram read out of the socket's queue", &mut |i| {
            let _ = black_box(p.get_mut(_id).unwrap().recv().is_some() || i > 99999);
        });
    }
    send_side_and_filters();
}


/// The send side and the input filter, which only exist in the tree with the multicast work in it.
fn send_side_and_filters() {
    use crate::net::ipv6::mapped;
    use crate::net::mcast::{self, Mcast, Src};
    let four = [192, 168, 77, 2];
    let ll: Ip6 = [0xfe, 0x80, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x50, 0x54, 0x00, 0x01];
    let src = Src { v4: Some(four), ll: Some(ll) };
    measure("multicast send: the message and the frame around it, v6", &mut |i| {
        let m = mcast::report6(&ll, &black_box(mapped([239, 12, 34, 40 + i as u8])));
        let f = mcast::packet6(&ll, &g(4), true, black_box(&m));
        let _ = black_box(f.len() + m.len());
    });
    measure("multicast send: the same for the other family, v3", &mut |i| {
        let m = mcast::report4(black_box([239, 12, 34, 40 + i as u8]), 3, true, four);
        let f = mcast::packet4(four, [239, 12, 34, 40 + i as u8], 7, true, black_box(&m));
        let _ = black_box(f.len() + m.len());
    });
    {
        // What an interface with no group at all costs on every frame that arrives: the call the
        // input path makes before it decides that nothing here is its business.
        let m = Mcast::new();
        measure("input filter: an idle interface asked whether it owes a wakeup", &mut |i| {
            let _ = black_box(m.idle() && i != 99999);
        });
    }
    {
        // The same interface with three groups and nothing owed, which is the state of a host that
        // is listening and has just answered.
        let mut m = Mcast::new();
        for b in [11u8, 12, 13] {
            // A group of a scope a host may join, which is what the interface is asked to listen to
            // (RFC 4291 §2.4, RFC 3376 §5.1).
            let mut a = [0u8; 16];
            a[0] = 0xff;
            a[1] = 0x0e;
            a[15] = b;
            m.join(&a, 1_000_000, 7).unwrap();
        }
        m.tick(1_000_000, src.clone());
        measure("timers: one tick of an interface with three groups, nothing owed", &mut |i| {
            let _ = black_box(m.tick(1_000_001 + i as u64, Src { v4: Some(four), ll: Some(ll) }).len());
        });
    }
}


fn joins(p: &mut crate::net::udp::Port, groups: &[u8]) {
    for b in groups {
        p.hold(Join { group: g(*b), link: 1 });
    }
}
