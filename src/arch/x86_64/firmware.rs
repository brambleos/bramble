//! Reboot and power off. `system_reset` runs the order in
//! [`reset`]: the ACPI FADT reset register if the entry code stored one
//! with [`set_reset_register`] after parsing the FADT, then 0xCF9, then the
//! keyboard controller, then a triple fault. The register lives in atomics, not
//! a lock: it is written once at boot, read at reboot possibly from another
//! core, and a lock could deadlock the very path that must always work.
//!
//! [`system_off`] puts the machine into S5 with the registers and sleep types
//! [`init_power`] kept from the boot, and returns if the power is still on
//! three seconds later, so the shared code can say it is safe to switch off.
//! The power button arrives as the SCI and is handed on as the power key.

use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, Ordering};

use super::ioapic::{Polarity, Trigger};
use crate::acpi::{Acpi, Fadt, Gas};
use crate::acpi_s5::{self, byte_at, read_gas, word_at, write_gas, PWRBTN, SCI_EN};
use crate::println;

// Declared here so the orphan file is compiled and tested today. Once
// `pub mod reset;` lands in `mod.rs` (integrator), delete these two lines and
// `use super::reset;` binds the same file through the module tree instead.
#[path = "reset.rs"]
mod reset;

/// The GAS space of the FADT reset register, or `u8::MAX` for none. Written
/// last with Release, read first with Acquire, so a core that sees a space
/// also sees the address and value stored before it.
const NO_REGISTER: u8 = u8::MAX;
static RESET_SPACE: AtomicU8 = AtomicU8::new(NO_REGISTER);
static RESET_ADDRESS: AtomicU64 = AtomicU64::new(0);
static RESET_VALUE: AtomicU8 = AtomicU8::new(0);

/// Store the FADT reset register as `(GAS space, address, RESET_VALUE)` for
/// `system_reset` to use. Call once, after the FADT is parsed; calling it with
/// `None` or again later only re-decides what the reset path will try first.
pub fn set_reset_register(r: Option<(u8, u64, u8)>) {
    RESET_SPACE.store(NO_REGISTER, Ordering::Relaxed);
    if let Some((space, address, value)) = r {
        RESET_ADDRESS.store(address, Ordering::Relaxed);
        RESET_VALUE.store(value, Ordering::Relaxed);
        RESET_SPACE.store(space, Ordering::Release);
    }
}

/// The stored reset register, if the boot found a usable one.
fn reset_register() -> Option<(u8, u64, u8)> {
    let space = RESET_SPACE.load(Ordering::Acquire);
    if space == NO_REGISTER {
        None
    } else {
        Some((space, RESET_ADDRESS.load(Ordering::Relaxed), RESET_VALUE.load(Ordering::Relaxed)))
    }
}

/// Restart the machine: the ACPI reset register when known, then 0xCF9, the
/// keyboard controller, and a triple fault. Does not return in practice.
///
/// # Safety
///
/// Kills every core and all device state; the caller must mean it.
pub fn system_reset() {
    // Say which path was chosen before taking it: `reboot` is rare, the line
    // is the proof the FADT register was really the one wired up.
    let reg = reset_register();
    match reg {
        Some((space, address, value)) => {
            let kind = match space {
                crate::acpi::Gas::SPACE_MEMORY => "mem",
                crate::acpi::Gas::SPACE_IO => "io",
                crate::acpi::Gas::SPACE_PCI => "pci",
                _ => "space",
            };
            println!("reset: ACPI register {} 0x{:X} value 0x{:X}", kind, address, value);
        }
        None => println!("reset: no ACPI register, port 0xCF9 next"),
    }
    unsafe { reset::reset(reg) }
}

/// The FADT and the S5 sleep types, written once by [`init_power`] on the boot
/// core before anything can ask for them, then only read.
struct Power {
    known: UnsafeCell<Option<(Fadt, Option<(u8, u8)>)>>,
    ready: AtomicBool,
}

unsafe impl Sync for Power {}

static POWER: Power = Power { known: UnsafeCell::new(None), ready: AtomicBool::new(false) };

fn power() -> Option<&'static (Fadt, Option<(u8, u8)>)> {
    if !POWER.ready.load(Ordering::Acquire) {
        return None;
    }
    unsafe { (*POWER.known.get()).as_ref() }
}

/// Switch the machine off through ACPI S5. Returns when it cannot, or when the
/// power is still on after three seconds. Interrupts are off and the disks are
/// flushed: `power::poweroff` sees to both.
pub fn system_off() {
    let Some((fadt, Some(s5))) = power() else {
        println!("power: no ACPI S5 on this machine");
        return;
    };
    println!("power: S5, sleep types {} and {}", s5.0, s5.1);
    crate::uart::sync_output();
    if unsafe { acpi_s5::power_off(fadt, *s5) } {
        let until = crate::timer::deadline_us(3_000_000);
        while crate::timer::now() < until {
            core::hint::spin_loop();
        }
        println!("power: the machine is still on after 3 s");
    }
}

