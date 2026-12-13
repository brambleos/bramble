//! Host tests for the Intel GDT, TSS and IDT: `gdt.rs` and `idt.rs`
//! included by path, so they test exactly what the kernel builds.
//!
//! Run: `timeout 120 ~/.cargo/bin/cargo test` in this directory. Nothing
//! here spins; every check is a pure computation over the structures or
//! over the trap stub text.
//!
//! The trap stubs run on real hardware, not here, so what this crate can
//! check is the two things the task names: that the common code is
//! reachable from the stubs, and that the stubs push the dummy error code
//! where they must. Those are checks over `TRAP_ASM`, the assembler text
//! that the kernel really assembles, and they check it completely: the
//! tests parse the macro and the vector list rather than trusting a count.

#![cfg_attr(not(test), no_std)]
// The kernel target wants no main; the host test harness provides its own.
#![cfg_attr(not(test), no_main)]
// offset_of! through a repr(C) type: internal_features is the crate
// attribute gate, and repr(C) is exactly what makes it sound here.
#![allow(internal_features)]
// These modules are the kernel's; not every item is used by the
// host checks yet, and none of them is dead.
#![allow(dead_code)]

pub extern crate alloc;

#[path = "../../../src/arch/x86_64/gdt.rs"]
mod gdt;

#[path = "../../../src/arch/x86_64/idt.rs"]
mod idt;

#[cfg(test)]
mod tests;
