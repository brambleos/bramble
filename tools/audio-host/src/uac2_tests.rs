use crate::uac::{self, ClockKind, Pace, Rates};

fn finish(mut c: Vec<u8>) -> Vec<u8> {
    let n = c.len() as u16;
    c[2..4].copy_from_slice(&n.to_le_bytes());
    c
}

fn as_alt(c: &mut Vec<u8>, alt: u8, subslot: u8, bits: u8, mps: u16, sync: u8, feedback: Option<(u8, u16, u8)>) {
    let eps = 1 + u8::from(feedback.is_some());
    c.extend_from_slice(&[9, 4, 1, alt, eps, 1, 2, 0x20, 0]);
    c.extend_from_slice(&[16, 0x24, 1, 1, 0, 1, 1, 0, 0, 0, 2, 3, 0, 0, 0, 0]);
    c.extend_from_slice(&[6, 0x24, 2, 1, subslot, bits]);
    let m = mps.to_le_bytes();
    c.extend_from_slice(&[7, 5, 0x01, 0x01 | sync << 2, m[0], m[1], 1]);
    c.extend_from_slice(&[8, 0x25, 1, 0, 0, 0, 0, 0]);
    if let Some((ep, mps, interval)) = feedback {
        let m = mps.to_le_bytes();
        c.extend_from_slice(&[7, 5, ep, 0x11, m[0], m[1], interval]);
    }
}

fn dac_config(clock: &[u8], terminal_clock: u8) -> Vec<u8> {
    let mut c = vec![9, 2, 0, 0, 2, 1, 0, 0x80, 50];
    c.extend_from_slice(&[8, 0x0B, 0, 2, 1, 0, 0x20, 0]);
    c.extend_from_slice(&[9, 4, 0, 0, 0, 1, 1, 0x20, 0]);
    c.extend_from_slice(&[9, 0x24, 1, 0x00, 0x02, 0x01, 0, 0, 0]);
    c.extend_from_slice(clock);
    c.extend_from_slice(&[17, 0x24, 2, 1, 0x01, 0x01, 0, terminal_clock, 2, 3, 0, 0, 0, 0, 0, 0, 0]);
    c.extend_from_slice(&[18, 0x24, 6, 2, 1, 0x0F, 0, 0, 0, 0x0C, 0, 0, 0, 0x0C, 0, 0, 0, 0]);
    c.extend_from_slice(&[12, 0x24, 3, 3, 0x02, 0x03, 0, 2, terminal_clock, 0, 0, 0]);
    c.extend_from_slice(&[9, 4, 1, 0, 0, 1, 2, 0x20, 0]);
    c
}

fn hs_async_dac() -> Vec<u8> {
    let mut c = dac_config(&[8, 0x24, 0x0A, 41, 0x03, 0x07, 0, 0], 41);
    as_alt(&mut c, 1, 4, 24, 104, 1, Some((0x81, 4, 4)));
    as_alt(&mut c, 2, 2, 16, 56, 1, Some((0x81, 4, 4)));
    as_alt(&mut c, 3, 3, 24, 78, 1, Some((0x81, 4, 4)));
    finish(c)
}

fn range32(subs: &[(u32, u32, u32)]) -> Vec<u8> {
    let mut v = (subs.len() as u16).to_le_bytes().to_vec();
    for &(a, b, r) in subs {
        for x in [a, b, r] {
            v.extend_from_slice(&x.to_le_bytes());
        }
    }
    v
}

fn range16(subs: &[(i16, i16, i16)]) -> Vec<u8> {
    let mut v = (subs.len() as u16).to_le_bytes().to_vec();
    for &(a, b, r) in subs {
        for x in [a, b, r] {
            v.extend_from_slice(&x.to_le_bytes());
        }
    }
    v
}

