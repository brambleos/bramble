//! Power facade for the Wyse build. The Pi layer (src/power.rs) owns the
//! BCM2835 watchdog and the mailbox-driven panic screen; here those seams
//! are honest no-ops: the Wyse has no boot watchdog, and firmware.rs already
//! routes reboot and power-off through the ACPI reset register and the
//! 0xCF9 fallback (reset.rs). Cost: nothing — each call is an inlined unit.

/// The Pi watchdog does not exist here; shared code guards on the bool.
pub fn watchdog_start(_seconds: u32) -> bool {
    false
}

pub fn watchdog_pet(_seconds: u32) {}

/// Restart through the firmware layer: ACPI FADT register if the boot found
/// one, else the 0xCF9 port step (firmware::system_reset logs the choice).
pub fn reboot() -> ! {
    crate::arch::firmware::system_reset();
    crate::arch::entry::halt()
}

/// A trap is already fatal here: print where it happened and stop the core.
pub fn panic(info: &core::panic::PanicInfo) -> ! {
    crate::arch::entry::entry_panic(info)
}

/// S5 via ACPI is wired when the shutdown step lands; until then, halt.
pub fn poweroff() -> ! {
    crate::arch::entry::halt()
}
