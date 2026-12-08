#![no_std]
#![no_main]

use rt as _;

const KERNEL: u64 = 0x4028_0000;

#[unsafe(no_mangle)]
extern "C" fn main() -> i32 {
    unsafe { core::arch::asm!("blr {a}", a = in(reg) KERNEL, clobber_abi("C")) };
    0
}
