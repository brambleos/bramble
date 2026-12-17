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

use crate::println;

/// Enumerate the bus and bring up the controllers that need it. Called once,
/// from `entry_main`, with every core online and its local APIC armed, so a
/// message can name any of them.
pub fn init(acpi: &crate::acpi::Acpi) {
    println!("{}", crate::arch::x86_64::mmu::context_line());
    println!("{}", crate::arch::x86_64::mmu::xsave_line());
    crate::pci::init(acpi);
    // Claim a top-level page table for every slot a physical address can name,
    // now that the BARs the firmware assigned are known and before any driver has
    // mapped one. Cost: a few dozen frames, once, on core 0. Without it a driver
    // mapping a BAR after the first program ran would meet `Error::Closed`,
    // because a kernel mapping no program can see is refused by then.
    let (kept, made, refused) = crate::arch::x86_64::mmu::prepopulate_kernel_pdpts();
    println!("mmu: kernel root pre-populated: {kept} slots already, {made} tables added, {refused} refused");
    // The controller comes up and its messages are armed here; the devices are
    // found by the first `usb::poll` of the shell's run loop, so a stick that
    // answers nothing cannot hold the ready line. `usb::report_after_scan` prints
    // what came up, once, from that same pass.
    crate::usb::init_pci();
    crate::splash::step(crate::splash::Step::Usb);
    // The eMMC behind the SD host controller (8086:31cc on the 5070): one
    // claim, MSI first with an INTx fallback, ADMA2, interrupt-driven.
    // Cost: a bounded boot-time bring-up, once on core 0; the interrupt
    // lands on the core its message names, and completions wait with
    // sti;hlt, so core 0 only pays the initial command round-trips.
    crate::sd::init(acpi);
    crate::ahci_pci::init();
    crate::splash::step(crate::splash::Step::Storage);
    // slot: ahci (agent 15)
    // HD Audio (8086:2668 on the 5070): the boot path claims the function, routes
    // one message to a run core, and puts the controller into reset. Everything
    // that can wait - the reset's completion, the two rings, every codec verb - is
    // `finish` below, and the walk itself is driven by the response message, so no
    // core spins on a codec. Cost on the ready line: one claim, one vector, one
    // register write.
    crate::hda::kern::init();
    // slot: hda (agent 1900)
    // slot: net (agent 12)
    // Wired Ethernet: claim the NIC, walk its capabilities, stand up its queues
    // and program its vectors. Cost: one bring-up per card, once, on core 0; the
    // packets are interrupt work on the core each card's message names.
    crate::net::init_pci();
    crate::splash::step(crate::splash::Step::Network);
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
    // The second half of HD Audio: lift the controller out of reset and arm the
    // state machine. Two register accesses, and the run loop and the response
    // message do everything else. Last, because the user's filesystem is what the
    // shell session waits on.
    crate::hda::kern::finish();
    // slot: hda, second half (out of reset, rings, codec walk)
    // slot: shell session (agent 19)
}
