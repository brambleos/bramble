use std::collections::VecDeque;

use crate::aes::{self, cmac};
use crate::att::{self, Discovery, Gatt};
use crate::bond::{self, Bond, Kind};
use crate::crypto::{self, Drbg};
use crate::hci::{self, Addr, Event, Framer};
use crate::hid::{self, Decoder, Report};
use crate::host::{Answer, Host, Note, Phase, Prompt};
use crate::l2cap::{self, Reassembly, Signal, Signalling};
use crate::p256;
use crate::smp::{self, Method, Out, Pairing};

fn h(s: &str) -> Vec<u8> {
    let s: String = s.chars().filter(|c| !c.is_whitespace()).collect();
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
}

fn a16(s: &str) -> [u8; 16] {
    h(s).try_into().unwrap()
}

fn a32(s: &str) -> [u8; 32] {
    h(s).try_into().unwrap()
}

fn a7(s: &str) -> [u8; 7] {
    h(s).try_into().unwrap()
}

const PKA_X: &str = "20b003d2 f297be2c 5e2c83a7 e9f9a5b9 eff49111 acf4fddb cc030148 0e359de6";
const PKB_X: &str = "55188b3d 32f6bb9a 900afcfb eed4e72a 59cb9ac2 f19d7cfb 6b4fdd49 f47fc5fd";
const N1: &str = "d5cb8454 d177733e ffffb2ec 712baeab";
const N2: &str = "a6e8e7cc 25a75f6e 216583f7 ff3dc4cf";
const DHKEY: &str = "ec0234a3 57c8ad05 341010a6 0a397d9b 99796b13 b4f866f1 868d34f3 73bfa698";
const A1: &str = "00561237 37bfce";
const A2: &str = "00a71370 2dcfc1";

#[test]
fn aes_fips197() {
    let out = aes::e(&a16("000102030405060708090a0b0c0d0e0f"), &a16("00112233445566778899aabbccddeeff"));
    assert_eq!(out, a16("69c4e0d86a7b0430d8cdb78070b4c55a"));
}

#[test]
fn cmac_rfc4493() {
    let k = a16("2b7e1516 28aed2a6 abf71588 09cf4f3c");
    let m = h("6bc1bee2 2e409f96 e93d7e11 7393172a ae2d8a57 1e03ac9c 9eb76fac 45af8e51 30c81c46 a35ce411 e5fbc119 1a0a52ef f69f2445 df4f9b17 ad2b417b e66c3710");
    assert_eq!(cmac(&k, &[]), a16("bb1d6929 e9593728 7fa37d12 9b756746"));
    assert_eq!(cmac(&k, &m[..16]), a16("070a16b4 6b4d4144 f79bdd9d d04a287c"));
    assert_eq!(cmac(&k, &m[..40]), a16("dfa66747 de9ae630 30ca3261 1497c827"));
    assert_eq!(cmac(&k, &m), a16("51f0bebf 7e3b9d92 fc497417 79363cfe"));
}

#[test]
fn f4_sample() {
    let out = crypto::f4(&a32(PKA_X), &a32(PKB_X), &a16(N1), 0);
    assert_eq!(out, a16("f2c916f1 07a9bd1c f1eda1be a974872d"));
}

#[test]
fn f5_sample() {
    let (mac, ltk) = crypto::f5(&a32(DHKEY), &a16(N1), &a16(N2), &a7(A1), &a7(A2));
    assert_eq!(mac, a16("2965f176 a1084a02 fd3f6a20 ce636e20"));
    assert_eq!(ltk, a16("69867911 69d7cd23 980522b5 94750a38"));
}

#[test]
fn f6_sample() {
    let out = crypto::f6(&a16("2965f176 a1084a02 fd3f6a20 ce636e20"), &a16(N1), &a16(N2), &a16("12a3343b b453bb54 08da42d2 0c2d0fc8"), &[0x01, 0x01, 0x02], &a7(A1), &a7(A2));
    assert_eq!(out, a16("e3c47398 9cd0e8c5 d26c0b09 da958f61"));
}

#[test]
fn g2_sample() {
    assert_eq!(crypto::g2(&a32(PKA_X), &a32(PKB_X), &a16(N1), &a16(N2)), 0x2f9ed5ba);
}

#[test]
fn cmac_h6_sample() {
    assert_eq!(aes::cmac(&a16("ec0234a3 57c8ad05 341010a6 0a397d9b"), b"lebr"), a16("2d9ae102 e76dc91c e8d3a9e2 80b16399"));
}

#[test]
fn ah_sample() {
    let irk = a16("ec0234a3 57c8ad05 341010a6 0a397d9b");
    assert_eq!(crypto::ah(&irk, &[0x70, 0x81, 0x94]), [0x0d, 0xfb, 0xaa]);
    assert!(crypto::resolves(&irk, &[0x70, 0x81, 0x94, 0x0d, 0xfb, 0xaa]));
    assert!(!crypto::resolves(&irk, &[0x70, 0x81, 0x94, 0x0d, 0xfb, 0xab]));
}

#[test]
fn c1_sample() {
    let mut preq = h("07071000000101");
    preq.reverse();
    let mut pres = h("05000800000302");
    pres.reverse();
    let mut ia = [0u8; 7];
    ia[0] = 1;
    ia[1..].copy_from_slice(&h("A1A2A3A4A5A6"));
    let mut ra = [0u8; 7];
    ra[1..].copy_from_slice(&h("B1B2B3B4B5B6"));
    let out = crypto::c1(&[0; 16], &a16("5783D521 56AD6F0E 6388274E C6702EE0"), &preq.try_into().unwrap(), &pres.try_into().unwrap(), &ia, &ra);
    assert_eq!(out, a16("1E1E3FEF 878988EA D2A74DC5 BEF13B86"));
}

#[test]
fn s1_sample() {
    let out = crypto::s1(&[0; 16], &a16("000F0E0D 0C0B0A09 11223344 55667788"), &a16("01020304 05060708 99AABBCC DDEEFF00"));
    assert_eq!(out, a16("9a1fe1f0 e8b0f49b 5b4216ae 796da062"));
}

#[test]
fn p256_debug_keys() {
    let ska = a32("3f49f6d4 a3c55f38 74c9b3e3 d2103f50 4aff607b eb40b799 5899b8a6 cd3c1abd");
    let skb = a32(PKB_X);
    let (x, y) = p256::public_key(&ska).unwrap();
    assert_eq!(x, a32(PKA_X));
    assert_eq!(y, a32("dc809c49 652aeb6d 63329abf 5a52155c 766345c2 8fed3024 741c8ed0 1589d28b"));
    let (bx, by) = p256::public_key(&skb).unwrap();
    assert_eq!(bx, a32("1ea1f0f0 1faf1d96 09592284 f19e4c00 47b58afd 8615a69f 559077b2 2faaa190"));
    assert_eq!(by, a32("4c55f33e 429dad37 7356703a 9ab85160 472d1130 e28e3676 5f89aff9 15b1214a"));
    assert_eq!(p256::shared_secret(&ska, &bx, &by).unwrap(), a32(DHKEY));
    assert_eq!(p256::shared_secret(&skb, &x, &y).unwrap(), a32(DHKEY));
}

#[test]
fn p256_second_set() {
    let ska = a32("06a51669 3c9aa31a 6084545d 0c5db641 b48572b9 7203ddff b7ac73f7 d0457663");
    let skb = a32("529aa067 0d72cd64 97502ed4 73502b03 7e8803b5 c60829a5 a3caa219 505530ba");
    let (ax, ay) = p256::public_key(&ska).unwrap();
    let (bx, by) = p256::public_key(&skb).unwrap();
    assert_eq!(ax, a32("2c31a47b 5779809e f44cb5ea af5c3e43 d5f8faad 4a8794cb 987e9b03 745c78dd"));
    assert_eq!(ay, a32("91951218 3898dfbe cd52e240 8e43871f d0211091 17bd3ed4 eaf84377 43715d4f"));
    assert_eq!(bx, a32("f465e43f f23d3f1b 9dc7dfc0 4da87581 84dbc966 204796ec cf0d6cf5 e16500cc"));
    assert_eq!(by, a32("0201d048 bcbbd899 eeefc424 164e33c2 01c2b010 ca6b4d43 a8a155ca d8ecb279"));
    let want = a32("ab85843a 2f6d883f 62e5684b 38e30733 5fe6e194 5ecd1960 4105c6f2 3221eb69");
    assert_eq!(p256::shared_secret(&ska, &bx, &by).unwrap(), want);
    assert_eq!(p256::shared_secret(&skb, &ax, &ay).unwrap(), want);
}

#[test]
fn p256_rejects_bad_points_and_scalars() {
    let ska = a32("3f49f6d4 a3c55f38 74c9b3e3 d2103f50 4aff607b eb40b799 5899b8a6 cd3c1abd");
    let (x, mut y) = p256::public_key(&ska).unwrap();
    assert!(p256::on_curve(&x, &y));
    y[31] ^= 1;
    assert!(!p256::on_curve(&x, &y));
    assert!(p256::shared_secret(&ska, &x, &y).is_none());
    assert!(p256::public_key(&[0; 32]).is_none());
    assert!(p256::public_key(&[0xFF; 32]).is_none());
}

#[test]
fn drbg_is_deterministic_and_moves() {
    let mut a = Drbg::new(b"seed");
    let mut b = Drbg::new(b"seed");
    let x = a.block();
    assert_eq!(x, b.block());
    assert_ne!(x, a.block());
    b.mix(b"more");
    assert_ne!(a.block(), b.block());
    assert!(a.below(1_000_000) < 1_000_000);
}

#[test]
fn addr_formats() {
    let a = Addr::parse("b8:27:eb:12:34:56").unwrap();
    assert_eq!(a.0, [0xB8, 0x27, 0xEB, 0x12, 0x34, 0x56]);
    assert_eq!(a.to_string(), "B8:27:EB:12:34:56");
    assert_eq!(a.wire(), [0x56, 0x34, 0x12, 0xEB, 0x27, 0xB8]);
    assert_eq!(Addr::from_wire(&a.wire()), Some(a));
    assert!(Addr::parse("b8:27:eb:12:34").is_none());
    assert!(Addr::parse("b8:27:eb:12:34:56:00").is_none());
    assert!(Addr::parse("zz:27:eb:12:34:56").is_none());
}

