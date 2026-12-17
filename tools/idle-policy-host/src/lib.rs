//! Host tests for the deep-idle picker: `idle_policy.rs` included by path,
//! so the checks run against exactly what the kernel builds. The picker is
//! pure microsecond arithmetic - no stubs, no hardware.
//!
//! Run: `timeout 120 ~/.cargo/bin/cargo test` in this directory. Nothing
//! here touches hardware.

#![cfg_attr(not(test), no_std)]
#![allow(dead_code)]

#[path = "../../../src/idle_policy.rs"]
pub mod idle_policy;

#[cfg(test)]
mod tests;
