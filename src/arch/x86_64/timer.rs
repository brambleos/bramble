//! Time: the timestamp counter and the local-APIC timer.
//!
//! The TSC frequency is measured or read once, at boot, by [`calibrate`],
//! and every hot-path conversion ([`freq`], [`us_to_ticks`], [`ticks_to_us`],
//! [`deadline_us`], [`start_periodic`]) reads a single cached word - no
//! CPUID and no MSR read on any of them. CPUID is serialising and traps in
//! a VM, so it must never sit on a hot path.
//!
//! Arming goes through [`arm_deadline`], which picks the delivery at boot:
//! the IA32_TSC_DEADLINE MSR when CPUID.1:ECX[24] says the core has it (the
//! real Gemini Lake does), else a one-shot LAPIC count converted from the
//! TSC delta with the calibrated `lapic_hz` (QEMU's TCG has no deadline
//! mode). The last armed deadline is kept per core, so [`on_irq`] never
//! reads the deadline MSR back - the SDM clears it when the timer fires,
//! which would lose the phase anyway.
//!
//! The interrupt only arrives once the local APIC timer is unmasked in
//! stage 1 step 8; nothing parks on it before then.

use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

#[cfg(target_arch = "x86_64")]
use core::arch::asm;
#[cfg(target_arch = "x86_64")]
use super::{apic, cpu, hpet::Hpet};
#[cfg(target_arch = "x86_64")]
use crate::smp::MAX_CORES;
// The host test build (tools/x86timer-host) includes this file on aarch64
// and only exercises the pure maths; mirror the kernel bound there.
#[cfg(not(target_arch = "x86_64"))]
const MAX_CORES: usize = 4;

// Host-build stubs: tools/x86timer-host includes this file on aarch64 and
// checks only the pure maths below; the hardware paths compile away.
#[cfg(not(target_arch = "x86_64"))]
#[inline(always)]
pub fn now() -> u64 {
    0
}
#[cfg(not(target_arch = "x86_64"))]
pub fn ticks() -> u64 {
    0
}
#[cfg(not(target_arch = "x86_64"))]
pub fn on_irq() {}
#[cfg(not(target_arch = "x86_64"))]
pub fn arm_deadline(_deadline: u64) {}
#[cfg(not(target_arch = "x86_64"))]
pub fn disarm() {}
#[cfg(not(target_arch = "x86_64"))]
pub fn suspend_state() -> (u64, u64) {
    (0, 0)
}

/// Calibrated TSC ticks per second; 0 until [`calibrate`] runs.
static TSC_HZ: AtomicU64 = AtomicU64::new(0);
/// Calibrated local-APIC count rate (before the divide), 0 when unmeasured.
static LAPIC_HZ: AtomicU64 = AtomicU64::new(0);
/// The LAPIC divide programmed with the one-shot fallback: 1 or 16.
static LAPIC_DIVIDE: AtomicU32 = AtomicU32::new(1);
/// True once [`calibrate`] has seen CPUID.1:ECX[24]; the deadline MSR path
/// exists only then.
static DEADLINE_MODE: AtomicBool = AtomicBool::new(false);

/// The calling core, for the per-core timer state; the host test build has
/// no cores and is core 0.
#[inline(always)]
fn this_core() -> usize {
    #[cfg(target_arch = "x86_64")]
    {
        cpu::core_id()
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        0
    }
}

/// The periodic beat's interval, per core: 0 means one-shot. Per core because
/// [`wake_at`] (any core's idle nap, `smp::rest`) clears it, and a shared word
/// let one core's nap stop every other core's beat.
static PERIOD: [AtomicU64; MAX_CORES] = [const { AtomicU64::new(0) }; MAX_CORES];
static IDLE: AtomicU64 = AtomicU64::new(0);
/// Timer interrupts delivered, per core. `ticks()` returns the calling
/// core's count, so the self-test (100 ticks at 1000 Hz on core 0) stays
/// correct however many cores are ticking.
static CORE_TICKS: [AtomicU64; MAX_CORES] = [const { AtomicU64::new(0) }; MAX_CORES];
/// The last deadline this core armed, per core; [`on_irq`] re-arms from it
/// instead of reading IA32_TSC_DEADLINE back (which the SDM says is cleared
/// when the timer fires, losing the phase).
static DEADLINES: [AtomicU64; MAX_CORES] = [const { AtomicU64::new(0) }; MAX_CORES];

