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

const CTR_DIC: u64 = 1 << 29;
const CTR_L1IP_PIPT: u64 = 0b11;
const CODE_BY_LINE_MAX: usize = 64 << 10;

pub fn sync_code(addr: usize, len: usize) {
    clean_invalidate(addr, len);
    let ctr = sysreg!(ctr_el0);
    if ctr & CTR_DIC != 0 {
        unsafe { asm!("dsb ish", "isb", options(nostack, preserves_flags)) };
        return;
    }
    if (ctr >> 14) & 0b11 != CTR_L1IP_PIPT || len > CODE_BY_LINE_MAX {
        invalidate_icache();
        return;
    }
    let line = 4usize << (ctr & 0xf);
    let end = addr + len;
    let mut a = addr & !(line - 1);
    while a < end {
        unsafe { asm!("ic ivau, {}", in(reg) a, options(nostack, preserves_flags)) };
        a += line;
    }
    unsafe { asm!("dsb ish", "isb", options(nostack, preserves_flags)) };
}
