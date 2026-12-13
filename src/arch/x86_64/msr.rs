//! Model-specific registers.

#[cfg(target_arch = "x86_64")]
use core::arch::asm;

// Intel 64 and IA-32 architecturally defined MSR indices.

/// IA32_APIC_BASE: local APIC base.
pub const IA32_APIC_BASE: u32 = 0x1B;
/// IA32_EFER: extended features.
pub const IA32_EFER: u32 = 0xC0000080;
/// IA32_STAR: system call entry selectors.
pub const IA32_STAR: u32 = 0xC0000081;
/// IA32_LSTAR: 64-bit system call entry point.
pub const IA32_LSTAR: u32 = 0xC0000082;
/// IA32_FMASK: rflags mask for system calls.
pub const IA32_FMASK: u32 = 0xC0000084;
/// IA32_FS_BASE.
pub const IA32_FS_BASE: u32 = 0xC0000100;
/// IA32_GS_BASE.
pub const IA32_GS_BASE: u32 = 0xC0000101;
/// IA32_KERNEL_GS_BASE.
pub const IA32_KERNEL_GS_BASE: u32 = 0xC0000102;
/// IA32_TSC_AUX: scratch register; holds this core's index.
pub const IA32_TSC_AUX: u32 = 0xC0000103;
/// IA32_MISC_ENABLE: miscellaneous features.
pub const IA32_MISC_ENABLE: u32 = 0x1A0;
/// IA32_PAT: page attribute table.
pub const IA32_PAT: u32 = 0x277;
/// IA32_TSC_DEADLINE: high-performance timer deadline (aperiodic mode).
pub const IA32_TSC_DEADLINE: u32 = 0x6E0;

// IA32_EFER bits.

/// Enable 64-bit mode.
pub const EFER_LME: u64 = 1 << 10;
/// Enable the NX bit.
pub const EFER_NXE: u64 = 1 << 11;
/// Enable system call extensions (SYSCALL/SYSRET).
pub const EFER_SCE: u64 = 1 << 0;

/// Read `msr` with `rdmsr`.
///
/// # Safety
///
/// Must run in ring 0. `IA32_TSC_AUX` (the core index) is always readable,
/// but writing it requires RDTSCP support (CPUID 0x80000001 `edx` bit 27);
/// without it the write faults.
#[cfg(target_arch = "x86_64")]
#[inline]
#[must_use]
pub unsafe fn rdmsr(msr: u32) -> u64 {
    let lo: u32;
    let hi: u32;
    unsafe {
        asm!(
            "rdmsr",
            in("ecx") msr,
            out("eax") lo,
            out("edx") hi,
            options(nomem, nostack, preserves_flags)
        );
    }
    ((hi as u64) << 32) | (lo as u64)
}

/// Write `value` to `msr` with `wrmsr`.
///
/// # Safety
///
/// Must run in ring 0, and `msr` must be writable on the processor; writing
/// an undefined or locked index faults or silently misbehaves.
#[cfg(target_arch = "x86_64")]
#[inline]
pub unsafe fn wrmsr(msr: u32, value: u64) {
    unsafe {
        asm!(
            "wrmsr",
            in("ecx") msr,
            in("eax") value as u32,
            in("edx") (value >> 32) as u32,
            options(nomem, nostack, preserves_flags)
        );
    }
}

// Stubs for non-Intel targets so the tree compiles.
#[cfg(not(target_arch = "x86_64"))]
#[inline]
pub unsafe fn rdmsr(_msr: u32) -> u64 {
    0
}

#[cfg(not(target_arch = "x86_64"))]
#[inline]
pub unsafe fn wrmsr(_msr: u32, _value: u64) {}
