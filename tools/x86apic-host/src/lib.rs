//! Host tests for the interrupt-controller and start-up layer: `apic.rs`,
//! `ioapic.rs`, `hpet.rs` and `smpboot.rs` included by path, so the checks
//! run against exactly what the kernel builds.
//!
//! Run: `timeout 120 ~/.cargo/bin/cargo test` in this directory. Nothing
//! here touches hardware or spins: the encoders, the calibration math and
//! the trampoline page layout are all pure values.

#![cfg_attr(not(test), no_std)]
#![cfg_attr(not(test), no_main)]
#![allow(internal_features)]
// These modules are the kernel's; the host checks exercise parts of them.
#![allow(dead_code)]

extern crate alloc;

#[path = "../../../src/arch/x86_64/msr.rs"]
mod msr;

#[path = "../../../src/arch/x86_64/port.rs"]
mod port;

#[path = "../../../src/arch/x86_64/apic.rs"]
mod apic;

#[path = "../../../src/arch/x86_64/ioapic.rs"]
mod ioapic;

#[path = "../../../src/arch/x86_64/hpet.rs"]
mod hpet;

#[path = "../../../src/arch/x86_64/smpboot.rs"]
mod smpboot;

#[cfg(test)]
mod tests;
