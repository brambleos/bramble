//! Intel64 (x86_64) processor layer for the Dell Wyse 5070 (Gemini Lake).
//! Implements the interface in docs/arch.md. Porting status: stage 1 - the
//! kernel builds, starts from the UEFI loader and prints its first line;
//! GDT/IDT loading, page tables, the APIC timer, IPIs and MWAIT wake-up
//! arrive with the later stage-1 steps and replace the marked minima.
//!
//! Sibling files owned by other porting work, wired in here: `port`,
//! `serial`, `msr`, `paging`, `memmap`, `gdt`, `idt`, `linux_abi`,
//! `syscall_adapter`.

// Step 9 (cores 1-3): ap.rs with the trampoline (smpboot), the ICR (apic)
// and the TSC helpers smpboot uses (hpet). Step 8 wires apic/hpet further;
// these declarations are already here, do not add them a second time.
/// WFE/pause resumption: how far the program counter moves past the
/// instruction that parked. AArch64 is fixed-width; on x86 the SYSCALL
/// return takes RIP from RCX and pause needs nothing, so zero.
pub const WFX_PC_ADVANCE: u64 = 0;

pub mod ap;
pub mod apic;
pub mod hpet;
pub mod smpboot;
pub mod tramp_page;
pub mod cache;
pub mod devices;
pub mod cpu;
pub mod cpuid;
pub mod cr;
pub mod entry;
pub mod exception;
pub mod fiber;
pub mod firmware;
pub mod gdt;
pub mod idt;
pub mod idle;
pub mod ioapic;
pub mod linux_abi;
pub mod syscall_adapter;
pub mod user;
pub mod user_regs;
pub mod signal;
// memmap.rs is another agent's file; its clippy cleanups belong with it, so
// the declaration site quiets them instead of editing across the boundary.
#[allow(clippy::len_without_is_empty, clippy::new_without_default)]
pub mod memmap;
pub mod mmu;
pub mod msr;
pub mod paging;
pub mod pci_cfg;
pub mod port;
pub mod pstate;
pub mod rng;
#[cfg(feature = "wyse")]
pub mod rtc;
#[cfg(any(feature = "qemu-exit", feature = "sim"))]
pub mod semihost;
pub mod serial;
pub mod start;
pub mod timer;

core::arch::global_asm!(include_str!("boot.S"));

