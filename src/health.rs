use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

use crate::sync::SpinLock;
use crate::{console, initrd, println, timer, vfs};

const SESSION_FILE: &str = "session.txt";
const CHECK_EVERY_US: u64 = 5_000_000;
const LOG_EVERY_US: u64 = 30_000_000;
const EARLY_LOG_EVERY_US: u64 = 3_000_000;
const EARLY_US: u64 = 120_000_000;
const UNDER_VOLTAGE: u32 = 1;
const THROTTLED: u32 = 1 << 2;

static NEXT_CHECK: AtomicU64 = AtomicU64::new(0);
static NEXT_LOG: AtomicU64 = AtomicU64::new(0);
static LOGGED: AtomicU64 = AtomicU64::new(0);
static SOON: AtomicBool = AtomicBool::new(false);
static SEEN: AtomicU32 = AtomicU32::new(0);
static STARTED: AtomicBool = AtomicBool::new(false);
static NOTICE: SpinLock<Option<(String, String)>> = SpinLock::new(None);
#[cfg(not(feature = "pi5"))]
static TEMP: AtomicU32 = AtomicU32::new(0);

fn fact(slot: &AtomicU64) -> Option<u32> {
    let v = slot.load(Ordering::Relaxed);
    (v != u64::MAX).then_some(v as u32)
}

fn reasons(bits: u32) -> Vec<&'static str> {
    [(0, "over-voltage"), (1, "under-voltage"), (2, "over-temperature"), (3, "power button or enable pin"), (4, "power chip watchdog")]
        .iter()
        .filter(|(b, _)| bits & 1 << b != 0)
        .map(|(_, t)| *t)
        .collect()
}

pub fn start() {
    let reset = fact(&initrd::POWER_RESET);
    let current = fact(&initrd::MAX_CURRENT);
    let rsts = fact(&initrd::PM_RSTS);
    if reset.is_some() || current.is_some() || rsts.is_some() {
        let why = reset.map(reasons).filter(|r| !r.is_empty()).map_or(String::from("none"), |r| r.join(", "));
        println!(
            "power: reset flags {} ({why}), supply limit {}, pm_rsts {}",
            reset.map_or(String::from("-"), |v| format!("{v:#x}")),
            current.map_or(String::from("-"), |v| format!("{v} mA")),
            rsts.map_or(String::from("-"), |v| format!("{v:#x}"))
        );
    }
    let before = vfs::with(|v| v.load_saved(SESSION_FILE, |d| d.starts_with(b"running") || d.starts_with(b"stopped"))).flatten();
    let unexpected = before.as_deref().is_some_and(|d| d.starts_with(b"running"));
    let saved = vfs::with(|v| v.can_save() && v.save(SESSION_FILE, b"running\n").is_ok()).unwrap_or(false);
    STARTED.store(saved, Ordering::Relaxed);
    if unexpected {
        let cause = reset.map(reasons).unwrap_or_default();
        let mut text = String::from("Bramble restarted without shutting down.");
        if !cause.is_empty() {
            text += &format!(" The power chip reported: {}.", cause.join(", "));
        }
        if let Some(ma) = current.filter(|&ma| ma < 5000) {
            text += &format!(" The power supply offers only {ma} mA; a Raspberry Pi 5 needs 5 A.");
        }
        if cfg!(feature = "wyse") {
            text += " Details are in boot.log on the disk.";
        } else {
            text += " Details are in boot.log on the SD card.";
        }
        println!("power: the last session ended unexpectedly");
        *NOTICE.lock() = Some((String::from("Unexpected restart"), text));
    }
}

pub fn end() {
    if STARTED.load(Ordering::Relaxed) {
        vfs::with(|v| {
            if v.can_save() {
                let _ = v.save(SESSION_FILE, b"stopped\n");
            }
        });
    }
}

pub fn save_soon() {
    SOON.store(true, Ordering::Relaxed);
}

pub fn take_notice() -> Option<(String, String)> {
    NOTICE.lock().take()
}

#[cfg(feature = "pi5")]
pub fn temperature() -> Option<u32> {
    crate::fan::status().and_then(|(t, _)| t)
}

#[cfg(not(feature = "pi5"))]
pub fn temperature() -> Option<u32> {
    let t = TEMP.load(Ordering::Relaxed);
    (t > 0).then_some(t)
}

pub fn poll(now: u64) {
    if now >= NEXT_CHECK.load(Ordering::Relaxed) {
        NEXT_CHECK.store(now + timer::us_to_ticks(CHECK_EVERY_US), Ordering::Relaxed);
        check_supply();
    }
    #[cfg(not(feature = "wyse"))]
    crate::update::poll(now);
    let due = SOON.load(Ordering::Relaxed) || now >= NEXT_LOG.load(Ordering::Relaxed);
    if due && STARTED.load(Ordering::Relaxed) {
        SOON.store(false, Ordering::Relaxed);
        let every = if timer::ticks_to_us(now) < EARLY_US { EARLY_LOG_EVERY_US } else { LOG_EVERY_US };
        NEXT_LOG.store(now + timer::us_to_ticks(every), Ordering::Relaxed);
        let total = console::log_total();
        if LOGGED.swap(total, Ordering::Relaxed) != total {
            crate::save_log();
        }
    }
}

#[cfg(feature = "pi5")]
fn supply_flags() -> Option<u32> {
    crate::mailbox::throttled()
}

#[cfg(not(any(feature = "virt", feature = "pi5", feature = "wyse")))]
fn supply_flags() -> Option<u32> {
    let (bits, temp) = crate::mailbox::throttled_and_temperature();
    TEMP.store(temp.unwrap_or(0), Ordering::Relaxed);
    bits
}

#[cfg(feature = "wyse")]
fn supply_flags() -> Option<u32> {
    // No firmware mailbox on this machine, so no throttle or temperature
    // reading; health polls without it.
    None
}

#[cfg(not(feature = "virt"))]
fn check_supply() {
    let Some(bits) = supply_flags() else { return };
    let now = bits & (UNDER_VOLTAGE | THROTTLED);
    let old = SEEN.swap(now, Ordering::Relaxed);
    if now & !old & UNDER_VOLTAGE != 0 {
        println!("power: under-voltage now (throttle flags {bits:#x})");
        *NOTICE.lock() = Some((
            String::from("Low power supply voltage"),
            String::from("The power supply cannot keep up. Use the official supply; Wi-Fi and USB devices may stop working."),
        ));
        save_soon();
    }
    if now & !old & THROTTLED != 0 {
        println!("power: the processor is being slowed (throttle flags {bits:#x})");
        save_soon();
    }
    if old & !now & UNDER_VOLTAGE != 0 {
        println!("power: voltage back to normal (throttle flags {bits:#x})");
    }
}

#[cfg(feature = "virt")]
fn check_supply() {
    let _ = (&SEEN, UNDER_VOLTAGE, THROTTLED);
}