#[test]
fn hci_builds_packets() {
    assert_eq!(hci::command(hci::RESET, &[]), vec![0x01, 0x03, 0x0C, 0x00]);
    assert_eq!(hci::command(hci::WRITE_SCAN_ENABLE, &[2]), vec![0x01, 0x1A, 0x0C, 0x01, 0x02]);
    assert_eq!(hci::acl(0x0040, true, false, &[1, 2]), vec![0x02, 0x40, 0x20, 0x02, 0x00, 1, 2]);
    assert_eq!(hci::acl(0x0040, true, true, &[1]), vec![0x02, 0x40, 0x00, 0x01, 0x00, 1]);
    assert_eq!(hci::acl(0x0041, false, true, &[]), vec![0x02, 0x41, 0x10, 0x00, 0x00]);
    let m = u64::from_le_bytes(hci::event_mask());
    assert!(m & 1 << (0x3E - 1) != 0);
    assert!(m & 1 << (0x2F - 1) != 0);
    assert!(m & 1 << (0x0E - 1) == 0);
}

#[test]
fn hci_parses_events() {
    let e = h("0e 0a 01 09 10 00 56 34 12 eb 27 b8");
    match hci::parse_event(&e).unwrap() {
        Event::CommandComplete { op, ret } => {
            assert_eq!(op, hci::READ_BD_ADDR);
            assert_eq!(Addr::from_wire(&ret[1..]).unwrap().to_string(), "B8:27:EB:12:34:56");
        }
        e => panic!("{e:?}"),
    }
    assert_eq!(hci::parse_event(&h("0f 04 0c 01 05 04")), Some(Event::CommandStatus { op: hci::CREATE_CONNECTION, status: 0x0C }));
    assert_eq!(hci::parse_event(&h("13 05 01 40 00 03 00")), Some(Event::Completed(vec![(0x40, 3)])));
    assert_eq!(hci::parse_event(&h("0e 0a 01")), None);
    let conn = h("03 0b 00 40 00 06 05 04 03 02 01 01 00");
    assert_eq!(hci::parse_event(&conn), Some(Event::Connected { status: 0, handle: 0x40, addr: Addr([1, 2, 3, 4, 5, 6]), encrypted: false }));
    let le = h("3e 13 01 00 41 00 00 01 66 55 44 33 22 c1 18 00 00 00 c8 00 00");
    assert_eq!(hci::parse_event(&le), Some(Event::LeConnected { status: 0, handle: 0x41, central: true, random: true, addr: Addr([0xC1, 0x22, 0x33, 0x44, 0x55, 0x66]), interval: 0x18 }));
    assert_eq!(hci::parse_event(&h("31 06 06 05 04 03 02 01")), Some(Event::IoRequest(Addr([1, 2, 3, 4, 5, 6]))));
    assert_eq!(hci::parse_event(&h("3b 0a 06 05 04 03 02 01 40 e2 01 00")), Some(Event::PasskeyNotify { addr: Addr([1, 2, 3, 4, 5, 6]), value: 123456 }));
}

#[test]
fn hci_parses_inquiry_results() {
    let mut eir = h("2f 00 01 06 05 04 03 02 01 01 00 40 25 00 00 00 c5");
    eir.extend_from_slice(&h("05 09 4b 65 79 73 00"));
    eir[1] = (eir.len() - 2) as u8;
    match hci::parse_event(&eir).unwrap() {
        Event::Inquiry(f) => {
            assert_eq!(f.len(), 1);
            assert_eq!(f[0].addr, Addr([1, 2, 3, 4, 5, 6]));
            assert_eq!(f[0].class, 0x002540);
            assert_eq!(f[0].rssi, Some(-59));
            assert_eq!(f[0].mode, 1);
            assert_eq!(f[0].name.as_deref(), Some("Keys"));
            assert_eq!(Kind::from_class(f[0].class), Kind::Keyboard);
        }
        e => panic!("{e:?}"),
    }
    let rssi = h("22 1d 02 06 05 04 03 02 01 16 15 14 13 12 11 01 02 00 00 40 25 00 80 25 00 00 00 00 00 c0 c1");
    match hci::parse_event(&rssi).unwrap() {
        Event::Inquiry(f) => {
            assert_eq!(f.len(), 2);
            assert_eq!(f[1].addr, Addr([0x11, 0x12, 0x13, 0x14, 0x15, 0x16]));
            assert_eq!((f[0].mode, f[1].mode), (1, 2));
            assert_eq!(f[1].class, 0x002580);
            assert_eq!(Kind::from_class(f[1].class), Kind::Mouse);
            assert_eq!(f[1].rssi, Some(-63));
        }
        e => panic!("{e:?}"),
    }
    let plain = h("02 0f 01 06 05 04 03 02 01 02 00 00 c0 25 00 00 00");
    match hci::parse_event(&plain).unwrap() {
        Event::Inquiry(f) => {
            assert_eq!(f[0].class, 0x0025C0);
            assert_eq!(Kind::from_class(f[0].class), Kind::Combo);
            assert_eq!(f[0].mode, 2);
        }
        e => panic!("{e:?}"),
    }
}

#[test]
fn hci_parses_adverts() {
    let data = h("02 01 06 03 03 12 18 03 19 c1 03 07 09 4d 79 20 4b 62 64");
    let mut ev = h("3e 00 02 01 00 01 66 55 44 33 22 c1");
    ev.push(data.len() as u8);
    ev.extend_from_slice(&data);
    ev.push(0xB0);
    ev[1] = (ev.len() - 2) as u8;
    match hci::parse_event(&ev).unwrap() {
        Event::LeAdverts(a) => {
            assert_eq!(a.len(), 1);
            assert!(a[0].random);
            assert_eq!(a[0].rssi, -80);
            assert_eq!(hci::ad_name(&a[0].data).as_deref(), Some("My Kbd"));
            assert!(hci::ad_has_uuid16(&a[0].data, 0x1812));
            assert_eq!(hci::ad_appearance(&a[0].data), Some(0x03C1));
        }
        e => panic!("{e:?}"),
    }
    assert_eq!(hci::ad_name(&h("02 01 06 00 05 09 41")), None);
}

#[test]
fn framer_splits_and_resyncs() {
    let mut f = Framer::default();
    let mut out = Vec::new();
    let stream = h("00 ff 04 0e 04 01 03 0c 00 02 40 20 02 00 aa bb 04 05");
    for b in &stream {
        f.push(&[*b], &mut out);
    }
    assert_eq!(out, vec![h("04 0e 04 01 03 0c 00"), h("02 40 20 02 00 aa bb")]);
    assert_eq!(f.dropped, 2);
    assert!(!f.idle());
    f.push(&h("00 00 00 00 00"), &mut out);
    assert_eq!(out.len(), 3);
    assert!(f.idle());
}

#[test]
fn hcd_patches_parse() {
    for (file, records) in [(&include_bytes!("../../../boot/firmware/BCM43430A1.hcd")[..], 121), (&include_bytes!("../../../boot/firmware/BCM4345C0.hcd")[..], 323)] {
        let r = hci::patch_records(file).unwrap();
        assert_eq!(r.len(), records);
        assert!(r[..records - 1].iter().all(|(op, _)| *op == 0xFC4C));
        assert_eq!(r[records - 1].0, hci::BCM_LAUNCH_RAM);
    }
    assert!(hci::patch_records(&[0x4c, 0xfc, 0x05, 1, 2]).is_none());
    assert!(hci::patch_records(&[0x03, 0x0c, 0x00]).is_none());
    assert!(hci::patch_records(&[]).is_none());
}

#[test]
fn l2cap_frames_and_reassembles() {
    let pdu = l2cap::frame(0x0040, &[1, 2, 3, 4, 5]);
    assert_eq!(pdu, vec![5, 0, 0x40, 0, 1, 2, 3, 4, 5]);
    assert_eq!(l2cap::unframe(&pdu), Some((0x0040, &[1u8, 2, 3, 4, 5][..])));
    let parts = l2cap::fragments(&pdu, 4);
    assert_eq!(parts.len(), 3);
    let mut r = Reassembly::default();
    let mut got = None;
    for (i, p) in parts.iter().enumerate() {
        let packet = hci::acl(0x41, i == 0, false, p);
        assert!(got.is_none());
        got = r.push(&packet[1..]);
    }
    assert_eq!(got, Some((0x41, pdu.clone())));
    assert_eq!(r.push(&hci::acl(0x41, false, false, &[1, 2])[1..]), None);
}

#[test]
fn l2cap_outgoing_channel_opens() {
    let mut s = Signalling::default();
    let Signal::Send(0x40, req) = s.open(0x40, l2cap::PSM_HID_CONTROL) else { panic!() };
    let c = &l2cap::commands(&req)[0];
    assert_eq!(c.code, l2cap::CONNECTION_REQUEST);
    let local = l2cap::u16_at(c.data, 2);
    assert_eq!(l2cap::u16_at(c.data, 0), l2cap::PSM_HID_CONTROL);
    let rsp = l2cap::command(l2cap::CONNECTION_RESPONSE, c.id, &l2cap::words(&[0x0070, local, 0, 0]));
    let out = s.on_signal(0x40, &rsp, |_| true);
    let Signal::Send(_, cfg) = &out[0] else { panic!() };
    let cfg = &l2cap::commands(cfg)[0];
    assert_eq!(cfg.code, l2cap::CONFIGURE_REQUEST);
    assert_eq!(l2cap::u16_at(cfg.data, 0), 0x0070);
    let mut both = l2cap::command(l2cap::CONFIGURE_RESPONSE, cfg.id, &l2cap::words(&[local, 0, 0]));
    both.extend(l2cap::command(l2cap::CONFIGURE_REQUEST, 9, &[local as u8, (local >> 8) as u8, 0, 0, 1, 2, 0x30, 0]));
    let out = s.on_signal(0x40, &both, |_| true);
    assert!(matches!(&out[0], Signal::Send(_, r) if l2cap::commands(r)[0].code == l2cap::CONFIGURE_RESPONSE && l2cap::u16_at(l2cap::commands(r)[0].data, 0) == 0x0070));
    assert_eq!(out[1], Signal::Opened(0x40, l2cap::PSM_HID_CONTROL));
    assert!(s.is_open(0x40, l2cap::PSM_HID_CONTROL));
    assert_eq!(s.find(0x40, l2cap::PSM_HID_CONTROL).unwrap().mtu, 48);
}

