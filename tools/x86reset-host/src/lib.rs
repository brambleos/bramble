//! Host tests for the restart path: `reset.rs` (and the `port`/`cr` helpers
//! it names through `crate::arch::x86_64`) included by path, so the checks
//! run against exactly what the kernel builds. The encoders and the plan are
//! pure values; the hardware paths are cfg'd to x86_64, compiled here on the
//! x86_64 host run and exercised on real (emulated) silicon by the boot test.
//!
//! Run: `~/.cargo/bin/cargo test` in this directory, on either arch.

#![cfg_attr(not(test), no_std)]
#![cfg_attr(not(test), no_main)]
#![allow(internal_features)]
// These modules are the kernel's; the host checks exercise parts of them.
#![allow(dead_code)]

#[path = "../../../src/arch/x86_64/port.rs"]
pub mod port;

#[path = "../../../src/arch/x86_64/cr.rs"]
pub mod cr;

// The kernel path `reset.rs` uses for its helpers, rebuilt from the two above.
#[allow(unused_imports)]
mod arch {
    pub mod x86_64 {
        pub use crate::cr;
        pub use crate::port;
    }
}

#[path = "../../../src/arch/x86_64/reset.rs"]
mod reset;

#[cfg(test)]
mod tests;
