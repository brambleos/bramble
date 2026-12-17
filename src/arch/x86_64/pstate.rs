//! Processor speed.
//!
//! The firmware may hand the cores over at their base speed and leave the burst
//! speeds for the system to ask for. So each core asks for the top one, once, as
//! `mailbox::boost_arm` does on the Pi. An idle core sleeps whatever was asked
//! for, and the processor still slows itself down when it gets hot.
//!
//! Registers and bits: Intel 64 and IA-32 Software Developer's Manual, volume 3,
//! "Power and Thermal Management", and volume 4 for the model's own registers.
//!
//! Cost: a few register accesses per core at start-up, and nothing afterwards.

const MISC_ENABLE: u32 = 0x1A0;
const PLATFORM_INFO: u32 = 0xCE;
const PERF_STATUS: u32 = 0x198;
const PERF_CTL: u32 = 0x199;
const TURBO_RATIO_LIMIT: u32 = 0x1AD;
const ENERGY_PERF_BIAS: u32 = 0x1B0;
const HWP_ENABLE: u32 = 0x770;
const HWP_CAPABILITIES: u32 = 0x771;
const HWP_REQUEST: u32 = 0x774;
const MPERF: u32 = 0xE7;
const APERF: u32 = 0xE8;

/// The bus clock that the ratios of these processors multiply, in MHz.
const BUS_MHZ: u32 = 100;
/// Ratios outside this range are not an answer from a processor this kernel knows.
const RATIOS: core::ops::RangeInclusive<u8> = 4..=80;

/// How this processor takes a speed.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Way {
    /// The processor chooses for itself between the limits it is given.
    Own,
    /// The system writes the ratio.
    Ratio,
    /// Neither, or a processor whose registers are not known here.
    No,
}

/// `power` is CPUID leaf 6 EAX, `features` leaf 1 ECX.
#[must_use]
pub fn way(intel: bool, family: u32, model: u32, power: u32, features: u32) -> Way {
    if !intel {
        Way::No
    } else if power & 1 << 7 != 0 {
        Way::Own
    } else if features & 1 << 7 != 0 && family == 6 && matches!(model, 0x5C | 0x5F | 0x7A) {
        // Goldmont and Goldmont Plus: the base and burst ratios are where
        // PLATFORM_INFO and TURBO_RATIO_LIMIT are read below. The 5070 is 0x7A.
        Way::Ratio
    } else {
        Way::No
    }
}

/// The base and the top ratio out of PLATFORM_INFO and TURBO_RATIO_LIMIT. The
/// limit holds one ratio per number of busy cores; asking for the largest is
/// right for any number, because the processor lowers it by itself.
#[must_use]
pub fn ratios(info: u64, limit: u64, burst: bool) -> Option<(u8, u8)> {
    let base = (info >> 8) as u8;
    let most = limit.to_le_bytes().into_iter().filter(|r| RATIOS.contains(r)).max().unwrap_or(0);
    RATIOS.contains(&base).then_some((base, if burst { most.max(base) } else { base }))
}

/// The request for [`Way::Own`] out of HWP_CAPABILITIES: never below the speed
/// the processor guarantees while it works, up to its highest, no preferred
/// speed, and speed before energy.
#[must_use]
pub fn own_request(caps: u64) -> Option<(u64, u8, u8)> {
    let (highest, guaranteed) = (caps as u8, (caps >> 8) as u8);
    (highest != 0 && guaranteed <= highest).then_some((guaranteed as u64 | (highest as u64) << 8, guaranteed, highest))
}

/// The average speed in MHz between two looks at APERF and MPERF, which count
/// only while the core works: the first at the real speed, the second at the base.
#[must_use]
pub fn average(base_mhz: u32, actual: u64, steady: u64) -> Option<u32> {
    (steady != 0).then(|| (base_mhz as u128 * actual as u128 / steady as u128) as u32)
}

#[cfg(all(target_arch = "x86_64", target_os = "none"))]
pub use machine::{begin, measured, report};

