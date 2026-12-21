use crate::net::ipv6::mapped;
use crate::net::tcp::{Handle, Recv, Table};
use crate::net::wire::{be16, be32, seg_checksum};
use crate::net::Ip6;

const STEP: u64 = 100;

fn a_ip() -> Ip6 {
    mapped([10, 0, 0, 1])
}

fn b_ip() -> Ip6 {
    mapped([10, 0, 0, 2])
}

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn chance(&mut self, per_mille: u64) -> bool {
        self.next() % 1000 < per_mille
    }
}

#[derive(Clone, Copy, Default)]
struct Path {
    loss: u64,
    delay: u64,
    jitter: u64,
    strip: bool,
}

struct Link {
    rng: Rng,
    flight: Vec<(u64, u64, bool, Vec<u8>)>,
    order: u64,
    lost: u64,
    carried: u64,
    data: u64,
    acks: u64,
}

fn strip_options(seg: &[u8], src: &Ip6, dst: &Ip6) -> Vec<u8> {
    let off = (seg[12] >> 4) as usize * 4;
    if seg[13] & 2 == 0 || off <= 24 {
        return seg.to_vec();
    }
    let mut s = seg[..20].to_vec();
    s.extend_from_slice(&seg[20..24]);
    s[12] = 6 << 4;
    s[16..18].copy_from_slice(&[0, 0]);
    s.extend_from_slice(&seg[off..]);
    let c = seg_checksum(src, dst, 6, &s);
    s[16..18].copy_from_slice(&c.to_be_bytes());
    s
}

impl Link {
    fn new(seed: u64) -> Self {
        Link { rng: Rng(seed), flight: Vec::new(), order: 0, lost: 0, carried: 0, data: 0, acks: 0 }
    }

    fn carry(&mut self, out: Vec<(Ip6, Ip6, Vec<u8>)>, to_b: bool, p: Path, now: u64) {
        for (src, dst, seg) in out {
            self.carried += 1;
            if seg.len() > (seg[12] >> 4) as usize * 4 {
                self.data += to_b as u64;
            } else {
                self.acks += !to_b as u64;
            }
            if p.loss > 0 && self.rng.chance(p.loss) {
                self.lost += 1;
                continue;
            }
            let seg = if p.strip { strip_options(&seg, &src, &dst) } else { seg };
            let jitter = if p.jitter > 0 { self.rng.next() % p.jitter } else { 0 };
            self.order += 1;
            self.flight.push((now + p.delay + jitter, self.order, to_b, seg));
        }
    }

    fn due(&mut self, now: u64) -> Vec<(bool, Vec<u8>)> {
        self.flight.sort_by_key(|f| (f.0, f.1));
        let n = self.flight.iter().take_while(|f| f.0 <= now).count();
        self.flight.drain(..n).map(|f| (f.2, f.3)).collect()
    }
}

struct Run {
    got: Vec<u8>,
    elapsed: u64,
    eof: bool,
    client_wnd: usize,
    client_retrans: u32,
    lost: u64,
    data: u64,
    acks: u64,
}

fn transfer(size: usize, ab: Path, ba: Path, seed: u64, limit_us: u64) -> Run {
    transfer_by(size, ab, ba, seed, limit_us, plain)
}

fn plain(b: &mut Table, s: Handle, got: &mut Vec<u8>, _: &mut u64) -> bool {
    loop {
        match b.recv(s, 1 << 16) {
            Ok(Recv::Data(d)) => got.extend_from_slice(&d),
            Ok(Recv::Eof) => return true,
            _ => return false,
        }
    }
}

fn copied(b: &mut Table, s: Handle, got: &mut Vec<u8>, turn: &mut u64) -> bool {
    loop {
        *turn += 1;
        let fail = turn.is_multiple_of(3);
        let max = 1 + (*turn as usize * 977) % 9000;
        let before = b.queued(s);
        let took = b.recv_with(s, max, |x, y| {
            if fail {
                return false;
            }
            got.extend_from_slice(x);
            got.extend_from_slice(y);
            true
        });
        match took {
            Some(n) => assert_eq!(b.queued(s), before - n),
            None if fail && before > 0 => assert_eq!(b.queued(s), before, "a failed copy drained data"),
            None => return matches!(b.peek(s, 1), Ok(Recv::Eof)),
        }
    }
}

