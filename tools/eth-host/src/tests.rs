use crate::desc::{self, Ring, Rx};
use crate::frames::{self, Chip};
use crate::{hwaddr, mii};

fn frame(len: usize, seed: u8) -> Vec<u8> {
    (0..len).map(|i| (i as u8).wrapping_mul(7).wrapping_add(seed)).collect()
}

fn lan95_rx(out: &mut Vec<u8>, data: &[u8], status: u32) {
    while !out.len().is_multiple_of(4) {
        out.push(0xEE);
    }
    let len = data.len() as u32 + 4;
    out.extend_from_slice(&((len << 16) | status).to_le_bytes());
    out.extend_from_slice(data);
    out.extend_from_slice(&[0xC1, 0xC2, 0xC3, 0xC4]);
}

fn lan78_rx(out: &mut Vec<u8>, data: &[u8], status: u32) {
    while !out.len().is_multiple_of(4) {
        out.push(0xEE);
    }
    out.extend_from_slice(&(data.len() as u32 | status).to_le_bytes());
    out.extend_from_slice(&0xABCD_0000u32.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(data);
}

fn collect(chip: Chip, buf: &[u8]) -> (Vec<Vec<u8>>, frames::Unpacked) {
    let mut got = Vec::new();
    let r = frames::unpack(chip, buf, |f| got.push(f.to_vec()));
    (got, r)
}

#[test]
fn lan95_unpacks_several_frames_and_drops_fcs() {
    let (a, b, c) = (frame(60, 1), frame(1514, 2), frame(61, 3));
    let mut buf = Vec::new();
    lan95_rx(&mut buf, &a, 0);
    lan95_rx(&mut buf, &b, 1 << 13);
    lan95_rx(&mut buf, &c, 0);
    let (got, r) = collect(Chip::Lan95, &buf);
    assert_eq!(got, vec![a, b, c]);
    assert_eq!(r, frames::Unpacked { good: 3, bad: 0, torn: false });
}

#[test]
fn lan95_skips_errored_and_filtered_frames() {
    let mut buf = Vec::new();
    lan95_rx(&mut buf, &frame(100, 4), 1 << 15 | 1 << 1);
    lan95_rx(&mut buf, &frame(64, 5), 1 << 30);
    lan95_rx(&mut buf, &frame(70, 6), 0);
    lan95_rx(&mut buf, &frame(10, 7), 0);
    let (got, r) = collect(Chip::Lan95, &buf);
    assert_eq!(got, vec![frame(70, 6)]);
    assert_eq!(r, frames::Unpacked { good: 1, bad: 3, torn: false });
}

#[test]
fn lan95_stops_at_a_torn_frame() {
    let mut buf = Vec::new();
    lan95_rx(&mut buf, &frame(80, 8), 0);
    let keep = buf.len();
    lan95_rx(&mut buf, &frame(300, 9), 0);
    buf.truncate(keep + 100);
    let (got, r) = collect(Chip::Lan95, &buf);
    assert_eq!(got, vec![frame(80, 8)]);
    assert!(r.torn);
}

#[test]
fn lan95_stops_at_zero_length() {
    let mut buf = Vec::new();
    lan95_rx(&mut buf, &frame(80, 8), 0);
    buf.extend_from_slice(&[0; 8]);
    let (got, r) = collect(Chip::Lan95, &buf);
    assert_eq!(got.len(), 1);
    assert!(r.torn);
}

#[test]
fn lan78_unpacks_with_three_command_words() {
    let (a, b) = (frame(1514, 10), frame(97, 11));
    let mut buf = Vec::new();
    lan78_rx(&mut buf, &a, 1 << 25);
    let second = buf.len().next_multiple_of(4);
    lan78_rx(&mut buf, &b, 1 << 15);
    assert_eq!((second + 10) % 4, 2);
    let (got, r) = collect(Chip::Lan78, &buf);
    assert_eq!(got, vec![a, b]);
    assert_eq!(r, frames::Unpacked { good: 2, bad: 0, torn: false });
}

#[test]
fn lan78_drops_receive_errors() {
    let mut buf = Vec::new();
    lan78_rx(&mut buf, &frame(200, 12), 1 << 22 | 1 << 16);
    lan78_rx(&mut buf, &frame(60, 13), 0);
    let (got, r) = collect(Chip::Lan78, &buf);
    assert_eq!(got, vec![frame(60, 13)]);
    assert_eq!((r.good, r.bad), (1, 1));
}

#[test]
fn lan95_pack_writes_command_words() {
    let mut out = [0xFFu8; 64];
    let f = frame(42, 14);
    let next = frames::pack(Chip::Lan95, &mut out, 0, &f).unwrap();
    assert_eq!(next, 52);
    let a = u32::from_le_bytes(out[0..4].try_into().unwrap());
    let b = u32::from_le_bytes(out[4..8].try_into().unwrap());
    assert_eq!(a, 1 << 13 | 1 << 12 | 42);
    assert_eq!(b, 42);
    assert_eq!(&out[8..50], &f[..]);
    assert_eq!(&out[50..52], &[0, 0]);
}

#[test]
fn lan78_pack_asks_for_fcs_and_pads_between_frames() {
    let mut out = vec![0u8; 4096];
    let (f1, f2) = (frame(61, 15), frame(1514, 16));
    let n1 = frames::pack(Chip::Lan78, &mut out, 0, &f1).unwrap();
    assert_eq!(n1, 72);
    let n2 = frames::pack(Chip::Lan78, &mut out, n1, &f2).unwrap();
    assert_eq!(n2, 72 + 8 + 1516);
    let a = u32::from_le_bytes(out[72..76].try_into().unwrap());
    let b = u32::from_le_bytes(out[76..80].try_into().unwrap());
    assert_eq!(a, 1 << 22 | 1514);
    assert_eq!(b, 0);
    assert_eq!(&out[80..80 + 1514], &f2[..]);
}

#[test]
fn pack_refuses_bad_input() {
    let mut out = [0u8; 100];
    assert_eq!(frames::pack(Chip::Lan95, &mut out, 0, &frame(93, 0)), None);
    assert_eq!(frames::pack(Chip::Lan95, &mut out, 2, &frame(20, 0)), None);
    assert_eq!(frames::pack(Chip::Lan78, &mut out, 0, &[]), None);
    let mut big = vec![0u8; 4000];
    assert_eq!(frames::pack(Chip::Lan78, &mut big, 0, &frame(1515, 0)), None);
    assert_eq!(frames::pack(Chip::Lan78, &mut out, 0, &frame(92, 0)), Some(100));
}

#[test]
fn burst_cap_units() {
    assert_eq!(frames::burst_units(512, 16384), 32);
    assert_eq!(frames::burst_units(1024, 16384), 16);
    assert_eq!(frames::burst_units(64, 16384), 255);
}

#[test]
fn mii_resolves_gigabit_first() {
    let (anar, gctrl) = mii::advertise(0x7949, 0x3000);
    assert_eq!((anar, gctrl), (0x01E1, 0x0300));
    assert_eq!(mii::resolve(anar, 0x45E1, gctrl, 0x3C00), Some(mii::Link { mbps: 1000, full: true }));
    assert_eq!(mii::resolve(anar, 0x45E1, gctrl, 0x0400), Some(mii::Link { mbps: 1000, full: false }));
    assert_eq!(mii::resolve(anar, 0x45E1, 0, 0x3C00), Some(mii::Link { mbps: 100, full: true }));
}

#[test]
fn mii_resolves_10_100() {
    assert_eq!(mii::resolve(0x01E1, 0x0081, 0, 0), Some(mii::Link { mbps: 100, full: false }));
    assert_eq!(mii::resolve(0x01E1, 0x0041, 0, 0), Some(mii::Link { mbps: 10, full: true }));
    assert_eq!(mii::resolve(0x0061, 0x0181, 0, 0), None);
    assert_eq!(mii::parallel(0x0080), mii::Link { mbps: 100, full: false });
    assert_eq!(mii::parallel(0), mii::Link { mbps: 10, full: false });
}

#[test]
fn mii_advertises_only_what_the_phy_can() {
    assert_eq!(mii::advertise(0x1849, 0), (0x0061, 0));
    assert_eq!(mii::advertise(0x7809, 0x3000), (0x01E1, 0));
    assert_eq!(mii::advertise(0x7949, 0x2000), (0x01E1, 0x0200));
}

#[test]
fn mii_ids() {
    assert_eq!(mii::id(0xFFFF, 0xFFFF), None);
    assert_eq!(mii::id(0, 0), None);
    assert_eq!(mii::id(0x600D, 0x84A2), Some(0x600D_84A2));
    assert_eq!(mii::id(0x0007, 0xC0F1), Some(0x0007_C0F1));
}

#[test]
fn mac_words_round_trip() {
    let mac = [0xB8, 0x27, 0xEB, 0x12, 0x34, 0x56];
    let (lo, hi) = hwaddr::to_words(&mac);
    assert_eq!((lo, hi), (0x12EB_27B8, 0x5634));
    assert_eq!(hwaddr::from_words(lo, hi | 0xFFFF_0000), mac);
}

#[test]
fn mac_usable() {
    assert!(hwaddr::usable(&[0xB8, 0x27, 0xEB, 1, 2, 3]));
    assert!(!hwaddr::usable(&[0xFF; 6]));
    assert!(!hwaddr::usable(&[0; 6]));
    assert!(!hwaddr::usable(&[0x01, 0, 0x5E, 0, 0, 1]));
    assert!(hwaddr::usable(&hwaddr::FALLBACK));
}

#[test]
fn mac_from_serial_is_local_and_stable() {
    let m = hwaddr::from_serial(0x1000_0000_00AB_CDEF, 0).unwrap();
    assert_eq!(m, [0xBA, 0x27, 0xEB, 0xAB, 0xCD, 0xEF]);
    assert_eq!(m[0] & 3, 2);
    assert!(hwaddr::usable(&m));
    assert_ne!(hwaddr::from_serial(0x00AB_CDEF, 1), Some(m));
    assert_eq!(hwaddr::from_serial(0x00AB_CDEF, 0), Some(m));
    assert_eq!(hwaddr::from_serial(0x1200_0000, 0), None);
}

#[test]
fn gem_rx_descriptors() {
    assert_eq!(desc::rx_word0(0x10_0020_1003, false), 0x0020_1000);
    assert_eq!(desc::rx_word0(0x10_0020_1000, true), 0x0020_1002);
    assert_eq!(desc::rx_state(0x0020_1002, 0xC000 | 60), Rx::Empty);
    assert_eq!(desc::rx_state(0x0020_1003, 0xC000 | 60), Rx::Frame(60));
    assert_eq!(desc::rx_state(0x0020_1001, 0x4000 | 1536), Rx::Broken);
    assert_eq!(desc::rx_state(0x0020_1001, 0xC000 | 0x2000 | 1514), Rx::Frame(1514));
}

#[test]
fn gem_tx_descriptors() {
    assert_eq!(desc::tx_idle(false), 1 << 31);
    assert_eq!(desc::tx_idle(true), 3 << 30);
    assert_eq!(desc::tx_ready(60, false), 1 << 15 | 60);
    assert_eq!(desc::tx_ready(1514, true), 1 << 30 | 1 << 15 | 1514);
    assert_eq!(desc::tx_done(desc::tx_ready(60, false)), None);
    assert_eq!(desc::tx_done(1 << 31 | 1 << 15 | 60), Some(true));
    assert_eq!(desc::tx_done(1 << 31 | 1 << 29 | 60), Some(false));
    assert_eq!(desc::tx_done(1 << 31 | 1 << 27), Some(false));
}

#[test]
fn gem_mdio_words() {
    assert_eq!(desc::mdio(1, 2, None), 0x608A_0000);
    assert_eq!(desc::mdio(1, 0, Some(0x1200)), 0x5082_1200);
    assert_eq!(desc::mdio(31, 31, Some(0xFFFF)), 0x5FFE_FFFF);
    assert_eq!(desc::mdio(33, 34, None), desc::mdio(1, 2, None));
}

#[test]
fn gem_speed_and_width() {
    assert_eq!(desc::speed_bits(1000, true), 1 << 10 | 1 << 1);
    assert_eq!(desc::speed_bits(100, false), 1 | 1 << 30);
    assert_eq!(desc::speed_bits(10, true), 1 << 1);
    assert_eq!(desc::speed_bits(1000, true) & !desc::CFG_SPEED_BITS, 0);
    assert_eq!(desc::bus_width_bits(1 << 25), Some(0));
    assert_eq!(desc::bus_width_bits(2 << 25 | 0xFF), Some(1));
    assert_eq!(desc::bus_width_bits(4 << 25), Some(2));
    assert_eq!(desc::bus_width_bits(0), None);
}

#[test]
fn ring_keeps_one_slot_free() {
    let mut r = Ring::new(4);
    assert_eq!(r.free(), 3);
    assert_eq!((r.claim(), r.claim(), r.claim(), r.claim()), (Some(0), Some(1), Some(2), None));
    assert_eq!(r.oldest(), Some(0));
    r.retire();
    assert_eq!(r.oldest(), Some(1));
    assert_eq!(r.claim(), Some(3));
    assert_eq!(r.claim(), None);
    r.retire();
    r.retire();
    assert_eq!(r.claim(), Some(0));
    assert_eq!(r.busy(), 2);
    r.reset();
    assert_eq!((r.busy(), r.oldest(), r.claim()), (0, None, Some(0)));
}

#[test]
fn ring_against_a_model_controller() {
    const N: usize = 16;
    let mut words = [desc::tx_idle(false); N];
    words[N - 1] = desc::tx_idle(true);
    let mut ring = Ring::new(N);
    let mut hw = 0usize;
    let mut sent = Vec::new();
    let mut reaped = Vec::new();
    let mut posted: Vec<Option<usize>> = vec![None; N];
    let mut seed = 0x1234_5678u32;
    for n in 0..5000usize {
        seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
        if seed >> 30 != 0
            && let Some(i) = ring.claim()
        {
            assert_eq!(desc::tx_done(words[i]), Some(true));
            words[i] = desc::tx_ready(60 + n % 1400, i + 1 == N);
            posted[i] = Some(n);
        }
        seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
        for _ in 0..(seed >> 29) {
            if words[hw] & (1 << 31) != 0 {
                break;
            }
            assert_eq!(words[hw] & 0x3FFF, (60 + posted[hw].unwrap() % 1400) as u32);
            sent.push(posted[hw].unwrap());
            words[hw] |= 1 << 31;
            hw = if words[hw] & (1 << 30) != 0 { 0 } else { hw + 1 };
        }
        while let Some(i) = ring.oldest() {
            if desc::tx_done(words[i]).is_none() {
                break;
            }
            reaped.push(posted[i].take().unwrap());
            words[i] = desc::tx_idle(i + 1 == N);
            ring.retire();
        }
    }
    assert!(reaped.len() > 1000);
    assert_eq!(&sent[..reaped.len()], &reaped[..]);
    assert!(sent.windows(2).all(|w| w[0] < w[1]));
}

mod routing {
    use crate::route::{self, Ip, Link};

    const ETH: Ip = [192, 168, 1, 50];
    const WLAN: Ip = [192, 168, 1, 51];
    const GW: Ip = [192, 168, 1, 1];
    const OUT: Ip = [93, 184, 216, 34];

    fn link(wired: bool, up: bool, ip: Option<Ip>) -> Link<'static> {
        Link { wired, up, addr: ip.map(|a| (a, 24)), gateway: ip.map(|_| GW), routes: &[], static_routes: &[], l3: false }
    }

    fn pick(links: &[Link], src: Option<Ip>, dst: Ip) -> Option<(usize, Ip, Ip)> {
        route::choose(links.len(), |i| links[i], src, dst)
    }

    #[test]
    fn ethernet_wins_when_both_are_up() {
        let links = [link(false, true, Some(WLAN)), link(true, true, Some(ETH))];
        assert_eq!(pick(&links, None, OUT), Some((1, GW, ETH)));
        assert_eq!(pick(&links, None, GW), Some((1, GW, ETH)));
    }

    /// A tunnel that takes every address, and the road to its own far end beside it.
    #[test]
    fn a_tunnel_takes_what_its_routes_name() {
        const PEER: Ip = [203, 0, 113, 7];
        let all = [([0, 0, 0, 0], 0)];
        let road = [(PEER, 32, GW)];
        let eth = Link { static_routes: &road, ..link(true, true, Some(ETH)) };
        let wg = Link { wired: false, up: true, addr: Some(([10, 9, 9, 2], 32)), gateway: None, routes: &all, static_routes: &[], l3: true };
        assert_eq!(pick(&[eth, wg], None, OUT), Some((1, OUT, [10, 9, 9, 2])));
        assert_eq!(pick(&[eth, wg], None, PEER), Some((0, GW, ETH)));
        assert_eq!(pick(&[eth, wg], None, GW), Some((0, GW, ETH)));
        let down = Link { up: false, ..wg };
        assert_eq!(pick(&[eth, down], None, OUT), Some((0, GW, ETH)));
    }

    #[test]
    fn wifi_takes_over_when_the_cable_goes() {
        let links = [link(false, true, Some(WLAN)), link(true, false, None)];
        assert_eq!(pick(&links, None, OUT), Some((0, GW, WLAN)));
        let waiting = [link(false, true, Some(WLAN)), link(true, true, None)];
        assert_eq!(pick(&waiting, None, OUT), Some((0, GW, WLAN)));
    }

    #[test]
    fn replies_leave_by_the_address_they_came_to() {
        let links = [link(true, true, Some(ETH)), link(false, true, Some(WLAN))];
        assert_eq!(pick(&links, Some(WLAN), OUT), Some((1, GW, WLAN)));
        assert_eq!(pick(&links, Some(ETH), OUT), Some((0, GW, ETH)));
        assert_eq!(pick(&links, Some([10, 0, 0, 9]), OUT), None);
    }

    #[test]
    fn on_link_beats_a_gateway() {
        let mut other = link(false, true, Some([10, 0, 0, 5]));
        other.gateway = None;
        let links = [link(true, true, Some(ETH)), other];
        assert_eq!(pick(&links, None, [10, 0, 0, 7]), Some((1, [10, 0, 0, 7], [10, 0, 0, 5])));
        assert_eq!(pick(&links, None, [255; 4]), Some((0, [255; 4], ETH)));
    }

    #[test]
    fn order_is_wired_first_then_registration() {
        let wired = [false, true, false, true];
        let order: Vec<usize> = route::ranked(4, |i| wired[i]).collect();
        assert_eq!(order, vec![1, 3, 0, 2]);
    }
}
