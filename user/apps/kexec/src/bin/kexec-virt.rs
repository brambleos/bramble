#![no_std]
#![no_main]

use rt as _;

const KERNEL: u64 = 0x4028_0000;

#[unsafe(no_mangle)]
extern "C" fn main() -> i32 {
    #[cfg(target_arch = "aarch64")]
    unsafe {
        core::arch::asm!("blr {a}", a = in(reg) KERNEL, clobber_abi("C"))
    };
    #[cfg(target_arch = "x86_64")]
    {
        // The x86_64 equivalent of `blr <kernel>`: call the kernel address
        // through a function pointer; the instruction fetch faults.
        let f: extern "C" fn() =
            unsafe { core::mem::transmute(KERNEL as *const u8 as usize) };
        f();
    }
    0
}
