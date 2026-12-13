//! Host-side tests for the RTL8111 driver core.
//!
//! The driver modules are pure Rust; they take their register and DMA access
//! through traits, so the whole state machine runs here against fakes. The
//! `mii` module is Bramble's shared link-type module, included so the driver
//!'s `use super::mii` resolves exactly as it does in the kernel.

#![cfg_attr(not(test), no_std)]
#![allow(dead_code)]

#[path = "../../../src/net/mii.rs"]
pub mod mii;
#[path = "../../../src/net/rtl8111/mod.rs"]
pub mod rtl8111;

#[cfg(test)]
mod tests;
