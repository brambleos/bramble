//! HPET: the High Precision Event Timer, and the TSC calibration that leans
//! on it (or the ACPI PM timer) at boot.
//!
//! The HPET is one MMIO block shared by the machine. Its main counter counts
//! at a fixed rate the datasheet calls the "counter period", in femtoseconds
//! per tick, read out of the capability register; the IA-PC HPET spec puts
//! the general registers at the base and comparator channels from base +
//! 0x100. We use it for one thing: a second opinion on how fast the TSC is,
//! once, at boot. After that the TSC-deadline timer runs each core's clock
//! and nobody reads the HPET again.
//!
//! The math (`Hpet::hz`, `tsc_hz_from_samples`) is pure and host-tested;
//! the counter reads are `cfg(target_arch = "x86_64")`.

/// General capabilities and ID, base+0x000.
pub const GEN_CAPS: u16 = 0x000;
/// General config, base+0x010: bit 0 enable, bit 1 legacy routing.
pub const GEN_CONFIG: u16 = 0x010;
/// Main counter, base+0x0F0: a 64-bit read when the counter is 64-bit.
pub const MAIN_COUNTER: u16 = 0x0F0;

/// Bit 0 of the general config: the whole timer runs only when set.
pub const CONFIG_ENABLE: u64 = 1;
/// Bit 13 of the capability register: the counter is 64 bits wide; if clear
/// it is 32 bits and wraps every ~4.3 ms at the 14.318 MHz base rate.
pub const CAP_64_BIT: u64 = 1 << 13;
/// The counter period field: femtoseconds per tick, capability bits 63:32.
/// Read it with [`Hpet::hz`].
pub const CAP_PERIOD_SHIFT: u32 = 32;
/// Bits 12:8: number of comparator channels, minus one.
pub const CAP_TIMERS_SHIFT: u32 = 8;
pub const CAP_TIMERS_MASK: u64 = 0x1F;

/// Turns the femtoseconds-per-tick field into a frequency: 10^15 / period.
/// The base 14.318180 MHz timer's period is 69_841_279 fs rounded to whole
/// femtoseconds, and the integer reciprocal lands within a hertz of
/// [`BASE_HZ`] - host-tested. A clean 125_000_000 fs (8 MHz) divides
/// exactly.
pub const fn hpet_hz(period_fs: u64) -> u64 {
    if period_fs == 0 {
        return 0;
    }
    1_000_000_000_000_000 / period_fs
}

/// The documented base counter frequency of every HPET.
pub const BASE_HZ: u64 = 14_318_180;

/// The block itself: where it lives and what its capability word said.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Hpet {
    /// MMIO base; the page must be mapped uncached by the caller.
    pub base: u64,
    /// The capability register as read at discovery.
    pub caps: u64,
}

impl Hpet {
    /// Adopt an HPET from its base and the capability word read there -
    /// separated so the host test can hand in a caps word of its own.
    pub const fn new(base: u64, caps: u64) -> Hpet {
        Hpet { base, caps }
    }

    /// Counter frequency from the period field, 0 if the field is blank.
    pub const fn hz(&self) -> u64 {
        hpet_hz(self.caps >> CAP_PERIOD_SHIFT)
    }

    /// Whether the main counter is 64 bits wide; a 32-bit counter needs its
    /// high half latched (there is none) - it just wraps, and the wrap-aware
    /// calibration math copes.
    pub const fn counter_64(&self) -> bool {
        self.caps & CAP_64_BIT != 0
    }

    /// Number of comparator channels.
    pub const fn timers(&self) -> u32 {
        ((self.caps >> CAP_TIMERS_SHIFT) & CAP_TIMERS_MASK) as u32 + 1
    }

    /// Start the counter running: set the enable bit of the general config,
    /// leaving legacy routing as the firmware left it. Idempotent.
    ///
    /// # Safety
    /// `base` must be the mapped uncached MMIO of a real HPET.
    #[cfg(target_arch = "x86_64")]
    pub unsafe fn enable(&self) {
        unsafe {
            let cfg = core::ptr::read_volatile((self.base + GEN_CONFIG as u64) as *const u64);
            core::ptr::write_volatile((self.base + GEN_CONFIG as u64) as *mut u64, cfg | CONFIG_ENABLE);
        }
    }

    /// Off-Intel no-op.
    #[cfg(not(target_arch = "x86_64"))]
    pub unsafe fn enable(&self) {}

    /// Read the main counter. A 64-bit counter is one volatile u64 load; a
    /// 32-bit one reads the low half at the same address (the high half of
    /// the register returns 0s, which is what the "high half latched"
    /// register pair at +0xF8/+0xFC is for - the spec makes the plain 32-bit
    /// read the wrapped value).
    ///
    /// # Safety
    /// As [`enable`].
    #[cfg(target_arch = "x86_64")]
    pub unsafe fn counter(&self) -> u64 {
        unsafe { core::ptr::read_volatile((self.base + MAIN_COUNTER as u64) as *const u64) }
    }

    /// Off-Intel stub.
    #[cfg(not(target_arch = "x86_64"))]
    pub unsafe fn counter(&self) -> u64 {
        0
    }
}

/// The PM timer as the FADT describes it: an I/O port of 3.579545 MHz ticks,
/// 24 or 32 bits wide.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct PmTimer {
    pub port: u16,
    /// 24 or 32: the width the FADT claims, which real firmware sometimes
    /// overstates - see [`PmTimer::from_samples`].
    pub bits: u32,
}