#[test]
fn l2cap_incoming_and_refusals() {
    let mut s = Signalling::default();
    let req = l2cap::command(l2cap::CONNECTION_REQUEST, 3, &l2cap::words(&[0x0001, 0x0050]));
    let out = s.on_signal(0x40, &req, |psm| psm == l2cap::PSM_HID_INTERRUPT);
    let Signal::Send(_, r) = &out[0] else { panic!() };
    let r = &l2cap::commands(r)[0];
    assert_eq!((r.code, r.id, l2cap::u16_at(r.data, 4)), (l2cap::CONNECTION_RESPONSE, 3, l2cap::RESULT_NO_PSM));
    let req = l2cap::command(l2cap::CONNECTION_REQUEST, 4, &l2cap::words(&[l2cap::PSM_HID_INTERRUPT, 0x0051]));
    let out = s.on_signal(0x40, &req, |psm| psm == l2cap::PSM_HID_INTERRUPT);
    assert_eq!(out.len(), 2);
    let ch = s.find(0x40, l2cap::PSM_HID_INTERRUPT).unwrap().clone();
    assert_eq!(ch.remote, 0x0051);
    let info = l2cap::command(l2cap::INFORMATION_REQUEST, 5, &l2cap::words(&[2]));
    let out = s.on_signal(0x40, &info, |_| false);
    let Signal::Send(_, r) = &out[0] else { panic!() };
    assert_eq!(l2cap::commands(r)[0].data, &[2, 0, 0, 0, 0, 0, 0, 0]);
    let disc = l2cap::command(l2cap::DISCONNECTION_REQUEST, 6, &l2cap::words(&[ch.local, 0x0051]));
    let out = s.on_signal(0x40, &disc, |_| false);
    assert_eq!(out[1], Signal::Closed(0x40, l2cap::PSM_HID_INTERRUPT));
    assert!(s.find(0x40, l2cap::PSM_HID_INTERRUPT).is_none());
    let upd = l2cap::command(l2cap::PARAMETER_UPDATE_REQUEST, 7, &l2cap::words(&[6, 12, 0, 200]));
    let out = s.on_le_signal(0x41, &upd);
    assert_eq!(out[1], Signal::ParamUpdate(0x41, [6, 12, 0, 200]));
    let bad = l2cap::command(l2cap::PARAMETER_UPDATE_REQUEST, 8, &l2cap::words(&[12, 6, 0, 200]));
    let out = s.on_le_signal(0x41, &bad);
    assert_eq!(out.len(), 1);
}

const KEYBOARD_MOUSE: &str = "05010906a101850105071 9e029e715002501750195088102950175088101950675081500256505071900296581 00c0 05010902a1018502 0901a1000509190129031500250195037501810295017505810105010930093109381581257f750895038106c0c0";

fn report_map() -> Vec<u8> {
    h(KEYBOARD_MOUSE)
}

#[test]
fn hid_parses_keyboard_and_mouse() {
    let d = Decoder::new(&report_map());
    let k = d.keyboard.unwrap();
    assert_eq!(k.id, 1);
    assert_eq!(k.mods, Some(0));
    assert_eq!(k.array, Some((16, 8, 6, 0)));
    assert_eq!(d.mouse.unwrap().id, 2);
    assert_eq!(d.decode(&[1, 0x02, 0, 0x04, 0x05, 0, 0, 0, 0]), Some(Report::Keys([0x02, 0, 0x04, 0x05, 0, 0, 0, 0])));
    assert_eq!(d.decode_with_id(2, &[0x01, 0xFF, 0x02, 0x01]), Some(Report::Mouse(1, -1, 2, 1)));
    assert_eq!(d.decode(&[3, 1, 2]), None);
}

#[test]
fn hid_parses_bitmap_keyboard() {
    let desc = h("05010906a101 05071 9e029e7 15002501 75019508 8102 05071900 2977 75019578 8102 c0");
    let k = hid::parse_keyboard(&desc).unwrap();
    assert_eq!((k.id, k.mods, k.bitmap), (0, Some(0), Some((8, 0, 0x78))));
    let mut r = [0u8; 16];
    r[0] = 0x01;
    r[1] = 1 << 4;
    r[2] = 1 << 3;
    assert_eq!(k.read(&r), Some([0x01, 0, 0x04, 0x0B, 0, 0, 0, 0]));
    assert!(hid::parse_keyboard(&h("05010902a10109010501c0")).is_none());
}

#[test]
fn hid_boot_reports_and_changes() {
    assert_eq!(hid::boot(&[0xA1, 1, 2, 0, 4, 0, 0, 0, 0, 0]), Some(Report::Keys([2, 0, 4, 0, 0, 0, 0, 0])));
    assert_eq!(hid::boot(&[0xA1, 2, 1, 0xFE, 3]), Some(Report::Mouse(1, -2, 3, 0)));
    assert_eq!(hid::boot(&[0xA1, 2, 1, 0xFE, 3, 0xFF]), Some(Report::Mouse(1, -2, 3, -1)));
    assert_eq!(hid::boot(&[0xA2, 1, 0, 0, 0]), None);
    assert_eq!(hid::key_changes(&[0, 0, 4, 5, 0, 0, 0, 0], &[0, 0, 5, 6, 0, 0, 0, 0]), vec![(4, false), (6, true)]);
    assert!(hid::key_changes(&[0; 8], &[0, 0, 1, 1, 1, 1, 1, 1]).is_empty());
}

#[test]
fn bonds_round_trip() {
    let b = Bond { addr: Addr([1, 2, 3, 4, 5, 6]), le: true, random: true, kind: Kind::Combo, key: [7; 16], key_type: 3, ediv: 0x1234, rand: 0xDEADBEEF, irk: Some([9; 16]), name: "Desk\tKeys".into(), owner: 501 };
    let line = b.line();
    let back = Bond::parse(&line, 501).unwrap();
    assert_eq!(back.name, "DeskKeys");
    assert_eq!(Bond { name: "Desk\tKeys".into(), ..back.clone() }, b);
    let b = Bond { name: "DeskKeys".into(), ..b };
    let c = Bond { le: false, random: false, irk: None, name: String::new(), kind: Kind::Mouse, ..b.clone() };
    let all = bond::parse_all(&bond::render(&[b.clone(), c.clone()]), 501);
    assert_eq!(all, vec![b, c]);
    assert!(Bond::parse("junk", 0).is_none());
    assert!(Bond::parse("01:02:03:04:05:06\tle\tpublic\tmouse\tzz\t0\t0\t0\t-\tx", 0).is_none());
}

#[test]
fn smp_method_table() {
    use smp::*;
    assert_eq!(method(true, true, IO_KEYBOARD_DISPLAY, IO_NONE), Method::JustWorks);
    assert_eq!(method(true, true, IO_KEYBOARD_DISPLAY, IO_KEYBOARD_ONLY), Method::Display);
    assert_eq!(method(true, true, IO_KEYBOARD_DISPLAY, IO_DISPLAY_ONLY), Method::Enter);
    assert_eq!(method(true, true, IO_KEYBOARD_DISPLAY, IO_DISPLAY_YES_NO), Method::Compare);
    assert_eq!(method(false, true, IO_KEYBOARD_DISPLAY, IO_DISPLAY_YES_NO), Method::Enter);
    assert_eq!(method(true, true, IO_KEYBOARD_DISPLAY, IO_KEYBOARD_DISPLAY), Method::Compare);
    assert_eq!(method(false, true, IO_KEYBOARD_DISPLAY, IO_KEYBOARD_DISPLAY), Method::Display);
    assert_eq!(method(true, false, IO_KEYBOARD_DISPLAY, IO_KEYBOARD_ONLY), Method::JustWorks);
}

struct Responder {
    io: u8,
    auth: u8,
    dist: u8,
    legacy_ltk: [u8; 16],
    preq: [u8; 7],
    pres: [u8; 7],
    a: [u8; 7],
    b: [u8; 7],
    sk: [u8; 32],
    pk: ([u8; 32], [u8; 32]),
    peer_x: [u8; 32],
    dh: [u8; 32],
    na: [u8; 16],
    nb: [u8; 16],
    peer_confirm: [u8; 16],
    passkey: u32,
    round: u8,
    mackey: [u8; 16],
    ltk: [u8; 16],
    rng: Drbg,
    irk: [u8; 16],
    identity: [u8; 7],
}

fn wire(b: &[u8]) -> Vec<u8> {
    b.iter().rev().copied().collect()
}

fn val<const N: usize>(pdu: &[u8], at: usize) -> [u8; N] {
    smp::reversed(&pdu[at..at + N].try_into().unwrap())
}

impl Responder {
    fn new(io: u8, auth: u8, a: [u8; 7], b: [u8; 7]) -> Responder {
        let sk = a32("529aa067 0d72cd64 97502ed4 73502b03 7e8803b5 c60829a5 a3caa219 505530ba");
        Responder {
            io,
            auth,
            dist: smp::KEY_ENC | smp::KEY_ID,
            legacy_ltk: [0x5A; 16],
            preq: [0; 7],
            pres: [0; 7],
            a,
            b,
            sk,
            pk: p256::public_key(&sk).unwrap(),
            peer_x: [0; 32],
            dh: [0; 32],
            na: [0; 16],
            nb: [0; 16],
            peer_confirm: [0; 16],
            passkey: 0,
            round: 0,
            mackey: [0; 16],
            ltk: [0; 16],
            rng: Drbg::new(b"responder"),
            irk: [0x11; 16],
            identity: [0x01, 0xC0, 0xFF, 0xEE, 0x00, 0x00, 0x01],
        }
    }

    fn sc(&self) -> bool {
        self.preq[3] & self.pres[3] & smp::AUTH_SC != 0
    }

    fn method(&self) -> Method {
        smp::method(self.sc(), (self.preq[3] | self.pres[3]) & smp::AUTH_MITM != 0, self.preq[1], self.pres[1])
    }

    fn bit(&self) -> u8 {
        0x80 | (self.passkey >> self.round & 1) as u8
    }

    fn tk(&self) -> [u8; 16] {
        let mut tk = [0u8; 16];
        tk[12..].copy_from_slice(&self.passkey.to_be_bytes());
        tk
    }

    fn confirm(&mut self) -> Vec<u8> {
        self.nb = self.rng.block();
        let c = if self.sc() {
            let z = if matches!(self.method(), Method::Display | Method::Enter) { self.bit() } else { 0 };
            crypto::f4(&self.pk.0, &self.peer_x, &self.nb, z)
        } else {
            crypto::c1(&self.tk(), &self.nb, &self.preq, &self.pres, &self.a, &self.b)
        };
        let mut p = vec![smp::PAIRING_CONFIRM];
        p.extend(wire(&c));
        p
    }