/// Upper bound on the HPET measurement spin: a few seconds of slowest
/// plausible emulated clock. The window itself is 1 ms of HPET counts; this
/// only keeps a dead counter from hanging boot.
#[cfg(target_arch = "x86_64")]
const CALIB_SPINS: u64 = 2_000_000_000;

/// The LAPIC divide the rate measurement runs at.
#[cfg(target_arch = "x86_64")]
const CALIB_DIVIDE: u32 = 16;

#[cfg(target_arch = "x86_64")]
#[inline(always)]
pub fn now() -> u64 {
    let (lo, hi): (u32, u32);
    unsafe { asm!("rdtsc", lateout("eax") lo, lateout("edx") hi, options(nomem, preserves_flags)) };
    ((hi as u64) << 32) | lo as u64
}

// ---- pure maths (host-tested in tools/x86timer-host) ----------------------

/// LAPIC one-shot counts covering `deadline - now` at the calibrated rates.
/// Rounds up so the interrupt never arrives early, clamps a delta longer
/// than a full u32 count run to the maximum (on_irq re-arms the remainder),
/// and gives 1 for a deadline already in the past - never 0, which stops
/// the timer instead of firing it.
pub const fn delta_to_counts(tsc_hz: u64, lapic_hz: u64, divide: u32, now: u64, deadline: u64) -> u32 {
    if deadline <= now {
        return 1;
    }
    let div = if divide == 0 { 1u64 } else { divide as u64 };
    let rate = lapic_hz / div;
    if rate == 0 || tsc_hz == 0 {
        return u32::MAX;
    }
    let counts = ((deadline - now) as u128 * rate as u128).div_ceil(tsc_hz as u128);
    if counts > u32::MAX as u128 {
        u32::MAX
    } else {
        counts as u32
    }
}

/// TSC frequency from the CPUID.15H words (EAX denominator, EBX numerator,
/// ECX crystal frequency); 0 when any word is absent. The real Gemini Lake
/// answers with a 19.2 MHz crystal.
pub const fn cpuid15_tsc_hz(denominator: u32, numerator: u32, crystal: u32) -> u64 {
    if denominator == 0 || numerator == 0 || crystal == 0 {
        0
    } else {
        crystal as u64 * numerator as u64 / denominator as u64
    }
}

/// The rate of something that counted `counts` while a reference clock of
/// `reference_hz` counted `reference_counts`: the HPET measurement window
/// gives both the TSC and the LAPIC rate from one pair of reads.
pub const fn measured_hz(counts: u64, reference_counts: u64, reference_hz: u64) -> u64 {
    if reference_counts == 0 {
        0
    } else {
        (counts as u128 * reference_hz as u128 / reference_counts as u128) as u64
    }
}

/// The LAPIC divide for the fallback: 16 once the raw count rate is past
/// what a single u32 run can cover, else 1.
pub const fn choose_divide(lapic_hz: u64) -> u32 {
    if lapic_hz > u32::MAX as u64 {
        16
    } else {
        1
    }
}

/// The next deadline after `last` for `period` ticks: keep the phase when
/// on time, skip to `now + period` when the last one is already late, so a
/// stalled core resynchronises instead of firing as fast as it can.
pub const fn next_deadline(last: u64, period: u64, now: u64) -> u64 {
    let next = last.saturating_add(period);
    if next > now {
        next
    } else {
        now.saturating_add(period)
    }
}

// ---- the kernel side -------------------------------------------------------

/// Counter ticks per second: one relaxed load of the value [`calibrate`]
/// stored. Before calibration (there is no such call before stage 1 step
/// 8) it degrades to the 1 GHz placeholder the old code ended on.
pub fn freq() -> u64 {
    let hz = TSC_HZ.load(Ordering::Relaxed);
    if hz == 0 {
        1_000_000_000
    } else {
        hz
    }
}

