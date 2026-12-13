//! Host tests for the boot real-time clock and the pure GPT boot-partition
//! finder: `arch/x86_64/rtc.rs` and `src/gpt.rs` included by path, so the
//! checks run against exactly what the kernel builds.
//!
//! Run: `~/.cargo/bin/cargo test --target aarch64-apple-darwin` in this
//! directory. Nothing here touches hardware: the CMOS side is driven
//! through injected register readers, the GPT side through tables built
//! in the test.

#![cfg_attr(not(test), no_std)]
#![cfg_attr(not(test), no_main)]
#![allow(dead_code)]

#[path = "../../../src/arch/x86_64/rtc.rs"]
pub mod rtc;

#[path = "../../../src/gpt.rs"]
pub mod gpt;

#[cfg(test)]
mod tests;