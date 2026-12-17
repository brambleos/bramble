//! Host-side tests for `arch/x86_64/user.rs`, the ring 3 entry and
//! exit. The file is included by path exactly as the kernel builds
//! it; the pure halves - the RFLAGS/SPSR translation, the ESR/FAR
//! synthesis, the register views and the frame layout - are tested
//! here, on any host, with no x86 in sight.
//!
//! The kernel target wants no main; the host test harness provides
//! its own. The x86-only halves (the entry assembly, the FXSAVE
//! image, the MSR setup) compile for the kernel target and are
//! exercised on the Wyse when the ring 3 window opens.

#![cfg_attr(not(test), no_std)]
#![cfg_attr(not(test), no_main)]
#![allow(internal_features)]
#![allow(dead_code)]

pub extern crate alloc;

#[path = "../../../src/arch/x86_64/user.rs"]
mod user;

/// Where the kernel re-exports the user frame.
pub mod exception {
    pub use crate::user::Regs;
}

#[path = "../../../src/arch/x86_64/user_regs.rs"]
mod user_regs;

#[path = "../../../src/arch/x86_64/cr.rs"]
mod cr;

#[path = "../../../src/arch/x86_64/msr.rs"]
mod msr;

#[path = "../../../src/arch/x86_64/gdt.rs"]
mod gdt;

#[path = "../../../src/arch/x86_64/idt.rs"]
mod idt;

// The SYSCALL dispatcher drives the adapter over the task's own tables,
// so the host build links the real translation tables and the real
// adapter; the paging module is a constants shim, since a host process
// has no page tables to walk and the tests never call the memory hooks
// on a real address.
#[path = "../../../src/arch/x86_64/linux_abi.rs"]
mod linux_abi;

#[path = "../../../src/arch/x86_64/syscall_adapter.rs"]
mod syscall_adapter;

pub mod paging {
    pub const PRESENT: u64 = 1 << 0;
    pub const WRITABLE: u64 = 1 << 1;
    pub const USER: u64 = 1 << 2;
    pub const LARGE: u64 = 1 << 7;
    pub const GLOBAL: u64 = 1 << 8;
    pub const NX: u64 = 1 << 63;
    pub const PAGE: u64 = 0x1000;
    pub const FRAME: u64 = !0xFFF;
    pub const KERNEL_FIRST: usize = 256;
    pub mod tlb {
        /// The host build never loads a root.
        ///
        /// # Safety
        /// Test-only no-op.
        #[inline]
        pub unsafe fn invlpg(_va: u64) {}
        /// The host build never loads a root.
        ///
        /// # Safety
        /// Test-only no-op.
        #[inline]
        pub unsafe fn reload_cr3(_cr3: u64) {}
    }
}

/// The trap entry timestamps the round trip; the host clock stands in.
pub mod timer {
    pub fn now() -> u64 {
        0
    }
    pub fn ticks_to_us(t: u64) -> u64 {
        t
    }
}

pub use user::*;

#[cfg(test)]
mod tests;

#[cfg(test)]
mod regs_tests;
