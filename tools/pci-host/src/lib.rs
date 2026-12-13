#![cfg_attr(not(test), no_std)]
#![allow(dead_code)]

#[path = "../../../src/pci.rs"]
mod pci;

#[cfg(test)]
mod tests;
