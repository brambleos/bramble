//! Host tests for the package thermal decision: `thermal.rs` included by path,
//! so the checks run against exactly what the kernel builds. The decision is
//! pure - temperatures and limits in, an action out - with no hardware, so it
//! runs here on the host. The machine part (the MSR reads, the APIC LVT, the
//! power-off) is compiled only for the kernel, not here.
//!
//! Run: `timeout 120 ~/.cargo/bin/cargo test` in this directory. Nothing here
//! touches hardware.

#![cfg_attr(not(test), no_std)]
#![allow(dead_code)]

// The policy uses `alloc::String` and `format!`; link it in both the no-std
// (host build) and the std (test) configurations.
extern crate alloc;

#[path = "../../../src/thermal.rs"]
pub mod thermal;

#[cfg(test)]
mod tests;