#[test]
fn uac2_high_speed_dac_parses_clock_terminal_unit_and_alt_settings() {
    let a = uac::parse(&hs_async_dac()).unwrap();
    assert!(a.version2);
    assert_eq!(a.control, Some(0));
    assert_eq!(a.formats.len(), 3);
    assert_eq!(a.candidates().len(), 3);
    let f = &a.formats[0];
    assert_eq!((f.interface, f.alt, f.endpoint, f.mps, f.interval, f.channels, f.bytes, f.bits, f.terminal, f.sync), (1, 1, 1, 104, 1, 2, 4, 24, 1, 1));
    assert!(f.pcm && !f.freq_control);
    assert_eq!(f.feedback, Some((0x81, 4, 4)));
    assert_eq!(f.sync_name(), "asynchronous");
    assert_eq!(a.clock_for(1), Some(41));
    let c = a.clock(41).unwrap();
    assert_eq!(c.kind, ClockKind::Source);
    assert!(c.programmable() && c.readable() && c.validity());
    let u = a.unit_for(1).unwrap();
    assert_eq!((u.id, u.source), (2, 1));
    assert!(uac::has_control(u.master, uac::MUTE_CONTROL, true));
    assert!(uac::has_control(u.master, uac::VOLUME_CONTROL, true));
    assert!(!uac::has_control(u.channels[0], uac::MUTE_CONTROL, true));
    assert!(uac::has_control(u.channels[0], uac::VOLUME_CONTROL, true));
    assert!(a.choose().is_none(), "UAC2 rates come from the clock, not the descriptors");
}

#[test]
fn uac2_clock_range_picks_16_bit_48k_and_falls_back_to_24_bit() {
    let mut a = uac::parse(&hs_async_dac()).unwrap();
    let rates = uac::rates_from(&uac::ranges32(&range32(&[(44_100, 44_100, 0), (48_000, 48_000, 0), (88_200, 88_200, 0), (96_000, 96_000, 0), (192_000, 192_000, 0)])));
    assert_eq!(rates, Rates::List(vec![44_100, 48_000, 88_200, 96_000, 192_000]));
    a.set_rates(41, &rates);
    let (f, rate) = a.choose_within(usize::MAX, 8000).unwrap();
    assert_eq!((f.alt, f.bytes, f.bits, rate), (2, 2, 16, 48_000));
    assert_eq!(uac::packet_bytes(48_000, 2, 2, 8000), 24);
    assert_eq!(uac::packet_bytes(44_100, 2, 3, 8000), 36);
    a.formats.retain(|f| f.bytes != 2);
    let (f, rate) = a.choose_within(usize::MAX, 8000).unwrap();
    assert_eq!((f.alt, f.bytes, f.bits, rate), (3, 3, 24, 48_000));
    let only_44 = uac::rates_from(&[(44_100, 44_100, 0)]);
    a.set_rates(41, &only_44);
    assert_eq!(a.choose_within(usize::MAX, 8000).unwrap().1, 44_100);
    a.set_rates(41, &uac::rates_from(&[(8_000, 8_000, 0)]));
    assert_eq!(a.choose_within(usize::MAX, 8000).unwrap().1, 8_000);
}

#[test]
fn uac2_continuous_clock_ranges_offer_the_usual_rates() {
    let r = uac::rates_from(&uac::ranges32(&range32(&[(8_000, 192_000, 1)])));
    for want in [8_000, 32_000, 44_100, 48_000, 96_000, 192_000] {
        assert!(r.has(want), "{want} missing from {r:?}");
    }
    assert_eq!(r.best_where(|_| true), Some(48_000));
    let r = uac::rates_from(&[(32_000, 96_000, 16_000)]);
    assert!(r.has(48_000) && !r.has(44_100));
    assert_eq!(uac::ranges32(&[3, 0]), vec![]);
    assert_eq!(uac::ranges32(&range32(&[(48_000, 48_000, 0)])[..10]), vec![]);
    let mut huge = range32(&[(48_000, 48_000, 0)]);
    huge[0] = 0xFF;
    assert_eq!(uac::ranges32(&huge).len(), 1);
}

