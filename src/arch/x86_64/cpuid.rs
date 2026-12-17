//! Processor identification and feature enumeration.
//!
//! CPUID runs on the calling core in a handful of instructions: no lock, no
//! wait, no core 0. The pure helpers (`decode_version`, `tsc_hz_from`) are
//! testable on the host.

#[cfg(target_arch = "x86_64")]
use core::arch::asm;

/// The 12-byte vendor signature of this processor (`"GenuineIntel"` on the 5070).
pub const VENDOR_INTEL: [u8; 12] = *b"GenuineIntel";

/// Execute the `cpuid` instruction with `leaf` in `eax` and `subleaf` in
/// `ecx`; returns `(eax, ebx, ecx, edx)`.
///
/// rustc reserves rbx on every x86-64 target and expects every asm block to
/// leave it unchanged, but `cpuid` writes all of rbx: save it first, then
/// swap it back against the cpuid EBX result so the caller's value is
/// intact and the result comes back in the scratch register.
#[cfg(target_arch = "x86_64")]
#[inline]
#[must_use]
pub fn cpuid_count(leaf: u32, subleaf: u32) -> (u32, u32, u32, u32) {
    let eax: u32;
    let ecx: u32;
    let edx: u32;
    let rbx: u64;
    unsafe {
        asm!(
            "mov {t}, rbx",
            "cpuid",
            "xchg {t}, rbx",
            t = out(reg) rbx,
            inout("eax") leaf => eax,
            inout("ecx") subleaf => ecx,
            out("edx") edx,
            options(nomem, nostack, preserves_flags)
        );
    }
    (eax, rbx as u32, ecx, edx)
}

/// `cpuid` with subleaf 0.
#[cfg(target_arch = "x86_64")]
#[inline]
#[must_use]
pub fn cpuid(leaf: u32) -> (u32, u32, u32, u32) {
    cpuid_count(leaf, 0)
}

/// The highest basic CPUID leaf the processor implements.
#[cfg(target_arch = "x86_64")]
#[must_use]
pub fn max_basic_leaf() -> u32 {
    cpuid(0).0
}

/// Processor version fields from leaf 1 `eax`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Cpu {
    /// Processor family, with the extended family bits applied.
    pub family: u32,
    /// Processor model, with the extended model bits applied for family 6.
    pub model: u32,
    /// Stepping.
    pub stepping: u32,
}

/// Decode family, model and stepping from leaf 1 `eax`, applying the SDM
/// rules: when the base family is 0xF the family is extended by `eax[31:20]`,
/// and when the computed family is 6 the model is extended by `eax[19:16]`.
#[must_use]
pub fn decode_version(eax: u32) -> Cpu {
    let stepping = eax & 0xF;
    let base_model = (eax >> 4) & 0xF;
    let extended_model = (eax >> 16) & 0xF;
    let base_family = (eax >> 8) & 0xF;
    let extended_family = (eax >> 20) & 0xFFF;
    let family = if base_family == 0xF {
        base_family + extended_family
    } else {
        base_family
    };
    let model = if family == 6 {
        (extended_model << 4) | base_model
    } else {
        base_model
    };
    Cpu {
        family,
        model,
        stepping,
    }
}

/// The family, model and stepping of this core.
#[cfg(target_arch = "x86_64")]
#[must_use]
pub fn version() -> Cpu {
    decode_version(cpuid(1).0)
}

/// The 12-byte vendor signature from leaf 0, `ebx:edx:ecx` little-endian.
#[cfg(target_arch = "x86_64")]
#[must_use]
pub fn vendor() -> [u8; 12] {
    let (_, ebx, ecx, edx) = cpuid(0);
    let mut v = [0u8; 12];
    v[0..4].copy_from_slice(&ebx.to_ne_bytes());
    v[4..8].copy_from_slice(&edx.to_ne_bytes());
    v[8..12].copy_from_slice(&ecx.to_ne_bytes());
    v
}

#[cfg(target_arch = "x86_64")]
fn put(reg: u32, out: &mut [u8]) {
    out.copy_from_slice(&reg.to_ne_bytes());
}

/// The 48-byte brand string from leaves 0x80000002-0x80000004,
/// NUL-terminated in ASCII; use `brand_str` to trim it.
#[cfg(target_arch = "x86_64")]
#[must_use]
pub fn brand() -> [u8; 48] {
    let mut b = [0u8; 48];
    for (i, leaf) in (0u32..3).zip([0x80000002u32, 0x80000003, 0x80000004]) {
        let (a, e, c, d) = cpuid_count(leaf, 0);
        let o = i as usize * 16;
        put(a, &mut b[o..o + 4]);
        put(e, &mut b[o + 4..o + 8]);
        put(c, &mut b[o + 8..o + 12]);
        put(d, &mut b[o + 12..o + 16]);
    }
    b
}

