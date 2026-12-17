//! The picker on the lives it was written for: a desktop nobody uses, somebody
//! typing, a film, a busy build, and processors whose states cost too much.

use super::idle_policy::*;

/// A sleep with a deadline `us` away that ends `cost` past it, as the kernel
/// runs it. Returns the state it used.
fn nap(p: &Picker, core: usize, us: u64, gates: u8, cost: impl Fn(u32) -> u64) -> u32 {
    let s = p.pick(core, Some(us), gates);
    p.record(core, s, us + cost(s), Some(cost(s)));
    s
}

fn picker(depth: u32) -> Picker {
    let p = Picker::new();
    p.set_depth(depth);
    p
}

/// Long sleeps until the picker has settled.
fn settle(p: &Picker, core: usize, cost: impl Fn(u32) -> u64) -> Vec<u32> {
    (0..40).map(|_| nap(p, core, 100_000, 0, &cost)).collect()
}

#[test]
fn hints_come_from_the_groups() {
    let list = |edx| {
        let (n, h) = mwait_hints(edx);
        h[..n].to_vec()
    };
    assert_eq!(list(0), [0x00]);
    assert_eq!(list(0x0000_0010), [0x00]);
    assert_eq!(list(0x0001_1020), [0x00, 0x20, 0x30]);
    // A group that is empty in the middle, and group 0, which is no sleep.
    assert_eq!(list(0x0001_001F), [0x00, 0x30]);
    assert_eq!(list(0xFFFF_FFFF), [0x00, 0x10, 0x20, 0x30, 0x40, 0x50, 0x60]);
}

#[test]
fn switched_off_is_always_shallow() {
    let p = picker(0);
    assert!(settle(&p, 0, |_| 1).iter().all(|s| *s == 0));
    assert_eq!(p.pick(0, None, 0), 0);
}

#[test]
fn states_are_tried_one_at_a_time() {
    let p = picker(3);
    let seen = settle(&p, 0, |s| s as u64 * 20);
    // Eight sleeps to know the core, three in each new state to know its cost.
    assert_eq!(seen[..8], [0; 8]);
    assert_eq!(seen[8..17], [1, 1, 1, 2, 2, 2, 3, 3, 3]);
    assert!(seen[17..].iter().all(|s| *s == 3), "{seen:?}");
}

#[test]
fn a_sleep_without_a_deadline_tries_nothing_new() {
    let p = picker(2);
    for _ in 0..20 {
        assert_eq!(p.pick(1, None, 0), 0);
        p.record(1, 0, 50_000, None);
    }
    // Core 0 measures both states, and core 1 may then use them.
    settle(&p, 0, |_| 30);
    assert_eq!(p.pick(1, None, 0), 2);
    // Its own sleeps have become short: shallow again.
    for _ in 0..8 {
        p.record(1, 0, 100, None);
    }
    assert_eq!(p.pick(1, None, 0), 0);
}

#[test]
fn a_state_that_costs_too_much_is_never_used_again() {
    let p = picker(3);
    let cost = |s| if s >= 2 { WAKE_LIMIT_US + 1 } else { 40 };
    let seen = settle(&p, 0, cost);
    assert_eq!(seen.iter().filter(|s| **s == 2).count(), 3, "three measurements and no more: {seen:?}");
    assert!(!seen.contains(&3), "deeper than a state that costs too much: {seen:?}");
    assert!(seen[14..].iter().all(|s| *s == 1), "{seen:?}");
    // Not even on another core, for a very long sleep.
    for _ in 0..8 {
        p.record(2, 0, 10_000_000, None);
    }
    assert_eq!(p.pick(2, Some(10_000_000), 0), 1);
}

#[test]
fn a_state_at_the_limit_is_kept() {
    let p = picker(1);
    assert_eq!(settle(&p, 0, |_| WAKE_LIMIT_US).last(), Some(&1));
}

#[test]
fn the_first_state_can_be_too_expensive() {
    let p = picker(2);
    assert_eq!(settle(&p, 0, |_| 5_000).last(), Some(&0));
    assert_eq!(p.pick(0, None, 0), 0);
}