/// How long the firmware may take to hand power management over.
const ACPI_MODE_US: u64 = 300_000;
/// SCIs in a row that were not the power button before the line is masked. It
/// is level triggered: an event nobody here clears would hold core 0 for ever.
const STRAY_LIMIT: u32 = 64;
static STRAYS: AtomicU32 = AtomicU32::new(0);

/// Keep what `system_off` needs and take over the power button. Until an
/// operating system asks for ACPI mode the button belongs to the firmware,
/// which cuts the power at once, files written or not.
///
/// Once per boot on the boot core: a few dozen port accesses (about a
/// microsecond each) and the wait for the firmware to answer, normally a few
/// milliseconds and never more than [`ACPI_MODE_US`].
pub fn init_power(a: &Acpi) {
    let Some(fadt) = a.fadt else { return };
    unsafe { *POWER.known.get() = Some((fadt, a.s5)) };
    POWER.ready.store(true, Ordering::Release);
    let s5 = a.s5.map_or("no S5 in the tables", |_| "S5 known");
    let button = match power_button(a, &fadt) {
        Ok(gsi) => {
            println!("power: {s5}; button on interrupt {gsi}");
            return;
        }
        Err(why) => why,
    };
    println!("power: {s5}; button not used: {button}");
}

fn power_button(a: &Acpi, fadt: &Fadt) -> Result<u32, &'static str> {
    if fadt.hw_reduced {
        return Err("hardware-reduced ACPI");
    }
    let (Some(evt), Some(cnt)) = (fadt.pm1a_evt, fadt.pm1a_cnt) else {
        return Err("no PM1 registers");
    };
    if fadt.pm1_evt_len < 4 || fadt.sci == 0 {
        return Err("no PM1 events");
    }
    let half = fadt.pm1_evt_len as u64 / 2;
    unsafe {
        // Every general purpose event off and cleared: their methods are AML,
        // which nothing here runs, so one of them could never be answered.
        for (g, len) in fadt.gpe.into_iter().flatten() {
            let half = len as u64 / 2;
            for i in 0..half {
                write_gas(&byte_at(&g, half + i), 0);
                write_gas(&byte_at(&g, i), 0xFF);
            }
        }
        for g in [Some(evt), fadt.pm1b_evt].into_iter().flatten() {
            write_gas(&word_at(&g, half), 0);
            let status = word_at(&g, 0);
            write_gas(&status, read_gas(&status));
        }
        let cnt = word_at(&cnt, 0);
        if read_gas(&cnt) & SCI_EN == 0 && fadt.smi_cmd != 0 && fadt.acpi_enable != 0 {
            let port = Gas { space: Gas::SPACE_IO, bit_width: 8, bit_offset: 0, access: 1, address: fadt.smi_cmd as u64 };
            write_gas(&port, fadt.acpi_enable as u16);
            let until = crate::timer::deadline_us(ACPI_MODE_US);
            while read_gas(&cnt) & SCI_EN == 0 && crate::timer::now() < until {
                core::hint::spin_loop();
            }
        }
        if read_gas(&cnt) & SCI_EN == 0 {
            return Err("the firmware kept power management");
        }
    }
    // The SCI is an ISA interrupt number the MADT may move; unless it says
    // otherwise it is level triggered and active low (ACPI 6.5, 5.2.9).
    let moved = a.madt.overrides.iter().take(a.madt.n_override).find(|o| o.irq as u16 == fadt.sci);
    let (gsi, flags) = moved.map_or((fadt.sci as u32, 0), |o| (o.gsi, o.flags));
    let polarity = if flags & 3 == 1 { Polarity::High } else { Polarity::Low };
    let trigger = if flags >> 2 & 3 == 1 { Trigger::Edge } else { Trigger::Level };
    if crate::irq::x86::route_gsi(gsi, polarity, trigger, 0, crate::irq::x86::Handler::Entry(sci_irq, gsi as usize)).is_none() {
        return Err("its interrupt could not be routed");
    }
    unsafe { write_gas(&word_at(&evt, half), PWRBTN) };
    Ok(gsi)
}

/// The SCI: acknowledge what the PM1 blocks report and pass the power button
/// on as the power key. At most four port accesses, and only on a press.
fn sci_irq(gsi: usize) {
    let Some((fadt, _)) = power() else { return };
    let mut status = 0;
    for g in [fadt.pm1a_evt, fadt.pm1b_evt].into_iter().flatten() {
        let g = word_at(&g, 0);
        let s = unsafe { read_gas(&g) };
        if s != 0 {
            unsafe { write_gas(&g, s) };
        }
        status |= s;
    }
    if status & PWRBTN != 0 {
        STRAYS.store(0, Ordering::Relaxed);
        crate::input::press_power_key();
    } else if STRAYS.fetch_add(1, Ordering::Relaxed) + 1 == STRAY_LIMIT {
        crate::irq::x86::mask_gsi(gsi as u32, true);
        println!("power: button off, its interrupt line will not stay quiet");
    }
}