#[test]
fn uac2_clock_selector_and_multiplier_lead_to_the_source() {
    let mut clocks = vec![];
    clocks.extend_from_slice(&[8, 0x24, 0x0A, 0x10, 0x01, 0x01, 0, 0]);
    clocks.extend_from_slice(&[8, 0x24, 0x0A, 0x11, 0x03, 0x03, 0, 0]);
    clocks.extend_from_slice(&[7, 0x24, 0x0C, 0x12, 0x11, 0x00, 0]);
    clocks.extend_from_slice(&[9, 0x24, 0x0B, 0x28, 2, 0x10, 0x12, 0x03, 0]);
    let mut c = dac_config(&clocks, 0x28);
    as_alt(&mut c, 1, 2, 16, 56, 2, None);
    let a = uac::parse(&finish(c)).unwrap();
    assert_eq!(a.clocks.len(), 4);
    assert_eq!(a.clock_for(1), Some(0x28));
    let sel = a.clock(0x28).unwrap();
    assert_eq!((sel.kind, sel.sources.clone()), (ClockKind::Selector, vec![0x10, 0x12]));
    let s = a.clock_source(0x28, |_| None).unwrap();
    assert_eq!(s.id, 0x10);
    assert!(s.readable() && !s.programmable());
    let s = a.clock_source(0x28, |c| (c.id == 0x28).then_some(2)).unwrap();
    assert_eq!(s.id, 0x11);
    assert!(s.programmable() && !s.validity());
    assert_eq!(a.clock_source(0x28, |_| Some(9)).unwrap().id, 0x10);
    assert!(a.clock_source(0x77, |_| None).is_none());
    assert_eq!(a.formats[0].sync_name(), "adaptive");
    assert_eq!(a.formats[0].feedback, None);
}

#[test]
fn uac2_skips_capture_and_non_pcm_settings() {
    let mut c = dac_config(&[8, 0x24, 0x0A, 41, 0x03, 0x07, 0, 0], 41);
    as_alt(&mut c, 1, 2, 16, 56, 1, None);
    let at = c.len() - 15;
    c[at + 2] = 0x82;
    as_alt(&mut c, 2, 2, 16, 56, 1, None);
    let general = c.len() - 15 - 6 - 16;
    c[general + 6] = 0;
    c[general + 9] = 0x80;
    let a = uac::parse(&finish(c)).unwrap();
    assert_eq!(a.formats.len(), 2);
    assert!(a.candidates().is_empty());
}

#[test]
fn uac2_feature_unit_volume_range_gives_0_db_or_the_nearest_level() {
    assert_eq!(uac::volume_level(&uac::ranges16(&range16(&[(-0x7F00, 0, 0x0100)]))), Some(0));
    assert_eq!(uac::volume_level(&uac::ranges16(&range16(&[(-0x6400, -0x0A00, 0x0080)]))), Some(-0x0A00));
    assert_eq!(uac::volume_level(&uac::ranges16(&range16(&[(0x0300, 0x0C00, 0x0100)]))), Some(0x0300));
    assert_eq!(uac::volume_level(&uac::ranges16(&range16(&[(-0x4000, -0x2000, 0x100), (-0x2000, 0x0600, 0x80)]))), Some(0));
    assert_eq!(uac::volume_level(&uac::ranges16(&range16(&[(i16::MIN, -0x0100, 0x100)]))), Some(-0x0100));
    assert_eq!(uac::volume_level(&[]), None);
    assert_eq!(uac::db(-0x0A00), (-10, 0));
    assert_eq!(uac::db(-0x0080), (0, 50));
    assert_eq!(uac::db(0x0180), (1, 50));
    assert!(uac::has_control(0b11, uac::MUTE_CONTROL, true));
    assert!(!uac::has_control(0b01, uac::MUTE_CONTROL, true));
    assert!(!uac::has_control(0b0100, uac::VOLUME_CONTROL, true));
    assert!(uac::has_control(0b10, uac::VOLUME_CONTROL, false));
}

