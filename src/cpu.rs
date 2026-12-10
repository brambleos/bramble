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

/// What the core calls itself in MIDR_EL1. Only the parts Bramble can boot on are named.
pub fn model() -> &'static str {
    match part() {
        Some(0xd03) => "ARM Cortex-A53",
        Some(0xd04) => "ARM Cortex-A35",
        Some(0xd05) => "ARM Cortex-A55",
        Some(0xd07) => "ARM Cortex-A57",
        Some(0xd08) => "ARM Cortex-A72",
        Some(0xd09) => "ARM Cortex-A73",
        Some(0xd0a) => "ARM Cortex-A75",
        Some(0xd0b) => "ARM Cortex-A76",
        Some(0xd0c) => "ARM Neoverse N1",
        Some(0xd0d) => "ARM Cortex-A77",
        _ => "ARM core",
    }
}

/// The MIDR_EL1 part number, or None when the implementer is not Arm Ltd.
pub fn part() -> Option<u32> {
    let m = sysreg!(midr_el1);
    (m >> 24 & 0xff == 0x41).then_some((m >> 4 & 0xfff) as u32)
}

/// The MIDR_EL1 variant and revision, so a core stepping can be reported.
pub fn stepping() -> Option<(u32, u32)> {
    let m = sysreg!(midr_el1);
    (m >> 24 & 0xff == 0x41).then_some(((m >> 20 & 0xf) as u32, (m & 0xf) as u32))
}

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
pub fn sevl() {
    unsafe { asm!("sevl", options(nostack, preserves_flags)) };
}

#[inline(always)]
pub fn isb() {
    unsafe { asm!("isb", options(nostack, preserves_flags)) };
}

#[inline(always)]
pub fn dsb_sy() {
    unsafe { asm!("dsb sy", options(nostack, preserves_flags)) };
}
