//! Host-side tests for the pure parts of the Intel processor layer.

#![cfg_attr(not(test), no_std)]
#![allow(dead_code)]

#[path = "../../../src/arch/x86_64/port.rs"]
pub mod port;
#[path = "../../../src/arch/x86_64/serial.rs"]
pub mod serial;
#[path = "../../../src/arch/x86_64/msr.rs"]
pub mod msr;
#[path = "../../../src/arch/x86_64/cpuid.rs"]
pub mod cpuid;
#[path = "../../../src/arch/x86_64/cr.rs"]
pub mod cr;
#[path = "../../../src/arch/x86_64/rtc.rs"]
pub mod rtc;
#[path = "../../../src/arch/x86_64/reset.rs"]
pub mod reset;
#[path = "../../../src/arch/x86_64/pstate.rs"]
pub mod pstate;

#[cfg(test)]
mod tests;