#[test]
fn feedback_values_follow_usb2_formats_and_reject_nonsense() {
    let hs48 = (6u32 << 16).to_le_bytes();
    assert_eq!(uac::feedback_q16(&hs48, true, 48_000), Some((6 << 16, true)));
    let hs441 = ((5.5125f64 * 65536.0) as u32).to_le_bytes();
    let (q, declared) = uac::feedback_q16(&hs441, true, 44_100).unwrap();
    assert!(declared && q.abs_diff(361_267) <= 1);
    let fs48 = (48u32 << 14).to_le_bytes();
    assert_eq!(uac::feedback_q16(&fs48[..3], false, 48_000), Some((48 << 16, true)));
    let fs_fast = ((48.02f64 * 16384.0) as u32).to_le_bytes();
    let (q, _) = uac::feedback_q16(&fs_fast[..3], false, 48_000).unwrap();
    assert_eq!(q >> 16, 48);
    let fs_as_16_16 = (48u32 << 16).to_le_bytes();
    assert_eq!(uac::feedback_q16(&fs_as_16_16, false, 48_000), Some((48 << 16, false)));
    let hs_per_frame = (48u32 << 16).to_le_bytes();
    assert_eq!(uac::feedback_q16(&hs_per_frame, true, 48_000), Some((6 << 16, false)));
    assert_eq!(uac::feedback_q16(&[0, 0, 0, 0], true, 48_000), None);
    assert_eq!(uac::feedback_q16(&((7u32 << 16).to_le_bytes()), true, 48_000), None);
    assert_eq!(uac::feedback_q16(&[1, 2], true, 48_000), None);
    assert_eq!(uac::per_packet_q16(6 << 16, true, 8000), 6 << 16);
    assert_eq!(uac::per_packet_q16(6 << 16, true, 1000), 48 << 16);
    assert_eq!(uac::per_packet_q16(48 << 16, false, 1000), 48 << 16);
    assert_eq!(uac::nominal_q16(44_100, 8000), 361_267);
}

#[test]
fn pace_sizes_packets_from_the_nominal_rate_then_from_feedback() {
    let mut p = Pace::new(44_100, 8000, 7);
    let n: Vec<usize> = (0..80).map(|_| p.next()).collect();
    assert_eq!(n.iter().sum::<usize>(), 441);
    assert!(n.iter().all(|&k| k == 5 || k == 6));
    let mut p = Pace::new(48_000, 8000, 7);
    assert!((0..16).all(|_| p.next() == 6));
    assert!(p.adjust(((6.1f64) * 65536.0) as u64));
    let sum: usize = (0..1000).map(|_| p.next()).sum();
    assert!((6099..=6100).contains(&sum), "{sum}");
    assert!(p.adjust(((5.95f64) * 65536.0) as u64));
    let sum: usize = (0..1000).map(|_| p.next()).sum();
    assert!((5949..=5951).contains(&sum), "{sum}");
    assert!(!p.adjust(8 << 16));
    assert!(!p.adjust(4 << 16));
    let mut tight = Pace::new(48_000, 8000, 6);
    assert!(!tight.adjust(((6.2f64) * 65536.0) as u64));
    assert!(tight.adjust(((5.9f64) * 65536.0) as u64));
    let mut fs = Pace::new(48_000, 1000, 49);
    assert!(fs.adjust(((48.25f64) * 65536.0) as u64));
    let four: Vec<usize> = (0..4).map(|_| fs.next()).collect();
    assert_eq!(four.iter().sum::<usize>(), 193);
    fs.restart();
    assert!((0..10).all(|_| fs.next() == 48));
    let mut capped = Pace::new(48_000, 1000, 40);
    assert!((0..5).all(|_| capped.next() == 40));
}
