#![no_std]
#![no_main]

use rt as _;

#[unsafe(no_mangle)]
extern "C" fn main() -> i32 {
    unsafe { core::arch::asm!("udf #0") };
    0
}