    fn keys(&self) -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        if !self.sc() && self.dist & smp::KEY_ENC != 0 {
            let mut p = vec![smp::ENCRYPTION_INFORMATION];
            p.extend(wire(&self.legacy_ltk));
            out.push(p);
            let mut p = vec![smp::CENTRAL_IDENTIFICATION, 0x34, 0x12];
            p.extend(0x0102030405060708u64.to_le_bytes());
            out.push(p);
        }
        if self.dist & smp::KEY_ID != 0 {
            let mut p = vec![smp::IDENTITY_INFORMATION];
            p.extend(wire(&self.irk));
            out.push(p);
            let mut p = vec![smp::IDENTITY_ADDRESS, self.identity[0]];
            p.extend(wire(&self.identity[1..]));
            out.push(p);
        }
        out
    }

    fn on(&mut self, pdu: &[u8]) -> Vec<Vec<u8>> {
        match pdu[0] {
            smp::PAIRING_REQUEST => {
                self.preq = pdu.try_into().unwrap();
                self.pres = [smp::PAIRING_RESPONSE, self.io, 0, self.auth, 16, 0, self.dist];
                self.dist &= pdu[6];
                vec![self.pres.to_vec()]
            }
            smp::PUBLIC_KEY => {
                self.peer_x = val(pdu, 1);
                let y: [u8; 32] = val(pdu, 33);
                self.dh = p256::shared_secret(&self.sk, &self.peer_x, &y).unwrap();
                let mut p = vec![smp::PUBLIC_KEY];
                p.extend(wire(&self.pk.0));
                p.extend(wire(&self.pk.1));
                let mut out = vec![p];
                if matches!(self.method(), Method::JustWorks | Method::Compare) {
                    out.push(self.confirm());
                }
                out
            }
            smp::PAIRING_CONFIRM => {
                self.peer_confirm = val(pdu, 1);
                vec![self.confirm()]
            }
            smp::PAIRING_RANDOM => {
                self.na = val(pdu, 1);
                if !self.sc() {
                    assert_eq!(crypto::c1(&self.tk(), &self.na, &self.preq, &self.pres, &self.a, &self.b), self.peer_confirm);
                    let mut p = vec![smp::PAIRING_RANDOM];
                    p.extend(wire(&self.nb));
                    return vec![p];
                }
                if matches!(self.method(), Method::Display | Method::Enter) {
                    assert_eq!(crypto::f4(&self.peer_x, &self.pk.0, &self.na, self.bit()), self.peer_confirm);
                    self.round += 1;
                }
                let mut p = vec![smp::PAIRING_RANDOM];
                p.extend(wire(&self.nb));
                vec![p]
            }
            smp::DHKEY_CHECK => {
                let (mac, ltk) = crypto::f5(&self.dh, &self.na, &self.nb, &self.a, &self.b);
                self.mackey = mac;
                self.ltk = ltk;
                let r = self.tk();
                let ea = crypto::f6(&mac, &self.na, &self.nb, &r, &[self.preq[3], self.preq[2], self.preq[1]], &self.a, &self.b);
                assert_eq!(val::<16>(pdu, 1), ea);
                let eb = crypto::f6(&mac, &self.nb, &self.na, &r, &[self.pres[3], self.pres[2], self.pres[1]], &self.b, &self.a);
                let mut p = vec![smp::DHKEY_CHECK];
                p.extend(wire(&eb));
                vec![p]
            }
            _ => Vec::new(),
        }
    }
}

fn run_pairing(r: &mut Responder, p: &mut Pairing, rng: &mut Drbg, first: Vec<u8>) -> Vec<Out> {
    let mut to_responder = VecDeque::from([first]);
    let mut outs = Vec::new();
    while let Some(pdu) = to_responder.pop_front() {
        for reply in r.on(&pdu) {
            for o in p.on_pdu(&reply, rng) {
                match o {
                    Out::Send(x) => to_responder.push_back(x),
                    Out::Ask(smp::Ask::Show(v)) => {
                        r.passkey = v;
                        outs.push(Out::Ask(smp::Ask::Show(v)));
                    }
                    o => outs.push(o),
                }
            }
        }
    }
    outs
}

fn addrs() -> ([u8; 7], [u8; 7]) {
    ([0, 0xB8, 0x27, 0xEB, 0x00, 0x00, 0x01], [1, 0xC1, 0x22, 0x33, 0x44, 0x55, 0x66])
}

#[test]
fn smp_secure_connections_just_works() {
    let (a, b) = addrs();
    let mut rng = Drbg::new(b"initiator");
    let (mut p, req) = Pairing::start(a, b, &mut rng);
    let mut r = Responder::new(smp::IO_NONE, smp::AUTH_BOND | smp::AUTH_SC, a, b);
    let outs = run_pairing(&mut r, &mut p, &mut rng, req);
    assert_eq!(p.method(), Method::JustWorks);
    assert!(p.secure());
    let ltk = r.ltk;
    assert_eq!(outs, vec![Out::Encrypt(ltk, 0, 0)]);
    let mut done = p.encrypted();
    for k in r.keys() {
        done.extend(p.on_pdu(&k, &mut rng));
    }
    let [Out::Done(keys)] = &done[..] else { panic!("{done:?}") };
    assert_eq!(keys.ltk, ltk);
    assert_eq!(keys.irk, Some([0x11; 16]));
    assert_eq!(keys.identity, Some(r.identity));
    assert!(keys.secure && !keys.authenticated);
    assert!(p.finished());
}

#[test]
fn smp_secure_connections_passkey() {
    let (a, b) = addrs();
    let mut rng = Drbg::new(b"initiator2");
    let (mut p, req) = Pairing::start(a, b, &mut rng);
    let mut r = Responder::new(smp::IO_KEYBOARD_ONLY, smp::AUTH_BOND | smp::AUTH_MITM | smp::AUTH_SC, a, b);
    r.dist = smp::KEY_ENC;
    let outs = run_pairing(&mut r, &mut p, &mut rng, req);
    assert_eq!(p.method(), Method::Display);
    assert_eq!(r.round, 20);
    assert!(matches!(outs[0], Out::Ask(smp::Ask::Show(v)) if v < 1_000_000));
    assert_eq!(outs[1], Out::Encrypt(r.ltk, 0, 0));
    let [Out::Done(keys)] = &p.encrypted()[..] else { panic!() };
    assert!(keys.authenticated);
    assert_eq!(keys.identity, None);
}

#[test]
fn smp_secure_connections_wrong_passkey_fails() {
    let (a, b) = addrs();
    let mut rng = Drbg::new(b"initiator3");
    let (mut p, req) = Pairing::start(a, b, &mut rng);
    let mut r = Responder::new(smp::IO_DISPLAY_ONLY, smp::AUTH_BOND | smp::AUTH_MITM | smp::AUTH_SC, a, b);
    let pres = r.on(&req).remove(0);
    let out = p.on_pdu(&pres, &mut rng);
    let [Out::Send(pk)] = &out[..] else { panic!() };
    let out: Vec<Out> = r.on(pk).iter().flat_map(|x| p.on_pdu(x, &mut rng)).collect();
    assert_eq!(out, vec![Out::Ask(smp::Ask::Enter)]);
    r.passkey = 123456;
    let out = p.passkey(Some(654321), &mut rng);
    let Out::Send(c) = &out[0] else { panic!() };
    let reply = r.on(c).remove(0);
    let Out::Send(na) = &p.on_pdu(&reply, &mut rng)[0] else { panic!() };
    let na = na.clone();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| r.on(&na)));
    assert!(result.is_err());
}

#[test]
fn smp_secure_connections_numeric_comparison() {
    let (a, b) = addrs();
    let mut rng = Drbg::new(b"initiator4");
    let (mut p, req) = Pairing::start(a, b, &mut rng);
    let mut r = Responder::new(smp::IO_DISPLAY_YES_NO, smp::AUTH_BOND | smp::AUTH_MITM | smp::AUTH_SC, a, b);
    let outs = run_pairing(&mut r, &mut p, &mut rng, req);
    let [Out::Ask(smp::Ask::Compare(v))] = outs[..] else { panic!("{outs:?}") };
    assert_eq!(v, crypto::g2(&r.peer_x, &r.pk.0, &r.na, &r.nb) % 1_000_000);
    let out = p.compare(true);
    let Out::Send(check) = &out[0] else { panic!() };
    let reply = r.on(check).remove(0);
    assert_eq!(p.on_pdu(&reply, &mut rng), vec![Out::Encrypt(r.ltk, 0, 0)]);
}

#[test]
fn smp_legacy_just_works() {
    let (a, b) = addrs();
    let mut rng = Drbg::new(b"initiator5");
    let (mut p, req) = Pairing::start(a, b, &mut rng);
    let mut r = Responder::new(smp::IO_NONE, smp::AUTH_BOND, a, b);
    let outs = run_pairing(&mut r, &mut p, &mut rng, req);
    assert!(!p.secure());
    let stk = crypto::s1(&[0; 16], &r.nb, &r.na);
    assert_eq!(outs, vec![Out::Encrypt(stk, 0, 0)]);
    let mut done = p.encrypted();
    for k in r.keys() {
        done.extend(p.on_pdu(&k, &mut rng));
    }
    let [Out::Done(keys)] = &done[..] else { panic!("{done:?}") };
    assert_eq!((keys.ltk, keys.ediv, keys.rand), ([0x5A; 16], 0x1234, 0x0102030405060708));
    assert_eq!(keys.irk, Some([0x11; 16]));
}

#[test]
fn smp_rejects_bad_confirm_and_small_keys() {
    let (a, b) = addrs();
    let mut rng = Drbg::new(b"initiator6");
    let (mut p, _) = Pairing::start(a, b, &mut rng);
    let out = p.on_pdu(&[smp::PAIRING_RESPONSE, smp::IO_NONE, 0, smp::AUTH_BOND, 6, 0, 0], &mut rng);
    assert_eq!(out, vec![Out::Send(vec![smp::PAIRING_FAILED, smp::FAIL_KEY_SIZE]), Out::Failed(smp::FAIL_KEY_SIZE)]);
    let (mut p, _) = Pairing::start(a, b, &mut rng);
    p.on_pdu(&[smp::PAIRING_RESPONSE, smp::IO_NONE, 0, smp::AUTH_BOND, 16, 0, 0], &mut rng);
    let mut c = vec![smp::PAIRING_CONFIRM];
    c.extend([0u8; 16]);
    p.on_pdu(&c, &mut rng);
    let mut rnd = vec![smp::PAIRING_RANDOM];
    rnd.extend([1u8; 16]);
    assert_eq!(p.on_pdu(&rnd, &mut rng).last(), Some(&Out::Failed(smp::FAIL_CONFIRM)));
    assert!(p.finished());
    assert_eq!(smp::mask(&[0xFF; 16], 7), {
        let mut k = [0u8; 16];
        k[9..].fill(0xFF);
        k
    });
}

