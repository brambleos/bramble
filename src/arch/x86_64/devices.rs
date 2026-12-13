//! Stage 2 device bring-up, in the place the Wyse boot sequence has for it.
//!
//! `entry_main` calls [`init`] after the cores are online and before the self
//! tests run, and [`after_ready`] after the ready line. That is the whole of
//! this file: an ordered list of one-line calls, one per driver, so the order
//! the plan sets is written down in one place and every agent's edit is a single
//! line of its own.
//!
//! Order, and why: PCI first, because every other device here hangs off the bus
//! and needs its function, its BAR window and its vector from the scan. Then the
//! controllers, in the order their drivers can report something useful: USB, the
//! eMMC, SATA, then the clock. A driver that fails prints one line and returns;
//! nothing in this list can stop the boot.
//!
//! Cost: one pass over the bus and one bring-up per controller, once, on core 0,
//! before the ready line. `after_ready` runs after it, off the critical path.

/// Enumerate the bus and bring up the controllers that need it. Called once,
/// from `entry_main`, with every core online and its local APIC armed, so a
/// message can name any of them.
pub fn init(acpi: &crate::acpi::Acpi) {
    crate::pci::init(acpi);
    crate::usb::init_pci();
    // The eMMC behind the SD host controller (8086:31cc on the 5070): one
    // claim, MSI first with an INTx fallback, ADMA2, interrupt-driven.
    // Cost: a bounded boot-time bring-up, once on core 0; the interrupt
    // lands on the core its message names, and completions wait with
    // sti;hlt, so core 0 only pays the initial command round-trips.
    crate::sd::init(acpi);
    crate::ahci_pci::init();
    // slot: ahci (agent 15)
    // slot: rtc/clock (agent 16)
    // The battery-backed clock seeds the wall clock before anything else
    // prints a date; the FADT century register, when the firmware has one,
    // says which century the CMOS year counts from. Cost: one bounded CMOS
    // read, a couple of dozen port accesses.
    crate::rtc::init(acpi.fadt.as_ref().and_then(|f| f.century_index));
}

/// What runs after the kernel has said it is ready: the filesystem that holds
/// the user's files, then the shell. Both wait for the controllers above, and
/// neither is on the way to the ready line.
pub fn after_ready() {
    crate::vfs::after_ready();
    // slot: shell session (agent 19)
}
