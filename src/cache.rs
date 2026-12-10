use core::arch::asm;

use crate::cpu::sysreg;

pub fn dcache_line() -> usize {
    4 << ((sysreg!(ctr_el0) >> 16) & 0xf)
}

pub fn clean_invalidate(addr: usize, len: usize) {
    let line = dcache_line();
    let end = addr + len;
    let mut a = addr & !(line - 1);
    while a < end {
        unsafe { asm!("dc civac, {}", in(reg) a, options(nostack, preserves_flags)) };
        a += line;
    }
    unsafe { asm!("dsb sy", options(nostack, preserves_flags)) };
}

pub fn clean(addr: usize, len: usize) {
    let line = dcache_line();
    let end = addr + len;
    let mut a = addr & !(line - 1);
    while a < end {
        unsafe { asm!("dc cvac, {}", in(reg) a, options(nostack, preserves_flags)) };
        a += line;
    }
    unsafe { asm!("dsb sy", options(nostack, preserves_flags)) };
}

pub fn invalidate(addr: usize, len: usize) {
    let line = dcache_line();
    let end = addr + len;
    let mut a = addr & !(line - 1);
    while a < end {
        unsafe { asm!("dc ivac, {}", in(reg) a, options(nostack, preserves_flags)) };
        a += line;
    }
    unsafe { asm!("dsb sy", options(nostack, preserves_flags)) };
}

pub fn invalidate_icache() {
    unsafe { asm!("ic ialluis", "dsb ish", "isb", options(nostack, preserves_flags)) };
}
