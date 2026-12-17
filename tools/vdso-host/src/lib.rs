//! Host tests for the vDSO data page (plan 3.3): its layout, and the arithmetic
//! the image performs.
//!
//! The image itself is machine code and is checked on hardware by
//! `apps/timebench`, which compares what it returns against the system call.
//! What can be checked here, and must be, is the maths both sides run: the
//! page layout, the multiply-and-shift that replaces the kernel's divide, and
//! the coarse-clock truncation. The file under test is the same text the kernel
//! and the image compile.
//!
//! Run: `timeout 120 ~/.cargo/bin/cargo test` in this directory.

#![cfg_attr(not(test), no_std)]
#![allow(dead_code)]

#[path = "../../../src/vdso/page.rs"]
pub mod page;

#[cfg(test)]
mod tests;