struct Server {
    mtu: u16,
    attrs: Vec<(u16, u16, Vec<u8>)>,
    writes: Vec<(u16, Vec<u8>)>,
}

impl Server {
    fn hid() -> Server {
        let mut attrs = vec![
            (1, 0x2800, vec![0x00, 0x18]),
            (2, 0x2803, vec![0x02, 3, 0, 0x00, 0x2A]),
            (3, 0x2A00, b"Kb".to_vec()),
            (4, 0x2800, vec![0x12, 0x18]),
            (5, 0x2803, vec![0x02, 6, 0, 0x4B, 0x2A]),
            (6, 0x2A4B, report_map()),
            (7, 0x2803, vec![0x12, 8, 0, 0x4D, 0x2A]),
            (8, 0x2A4D, vec![0; 8]),
            (9, 0x2902, vec![0, 0]),
            (10, 0x2908, vec![1, 1]),
            (11, 0x2803, vec![0x12, 12, 0, 0x4D, 0x2A]),
            (12, 0x2A4D, vec![0; 4]),
            (13, 0x2902, vec![0, 0]),
            (14, 0x2908, vec![2, 1]),
            (15, 0x2803, vec![0x0A, 16, 0, 0x4D, 0x2A]),
            (16, 0x2A4D, vec![0]),
            (17, 0x2908, vec![1, 2]),
            (18, 0x2803, vec![0x1A, 19, 0, 0x4D, 0x2A]),
            (19, 0x2A4D, vec![0]),
            (20, 0x2902, vec![0, 0]),
            (21, 0x2908, vec![3, 3]),
        ];
        let mut uuid128 = vec![0x0F; 16];
        uuid128.insert(0, 0);
        attrs.push((22, 0x2800, uuid128[1..].to_vec()));
        Server { mtu: 23, attrs, writes: Vec::new() }
    }

    fn end_of(&self, i: usize) -> u16 {
        self.attrs[i + 1..].iter().find(|a| a.1 == 0x2800).map_or(0xFFFF, |a| a.0 - 1)
    }

    fn on(&mut self, pdu: &[u8]) -> Vec<u8> {
        let u = |at: usize| l2cap::u16_at(pdu, at);
        let err = |op: u8, handle: u16, code: u8| att::error(op, handle, code);
        let room = self.mtu as usize - 2;
        match pdu[0] {
            att::EXCHANGE_MTU_REQUEST => vec![att::EXCHANGE_MTU_RESPONSE, self.mtu as u8, 0],
            att::READ_BY_GROUP_TYPE_REQUEST => {
                let (start, end) = (u(1), u(3));
                let mut out = Vec::new();
                let mut size = 0;
                for (i, a) in self.attrs.iter().enumerate() {
                    if a.1 != 0x2800 || a.0 < start || a.0 > end {
                        continue;
                    }
                    let rec_size = 4 + a.2.len();
                    if size != 0 && (rec_size != size || out.len() + rec_size > room) {
                        break;
                    }
                    size = rec_size;
                    out.extend(a.0.to_le_bytes());
                    out.extend(self.end_of(i).to_le_bytes());
                    out.extend(&a.2);
                }
                if out.is_empty() {
                    return err(pdu[0], start, att::ERR_NOT_FOUND);
                }
                let mut p = vec![att::READ_BY_GROUP_TYPE_RESPONSE, size as u8];
                p.extend(out);
                p
            }
            att::READ_BY_TYPE_REQUEST => {
                let (start, end, kind) = (u(1), u(3), u(5));
                let mut out = Vec::new();
                for a in &self.attrs {
                    if a.1 != kind || a.0 < start || a.0 > end || out.len() + 7 > room {
                        continue;
                    }
                    out.extend(a.0.to_le_bytes());
                    out.extend(&a.2);
                }
                if out.is_empty() {
                    return err(pdu[0], start, att::ERR_NOT_FOUND);
                }
                let mut p = vec![att::READ_BY_TYPE_RESPONSE, 7];
                p.extend(out);
                p
            }
            att::READ_REQUEST | att::READ_BLOB_REQUEST => {
                let handle = u(1);
                let offset = if pdu[0] == att::READ_BLOB_REQUEST { u(3) as usize } else { 0 };
                let Some(a) = self.attrs.iter().find(|a| a.0 == handle) else { return err(pdu[0], handle, 0x01) };
                let mut p = vec![pdu[0] + 1];
                p.extend(a.2.iter().skip(offset).take(self.mtu as usize - 1));
                p
            }
            att::FIND_INFORMATION_REQUEST => {
                let (start, end) = (u(1), u(3));
                let mut p = vec![att::FIND_INFORMATION_RESPONSE, 1];
                for a in self.attrs.iter().filter(|a| a.0 >= start && a.0 <= end).take(room / 4) {
                    p.extend(a.0.to_le_bytes());
                    p.extend(a.1.to_le_bytes());
                }
                if p.len() == 2 {
                    return err(pdu[0], start, att::ERR_NOT_FOUND);
                }
                p
            }
            att::WRITE_REQUEST => {
                self.writes.push((u(1), pdu[3..].to_vec()));
                vec![att::WRITE_RESPONSE]
            }
            op => err(op, 0, att::ERR_NOT_SUPPORTED),
        }
    }
}

#[test]
fn gatt_discovers_hid_service() {
    let mut server = Server::hid();
    let mut d = Discovery::new();
    let mut g = d.start();
    let mut steps = 0;
    let service = loop {
        steps += 1;
        assert!(steps < 100);
        match g {
            Gatt::Send(pdu) => g = d.on_pdu(&server.on(&pdu)),
            Gatt::Ready(s) => break s,
            other => panic!("{other:?}"),
        }
    };
    assert!(d.done());
    assert_eq!(service.report_map, report_map());
    assert_eq!(service.inputs, vec![att::Input { handle: 8, id: 1 }, att::Input { handle: 12, id: 2 }]);
    assert_eq!(server.writes, vec![(9, vec![1, 0]), (13, vec![1, 0])]);
}

#[test]
fn gatt_reports_missing_service() {
    let mut server = Server::hid();
    server.attrs.retain(|a| a.0 < 4);
    let mut d = Discovery::new();
    let mut g = d.start();
    for _ in 0..10 {
        match g {
            Gatt::Send(pdu) => g = d.on_pdu(&server.on(&pdu)),
            _ => break,
        }
    }
    assert_eq!(g, Gatt::Failed("no HID service", 0));
}

#[test]
fn att_server_replies() {
    assert_eq!(att::server_reply(&[att::EXCHANGE_MTU_REQUEST, 23, 0]), Some(vec![att::EXCHANGE_MTU_RESPONSE, 247, 0]));
    assert_eq!(att::server_reply(&[att::READ_BY_GROUP_TYPE_REQUEST, 1, 0, 0xFF, 0xFF, 0, 0x28]), Some(att::error(att::READ_BY_GROUP_TYPE_REQUEST, 1, att::ERR_NOT_FOUND)));
    assert_eq!(att::server_reply(&[att::HANDLE_VALUE_NOTIFICATION, 8, 0, 1]), None);
    assert_eq!(att::server_reply(&[att::WRITE_COMMAND, 8, 0, 1]), None);
    assert_eq!(att::uuid16(&[0xFB, 0x34, 0x9B, 0x5F, 0x80, 0x00, 0x00, 0x80, 0x00, 0x10, 0x00, 0x00, 0x12, 0x18, 0x00, 0x00]), Some(0x1812));
    assert_eq!(att::notification(&[att::HANDLE_VALUE_NOTIFICATION, 8, 0, 1, 2]), Some((8, &[1u8, 2][..])));
}

const BDADDR: [u8; 6] = [0xB8, 0x27, 0xEB, 0x00, 0x00, 0x01];

fn ev(code: u8, params: &[u8]) -> Vec<u8> {
    let mut p = vec![hci::EVENT, code, params.len() as u8];
    p.extend_from_slice(params);
    p
}

fn cat(parts: &[&[u8]]) -> Vec<u8> {
    parts.concat()
}

struct Sim {
    host: Host,
    now: u64,
    silent: bool,
    inbox: VecDeque<Vec<u8>>,
    cmds: Vec<(u16, Vec<u8>)>,
    acl: Vec<(u16, u16, Vec<u8>)>,
    reasm: Reassembly,
    notes: Vec<Note>,
    responder: Option<Responder>,
    server: Option<Server>,
    le_handle: u16,
}

const STATUS_COMMANDS: [u16; 10] = [
    hci::INQUIRY,
    hci::CREATE_CONNECTION,
    hci::DISCONNECT,
    hci::AUTHENTICATION_REQUESTED,
    hci::SET_ENCRYPTION,
    hci::REMOTE_NAME_REQUEST,
    hci::ACCEPT_CONNECTION,
    hci::LE_CREATE_CONNECTION,
    hci::LE_START_ENCRYPTION,
    hci::LE_CONNECTION_UPDATE,
];

impl Sim {
    fn new(patch: Option<Vec<u8>>) -> Sim {
        Sim {
            host: Host::new(b"test seed", patch),
            now: 1_000_000,
            silent: false,
            inbox: VecDeque::new(),
            cmds: Vec::new(),
            acl: Vec::new(),
            reasm: Reassembly::default(),
            notes: Vec::new(),
            responder: None,
            server: None,
            le_handle: 0x41,
        }
    }

    fn ready() -> Sim {
        let mut s = Sim::new(None);
        s.host.start(s.now, 0);
        s.step();
        assert_eq!(s.host.phase(), Phase::Ready);
        s.cmds.clear();
        s.notes.clear();
        s
    }

    fn reply(&mut self, op: u16, params: &[u8]) {
        if self.silent {
            return;
        }
        let o = op.to_le_bytes();
        if STATUS_COMMANDS.contains(&op) {
            self.inbox.push_back(ev(hci::EV_COMMAND_STATUS, &[0, 1, o[0], o[1]]));
            return;
        }
        let ret: Vec<u8> = match op {
            hci::READ_BD_ADDR => cat(&[&[0], &Addr(BDADDR).wire()]),
            hci::READ_BUFFER_SIZE => vec![0, 0xFD, 0x03, 0x40, 0x04, 0x00, 0x01, 0x00],
            hci::LE_READ_BUFFER_SIZE => vec![0, 27, 0, 4],
            hci::READ_LOCAL_VERSION => vec![0, 6, 0, 0, 6, 0x0F, 0, 0x34, 0x12],
            hci::READ_LOCAL_NAME => {
                let mut n = vec![0u8; 249];
                n[1..11].copy_from_slice(b"BCM43430A1");
                n
            }
            _ => vec![0],
        };
        let _ = params;
        self.inbox.push_back(ev(hci::EV_COMMAND_COMPLETE, &cat(&[&[1, o[0], o[1]], &ret])));
    }

