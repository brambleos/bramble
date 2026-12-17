//! Host-side tests for the RTL8111 driver core.
//!
//! The driver modules are pure Rust; they take their register and DMA access
//! through traits, so the whole state machine runs here against fakes. The
//! `mii` module is Bramble's shared link-type module, included so the driver
//!'s `use super::mii` resolves exactly as it does in the kernel.

#![cfg_attr(not(test), no_std)]
#![allow(dead_code)]

extern crate alloc;

/// The driver core prints its bounded receive trace through `crate::println!`,
/// which in the kernel goes to the console. Here it goes to the test output when
/// a test asks for it (`--nocapture`) and nowhere at all otherwise, so the ring
/// tests stay quiet.
#[macro_export]
macro_rules! println {
    ($($t:tt)*) => {{
        #[cfg(test)]
        std::println!($($t)*);
    }};
}

/// The driver core's one kernel-log line (a ring not empty at reset) resolves
/// here; the host keeps nothing, so the trace is inert.
pub mod console {
    pub fn log_line(_s: &str) {}
}

/// The driver core's tick conversions resolve here; the host passes plain
/// microsecond timestamps, so a tick is a microsecond.
pub mod timer {
    pub fn us_to_ticks(us: u64) -> u64 {
        us
    }
}

#[path = "../../../src/net/mii.rs"]
pub mod mii;
#[path = "../../../src/net/rtl8111/mod.rs"]
pub mod rtl8111;

#[cfg(test)]
mod tests;
