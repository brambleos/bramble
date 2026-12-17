//! Deep sleep: the MWAIT states below the shallow one that `cpu::wfe` uses.
//!
//! CPUID leaf 5 says which states the processor offers, `idle_policy` decides
//! which one a sleep may use, and this file connects the two. It costs nothing
//! while a core works. It is switched off until the settings say otherwise
//! (`ctl set deepidle on`), and then one load is all it adds to a sleep.

use super::{cpu, timer};
use crate::idle_policy::{DRAW_WINDOW_US, G_DRAW, G_INPUT, G_SOUND, KEY_WINDOW_US, MAX_STATES, Picker, mwait_hints};
use crate::println;
use alloc::string::String;
use core::fmt::Write;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};

static PICKER: Picker = Picker::new();

/// The MWAIT hint of each state. Filled once, at the start.
static HINTS: [AtomicU32; MAX_STATES] = [const { AtomicU32::new(0) }; MAX_STATES];

/// The deepest state this processor can be trusted with.
static DEEPEST: AtomicU32 = AtomicU32::new(0);

/// Ticks in a microsecond, whole: the lengths here need no more than that, and
/// the exact conversion divides 128-bit numbers on the way out of every sleep.
static TICKS_PER_US: AtomicU64 = AtomicU64::new(1_000);

/// Once at the start, when the clock is known.
///
/// A deep state needs four things of the processor: MWAIT, an interrupt that
/// ends it although interrupts are masked (leaf 5, ECX bit 1), a local timer
/// that runs on in it, or the deadline would never come (leaf 6, EAX bit 2), and
/// a time stamp counter that runs on, or the clock would stop (leaf 8000_0007h,
/// EDX bit 8).
pub fn init() {
    TICKS_PER_US.store((timer::freq() / 1_000_000).max(1), Relaxed);
    let caps = cpu::wake_caps();
    if caps & cpu::CAP_MWAIT == 0 {
        println!("idle: no mwait, no deep sleep");
        return;
    }
    let (.., edx5) = cpu::cpuid(5, 0);
    let (eax6, ..) = cpu::cpuid(6, 0);
    let (.., edx87) = cpu::cpuid(0x8000_0007, 0);
    let (n, hints) = mwait_hints(edx5);
    let mut line = String::from("idle: mwait hints");
    for (slot, h) in HINTS.iter().zip(&hints[..n]) {
        slot.store(*h, Relaxed);
        let _ = write!(line, " {h:02x}");
    }
    let trusted = caps & cpu::CAP_INT_BREAK != 0 && eax6 & 1 << 2 != 0 && edx87 & 1 << 8 != 0;
    if trusted {
        DEEPEST.store(n as u32 - 1, Relaxed);
    }
    println!("{line}, deep sleep {}", if trusted && n > 1 { "possible" } else { "not possible" });
}

/// The switch. It works at once.
pub fn set_deep(on: bool) {
    PICKER.set_depth(if on { DEEPEST.load(Relaxed) } else { 0 });
}

/// Sleep until an event, an interrupt or the deadline `wake`, which the caller
/// has armed; None when there is no deadline. `start` is the time now.
pub fn park(core: usize, start: u64, wake: Option<u64>) {
    if PICKER.depth() == 0 {
        cpu::wfe();
        return;
    }
    let per = TICKS_PER_US.load(Relaxed);
    let state = PICKER.pick(core, wake.map(|w| w.saturating_sub(start) / per), gates(start, per));
    cpu::wfe_hint(HINTS[state as usize % MAX_STATES].load(Relaxed));
    let end = timer::now();
    let late = wake.and_then(|w| end.checked_sub(w)).map(|t| t / per);
    PICKER.record(core, state, end.saturating_sub(start) / per, late);
}

/// What forbids a deep sleep now. Three loads and no lock: core 0 comes through
/// here as well.
fn gates(now: u64, per: u64) -> u8 {
    let within = |at: u64, us: u64| at != 0 && now.saturating_sub(at) < us * per;
    let mut g = 0;
    if within(crate::winserver::last_present(), DRAW_WINDOW_US) {
        g |= G_DRAW;
    }
    if crate::sound::busy_flag() {
        g |= G_SOUND;
    }
    if within(crate::input::last_activity().unwrap_or(0), KEY_WINDOW_US) {
        g |= G_INPUT;
    }
    g
}

/// One line for /proc/bramble/speed: for every state its hint, how often it was
/// entered, the time spent in it and the sleep it needs to pay for itself.
pub fn report() -> String {
    let depth = PICKER.depth() as usize;
    if depth == 0 {
        let can = DEEPEST.load(Relaxed) != 0;
        return String::from(if can { "deep_idle off" } else { "deep_idle not possible" });
    }
    let mut line = String::from("deep_idle on");
    for (s, (n, us)) in PICKER.stats().iter().enumerate().take(depth + 1) {
        let _ = write!(line, " [{:02x}] {n} x {} ms", HINTS[s].load(Relaxed), us / 1000);
        if s > 0 {
            let _ = write!(line, " pays {} us", PICKER.pays(s));
        }
    }
    line
}
