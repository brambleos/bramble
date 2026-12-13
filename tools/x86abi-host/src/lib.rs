#![cfg_attr(not(test), no_std)]

#[path = "../../../src/arch/x86_64/linux_abi.rs"]
pub mod linux_abi;
#[path = "../../../src/arch/x86_64/syscall_adapter.rs"]
pub mod syscall_adapter;

#[cfg(test)]
mod tests;
#[cfg(test)]
mod adapter_tests;
