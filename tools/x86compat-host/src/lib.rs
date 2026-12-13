//! Host tests for the x86_64 user-register compat layer. The real
//! `user_regs.rs` is pulled in by path so the tests exercise the kernel
//! code; a minimal `Regs` mock stands in for the kernel's frame, whose
//! only fields the layer reads are listed in docs/userspace-x86.md.
#![cfg_attr(not(test), no_std)]
extern crate alloc;

#[path = "exception.rs"]
pub mod exception;
#[path = "../../../src/arch/x86_64/user_regs.rs"]
pub mod user_regs;

#[cfg(test)]
mod tests;
