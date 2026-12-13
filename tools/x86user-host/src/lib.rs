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

#[path = "../../../src/arch/x86_64/cr.rs"]
mod cr;

#[path = "../../../src/arch/x86_64/msr.rs"]
mod msr;

#[path = "../../../src/arch/x86_64/gdt.rs"]
mod gdt;

#[path = "../../../src/arch/x86_64/idt.rs"]
mod idt;

pub use user::*;

#[cfg(test)]
mod tests;