fn transfer_by(size: usize, ab: Path, ba: Path, seed: u64, limit_us: u64, read: fn(&mut Table, Handle, &mut Vec<u8>, &mut u64) -> bool) -> Run {
    let mut turn = 0;
    let data: Vec<u8> = (0..size).map(|i| (i * 7 + i / 251) as u8).collect();
    let (mut a, mut b) = (Table::new(), Table::new());
    let (_, listener) = b.listen((None, 80), 8, 5, (true, false), 0).unwrap();
    let mut link = Link::new(seed | 1);
    let mut now = 1000;
    let h = a.connect(a_ip(), b_ip(), 80, now, 7).unwrap();
    let mut server: Option<Handle> = None;
    let (mut sent, mut closed, mut eof) = (0, false, false);
    let mut got = Vec::new();
    let mut client_wnd = 0;
    while now < limit_us && !eof {
        a.send_owed();
        b.send_owed();
        let out = core::mem::take(&mut a.out);
        link.carry(out, true, ab, now);
        let out = core::mem::take(&mut b.out);
        link.carry(out, false, ba, now);
        for (to_b, seg) in link.due(now) {
            if to_b {
                b.input(a_ip(), b_ip(), &seg, now, 11);
            } else {
                a.input(b_ip(), a_ip(), &seg, now, 13);
            }
        }
        a.tick(now);
        b.tick(now);
        if server.is_none() {
            server = b.accept(listener);
        }
        if sent < size {
            if let Ok(n) = a.send(h, &data[sent..], now) {
                sent += n;
            }
        } else if !closed {
            a.close(h, now);
            closed = true;
        }
        if let Some(s) = server {
            eof = read(&mut b, s, &mut got, &mut turn);
        }
        if let Some(i) = a.info(h) {
            client_wnd = client_wnd.max(i.snd_wnd);
        }
        now += STEP;
    }
    assert!(got == data[..got.len()], "received bytes differ from the bytes sent");
    let retrans = a.info(h).map_or(0, |i| i.retrans);
    Run { got, elapsed: now - 1000, eof, client_wnd, client_retrans: retrans, lost: link.lost, data: link.data, acks: link.acks }
}

fn rate(r: &Run) -> f64 {
    r.got.len() as f64 / (r.elapsed as f64 / 1e6) / 1e6
}

#[test]
fn clean_transfer_scales_the_window() {
    let p = Path { delay: 2000, ..Path::default() };
    let r = transfer(4 << 20, p, p, 1, 30_000_000);
    assert!(r.eof && r.got.len() == 4 << 20);
    assert!(r.client_wnd > 65535, "window scaling was not used: {}", r.client_wnd);
    assert_eq!(r.client_retrans, 0);
    assert!(r.acks * 10 < r.data * 6, "{} ACKs for {} segments", r.acks, r.data);
    println!("clean: {:.1} MB/s, {} ACKs for {} segments", rate(&r), r.acks, r.data);
    assert!(rate(&r) > 30.0, "{:.1} MB/s", rate(&r));
}

#[test]
fn lossy_transfer_recovers_quickly() {
    let p = Path { delay: 2000, loss: 20, ..Path::default() };
    let r = transfer(4 << 20, p, p, 2, 60_000_000);
    assert!(r.eof && r.got.len() == 4 << 20, "only {} bytes", r.got.len());
    println!("2% loss: {:.2} MB/s, {} lost, {} retransmitted", rate(&r), r.lost, r.client_retrans);
    assert!(rate(&r) > 2.0, "{:.2} MB/s", rate(&r));
}

#[test]
fn copy_out_reads_keep_the_stream_intact() {
    let p = Path { delay: 1000, jitter: 1500, loss: 10, ..Path::default() };
    let r = transfer_by(1 << 20, p, p, 9, 60_000_000, copied);
    assert!(r.eof && r.got.len() == 1 << 20, "only {} bytes", r.got.len());
}

#[test]
fn reordered_transfer_is_intact() {
    let p = Path { delay: 1000, jitter: 1500, ..Path::default() };
    let r = transfer(2 << 20, p, p, 3, 60_000_000);
    assert!(r.eof && r.got.len() == 2 << 20);
}

#[test]
fn peer_without_options_falls_back() {
    let p = Path { delay: 2000, loss: 10, strip: true, ..Path::default() };
    let r = transfer(2 << 20, p, p, 4, 60_000_000);
    assert!(r.eof && r.got.len() == 2 << 20);
    assert!(r.client_wnd <= 65535, "a scaled window was used without the option: {}", r.client_wnd);
    println!("1% loss, no options: {:.2} MB/s", rate(&r));
}

#[test]
fn heavy_loss_still_completes() {
    let p = Path { delay: 3000, loss: 100, jitter: 500, ..Path::default() };
    let r = transfer(256 << 10, p, p, 5, 600_000_000);
    assert!(r.eof && r.got.len() == 256 << 10, "only {} bytes", r.got.len());
}

