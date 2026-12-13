//! Processor layer. One module per instruction set; exactly one is compiled.
//!
//! The shared kernel refers to the active processor layer through the crate
//! root (`crate::cpu`, `crate::mmu`, ...) which re-exports this module's
//! contents, so call sites do not name the processor. The interface a
//! processor layer must provide is documented in docs/arch.md.

#[cfg(target_arch = "aarch64")]
mod aarch64;
#[cfg(target_arch = "aarch64")]
pub use aarch64::*;

#[cfg(target_arch = "x86_64")]
mod x86_64;
#[cfg(target_arch = "x86_64")]
pub use x86_64::*;

#[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
compile_error!("no processor layer for this target architecture");
