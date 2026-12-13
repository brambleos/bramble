//! Host checks for the Intel interrupt backend: `src/irq/x86.rs` and the
//! `wyse` side of `src/irq/mod.rs` included by path, next to the real
//! `src/pci.rs` and `src/arch/x86_64/ioapic.rs` they talk to, so the checks
//! run against exactly what the kernel builds.
//!
//! Run: `~/.cargo/bin/cargo test` in this directory. Nothing here touches
//! hardware or spins: the table, the allocation, the dispatch decision and the
//! two encodings (MSI and redirection entry) are all values. What the kernel
//! would do to the local APIC goes through the `Lapic` seam, and the tests
//! hand in a recorder instead - the same seam the boot code fills from
//! `apic.rs`.
//!
//! The crate builds with the `wyse` board feature on by default, which is how
//! `src/irq/mod.rs` picks this backend and how the checks see the same
//! `Source` enum the Wyse kernel does.

#![cfg_attr(not(test), no_std)]
#![cfg_attr(not(test), no_main)]
#![allow(internal_features)]
// These modules are the kernel's; the host checks exercise parts of them.
#![allow(dead_code)]

extern crate alloc;

#[path = "../../../src/pci.rs"]
mod pci;

#[path = "../../../src/arch/x86_64/ioapic.rs"]
mod ioapic;

// The two crate-root names `irq` reaches for on this board. The timer tick is
// counted so a check can see the dispatch reached the kernel's timer, and the
// event-broadcast stub counts too because the shared path calls it last.
mod timer {
    use core::sync::atomic::{AtomicU64, Ordering};

    static TICKS: AtomicU64 = AtomicU64::new(0);

    pub fn on_irq() {
        TICKS.fetch_add(1, Ordering::Relaxed);
    }

    pub fn ticks() -> u64 {
        TICKS.load(Ordering::Relaxed)
    }
}

mod cpu {
    use core::sync::atomic::{AtomicU64, Ordering};

    static SEVL: AtomicU64 = AtomicU64::new(0);

    pub fn sevl() {
        SEVL.fetch_add(1, Ordering::Relaxed);
    }

    pub fn events() -> u64 {
        SEVL.load(Ordering::Relaxed)
    }
}

#[path = "../../../src/irq/mod.rs"]
pub mod irq;

#[cfg(test)]
mod tests;