fn handshake(a: &mut Table, b: &mut Table) -> (Handle, Handle) {
    let (_, listener) = b.listen((None, 80), 8, 5, (true, false), 0).unwrap();
    let h = a.connect(a_ip(), b_ip(), 80, 1000, 7).unwrap();
    for _ in 0..3 {
        for (_, _, s) in core::mem::take(&mut a.out) {
            b.input(a_ip(), b_ip(), &s, 1000, 11);
        }
        for (_, _, s) in core::mem::take(&mut b.out) {
            a.input(b_ip(), a_ip(), &s, 1000, 13);
        }
    }
    (h, b.accept(listener).expect("no connection accepted"))
}

fn sack_blocks(seg: &[u8]) -> Vec<(u32, u32)> {
    let off = (seg[12] >> 4) as usize * 4;
    let mut o = &seg[20..off];
    while let Some(&k) = o.first() {
        match k {
            0 => break,
            1 => o = &o[1..],
            _ => {
                let len = o[1] as usize;
                if k == 5 {
                    return (0..(len - 2) / 8).map(|i| (be32(o, 2 + 8 * i), be32(o, 6 + 8 * i))).collect();
                }
                o = &o[len..];
            }
        }
    }
    Vec::new()
}

#[test]
fn out_of_order_data_is_sacked_and_kept() {
    let (mut a, mut b) = (Table::new(), Table::new());
    let (h, s) = handshake(&mut a, &mut b);
    let data: Vec<u8> = (0..5000u32).map(|i| i as u8).collect();
    a.send(h, &data, 2000).unwrap();
    let segs = core::mem::take(&mut a.out);
    assert!(segs.len() >= 4);
    let seq = |k: usize| be32(&segs[k].2, 4);
    let len = |k: usize| segs[k].2.len() - (segs[k].2[12] >> 4) as usize * 4;
    b.input(a_ip(), b_ip(), &segs[0].2, 2000, 1);
    b.out.clear();
    b.input(a_ip(), b_ip(), &segs[2].2, 2000, 1);
    let acks = core::mem::take(&mut b.out);
    let dup = &acks.last().unwrap().2;
    assert_eq!(be32(dup, 8), seq(1), "the duplicate ACK does not point at the hole");
    assert_eq!(sack_blocks(dup), vec![(seq(2), seq(2) + len(2) as u32)]);
    b.input(a_ip(), b_ip(), &segs[3].2, 2000, 1);
    let dup = &b.out.last().unwrap().2.clone();
    assert_eq!(sack_blocks(dup), vec![(seq(2), seq(3) + len(3) as u32)]);
    b.out.clear();
    b.input(a_ip(), b_ip(), &segs[1].2, 2000, 1);
    let ack = &b.out.last().unwrap().2.clone();
    assert_eq!(be32(ack, 8), seq(3) + len(3) as u32, "the hole did not release the queued data");
    assert!(sack_blocks(ack).is_empty());
    match b.recv(s, 1 << 16).unwrap() {
        Recv::Data(d) => assert_eq!(d, data[..d.len()]),
        _ => panic!("no data"),
    }
    assert!(be16(ack, 14) as usize > 0);
}

#[test]
fn fin_before_the_hole_waits_for_the_data() {
    let (mut a, mut b) = (Table::new(), Table::new());
    let (h, s) = handshake(&mut a, &mut b);
    a.send(h, b"first part, second part", 2000).unwrap();
    let first = core::mem::take(&mut a.out);
    a.close(h, 2000);
    let fin = core::mem::take(&mut a.out);
    for (_, _, f) in &fin {
        b.input(a_ip(), b_ip(), f, 2100, 1);
    }
    assert!(matches!(b.recv(s, 100), Ok(Recv::Empty)), "end of file before the data");
    for (_, _, f) in &first {
        b.input(a_ip(), b_ip(), f, 2200, 1);
    }
    match b.recv(s, 100).unwrap() {
        Recv::Data(d) => assert_eq!(d, b"first part, second part"),
        _ => panic!("no data"),
    }
    assert!(matches!(b.recv(s, 100), Ok(Recv::Eof)));
}

#[test]
#[ignore]
fn loss_sweep() {
    for loss in [5, 10, 20, 40] {
        let p = Path { delay: 2000, loss, ..Path::default() };
        let mut total = 0.0;
        for seed in 0..20 {
            let r = transfer(2 << 20, p, p, 100 + seed, 120_000_000);
            assert!(r.eof);
            total += rate(&r);
        }
        println!("loss {}%: mean {:.2} MB/s", loss as f64 / 10.0, total / 20.0);
    }
}

