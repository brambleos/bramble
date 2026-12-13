#![no_std]
#![no_main]

use rt as _;

#[unsafe(no_mangle)]
extern "C" fn main() -> i32 {
    #[cfg(target_arch = "aarch64")]
    unsafe {
        core::arch::asm!("udf #0")
    };
    #[cfg(target_arch = "x86_64")]
    unsafe {
        core::arch::asm!("ud2")
    };
    0
}