/// The length of the ASCII brand string, i.e. the offset of its NUL
/// terminator (48 when there is none).
#[cfg(target_arch = "x86_64")]
#[must_use]
pub fn brand_len(brand: &[u8]) -> usize {
    brand.iter().position(|&b| b == 0).unwrap_or(brand.len())
}

/// The initial APIC id of this core, leaf 1 `ebx[31:24]`.
#[cfg(target_arch = "x86_64")]
#[must_use]
pub fn initial_apic_id() -> u8 {
    (cpuid(1).1 >> 24) as u8
}

/// The x2APIC id of this core, leaf 0xB subleaf 0 `edx`; on the 5070 it
/// equals the initial APIC id (it fits in a byte).
#[cfg(target_arch = "x86_64")]
#[must_use]
pub fn x2apic_id() -> u32 {
    cpuid_count(0xB, 0).3
}

/// The XSAVE state area size in bytes, leaf 0xD subleaf 0 `edx:eax`
/// (at least 512, the XCR0 low 32 bits).
#[cfg(target_arch = "x86_64")]
#[must_use]
pub fn xsave_size() -> u64 {
    let (eax, _, _, edx) = cpuid_count(0xD, 0);
    ((edx as u64) << 32) | eax as u64
}

/// MONITOR/MWAIT supported (leaf 1 `ecx` bit 3). MWAIT is the low-cost idle
/// path: it parks the core in hardware instead of polling the timer.
#[cfg(target_arch = "x86_64")]
#[must_use]
pub fn monitor_mwait() -> bool {
    cpuid(1).2 & (1 << 3) != 0
}

/// Data, instruction and TLB cache line sizes in bytes, from leaf 5.
#[cfg(target_arch = "x86_64")]
#[must_use]
pub fn line_sizes() -> (u8, u8, u8) {
    let (_, data, instr, tlb) = cpuid(5);
    (data as u8, instr as u8, tlb as u8)
}

/// Nominal crystal oscillator frequency in Hz for models that do not report
/// their own (leaf 0x15 `ecx` 0), from the Intel SDM table of processors
/// with a known crystal (Vol. 3, 35.9); `None` for models not in it.
#[must_use]
pub fn nominal_crystal_hz(family: u32, model: u32) -> Option<u64> {
    if family != 6 {
        return None;
    }
    Some(match model {
        // Goldmont (0x5C) and Gemini Lake (0x7A).
        0x5C | 0x7A => 19_200_000,
        // Denverton (0x5F).
        0x5F => 25_000_000,
        // Apollo Lake (0x4E), Airmont (0x5E) and the 0x8E/0x9E models.
        0x4E | 0x5E | 0x8E | 0x9E => 24_000_000,
        _ => return None,
    })
}

/// TSC frequency in Hz from the raw leaf values: the crystal (leaf 0x15
/// `ecx`, or the SDM nominal table when it is 0) times the TSC ratio
/// (`ebx` / `eax`); when there is no ratio (or no leaf 0x15) fall back to
/// leaf 0x16 `eax` MHz; `None` when nothing is known.
#[must_use]
pub fn tsc_hz_from(
    leaf15_eax: u32,
    leaf15_ebx: u32,
    leaf15_ecx: u32,
    leaf16_eax: u32,
    family: u32,
    model: u32,
) -> Option<u64> {
    if leaf15_eax != 0 && leaf15_ebx != 0 {
        let crystal = if leaf15_ecx != 0 {
            leaf15_ecx as u64
        } else {
            nominal_crystal_hz(family, model)?
        };
        Some(crystal * (leaf15_ebx as u64) / (leaf15_eax as u64))
    } else if leaf16_eax != 0 {
        Some(leaf16_eax as u64 * 1_000_000)
    } else {
        None
    }
}

/// The TSC frequency in Hz for this core, or `None` if the processor
/// reports no usable frequency. Gemini Lake (the 5070) reports a ratio and
/// crystal in leaf 0x15, so this is exact, not the nominal MHz.
#[cfg(target_arch = "x86_64")]
#[must_use]
pub fn tsc_hz() -> Option<u64> {
    let (e15a, e15b, e15c, _) = cpuid(0x15);
    let (e16a, _, _, _) = cpuid(0x16);
    if e15a == 0 && e16a == 0 {
        return None;
    }
    let cpu = version();
    tsc_hz_from(e15a, e15b, e15c, e16a, cpu.family, cpu.model)
}