/// A bare SYN from `sport` of a to port 80 of b, as a machine that starts over sends it.
fn syn(sport: u16, seq: u32) -> Vec<u8> {
    let mut s = vec![0u8; 20];
    s[0..2].copy_from_slice(&sport.to_be_bytes());
    s[2..4].copy_from_slice(&80u16.to_be_bytes());
    s[4..8].copy_from_slice(&seq.to_be_bytes());
    s[12] = 5 << 4;
    s[13] = 2;
    s[14..16].copy_from_slice(&8192u16.to_be_bytes());
    let c = seg_checksum(&a_ip(), &b_ip(), 6, &s);
    s[16..18].copy_from_slice(&c.to_be_bytes());
    s
}

/// The SYN-ACKs among what b sent, as (port they go to, number they acknowledge).
fn welcomes(b: &mut Table) -> Vec<(u16, u32)> {
    core::mem::take(&mut b.out).iter().filter(|(_, _, s)| s[13] & 0x3F == 0x12).map(|(_, _, s)| (be16(s, 2), be32(s, 8))).collect()
}

#[test]
fn a_forged_syn_does_not_cut_a_connection() {
    for closing in [false, true] {
        let (mut a, mut b) = (Table::new(), Table::new());
        let (h, s) = handshake(&mut a, &mut b);
        if closing {
            a.close(h, 1500);
            for (_, _, f) in core::mem::take(&mut a.out) {
                b.input(a_ip(), b_ip(), &f, 1500, 1);
            }
        }
        let port = a.ends(h).unwrap().0.1;
        b.out.clear();
        for k in 0..64u32 {
            b.input(a_ip(), b_ip(), &syn(port, k.wrapping_mul(0x0400_0001)), 2000, 99);
        }
        assert!(welcomes(&mut b).is_empty(), "a SYN took the place of a live connection");
        b.send(s, b"still here", 3000).unwrap();
        for (_, _, f) in core::mem::take(&mut b.out) {
            a.input(b_ip(), a_ip(), &f, 3000, 1);
        }
        match a.recv(h, 100).unwrap() {
            Recv::Data(d) => assert_eq!(d, b"still here"),
            _ => panic!("the connection was cut"),
        }
    }
}

#[test]
fn a_later_syn_takes_the_place_of_a_finished_connection() {
    let (mut a, mut b) = (Table::new(), Table::new());
    let (h, s) = handshake(&mut a, &mut b);
    let port = a.ends(h).unwrap().0.1;
    b.close(s, 2000);
    b.release(s, 2000);
    let mut last = 0;
    for round in 0..4 {
        for (_, _, f) in core::mem::take(&mut b.out) {
            a.input(b_ip(), a_ip(), &f, 2100, 1);
        }
        if round == 0 {
            a.close(h, 2100);
        }
        for (_, _, f) in core::mem::take(&mut a.out) {
            last = be32(&f, 4);
            b.input(a_ip(), b_ip(), &f, 2200, 1);
        }
    }
    b.out.clear();
    b.input(a_ip(), b_ip(), &syn(port, last.wrapping_sub(5000)), 3000, 1);
    assert!(welcomes(&mut b).is_empty(), "an old SYN opened a connection");
    let seq = last.wrapping_add(70_000);
    b.input(a_ip(), b_ip(), &syn(port, seq), 3000, 1);
    assert_eq!(welcomes(&mut b), vec![(port, seq.wrapping_add(1))]);
}

#[test]
fn a_different_syn_replaces_a_half_open_connection_and_the_same_one_is_answered_again() {
    let mut b = Table::new();
    b.listen((None, 80), 8, 5, (true, false), 0).unwrap();
    for (seq, what) in [(1000, "first"), (1000, "repeated"), (900_000, "different")] {
        b.input(a_ip(), b_ip(), &syn(40_000, seq), 1000, 3);
        assert_eq!(welcomes(&mut b), vec![(40_000, seq + 1)], "{what}");
    }
    assert_eq!(b.slots_in_use(), 1);
}

#[test]
fn a_full_queue_is_silent_and_makes_room_only_for_want_of_an_answer() {
    let mut b = Table::new();
    b.listen((None, 80), 4, 5, (true, false), 0).unwrap();
    let mut now = 1000;
    for k in 0..4 {
        b.input(a_ip(), b_ip(), &syn(40_000 + k, 1), now, 3);
    }
    assert_eq!(welcomes(&mut b).len(), 4);
    b.input(a_ip(), b_ip(), &syn(41_000, 1), now, 3);
    assert!(b.out.is_empty(), "a full queue answered");
    while now < 3_500_000 {
        now += 10_000;
        b.tick(now);
    }
    b.out.clear();
    for k in 0..50 {
        b.input(a_ip(), b_ip(), &syn(42_000 + k, 1), now, 3);
        assert!(b.slots_in_use() <= 4, "half-open entries grew past the queue");
    }
    assert_eq!(welcomes(&mut b).len(), 4, "the stale entries did not make room");
}
