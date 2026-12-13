#![no_std]
#![no_main]

use rt as _;

#[unsafe(no_mangle)]
extern "C" fn main() -> i32 {
    #[cfg(target_arch = "aarch64")]
    {
        let v: u64;
        unsafe { core::arch::asm!("mov {a}, #0", "ldr {v}, [{a}]", a = out(reg) _, v = out(reg) v) };
        v as i32
    }
    #[cfg(target_arch = "x86_64")]
    {
        let v: u64;
        unsafe { core::arch::asm!("mov {v}, [{a}]", a = in(reg) 0u64, v = out(reg) v) };
        v as i32
    }
}