/// Measure the clock once, at boot, and return `(tsc_hz, lapic_hz, source)`
/// so the integrator can print one boot line. Order: CPUID.15H when it
/// gives crystal and ratio, else measure the TSC against the HPET over a
/// 1 ms window (in the same window the LAPIC count rate is measured, for
/// the no-deadline fallback), else CPUID.16H, else 1 GHz. MSR_PLATFORM_INFO
/// (0xCE) is never read: QEMU TCG may raise #GP for it.
///
/// The LAPIC rate measurement arms the local timer one-shot, so this runs
/// on a core whose APIC is already set up by [`apic::init_core`], before
/// anything depends on a tick. It prints nothing and runs once.
///
/// # Safety
/// `hpet`, when given, must be a discovered HPET with its counter enabled.
#[cfg(target_arch = "x86_64")]
pub fn calibrate(hpet: Option<&Hpet>) -> (u64, u64, &'static str) {
    // The capability bits init_core programs the LVT from; the fallback
    // path only exists when the deadline MSR does not.
    let (_, _, leaf1_ecx, _) = cpu::cpuid(1, 0);
    let (_, _, leaf6_eax, _) = cpu::cpuid(6, 0);
    let caps = apic::TimerCaps::from_cpuid(leaf1_ecx, leaf6_eax);
    DEADLINE_MODE.store(caps.deadline, Ordering::Relaxed);

    let mut tsc_hz = 0u64;
    let mut lapic_hz = 0u64;
    let mut source = "fallback";

    if cpu::cpuid_max() >= 0x15 {
        let (den, num, crystal, _) = cpu::cpuid(0x15, 0);
        tsc_hz = cpuid15_tsc_hz(den, num, crystal);
        if tsc_hz != 0 {
            source = "cpuid15";
        }
    }

    if tsc_hz == 0
        && let Some(h) = hpet
    {
        let hz = h.hz();
        let want = hz / 1000; // one millisecond of HPET counts
        if want != 0 {
            // The count-rate measurement needs the LAPIC live, and only
            // the fallback arms by count; in deadline mode leave the
            // timer alone.
            let need_lapic = !caps.deadline;
            if need_lapic {
                apic::arm_count(CALIB_DIVIDE, u32::MAX);
            }
            let lapic0 = if need_lapic { apic::current_count() } else { 0 };
            let t0 = now();
            let h0 = unsafe { h.counter() };
            let mut spins = 0u64;
            let (t1, h1, lapic1) = loop {
                let h1 = unsafe { h.counter() };
                if h1.wrapping_sub(h0) >= want || spins > CALIB_SPINS {
                    break (now(), h1, if need_lapic { apic::current_count() } else { 0 });
                }
                core::hint::spin_loop();
                spins += 1;
            };
            let hpet_delta = h1.wrapping_sub(h0);
            if hpet_delta != 0 {
                tsc_hz = measured_hz(t1.wrapping_sub(t0), hpet_delta, hz);
                // The count ran at the bus rate over CALIB_DIVIDE, and
                // delta_to_counts takes the undivided rate: storing the
                // divided one made every one-shot fire 16 times early, and
                // on_irq re-armed the remainder each time.
                lapic_hz = measured_hz(lapic0.wrapping_sub(lapic1) as u64, hpet_delta, hz) * CALIB_DIVIDE as u64;
                if tsc_hz != 0 {
                    source = "hpet";
                }
            }
        }
    }

    if tsc_hz == 0 && cpu::cpuid_max() >= 0x16 {
        let (base, _, _, _) = cpu::cpuid(0x16, 0);
        if base != 0 {
            tsc_hz = base as u64 * 1_000_000;
            source = "cpuid16";
        }
    }
    if tsc_hz == 0 {
        tsc_hz = 1_000_000_000;
    }

    TSC_HZ.store(tsc_hz, Ordering::Relaxed);
    LAPIC_HZ.store(lapic_hz, Ordering::Relaxed);
    LAPIC_DIVIDE.store(choose_divide(lapic_hz), Ordering::Relaxed);
    (tsc_hz, lapic_hz, source)
}

pub fn us_to_ticks(us: u64) -> u64 {
    (us as u128 * freq() as u128 / 1_000_000).min(u64::MAX as u128) as u64
}

pub fn ticks_to_us(ticks: u64) -> u64 {
    (ticks as u128 * 1_000_000 / freq().max(1) as u128) as u64
}

pub fn deadline_us(us: u64) -> u64 {
    now().saturating_add(us_to_ticks(us))
}

pub fn delay_us(us: u64) {
    let end = deadline_us(us);
    while now() < end {
        core::hint::spin_loop();
    }
}

pub fn delay_ms(ms: u64) {
    delay_us(ms * 1000);
}

/// The calling core's tick count; see [`CORE_TICKS`].
#[cfg(target_arch = "x86_64")]
pub fn ticks() -> u64 {
    CORE_TICKS[cpu::core_id()].load(Ordering::Relaxed)
}