    fn take(&mut self, packet: Vec<u8>) {
        match packet[0] {
            hci::COMMAND => {
                let op = u16::from_le_bytes([packet[1], packet[2]]);
                let params = packet[4..].to_vec();
                assert_eq!(packet[3] as usize, params.len());
                self.reply(op, &params);
                self.cmds.push((op, params));
            }
            hci::ACL => {
                let handle = u16::from_le_bytes([packet[1], packet[2]]) & 0x0FFF;
                let h = handle.to_le_bytes();
                self.inbox.push_back(ev(hci::EV_COMPLETED_PACKETS, &[1, h[0], h[1], 1, 0]));
                if let Some((handle, pdu)) = self.reasm.push(&packet[1..]) {
                    let (cid, payload) = l2cap::unframe(&pdu).unwrap();
                    self.route(handle, cid, payload.to_vec());
                    self.acl.push((handle, cid, payload.to_vec()));
                }
            }
            _ => panic!("bad packet type"),
        }
    }

    fn route(&mut self, handle: u16, cid: u16, payload: Vec<u8>) {
        if handle != self.le_handle {
            return;
        }
        let mut replies = Vec::new();
        if cid == l2cap::CID_SMP
            && let Some(r) = &mut self.responder
        {
            if let Some(Prompt::Type(_, v)) = self.host.prompt() {
                r.passkey = v.parse().unwrap();
            }
            for x in r.on(&payload) {
                replies.push((l2cap::CID_SMP, x));
            }
        }
        if cid == l2cap::CID_ATT
            && let Some(s) = &mut self.server
        {
            replies.push((l2cap::CID_ATT, s.on(&payload)));
        }
        for (cid, x) in replies {
            self.inbox.push_back(cat(&[&[hci::ACL], &hci::acl(handle, true, true, &l2cap::frame(cid, &x))[1..]]));
        }
    }

    fn step(&mut self) {
        for _ in 0..10_000 {
            self.host.poll(self.now);
            let tx = self.host.take_tx();
            self.notes.extend(self.host.take_notes());
            if tx.is_empty() && self.inbox.is_empty() {
                return;
            }
            for p in tx {
                self.take(p);
            }
            while let Some(p) = self.inbox.pop_front() {
                self.host.received(&p, self.now);
                self.notes.extend(self.host.take_notes());
            }
        }
        panic!("the simulation did not settle");
    }

    fn feed(&mut self, packet: Vec<u8>) {
        self.inbox.push_back(packet);
        self.step();
    }

    fn event(&mut self, code: u8, params: &[u8]) {
        self.feed(ev(code, params));
    }

    fn advance(&mut self, us: u64) {
        self.now += us;
        self.step();
    }

    fn ops(&self) -> Vec<u16> {
        self.cmds.iter().map(|c| c.0).collect()
    }

    fn sent(&self, op: u16) -> Option<&Vec<u8>> {
        self.cmds.iter().rev().find(|c| c.0 == op).map(|c| &c.1)
    }

    fn signal_to_host(&mut self, handle: u16, data: Vec<u8>) {
        self.feed(cat(&[&[hci::ACL], &hci::acl(handle, true, false, &l2cap::frame(l2cap::CID_SIGNALLING, &data))[1..]]));
    }

    fn last_signal(&self) -> (u8, u8, Vec<u8>) {
        let (_, _, p) = self.acl.iter().rev().find(|a| a.1 == l2cap::CID_SIGNALLING).unwrap();
        let c = &l2cap::commands(p)[0];
        (c.code, c.id, c.data.to_vec())
    }
}

#[test]
fn host_starts_without_patch() {
    let mut s = Sim::new(None);
    s.host.start(s.now, 0);
    s.step();
    assert_eq!(s.host.phase(), Phase::Ready);
    assert_eq!(s.host.addr, Addr(BDADDR));
    assert_eq!(s.host.firmware, "BCM43430A1");
    assert_eq!(s.host.version, (6, 0x000F, 0x1234));
    assert!(s.notes.contains(&Note::Ready));
    let ops = s.ops();
    assert_eq!(ops[0], hci::RESET);
    for op in [hci::SET_EVENT_MASK, hci::WRITE_SIMPLE_PAIRING_MODE, hci::WRITE_LE_HOST_SUPPORT, hci::WRITE_LOCAL_NAME, hci::WRITE_CLASS_OF_DEVICE] {
        assert!(ops.contains(&op), "{op:#x}");
    }
    assert_eq!(s.sent(hci::WRITE_SCAN_ENABLE), Some(&vec![0x02]));
    assert_eq!(&s.sent(hci::WRITE_LOCAL_NAME).unwrap()[..8], b"Bramble\0");
    assert!(!ops.contains(&hci::BCM_DOWNLOAD_MINIDRIVER));
}

#[test]
fn host_uploads_patch_then_resets() {
    let patch = cat(&[&[0x4C, 0xFC, 0x05, 0, 0, 0x21, 0, 0xAA], &[0x4C, 0xFC, 0x05, 4, 0, 0x21, 0, 0xBB], &[0x4E, 0xFC, 0x04, 0xFF, 0xFF, 0xFF, 0xFF]]);
    let mut s = Sim::new(Some(patch));
    s.host.start(s.now, 0);
    s.step();
    assert_eq!(s.host.phase(), Phase::Patching);
    assert_eq!(s.ops(), vec![hci::RESET, hci::BCM_DOWNLOAD_MINIDRIVER]);
    s.advance(60_000);
    assert_eq!(s.ops()[2..], [0xFC4C, 0xFC4C, hci::BCM_LAUNCH_RAM]);
    assert_eq!(s.cmds[3].1, vec![4, 0, 0x21, 0, 0xBB]);
    s.advance(100_000);
    assert_eq!(s.ops().len(), 5);
    s.advance(200_000);
    assert_eq!(s.ops()[5], hci::RESET);
    assert_eq!(s.host.phase(), Phase::Ready);
    assert!(s.notes.iter().any(|n| matches!(n, Note::Log(l) if l.contains("uploading firmware patch"))));
}

#[test]
fn host_reports_no_controller() {
    let mut s = Sim::new(Some(include_bytes!("../../../boot/firmware/BCM43430A1.hcd").to_vec()));
    s.silent = true;
    s.host.start(s.now, 0);
    s.step();
    assert_eq!(s.host.next_wake(), Some(s.now + 300_000));
    s.advance(300_000);
    assert!(!s.notes.contains(&Note::NoController));
    s.advance(300_000);
    assert_eq!(s.ops(), vec![hci::RESET, hci::RESET]);
    assert!(s.notes.contains(&Note::NoController));
    assert_eq!(s.host.phase(), Phase::Absent);
    assert_eq!(s.host.next_wake(), None);
    assert!(s.host.discover(s.now).is_err());
    assert!(s.host.connect(Addr([1; 6]), 0, s.now).is_err());
}

const KB: Addr = Addr([0x00, 0x1F, 0x20, 0x11, 0x22, 0x33]);

fn found_keyboard(s: &mut Sim) {
    s.host.discover(s.now).unwrap();
    s.step();
    assert!(s.sent(hci::INQUIRY).is_some());
    let mut p = cat(&[&[1], &KB.wire(), &[1, 0, 0x40, 0x25, 0x00, 0, 0, 0xC5]]);
    p.extend_from_slice(&[5, 0x09, b'K', b'e', b'y', b's']);
    p.resize(255, 0);
    s.event(hci::EV_EXTENDED_INQUIRY, &p);
}

fn open_classic_hid(s: &mut Sim, handle: u16) -> (u16, u16) {
    let mut remotes = Vec::new();
    for (psm, dcid) in [(l2cap::PSM_HID_CONTROL, 0x0070u16), (l2cap::PSM_HID_INTERRUPT, 0x0071)] {
        let (code, id, data) = s.last_signal();
        assert_eq!(code, l2cap::CONNECTION_REQUEST);
        assert_eq!(l2cap::u16_at(&data, 0), psm);
        let local = l2cap::u16_at(&data, 2);
        s.signal_to_host(handle, l2cap::command(l2cap::CONNECTION_RESPONSE, id, &l2cap::words(&[dcid, local, 0, 0])));
        let (code, id, data) = s.last_signal();
        assert_eq!((code, l2cap::u16_at(&data, 0)), (l2cap::CONFIGURE_REQUEST, dcid));
        s.signal_to_host(handle, l2cap::command(l2cap::CONFIGURE_RESPONSE, id, &l2cap::words(&[local, 0, 0])));
        s.signal_to_host(handle, l2cap::command(l2cap::CONFIGURE_REQUEST, 0x20, &l2cap::words(&[local, 0])));
        remotes.push(local);
    }
    (remotes[0], remotes[1])
}

