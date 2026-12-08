use core::arch::asm;

macro_rules! sysreg {
    ($name:ident) => {{
        let v: u64;
        unsafe {
            core::arch::asm!(concat!("mrs {}, ", stringify!($name)), out(reg) v, options(nostack, preserves_flags))
        };
        v
    }};
}

macro_rules! set_sysreg {
    ($name:ident, $v:expr) => {{
        let v: u64 = $v;
        core::arch::asm!(concat!("msr ", stringify!($name), ", {}"), in(reg) v, options(nostack, preserves_flags))
    }};
}

pub(crate) use set_sysreg;
pub(crate) use sysreg;

pub fn hwcap() -> (u64, u64) {
    let pfr0 = sysreg!(id_aa64pfr0_el1);
    let isar0 = sysreg!(id_aa64isar0_el1);
    let isar1 = sysreg!(id_aa64isar1_el1);
    let field = |v: u64, at: u64| (v >> at) & 0xF;
    let fp = field(pfr0, 16) != 0xF;
    let advsimd = field(pfr0, 20) != 0xF;
    let mut hwcap = 0;
    if fp {
        hwcap |= 1 << 11;
    }
    if advsimd {
        hwcap |= 1 << 12;
    }
    if field(isar1, 16) >= 1 {
        hwcap |= 1 << 1;
    }
    let mut hwcap2 = 0;
    if field(isar0, 4) >= 1 {
        hwcap2 |= 1 << 5;
    }
    if field(isar0, 8) >= 2 {
        hwcap2 |= 1 << 13;
    }
    (hwcap, hwcap2)
}

#[inline(always)]
pub fn irq_save() -> u64 {
    let daif: u64;
    unsafe { asm!("mrs {}, daif", "msr daifset, #2", out(reg) daif, options(nostack, preserves_flags)) };
    daif
}

#[inline(always)]
pub fn irq_restore(daif: u64) {
    unsafe { asm!("msr daif, {}", in(reg) daif, options(nostack, preserves_flags)) };
}

#[inline(always)]
pub fn irq_enable() {
    unsafe { asm!("msr daifclr, #2", options(nostack, preserves_flags)) };
}

#[inline(always)]
pub fn irq_disable() {
    unsafe { asm!("msr daifset, #2", options(nostack, preserves_flags)) };
}

#[inline(always)]
pub fn wfi() {
    unsafe { asm!("wfi", options(nostack, preserves_flags)) };
}

#[inline(always)]
pub fn wfe() {
    unsafe { asm!("wfe", options(nostack, preserves_flags)) };
}

#[inline(always)]
pub fn isb() {
    unsafe { asm!("isb", options(nostack, preserves_flags)) };
}

#[inline(always)]
pub fn dsb_sy() {
    unsafe { asm!("dsb sy", options(nostack, preserves_flags)) };
}