/// The PM timer's fixed rate, straight out of the ACPI spec.
pub const PM_TIMER_HZ: u64 = 3_579_545;

impl PmTimer {
    /// Read the counter through the port, 32 bits at a time as the spec
    /// requires (some chipsets drop the read if it is not 32-bit).
    ///
    /// # Safety
    /// `port` must be the I/O port base of a real PM timer discovered from
    /// the FADT, readable and writable as a 32-bit port across
    /// `port..port+3`; the caller must run on a core permitted to do port
    /// I/O.
    #[cfg(target_arch = "x86_64")]
    pub unsafe fn counter(&self) -> u64 {
        let v = unsafe { super::port::inl(self.port) } as u64;
        // Narrow to the claimed width so the wrap arithmetic is honest.
        v & ((1u64 << self.bits.min(32)) - 1)
    }

    /// Off-Intel stub.
    #[cfg(not(target_arch = "x86_64"))]
    pub unsafe fn counter(&self) -> u64 {
        0
    }
}

/// TSC frequency from four samples taken around one interval: the TSC before
/// and after (`tsc0`, `tsc1`, both 64-bit and monotonic) and the reference
/// counter before and after (`ref0`, `ref1`), which runs at `ref_hz` and is
/// `ref_bits` bits wide, so it may have wrapped - HPET at 14.3 MHz wraps a
/// 32-bit counter every 300 seconds and a 24-bit PM timer every ~4.7 seconds,
/// both well inside a long calibration.
///
/// Returns 0 for a zero reference delta so a caller can treat it as "measure
/// again" instead of dividing. Uses u128 for the multiply: a 4 GHz TSC over
/// 10 ms of a 32-bit 14.3 MHz reference is 40 million TSC ticks against
/// ~143 thousand reference ticks, and the product leaves 64 bits.
pub const fn tsc_hz_from_samples(tsc0: u64, tsc1: u64, ref0: u32, ref1: u32, ref_hz: u64, ref_bits: u32) -> u64 {
    let width: u64 = 1u64 << ref_bits;
    // Wrap-corrected difference, unsigned, for any ref_bits in 24..=32.
    let dref = (ref1.wrapping_sub(ref0) as u64) & (width - 1);
    if dref == 0 || tsc1 <= tsc0 {
        return 0;
    }
    let dtsc = tsc1 - tsc0;
    ((dtsc as u128 * ref_hz as u128) / dref as u128) as u64
}

/// The TSC's frequency, hertz, measured against `hpet` for about
/// `micros` (10_000 is the boot default: 10 ms, long enough that the
/// reference's own tick period is noise, short enough not to slow boot).
/// Returns 0 if the measurement could not be made within `max_spins` reads.
///
/// # Safety
/// Runs on any one core, with interrupts masked by the caller across the
/// whole measurement: a handler that stretched one sample would silently
/// stretch the answer, and the point of the exercise is a number the whole
/// kernel trusts.
#[cfg(target_arch = "x86_64")]
pub unsafe fn calibrate_tsc(hpet: &Hpet, micros: u64, max_spins: u32) -> u64 {
    let rhz = hpet.hz();
    if rhz == 0 {
        return 0;
    }
    let want = rhz * micros / 1_000_000;
    unsafe {
        hpet.enable();
        let t0 = rdtsc();
        let r0 = hpet.counter() as u32;
        // Poll the low half until the wanted number of ticks has gone by,
        // bounded: the delta is taken modulo 2^32, which is exact for any
        // window under 2^32 ticks (~300 s at the base rate, and we ask for
        // ten milliseconds).
        let mut spins = 0u32;
        let mut r1;
        loop {
            r1 = hpet.counter() as u32;
            if (r1.wrapping_sub(r0) as u64) >= want {
                break;
            }
            spins += 1;
            if spins > max_spins {
                return 0;
            }
        }
        let t1 = rdtsc();
        tsc_hz_from_samples(t0, t1, r0, r1, rhz, 32)
    }
}

/// Read the time-stamp counter. Kept here so `calibrate_tsc` and the smpboot
/// waits share one inline-asm site.
///
/// The lfence is the reason the site is one block. `rdtsc` retires out of
/// order with respect to the instructions before it, so the pair used to
/// measure a rate - an HPET read and this read - can report a timestamp from
/// before the MMIO load that starts the interval, which is a few hundred
/// cycles of error on a counter the width of a microsecond. The fence in
/// front serialises it against the load, the fence behind stops anything
/// after the read moving in front of it, and dropping `nomem` is what makes
/// the compiler honour both: an asm block that claims not to touch memory is
/// free to float across the very load being timed.
#[cfg(target_arch = "x86_64")]
#[inline]
pub fn rdtsc() -> u64 {
    let lo: u32;
    let hi: u32;
    unsafe {
        core::arch::asm!(
            "lfence",
            "rdtsc",
            "lfence",
            out("eax") lo,
            out("edx") hi,
            options(preserves_flags)
        );
    }
    ((hi as u64) << 32) | lo as u64
}

/// Off-Intel stub: the calibration math is host-tested through
/// [`tsc_hz_from_samples`], which does not need a counter.
#[cfg(not(target_arch = "x86_64"))]
#[inline]
pub fn rdtsc() -> u64 {
    0
}
