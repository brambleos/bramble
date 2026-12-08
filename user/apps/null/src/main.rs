#![no_std]
#![no_main]

use rt as _;

#[unsafe(no_mangle)]
extern "C" fn main() -> i32 {
    let v: u64;
    unsafe { core::arch::asm!("mov {a}, #0", "ldr {v}, [{a}]", a = out(reg) _, v = out(reg) v) };
    v as i32
}