#[test]
fn host_pairs_classic_keyboard() {
    let mut s = Sim::ready();
    found_keyboard(&mut s);
    let v = s.host.views(501);
    assert_eq!(v.len(), 1);
    assert_eq!((v[0].name.as_str(), v[0].kind, v[0].paired, v[0].rssi), ("Keys", Kind::Keyboard, false, Some(-59)));
    s.host.connect(KB, 501, s.now).unwrap();
    s.step();
    assert!(s.ops().contains(&hci::INQUIRY_CANCEL));
    let cc = s.sent(hci::CREATE_CONNECTION).unwrap();
    assert_eq!(cc[..6], KB.wire());
    assert_eq!(cc[8], 1);
    assert!(s.host.views(501)[0].busy);
    s.event(hci::EV_CONNECTION_COMPLETE, &cat(&[&[0, 0x40, 0x00], &KB.wire(), &[1, 0]]));
    assert_eq!(s.sent(hci::AUTHENTICATION_REQUESTED), Some(&vec![0x40, 0]));
    s.event(hci::EV_LINK_KEY_REQUEST, &KB.wire());
    assert_eq!(s.sent(hci::LINK_KEY_NEGATIVE), Some(&KB.wire().to_vec()));
    s.event(hci::EV_IO_CAPABILITY_REQUEST, &KB.wire());
    assert_eq!(s.sent(hci::IO_CAPABILITY_REPLY).unwrap()[6..], [0x01, 0x00, 0x05]);
    s.event(hci::EV_IO_CAPABILITY_RESPONSE, &cat(&[&KB.wire(), &[0x02, 0, 0x04]]));
    s.event(hci::EV_USER_PASSKEY_NOTIFICATION, &cat(&[&KB.wire(), &42u32.to_le_bytes()]));
    assert_eq!(s.host.prompt(), Some(&Prompt::Type(KB, "000042".into())));
    s.event(hci::EV_SIMPLE_PAIRING_COMPLETE, &cat(&[&[0], &KB.wire()]));
    s.event(hci::EV_LINK_KEY_NOTIFICATION, &cat(&[&KB.wire(), &[0xA5; 16], &[5]]));
    let saved = s.notes.iter().find_map(|n| if let Note::Saved(b) = n { Some(b.clone()) } else { None }).unwrap();
    assert_eq!((saved.addr, saved.owner, saved.kind, saved.key, saved.key_type, saved.name.as_str(), saved.le), (KB, 501, Kind::Keyboard, [0xA5; 16], 5, "Keys", false));
    s.event(hci::EV_AUTH_COMPLETE, &[0, 0x40, 0]);
    assert_eq!(s.host.prompt(), None);
    assert_eq!(s.sent(hci::SET_ENCRYPTION), Some(&vec![0x40, 0, 1]));
    s.event(hci::EV_ENCRYPTION_CHANGE, &[0, 0x40, 0, 1]);
    let (control, interrupt) = open_classic_hid(&mut s, 0x40);
    let set = s.acl.iter().rev().find(|a| a.1 == 0x0070).unwrap();
    assert_eq!(set.2, vec![hid::SET_PROTOCOL_BOOT]);
    let v = s.host.views(501);
    assert!(v[0].paired && v[0].connected && !v[0].busy);
    assert!(s.host.views(502).is_empty());
    let _ = control;
    s.notes.clear();
    s.feed(cat(&[&[hci::ACL], &hci::acl(0x40, true, false, &l2cap::frame(interrupt, &[0xA1, 1, 0x02, 0, 0x04, 0, 0, 0, 0, 0]))[1..]]));
    s.feed(cat(&[&[hci::ACL], &hci::acl(0x40, true, false, &l2cap::frame(interrupt, &[0xA1, 1, 0, 0, 0, 0, 0, 0, 0, 0]))[1..]]));
    s.feed(cat(&[&[hci::ACL], &hci::acl(0x40, true, false, &l2cap::frame(interrupt, &[0xA1, 2, 1, 5, 0xFB]))[1..]]));
    assert_eq!(s.notes, vec![Note::Modifiers(2), Note::Key(4, true, 2), Note::Modifiers(0), Note::Key(4, false, 0), Note::Mouse(1, 5, -5, 0)]);
    s.feed(cat(&[&[hci::ACL], &hci::acl(0x40, true, false, &l2cap::frame(interrupt, &[0xA1, 1, 0, 0, 0x05, 0, 0, 0, 0, 0]))[1..]]));
    s.notes.clear();
    s.event(hci::EV_DISCONNECTION_COMPLETE, &[0, 0x40, 0, 0x13]);
    assert!(s.notes.contains(&Note::Release));
    assert!(!s.host.views(501)[0].connected);
}

#[test]
fn host_legacy_pin_for_keyboard_and_mouse() {
    let mut s = Sim::ready();
    found_keyboard(&mut s);
    s.host.connect(KB, 501, s.now).unwrap();
    s.step();
    s.event(hci::EV_CONNECTION_COMPLETE, &cat(&[&[0, 0x40, 0x00], &KB.wire(), &[1, 0]]));
    s.event(hci::EV_PIN_REQUEST, &KB.wire());
    let Some(Prompt::Type(_, pin)) = s.host.prompt().cloned() else { panic!() };
    let reply = s.sent(hci::PIN_CODE_REPLY).unwrap();
    assert_eq!(reply[6] as usize, 4);
    assert_eq!(&reply[7..11], pin.as_bytes());
    s.event(hci::EV_PIN_REQUEST, &Addr([9; 6]).wire());
    assert_eq!(s.sent(hci::PIN_CODE_NEGATIVE), Some(&Addr([9; 6]).wire().to_vec()));
}

#[test]
fn host_reconnects_bonded_classic_device() {
    let mut s = Sim::ready();
    s.host.add_bond(Bond { addr: KB, le: false, random: false, kind: Kind::Keyboard, key: [0xA5; 16], key_type: 5, ediv: 0, rand: 0, irk: None, name: "Keys".into(), owner: 501 });
    s.event(hci::EV_CONNECTION_REQUEST, &cat(&[&KB.wire(), &[0x40, 0x25, 0x00, 1]]));
    assert_eq!(s.sent(hci::ACCEPT_CONNECTION), Some(&cat(&[&KB.wire(), &[1]])));
    s.event(hci::EV_CONNECTION_REQUEST, &cat(&[&Addr([9; 6]).wire(), &[0x40, 0x25, 0x00, 1]]));
    assert_eq!(s.sent(hci::REJECT_CONNECTION), Some(&cat(&[&Addr([9; 6]).wire(), &[0x0F]])));
    s.event(hci::EV_CONNECTION_COMPLETE, &cat(&[&[0, 0x42, 0x00], &KB.wire(), &[1, 0]]));
    s.event(hci::EV_LINK_KEY_REQUEST, &KB.wire());
    assert_eq!(s.sent(hci::LINK_KEY_REPLY), Some(&cat(&[&KB.wire(), &[0xA5; 16]])));
    s.event(hci::EV_IO_CAPABILITY_REQUEST, &KB.wire());
    assert_eq!(s.sent(hci::IO_CAPABILITY_NEGATIVE), Some(&cat(&[&KB.wire(), &[0x18]])));
    s.event(hci::EV_AUTH_COMPLETE, &[0, 0x42, 0]);
    s.event(hci::EV_ENCRYPTION_CHANGE, &[0, 0x42, 0, 1]);
    assert!(!s.acl.iter().any(|a| a.1 == l2cap::CID_SIGNALLING));
    for (id, psm, scid) in [(1u8, l2cap::PSM_HID_CONTROL, 0x0080u16), (2, l2cap::PSM_HID_INTERRUPT, 0x0081)] {
        s.signal_to_host(0x42, l2cap::command(l2cap::CONNECTION_REQUEST, id, &l2cap::words(&[psm, scid])));
        let (code, _, data) = s.last_signal();
        assert_eq!(code, l2cap::CONFIGURE_REQUEST);
        assert_eq!(l2cap::u16_at(&data, 0), scid);
        let local = s.acl.iter().rev().filter(|a| a.1 == l2cap::CID_SIGNALLING).nth(1).map(|a| l2cap::u16_at(l2cap::commands(&a.2)[0].data, 0)).unwrap();
        s.signal_to_host(0x42, l2cap::command(l2cap::CONFIGURE_RESPONSE, 7, &l2cap::words(&[local, 0, 0])));
        s.signal_to_host(0x42, l2cap::command(l2cap::CONFIGURE_REQUEST, 8, &l2cap::words(&[local, 0])));
    }
    assert_eq!(s.acl.iter().rev().find(|a| a.1 == 0x0080).map(|a| a.2.clone()), Some(vec![hid::SET_PROTOCOL_BOOT]));
    assert!(s.host.views(501)[0].connected);
    s.host.forget(KB, 501).unwrap();
    s.step();
    assert!(s.notes.contains(&Note::Removed(KB, 501)));
    assert_eq!(s.acl.iter().rev().find(|a| a.1 == 0x0080).map(|a| a.2.clone()), Some(vec![hid::CONTROL_UNPLUG]));
    assert_eq!(s.sent(hci::DISCONNECT), Some(&vec![0x42, 0, 0x13]));
    assert!(s.host.views(501).iter().all(|v| !v.paired));
}

#[test]
fn host_stale_link_key_drops_bond() {
    let mut s = Sim::ready();
    s.host.add_bond(Bond { addr: KB, le: false, random: false, kind: Kind::Keyboard, key: [0xA5; 16], key_type: 5, ediv: 0, rand: 0, irk: None, name: "Keys".into(), owner: 501 });
    s.event(hci::EV_CONNECTION_COMPLETE, &cat(&[&[0, 0x42, 0x00], &KB.wire(), &[1, 0]]));
    s.event(hci::EV_AUTH_COMPLETE, &[0x06, 0x42, 0]);
    assert!(s.notes.contains(&Note::Removed(KB, 501)));
    assert!(s.host.message().is_some_and(|m| m.1.contains("pair it again")));
    assert_eq!(s.sent(hci::DISCONNECT), Some(&vec![0x42, 0, 0x05]));
}

const LE: Addr = Addr([0xC1, 0x22, 0x33, 0x44, 0x55, 0x66]);

fn advert(addr: Addr, kind: u8, data: &[u8]) -> Vec<u8> {
    cat(&[&[hci::LE_ADVERTISING_REPORT, 1, kind, 1], &addr.wire(), &[data.len() as u8], data, &[0xC0]])
}

fn le_pair(s: &mut Sim, io: u8, auth: u8) {
    s.host.discover(s.now).unwrap();
    s.step();
    s.advance(10_000);
    assert_eq!(s.sent(hci::LE_SET_SCAN_ENABLE), Some(&vec![1, 1]));
    s.event(hci::EV_LE_META, &advert(LE, 0, &h("02 01 06 03 03 12 18 03 19 c1 03 07 09 4d 79 20 4b 62 64")));
    let v = s.host.views(501);
    assert_eq!((v[0].name.as_str(), v[0].kind, v[0].le), ("My Kbd", Kind::Keyboard, true));
    s.host.connect(LE, 501, s.now).unwrap();
    s.step();
    assert_eq!(s.sent(hci::LE_SET_SCAN_ENABLE), Some(&vec![0, 0]));
    let cc = s.sent(hci::LE_CREATE_CONNECTION).unwrap().clone();
    assert_eq!(cc.len(), 25);
    assert_eq!((cc[5], &cc[6..12]), (1, &LE.wire()[..]));
    let mut a = [0u8; 7];
    a[1..].copy_from_slice(&BDADDR);
    let mut b = [1u8; 7];
    b[1..].copy_from_slice(&LE.0);
    s.responder = Some(Responder::new(io, auth, a, b));
    s.server = Some(Server::hid());
    s.event(hci::EV_LE_META, &cat(&[&[hci::LE_CONNECTION_COMPLETE, 0, 0x41, 0x00, 0, 1], &LE.wire(), &[0x0C, 0, 0, 0, 0xC8, 0, 0]]));
    let enc = s.sent(hci::LE_START_ENCRYPTION).unwrap().clone();
    let r = s.responder.as_ref().unwrap();
    let ltk = if r.sc() { r.ltk } else { crypto::s1(&r.tk(), &r.nb, &r.na) };
    assert_eq!(enc[..2], [0x41, 0]);
    assert_eq!(enc[2..12], [0; 10]);
    assert_eq!(enc[12..], wire(&ltk)[..]);
    s.event(hci::EV_ENCRYPTION_CHANGE, &[0, 0x41, 0, 1]);
    let keys = s.responder.as_ref().unwrap().keys();
    for k in keys {
        s.feed(cat(&[&[hci::ACL], &hci::acl(0x41, true, true, &l2cap::frame(l2cap::CID_SMP, &k))[1..]]));
    }
}