#[test]
fn the_sleep_has_to_pay_for_the_wake() {
    let p = picker(1);
    settle(&p, 0, |_| 100);
    // Four times 100 us. The next deadline counts, whatever the history says.
    assert_eq!(p.pick(0, Some(399), 0), 0);
    assert_eq!(p.pick(0, Some(400), 0), 1);
    // And the history counts, whatever the next deadline says.
    for _ in 0..8 {
        p.record(0, 0, 50, None);
    }
    assert_eq!(p.pick(0, Some(100_000), 0), 0);
}

#[test]
fn every_gate_alone_forbids() {
    let p = picker(1);
    settle(&p, 0, |_| 10);
    for g in [G_DRAW, G_SOUND, G_INPUT, G_DRAW | G_SOUND | G_INPUT] {
        assert_eq!(p.pick(0, Some(100_000), g), 0);
    }
    assert_eq!(p.pick(0, Some(100_000), 0), 1);
}

/// The machine's clock with the gates as `idle::gates` builds them, so that the
/// windows are the numbers the kernel uses.
fn gates(now: u64, frame: u64, key: u64) -> u8 {
    u8::from(now - frame < DRAW_WINDOW_US) * G_DRAW | u8::from(now - key < KEY_WINDOW_US) * G_INPUT
}

#[test]
fn a_film_is_never_disturbed() {
    let p = picker(2);
    settle(&p, 0, |_| 10);
    let (mut now, mut frame) = (10_000_000, 0);
    for i in 0..600 {
        if i % 4 == 0 {
            frame = now;
        }
        assert_eq!(p.pick(0, Some(4_167), gates(now, frame, 0)), 0);
        p.record(0, 0, 4_167, None);
        now += 4_167;
    }
    // The film ends; a fifth of a second later the core may sleep deeply.
    assert_eq!(p.pick(0, Some(4_167), gates(frame + DRAW_WINDOW_US, frame, 0)), 2);
}

#[test]
fn typing_keeps_the_cores_awake() {
    let p = picker(2);
    settle(&p, 0, |_| 10);
    let key = 10_000_000;
    for after in [0, 1_000, 50_000, 99_999] {
        assert_eq!(p.pick(0, Some(30_000), gates(key + after, 0, key)), 0, "{after} us after a key");
    }
    assert_eq!(p.pick(0, Some(30_000), gates(key + 100_000, 0, key)), 2);
}

#[test]
fn a_busy_build_stays_shallow() {
    let p = picker(2);
    settle(&p, 0, |_| 10);
    for i in 0..1000 {
        let s = nap(&p, 0, 10 + i * 37 % 180, 0, |_| 5);
        assert!(i < 8 || s == 0, "gap {i}: {s}");
    }
}

#[test]
fn the_history_forgets() {
    let p = picker(1);
    settle(&p, 0, |_| 10);
    // Many turns of the ring: the sum stays the sum of the last eight.
    for i in 0..10_000u64 {
        p.record(0, 0, i % 977, None);
    }
    for _ in 0..8 {
        p.record(0, 0, 250, None);
    }
    assert_eq!(p.pick(0, None, 0), 1);
    p.record(0, 0, 0, None);
    p.record(0, 0, 0, None);
    assert_eq!(p.pick(0, None, 0), 0);
}

#[test]
fn four_cores_at_once() {
    let p = picker(3);
    std::thread::scope(|t| {
        for core in 0..4 {
            let p = &p;
            t.spawn(move || {
                for _ in 0..50_000 {
                    assert!(nap(p, core, 5_000, 0, |s| s as u64 * 50) <= 3);
                }
            });
        }
    });
    assert_eq!(p.stats().iter().map(|s| s.0).sum::<u64>(), 200_000);
    assert_eq!(p.pick(0, None, 0), 3);
}

#[test]
fn it_costs_next_to_nothing() {
    let p = picker(3);
    settle(&p, 0, |s| s as u64 * 50);
    let start = std::time::Instant::now();
    for _ in 0..100_000 {
        std::hint::black_box(nap(&p, 0, 5_000, 0, |s| s as u64 * 50));
    }
    let ns = start.elapsed().as_nanos() / 100_000;
    println!("pick and record: {ns} ns");
    assert!(ns < 400, "{ns} ns");
}
