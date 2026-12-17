#![cfg_attr(not(test), no_std)]
#![allow(dead_code)]

extern crate alloc;

#[path = "../../../src/acpi.rs"]
mod acpi;

#[path = "../../../src/acpi_s5.rs"]
mod acpi_s5;

#[cfg(test)]
mod tests;