#[cfg(all(target_arch = "x86_64", target_os = "none"))]
mod machine {
    use super::*;
    use crate::arch::cpuid::{cpuid, max_basic_leaf, vendor, version};
    use core::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};

    /// What core 0 found, packed: the base, top and first ratio, a byte each,
    /// then whether burst is allowed.
    static FOUND: AtomicU32 = AtomicU32::new(0);
    static SEEN: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

    /// A register this processor may not have: None instead of a stop.
    fn read(msr: u32) -> Option<u64> {
        let (lo, hi, ok): (u32, u32, u64);
        unsafe {
            core::arch::asm!(
                "2: rdmsr",
                "   mov {ok}, 1",
                "   jmp 6f",
                "5: mov {ok}, 0",
                "6:",
                ".pushsection .fixup,\"a\"",
                ".quad 2b, 5b",
                ".popsection",
                ok = out(reg) ok,
                in("ecx") msr,
                out("eax") lo,
                out("edx") hi,
                options(nostack)
            );
        }
        (ok != 0).then_some((hi as u64) << 32 | lo as u64)
    }

    fn write(msr: u32, value: u64) -> bool {
        let ok: u64;
        unsafe {
            core::arch::asm!(
                "2: wrmsr",
                "   mov {ok}, 1",
                "   jmp 6f",
                "5: mov {ok}, 0",
                "6:",
                ".pushsection .fixup,\"a\"",
                ".quad 2b, 5b",
                ".popsection",
                ok = out(reg) ok,
                in("ecx") msr,
                in("eax") value as u32,
                in("edx") (value >> 32) as u32,
                options(nostack)
            );
        }
        ok != 0
    }

    fn counters() -> Option<[u64; 2]> {
        if max_basic_leaf() < 6 || cpuid(6).2 & 1 == 0 {
            return None;
        }
        Some([read(APERF)?, read(MPERF)?])
    }

    /// Asks for the top speed on the core this runs on. Needs the interrupt
    /// table, for registers that turn out not to be there.
    pub fn begin(core: usize) {
        if max_basic_leaf() < 6 {
            return;
        }
        let v = version();
        let (power, _, bias, _) = cpuid(6);
        let found = match way(&vendor() == b"GenuineIntel", v.family, v.model, power, cpuid(1).2) {
            Way::No => return,
            Way::Own => {
                write(HWP_ENABLE, 1);
                read(HWP_CAPABILITIES).and_then(own_request).filter(|&(request, ..)| write(HWP_REQUEST, request)).map(|(_, base, top)| [base, top, 0, 1])
            }
            Way::Ratio => {
                // Bit 16 lets the ratio be changed at all. Bit 38 is the owner's
                // choice in the firmware settings to do without burst: kept.
                let misc = read(MISC_ENABLE).unwrap_or(0);
                if misc & 1 << 16 == 0 {
                    write(MISC_ENABLE, misc | 1 << 16);
                }
                let burst = misc & 1 << 38 == 0;
                let first = (read(PERF_STATUS).unwrap_or(0) >> 8) as u8;
                read(PLATFORM_INFO)
                    .and_then(|info| ratios(info, read(TURBO_RATIO_LIMIT).unwrap_or(0), burst))
                    .filter(|&(_, top)| write(PERF_CTL, (top as u64) << 8))
                    .map(|(base, top)| [base, top, first, burst as u8])
            }
        };
        if bias & 1 << 3 != 0 {
            write(ENERGY_PERF_BIAS, 0);
        }
        if core == 0 {
            FOUND.store(found.map_or(0, u32::from_le_bytes), Relaxed);
            if let Some(now) = counters() {
                SEEN[0].store(now[0], Relaxed);
                SEEN[1].store(now[1], Relaxed);
            }
        }
    }

    /// Core 0's average speed in MHz since the last call. None on other cores:
    /// the counters belong to the core that reads them.
    pub fn measured() -> Option<u32> {
        let [base, ..] = FOUND.load(Relaxed).to_le_bytes();
        if base == 0 || crate::arch::cpu::core_id() != 0 {
            return None;
        }
        let [actual, steady] = counters()?;
        average(base as u32 * BUS_MHZ, actual.wrapping_sub(SEEN[0].swap(actual, Relaxed)), steady.wrapping_sub(SEEN[1].swap(steady, Relaxed)))
    }

    /// The start-up line, or None where the speed is not this kernel's to set.
    pub fn report() -> Option<alloc::string::String> {
        let [base, top, first, burst] = FOUND.load(Relaxed).to_le_bytes();
        if base == 0 {
            return None;
        }
        let mhz = |r: u8| r as u32 * BUS_MHZ;
        let mut s = alloc::format!("cpu: base {} MHz, asking for {} MHz", mhz(base), mhz(top));
        if burst == 0 {
            s.push_str(" (burst is off in the firmware settings)");
        }
        if first != 0 {
            s.push_str(&alloc::format!("; the firmware left it at {} MHz", mhz(first)));
        }
        if let Some(m) = measured() {
            s.push_str(&alloc::format!("; measured {m} MHz"));
        }
        Some(s)
    }
}
