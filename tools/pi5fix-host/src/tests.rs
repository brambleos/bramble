use crate::kmsg::{self, BUDGET, Entry, Follow};
use crate::rootwatch::{self, Action, CCS, CEC, OCA, OCC, PP, PR, Port};

const S: u64 = 1_000_000;

fn link(pls: u32) -> u32 {
    PP | (pls << 5)
}

const INACTIVE: u32 = 6;
const COMPLIANCE: u32 = 10;
const RX_DETECT: u32 = 5;
const U0: u32 = 0;

fn warm(p: &mut Port, sc: u32, now: u64) -> Option<(u32, u64)> {
    let (n, a) = p.step(sc, true, now);
    assert_eq!(n.warm.is_some(), matches!(a, Action::WarmReset));
    n.warm
}

#[test]
fn warm_reset_backs_off_and_caps() {
    let mut p = Port::default();
    let sc = link(INACTIVE);
    assert_eq!(warm(&mut p, sc, 0), Some((1, S)));
    assert_eq!(warm(&mut p, sc, S / 2), None);
    assert_eq!(warm(&mut p, sc, S), Some((2, 2 * S)));
    assert_eq!(warm(&mut p, sc, 2 * S), None);
    assert_eq!(warm(&mut p, sc, 3 * S), Some((3, 4 * S)));
    let mut now = 3 * S;
    let mut delays = Vec::new();
    for _ in 0..8 {
        now += 64 * S;
        delays.push(warm(&mut p, sc, now).unwrap().1);
    }
    assert_eq!(delays, vec![8 * S, 16 * S, 32 * S, 64 * S, 64 * S, 64 * S, 64 * S, 64 * S]);
}

#[test]
fn compliance_mode_also_gets_a_warm_reset() {
    let mut p = Port::default();
    assert_eq!(warm(&mut p, link(COMPLIANCE), 0), Some((1, S)));
}

#[test]
fn no_warm_reset_on_usb2_ports_or_while_resetting_or_connected() {
    let mut p = Port::default();
    let (n, a) = p.step(link(INACTIVE), false, 0);
    assert!(n.warm.is_none() && matches!(a, Action::None));
    assert_eq!(warm(&mut p, link(INACTIVE) | PR, 0), None);
    assert_eq!(warm(&mut p, link(INACTIVE) | CCS, 0), None);
}

#[test]
fn a_working_link_starts_the_backoff_again() {
    let mut p = Port::default();
    warm(&mut p, link(INACTIVE), 0);
    warm(&mut p, link(INACTIVE), S);
    assert_eq!(warm(&mut p, link(U0) | CCS, 2 * S), None);
    assert_eq!(warm(&mut p, link(INACTIVE), 2 * S + 1), Some((1, S)));
}

#[test]
fn a_long_quiet_spell_with_nothing_plugged_in_starts_the_backoff_again() {
    let mut p = Port::default();
    warm(&mut p, link(INACTIVE), 0);
    assert_eq!(warm(&mut p, link(RX_DETECT), 10 * S), None);
    assert_eq!(warm(&mut p, link(INACTIVE), 11 * S), Some((2, 2 * S)));
    assert_eq!(warm(&mut p, link(RX_DETECT), 13 * S + 64 * S), None);
    assert_eq!(warm(&mut p, link(INACTIVE), 13 * S + 64 * S + 1), Some((1, S)));
}

#[test]
fn over_current_is_reported_and_the_port_is_powered_again_once_it_clears() {
    let mut p = Port::default();
    let (n, a) = p.step(OCA | OCC | link(RX_DETECT) & !PP, true, 0);
    assert_eq!(n.over_current, Some(true));
    assert!(matches!(a, Action::None));
    let (n, a) = p.step(OCA | link(RX_DETECT) & !PP, true, S);
    assert_eq!(n.over_current, None);
    assert!(!n.any());
    assert!(matches!(a, Action::None));
    let (n, a) = p.step(OCC | link(RX_DETECT) & !PP, true, 2 * S);
    assert_eq!(n.over_current, Some(false));
    assert!(n.repowered);
    assert!(matches!(a, Action::PowerOn));
    let (n, a) = p.step(link(RX_DETECT), true, 3 * S);
    assert!(!n.any());
    assert!(matches!(a, Action::None));
}

#[test]
fn a_port_still_powered_after_over_current_is_not_touched() {
    let mut p = Port::default();
    p.step(OCA | OCC | link(RX_DETECT), true, 0);
    let (n, a) = p.step(OCC | link(RX_DETECT), true, S);
    assert_eq!(n.over_current, Some(false));
    assert!(!n.repowered);
    assert!(matches!(a, Action::None));
}

#[test]
fn no_warm_reset_during_over_current() {
    let mut p = Port::default();
    assert_eq!(warm(&mut p, OCA | link(INACTIVE), 0), None);
}

#[test]
fn link_errors_are_noted() {
    let mut p = Port::default();
    let (n, _) = p.step(CEC | link(INACTIVE), true, 0);
    assert!(n.link_error && n.any());
}

