//! Reboot and power off. `system_reset` runs the order in
//! [`reset`]: the ACPI FADT reset register if the entry code stored one
//! with [`set_reset_register`] after parsing the FADT, then 0xCF9, then the
//! keyboard controller, then a triple fault. The register lives in atomics, not
//! a lock: it is written once at boot, read at reboot possibly from another
//! core, and a lock could deadlock the very path that must always work.
//! system_off returns without effect - the shared power code then halts each
//! core with the message, which on the 5070 leaves the box on, as planned.

use core::sync::atomic::{AtomicU64, AtomicU8, Ordering};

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

/// STAGE (step 10): ACPI power off.
pub fn system_off() {}