/// Stage 1 step 8 delivers the first tick; the period is kept so arming and
/// the reschedule in on_irq become live the moment the APIC timer is set up.
pub fn start_periodic(hz: u64) {
    let period = freq() / hz.max(1);
    PERIOD[this_core()].store(period, Ordering::Relaxed);
    // The x86 timer is always deadline-shaped (or a one-shot count in the
    // fallback), so starting the beat means arming the first tick: on_irq
    // re-arms while the period stands.
    arm_deadline(now() + period);
}

/// Whether the calling core's periodic beat is running: [`wake_at`] and
/// [`stop`] end it.
pub fn periodic() -> bool {
    PERIOD[this_core()].load(Ordering::Relaxed) != 0
}

#[cfg(target_arch = "x86_64")]
pub fn on_irq() {
    let core = cpu::core_id();
    let t = now();
    let deadline = DEADLINES[core].load(Ordering::Relaxed);
    if deadline == 0 {
        // A timer interrupt we did not arm: nothing to count or re-arm.
        cpu::sevl();
        return;
    }
    if deadline > t {
        // Early wake: the one-shot fallback ran its counts out before the
        // TSC deadline (a delta past one u32 run clamps to the maximum).
        // Re-arm the remainder; this is not a tick.
        arm_deadline(deadline);
        return;
    }
    CORE_TICKS[core].fetch_add(1, Ordering::Relaxed);
    let period = PERIOD[core].load(Ordering::Relaxed);
    if period == 0 {
        disarm();
        cpu::sevl();
        return;
    }
    let next = next_deadline(deadline, period, t);
    DEADLINES[core].store(next, Ordering::Relaxed);
    arm_deadline(next);
}

pub fn wake_at(deadline: u64) {
    PERIOD[this_core()].store(0, Ordering::Relaxed);
    arm_deadline(deadline);
}

pub fn stop() {
    PERIOD[this_core()].store(0, Ordering::Relaxed);
    disarm();
}

/// Arm the next interrupt at `deadline`, keeping it in this core's slot for
/// the on_irq reschedule. With the deadline MSR the write is the MSR write
/// the old code did unconditionally; without it, the TSC delta becomes a
/// one-shot LAPIC count and on_irq re-arms until the deadline is really
/// reached.
#[cfg(target_arch = "x86_64")]
#[inline]
pub fn arm_deadline(deadline: u64) {
    DEADLINES[cpu::core_id()].store(deadline, Ordering::Relaxed);
    if DEADLINE_MODE.load(Ordering::Relaxed) {
        apic::arm_deadline(deadline);
    } else {
        let divide = LAPIC_DIVIDE.load(Ordering::Relaxed);
        let counts =
            delta_to_counts(freq(), LAPIC_HZ.load(Ordering::Relaxed), divide, now(), deadline);
        apic::arm_count(divide, counts);
    }
}

#[cfg(target_arch = "x86_64")]
#[inline]
pub fn disarm() {
    if DEADLINE_MODE.load(Ordering::Relaxed) {
        // Writing 0 to the deadline MSR is the documented way to drop a
        // pending deadline.
        apic::disarm();
    } else {
        // One-shot: an initial count of 0 stops the countdown.
        apic::arm_count(LAPIC_DIVIDE.load(Ordering::Relaxed), 0);
    }
    DEADLINES[cpu::core_id()].store(0, Ordering::Relaxed);
}

/// Park-and-restore for driver sleeps (src/sd): keep the deadline, since the
/// APIC timer mode/state comes back with step 8.
#[cfg(target_arch = "x86_64")]
pub fn suspend_state() -> (u64, u64) {
    (0, DEADLINES[cpu::core_id()].load(Ordering::Relaxed))
}

pub fn resume_state(state: (u64, u64)) {
    let _ = state;
}

/// The ARM event stream bounds a masked core's WFE; x86 has nothing parked
/// with IRQs masked yet (see cpu::wfe), so this stays a no-op until the
/// scheduler runs on this port.
pub fn event_stream(_on: bool) {}

/// Proven by the boot probe once the APIC timer has delivered a tick to the
/// handler stack (entry.rs, stage 1 step 8).
pub fn irq_works() -> bool {
    IRQ_OK.load(Ordering::Relaxed)
}

static IRQ_OK: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// Marks the timer interrupt path as delivered end to end; only entry.rs's
/// probe may call it, after a tick actually arrived.
pub fn attest_irq() {
    IRQ_OK.store(true, Ordering::Relaxed);
}

pub fn add_idle(ticks: u64) {
    IDLE.fetch_add(ticks, Ordering::Relaxed);
}

pub fn idle_ticks() -> u64 {
    IDLE.load(Ordering::Relaxed)
}