#[test]
fn port_state_text() {
    assert_eq!(rootwatch::state(0x0000_02c0), "inactive, portsc 000002c0");
    assert_eq!(rootwatch::link(link(RX_DETECT)), "RxDetect");
    assert_eq!(rootwatch::dropped(link(RX_DETECT)), "nothing answers on the port (unplugged or switched off)");
    assert_eq!(rootwatch::dropped(link(INACTIVE)), "the SuperSpeed link failed");
    assert_eq!(rootwatch::dropped(link(U0)), "the link went down");
    assert_eq!(rootwatch::warm_delay_us(0), S);
    assert_eq!(rootwatch::warm_delay_us(40), 64 * S);
}

fn ring(now: &str, lines: &[(u64, &str)]) -> String {
    let mut s = format!("now\t{now}\n");
    for (seq, l) in lines {
        s.push_str(&format!("{seq}\t{l}\n"));
    }
    s
}

fn texts(e: &[Entry]) -> Vec<&str> {
    e.iter().map(|e| e.text.as_str()).collect()
}

#[test]
fn stamps_parse() {
    assert_eq!(kmsg::stamp_us("[    1.000250] usb: hi"), Some((1_000_250, "usb: hi")));
    assert_eq!(kmsg::stamp_us("usb: hi"), None);
    assert_eq!(kmsg::now_us("now\t12.500000\n0\t[    1.000000] x\n"), Some(12_500_000));
}

#[test]
fn follows_only_new_lines() {
    let mut f = Follow::default();
    let a = f.step(&ring("2.000000", &[(0, "[    1.000000] usb: one"), (1, "[    1.500000] usb: two")]));
    assert_eq!(texts(&a), ["[    1.000000] usb: one", "[    1.500000] usb: two"]);
    assert_eq!(a[1].at_us, 1_500_000);
    let b = f.step(&ring("3.000000", &[(0, "[    1.000000] usb: one"), (1, "[    1.500000] usb: two"), (2, "[    2.500000] usb: three")]));
    assert_eq!(texts(&b), ["[    2.500000] usb: three"]);
    assert!(f.step(&ring("4.000000", &[(2, "[    2.500000] usb: three")])).is_empty());
}

#[test]
fn says_when_lines_were_overwritten() {
    let mut f = Follow::default();
    f.step(&ring("1.000000", &[(0, "[    0.500000] a")]));
    let b = f.step(&ring("9.000000", &[(5, "[    8.000000] f")]));
    assert_eq!(texts(&b), ["4 kernel message(s) were overwritten before they reached the log", "[    8.000000] f"]);
}

#[test]
fn repeats_collapse_into_one_line() {
    let mut f = Follow::default();
    let lines: Vec<(u64, String)> = (0..6).map(|i| (i, format!("[    1.{:06}] usb2-1: over-current", i * 1000))).collect();
    let refs: Vec<(u64, &str)> = lines.iter().map(|(s, l)| (*s, l.as_str())).collect();
    let a = f.step(&ring("1.100000", &refs));
    assert_eq!(texts(&a), ["[    1.000000] usb2-1: over-current"]);
    let b = f.step(&ring("1.200000", &[(6, "[    1.150000] usb2-1: over-current cleared")]));
    assert_eq!(texts(&b), ["last kernel message repeated 5 time(s)", "[    1.150000] usb2-1: over-current cleared"]);
}

#[test]
fn repeats_are_counted_out_after_a_quiet_spell() {
    let mut f = Follow::default();
    f.step(&ring("1.0", &[(0, "[    1.000000] x"), (1, "[    1.100000] x")]));
    assert!(f.step(&ring("5.000000", &[])).is_empty());
    let b = f.step(&ring("12.000000", &[]));
    assert_eq!(texts(&b), ["last kernel message repeated 1 time(s)"]);
    let c = f.step(&ring("13.000000", &[(2, "[   12.500000] x")]));
    assert_eq!(texts(&c), ["[   12.500000] x"]);
}

#[test]
fn the_boot_messages_all_go_in() {
    let mut f = Follow::default();
    let lines: Vec<(u64, String)> = (0..BUDGET as u64 * 2).map(|i| (i, format!("[    1.{:06}] boot {i}", i))).collect();
    let refs: Vec<(u64, &str)> = lines.iter().map(|(s, l)| (*s, l.as_str())).collect();
    assert_eq!(f.step(&ring("1.500000", &refs)).len(), BUDGET as usize * 2);
}

#[test]
fn a_flood_is_cut_to_the_budget() {
    let mut f = Follow::default();
    f.step(&ring("0.500000", &[]));
    let lines: Vec<(u64, String)> = (0..BUDGET as u64 + 50).map(|i| (i, format!("[    1.{:06}] line {i}", i))).collect();
    let refs: Vec<(u64, &str)> = lines.iter().map(|(s, l)| (*s, l.as_str())).collect();
    let a = f.step(&ring("1.500000", &refs));
    assert_eq!(a.len(), BUDGET as usize);
    let b = f.step(&ring("20.000000", &[]));
    assert_eq!(texts(&b), [format!("50 kernel message(s) left out: more than {BUDGET} in 10 s").as_str()]);
    let c = f.step(&ring("21.000000", &[(BUDGET as u64 + 50, "[   20.500000] calm")]));
    assert_eq!(texts(&c), ["[   20.500000] calm"]);
}