#[test]
fn host_pairs_le_keyboard_with_secure_connections() {
    let mut s = Sim::ready();
    le_pair(&mut s, smp::IO_NONE, smp::AUTH_BOND | smp::AUTH_SC);
    let id = Addr([0xC0, 0xFF, 0xEE, 0x00, 0x00, 0x01]);
    let saved = s.notes.iter().find_map(|n| if let Note::Saved(b) = n { Some(b.clone()) } else { None }).unwrap();
    assert_eq!((saved.addr, saved.le, saved.random, saved.irk, saved.owner, saved.kind), (id, true, true, Some([0x11; 16]), 501, Kind::Keyboard));
    assert_eq!(saved.key, s.responder.as_ref().unwrap().ltk);
    assert_eq!(saved.key_type, 2);
    let v = s.host.views(501);
    assert_eq!(v.len(), 1);
    assert!(v[0].paired && v[0].connected, "{v:?}");
    assert_eq!(s.server.as_ref().unwrap().writes.len(), 2);
    s.notes.clear();
    let notify = cat(&[&[att::HANDLE_VALUE_NOTIFICATION, 8, 0], &[0x01, 0, 0x1E, 0, 0, 0, 0, 0]]);
    s.feed(cat(&[&[hci::ACL], &hci::acl(0x41, true, true, &l2cap::frame(l2cap::CID_ATT, &notify))[1..]]));
    let mouse = [att::HANDLE_VALUE_NOTIFICATION, 12, 0, 0x02, 0x03, 0xFD, 0x00];
    s.feed(cat(&[&[hci::ACL], &hci::acl(0x41, true, true, &l2cap::frame(l2cap::CID_ATT, &mouse))[1..]]));
    assert_eq!(s.notes, vec![Note::Modifiers(1), Note::Key(0x1E, true, 1), Note::Mouse(2, 3, -3, 0)]);
    s.event(hci::EV_DISCONNECTION_COMPLETE, &[0, 0x41, 0, 0x13]);
    assert!(s.notes.contains(&Note::Release));
}

#[test]
fn host_pairs_le_keyboard_with_passkey() {
    let mut s = Sim::ready();
    le_pair(&mut s, smp::IO_KEYBOARD_ONLY, smp::AUTH_BOND | smp::AUTH_MITM | smp::AUTH_SC);
    assert_eq!(s.responder.as_ref().unwrap().round, 20);
    let saved = s.notes.iter().find_map(|n| if let Note::Saved(b) = n { Some(b.clone()) } else { None }).unwrap();
    assert_eq!(saved.key_type, 3);
    assert!(s.host.views(501)[0].connected);
    assert_eq!(s.host.prompt(), None);
}

#[test]
fn host_pairs_le_mouse_with_legacy_pairing() {
    let mut s = Sim::ready();
    le_pair(&mut s, smp::IO_NONE, smp::AUTH_BOND);
    let saved = s.notes.iter().find_map(|n| if let Note::Saved(b) = n { Some(b.clone()) } else { None }).unwrap();
    assert_eq!((saved.key, saved.ediv, saved.rand), ([0x5A; 16], 0x1234, 0x0102030405060708));
    assert!(s.host.views(501)[0].connected);
}

#[test]
fn host_numeric_comparison_needs_an_answer() {
    let mut s = Sim::ready();
    s.host.discover(s.now).unwrap();
    s.advance(10_000);
    s.event(hci::EV_LE_META, &advert(LE, 0, &h("05 09 4d 79 20 4b")));
    s.host.connect(LE, 501, s.now).unwrap();
    s.step();
    let mut a = [0u8; 7];
    a[1..].copy_from_slice(&BDADDR);
    let mut b = [1u8; 7];
    b[1..].copy_from_slice(&LE.0);
    s.responder = Some(Responder::new(smp::IO_DISPLAY_YES_NO, smp::AUTH_BOND | smp::AUTH_MITM | smp::AUTH_SC, a, b));
    s.server = Some(Server::hid());
    s.event(hci::EV_LE_META, &cat(&[&[hci::LE_CONNECTION_COMPLETE, 0, 0x41, 0x00, 0, 1], &LE.wire(), &[0x0C, 0, 0, 0, 0xC8, 0, 0]]));
    let Some(Prompt::Compare(addr, v)) = s.host.prompt().cloned() else { panic!("{:?}", s.host.prompt()) };
    assert_eq!(addr, LE);
    let r = s.responder.as_ref().unwrap();
    assert_eq!(v, crypto::g2(&r.peer_x, &r.pk.0, &r.na, &r.nb) % 1_000_000);
    assert!(s.sent(hci::LE_START_ENCRYPTION).is_none());
    s.host.answer(Answer::Confirm(true)).unwrap();
    s.step();
    assert!(s.sent(hci::LE_START_ENCRYPTION).is_some());
    assert!(s.host.answer(Answer::Confirm(true)).is_err());
}

#[test]
fn host_reconnects_bonded_le_device_by_irk() {
    let mut s = Sim::ready();
    let irk = [0x11; 16];
    s.host.add_bond(Bond { addr: Addr([0xC0, 0xFF, 0xEE, 0, 0, 1]), le: true, random: true, kind: Kind::Mouse, key: [0x77; 16], key_type: 2, ediv: 0, rand: 0, irk: Some(irk), name: "Mouse".into(), owner: 501 });
    s.advance(10_000);
    assert_eq!(s.sent(hci::LE_SET_SCAN_ENABLE), Some(&vec![1, 1]));
    let hash = crypto::ah(&irk, &[0x52, 0x34, 0x56]);
    let rpa = Addr([0x52, 0x34, 0x56, hash[0], hash[1], hash[2]]);
    s.event(hci::EV_LE_META, &advert(Addr([0x40, 1, 2, 3, 4, 5]), 0, &[]));
    assert!(s.sent(hci::LE_CREATE_CONNECTION).is_none());
    s.event(hci::EV_LE_META, &advert(rpa, 0, &[]));
    assert_eq!(s.sent(hci::LE_CREATE_CONNECTION).unwrap()[6..12], rpa.wire());
    s.event(hci::EV_LE_META, &cat(&[&[hci::LE_CONNECTION_COMPLETE, 0, 0x43, 0x00, 0, 1], &rpa.wire(), &[0x0C, 0, 0, 0, 0xC8, 0, 0]]));
    assert_eq!(s.sent(hci::LE_START_ENCRYPTION).unwrap()[12..], [0x77; 16]);
    s.server = Some(Server::hid());
    s.le_handle = 0x43;
    s.event(hci::EV_ENCRYPTION_CHANGE, &[0, 0x43, 0, 1]);
    assert!(s.host.views(501)[0].connected);
    assert!(s.notes.iter().any(|n| matches!(n, Note::Log(l) if l.contains("connected"))));
}

#[test]
fn host_power_off_disconnects_and_times_out_attempts() {
    let mut s = Sim::ready();
    found_keyboard(&mut s);
    s.host.connect(KB, 501, s.now).unwrap();
    s.step();
    assert!(s.host.connect(Addr([5; 6]), 501, s.now).is_err());
    s.advance(61_000_000);
    assert!(s.host.message().is_some_and(|m| m.0 == KB));
    assert!(!s.host.views(501)[0].busy);
    s.event(hci::EV_CONNECTION_COMPLETE, &cat(&[&[0, 0x40, 0x00], &KB.wire(), &[1, 0]]));
    s.host.set_power(false);
    s.step();
    assert_eq!(s.sent(hci::DISCONNECT), Some(&vec![0x40, 0, 0x15]));
    assert_eq!(s.sent(hci::WRITE_SCAN_ENABLE), Some(&vec![0]));
    assert!(s.host.discover(s.now).is_err());
    s.host.set_power(true);
    s.step();
    assert_eq!(s.sent(hci::WRITE_SCAN_ENABLE), Some(&vec![2]));
}

#[test]
fn host_names_classic_devices_after_inquiry() {
    let mut s = Sim::ready();
    s.host.discover(s.now).unwrap();
    s.step();
    s.event(hci::EV_INQUIRY_RESULT_RSSI, &cat(&[&[1], &KB.wire(), &[1, 0, 0x80, 0x25, 0x00, 0, 0, 0xC0]]));
    assert!(s.host.views(501)[0].name.is_empty());
    s.event(hci::EV_INQUIRY_COMPLETE, &[0]);
    let req = s.sent(hci::REMOTE_NAME_REQUEST).unwrap();
    assert_eq!(req[..6], KB.wire());
    let mut name = cat(&[&[0], &KB.wire(), b"Mouse"]);
    name.resize(255, 0);
    s.event(hci::EV_REMOTE_NAME, &name);
    assert_eq!(s.host.views(501)[0].name, "Mouse");
    assert_eq!(s.host.views(501)[0].kind, Kind::Mouse);
}

#[test]
fn host_credits_limit_acl_packets() {
    let mut s = Sim::ready();
    s.host.add_bond(Bond { addr: KB, le: false, random: false, kind: Kind::Keyboard, key: [1; 16], key_type: 5, ediv: 0, rand: 0, irk: None, name: String::new(), owner: 0 });
    s.event(hci::EV_CONNECTION_COMPLETE, &cat(&[&[0, 0x40, 0x00], &KB.wire(), &[1, 0]]));
    s.silent = true;
    for i in 0..6u8 {
        let mut p = l2cap::command(l2cap::ECHO_REQUEST, i + 1, &[i]);
        p = l2cap::frame(l2cap::CID_SIGNALLING, &p);
        s.host.received(&cat(&[&[hci::ACL], &hci::acl(0x40, true, false, &p)[1..]]), s.now);
    }
    s.host.poll(s.now);
    let sent = s.host.take_tx().iter().filter(|p| p[0] == hci::ACL).count();
    assert_eq!(sent, 4);
    s.host.received(&ev(hci::EV_COMPLETED_PACKETS, &[1, 0x40, 0, 2, 0]), s.now);
    let sent = s.host.take_tx().iter().filter(|p| p[0] == hci::ACL).count();
    assert_eq!(sent, 2);
}
