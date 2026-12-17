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

    pub fn cpuid(_leaf: u32, _sub: u32) -> (u32, u32, u32, u32) {
        (0, 0, 0, 0)
    }
}

/// Stand-ins for the kernel's x86 layer that `irq/x86.rs` names: the core
/// limit, and a local APIC reported as disabled so `init_core` touches no
/// hardware on the host.
pub mod arch {
    pub mod ap {
        pub const MAX_CORES: usize = 4;
    }
}

pub mod apic {
    #[derive(Clone, Copy, PartialEq, Eq)]
    pub enum Kind {
        Disabled,
    }

    pub fn kind() -> Kind {
        Kind::Disabled
    }

    pub struct TimerCaps;

    impl TimerCaps {
        pub fn from_cpuid(_ecx1: u32, _eax6: u32) -> Self {
            TimerCaps
        }
    }

    pub struct Lint;

    impl Lint {
        pub const MASKED: Lint = Lint;
    }

    /// # Safety
    /// None on the host: it does nothing.
    pub unsafe fn init_core(_svr: u8, _timer: u8, _caps: TimerCaps, _lint0: Lint, _lint1: Lint) {}
}

/// Stand-in for the kernel's smp layer: records which cores were marked as
/// taking device interrupts.
pub mod smp {
    use core::sync::atomic::{AtomicU64, Ordering};

    static SERVE: AtomicU64 = AtomicU64::new(0);

    pub fn serve_irqs(core: usize) {
        SERVE.fetch_or(1 << core, Ordering::Relaxed);
    }

    pub fn serving_mask() -> u64 {
        SERVE.load(Ordering::Relaxed)
    }
}

#[path = "../../../src/irq/mod.rs"]
pub mod irq;

#[cfg(test)]
mod tests;
