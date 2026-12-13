#![no_std]
#![no_main]

use rt as _;

const KERNEL: u64 = 0x4028_0000;

#[unsafe(no_mangle)]
extern "C" fn main() -> i32 {
    #[cfg(target_arch = "aarch64")]
    {
        let v: u64;
        unsafe { core::arch::asm!("ldr {v}, [{a}]", a = in(reg) KERNEL, v = out(reg) v) };
        v as i32
    }
    #[cfg(target_arch = "x86_64")]
    {
        let v: u64;
        unsafe { core::arch::asm!("mov {v}, [{a}]", a = in(reg) KERNEL, v = out(reg) v) };
        v as i32
    }
}
