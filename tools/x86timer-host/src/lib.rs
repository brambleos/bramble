//! Host tests for the x86 timer maths: `timer.rs` included by path, so the
//! checks run against exactly what the kernel builds. The hardware paths in
//! the kernel file are cfg'd to x86_64 and stubbed away here; only the pure
//! functions - the delta-to-count conversion, the frequency choice from
//! CPUID.15H and the HPET measurement arithmetic, and the next-deadline
//! rule - are exercised.
//!
//! Run: `timeout 120 ~/.cargo/bin/cargo test` in this directory. Nothing
//! here touches hardware.

#![cfg_attr(not(test), no_std)]
// These modules are the kernel's; the host checks exercise parts of them.
#![allow(dead_code)]

#[path = "../../../src/arch/x86_64/timer.rs"]
pub mod timer;

#[cfg(test)]
mod tests;