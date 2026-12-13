//! Host tests for the Intel display engine Phase 1 layer:
//! `src/igd/*` included by path, so the checks run against exactly
//! what the kernel builds.
//!
//! Run: `timeout 120 ~/.cargo/bin/cargo test` in this directory.
//! Nothing touches hardware: every register access goes to the fake
//! window in `tests`, and every test bounds itself by construction.

#![cfg_attr(not(test), no_std)]
#![allow(internal_features)]
// The kernel modules include parts only the driver proper uses.
#![allow(dead_code)]

extern crate alloc;

#[path = "../../../src/igd/mod.rs"]
pub mod igd;

#[cfg(test)]
mod tests;
