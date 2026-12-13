//! Armv8-A (AArch64) processor layer: boot trampoline, exception vectors,
//! system registers, MMU and caches, generic timer, core start-up, context
//! switch and semihosting. See docs/arch.md for the interface this satisfies.

/// WFE resumption: AArch64 is fixed-width, the advance past a WFE is 4.
pub const WFX_PC_ADVANCE: u64 = 4;

pub mod cache;
pub mod cpu;
pub mod exception;
pub mod fiber;
pub mod firmware;
pub mod mmu;
pub mod start;
#[cfg(any(feature = "qemu-exit", feature = "sim"))]
pub mod semihost;
pub mod timer;

core::arch::global_asm!(include_str!("boot.s"));
