#![cfg_attr(not(test), no_std)]
#![allow(dead_code)]

#[path = "../../../src/arch/x86_64/signal.rs"]
mod signal;

#[cfg(test)]
mod tests;