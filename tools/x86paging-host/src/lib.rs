#![cfg_attr(not(test), no_std)]
#![allow(dead_code)]

#[path = "../../../src/arch/x86_64/msr.rs"]
mod msr;

#[path = "../../../src/arch/x86_64/paging.rs"]
mod paging;

#[path = "../../../src/arch/x86_64/memmap.rs"]
mod memmap;

#[path = "../../../src/arch/x86_64/tramp_page.rs"]
mod tramp_page;

#[cfg(test)]
mod tests;
