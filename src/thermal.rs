//! Package thermal management for the Goldmont Plus (the Dell Wyse 5070).
//!
//! The path is zero-cost while the package is cool: there is no polling loop
//! and no timer. The processor's own digital thermal sensor (CPUID leaf 06H,
//! bit 0) raises its package thermal interrupt; the two programmable
//! thresholds are written into the `IA32_PACKAGE_THERM_INTERRUPT` MSR, and the
//! interrupt is routed (the APIC LVT thermal entry) to a core other than core
//! 0, so the handler runs off core 0. Above the passive limit the performance
//! state is capped on every core; at the firmware's critical limit the machine
//! goes down on the normal power-off path. The interrupt re-arms on hysteresis, not on
//! every reading.
//!
//! The temperature is the package digital readout in
//! `IA32_PACKAGE_THERM_STATUS` (0x1B1, bits 22:16), an implied-negative offset
//! from Tjmax, so the temperature is Tjmax minus that field, with Tjmax from
//! the `TEMPERATURE_TARGET` MSR. The package register has no reading-valid bit
//! (only the per-core `IA32_THERM_STATUS` has one, bit 31); bits 11:0 are
//! status and log bits, 15:12 reserved.
//!
//! At boot the limits come from Tjmax (passive Tjmax minus ten): two MSR reads,
//! no AML. These never switch the machine off: at Tjmax the processor slows
//! itself down, and it cuts its own power if that fails, so an early power-off
//! would only lose open work. The firmware's `_PSV`/`_CRT` are
//! read only when the user asks (`thermal limits`), in thread context, through
//! the AML interpreter; never at boot and never in the handler. Adopted limits
//! are sanity-checked (passive below critical, both below Tjmax plus five) and
//! re-arm the thresholds.
//!
//! The handler never prints and never powers off: it counts, records and asks
//! (`shell::request_action`); the run loop takes the request in thread context
//! and prints the event once. The decision, the register encodings and the
//! cap ratio choice are pure functions so the host tests them
//! (`tools/thermal-host`) without hardware. The machine part (the sensor
//! read, the MSR thresholds, the APIC LVT, the handler) is Wyse-only and
//! `target_os = "none"`, so the Pi builds do not compile it and the host tests
//! see only the pure part.
//!
//! Sources: Intel SDM volume 3 (the `IA32_THERM_STATUS` figure and its package
//! form, `IA32_THERM_INTERRUPT`, the APIC LVT thermal entry) and volume 4 (the
//! MSR addresses for Goldmont Plus: `TEMPERATURE_TARGET` 0x1A2,
//! `IA32_PACKAGE_THERM_STATUS` 0x1B1, `IA32_PACKAGE_THERM_INTERRUPT` 0x1B2,
//! `IA32_PERF_CTL` 0x199); the ACPI 6.x specification (the thermal zone
//! `_PSV`/`_CRT` predefined methods). No other ACPI implementation was
//! consulted.

use alloc::string::String;

/// The firmware's thermal limits, in whole degrees Celsius. Both come from the
/// ACPI thermal zone's predefined methods, `_PSV` (passive) and `_CRT`
/// (critical), which ACPI defines in tenths of a degree.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// Above this, cap the performance state (the passive limit, `_PSV`).
    pub passive: i32,
    /// At or above this, power off (the critical limit, `_CRT`), when `firm`.
    pub critical: i32,
    /// The firmware gave these. Limits made up from Tjmax only cap.
    pub firm: bool,
}

/// What to do about one reading, given the limits and whether the cap is in
/// effect.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Action {
    /// The reading changes nothing: cool, or in the hysteresis band.
    None,
    /// Crossed above the passive limit: cap the performance state.
    Cap,
    /// Fell to the release point while capped: release the cap.
    Release,
    /// At or above the critical limit: power off (once - the caller never
    /// returns).
    PowerOff,
}

/// The hysteresis band, in whole degrees. The cap is released when the
/// temperature falls to the passive limit minus this, so a reading that
/// oscillates around the passive limit does not flip the cap, and the
/// interrupt re-arms at this point rather than on every reading.
pub const HYSTERESIS: i32 = 5;

/// The previous state of the cap: the one thing the decision needs to know
/// about history, so the release is distinct from the cap.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct State {
    /// The performance state is currently capped.
    pub capped: bool,
}

/// The fallback margin, in whole degrees, when the firmware's limits are not
/// known: the passive limit is Tjmax minus the margin. The critical field is
/// Tjmax, for the report only: it switches nothing off.
pub const FALLBACK_MARGIN: i32 = 10;

pub fn fallback_limits(tjmax: i32) -> Limits {
    Limits { passive: tjmax - FALLBACK_MARGIN, critical: tjmax, firm: false }
}

/// Whether limits read from the firmware are sane enough to adopt: passive
/// below critical, both positive, and both below Tjmax plus five degrees (the
/// critical limit may sit a touch above Tjmax, as some firmware puts it at
/// Tjmax + 2, but nothing wilder). A failed read leaves the Tjmax limits in
/// place.
pub fn limits_sane(l: &Limits, tjmax: i32) -> bool {
    l.passive > 0 && l.critical > l.passive && l.critical < tjmax + 5
}

/// The decision: what to do about one reading. Pure - no hardware, so the
/// host can exercise every branch.
///
/// - at or above a `critical` the firmware gave: `PowerOff`.
/// - capped and at or below `passive - HYSTERESIS`: `Release`.
/// - capped and above the release point: `None` (stay capped).
/// - not capped and above `passive`: `Cap`.
/// - otherwise: `None` (cool).
pub fn decide(temp: i32, limits: &Limits, state: &State) -> Action {
    if limits.firm && temp >= limits.critical {
        return Action::PowerOff;
    }
    if state.capped {
        return if temp <= limits.passive - HYSTERESIS {
            Action::Release
        } else {
            Action::None
        };
    }
    if temp > limits.passive {
        return Action::Cap;
    }
    Action::None
}

// ---------------------------------------------------------------------------
// The register encodings (Intel SDM volume 3, the `IA32_THERM_STATUS` figure
// and its package form; volume 4 for the addresses). Pure, so the host tests
// them with values built from the layout.
// ---------------------------------------------------------------------------

/// The package thermal status MSR: `IA32_PACKAGE_THERM_STATUS` (volume 4,
/// 0x1B1).
pub const PKG_THERM_STATUS: u32 = 0x1B1;
/// The package thermal interrupt MSR: `IA32_PACKAGE_THERM_INTERRUPT` (0x1B2).
pub const PKG_THERM_INTERRUPT: u32 = 0x1B2;
/// Tjmax, the maximum operating temperature, bits 23:16 of
/// `TEMPERATURE_TARGET` (0x1A2).
pub const TEMPERATURE_TARGET: u32 = 0x1A2;

/// The package digital readout, bits 22:16 of `IA32_PACKAGE_THERM_STATUS`: a
/// 7-bit offset below Tjmax. The register has no reading-valid bit: 15:12 and
/// 63:23 are reserved, 11:0 are status and log bits.
pub const READOUT_SHIFT: u32 = 16;

/// The temperature in whole degrees from one `IA32_PACKAGE_THERM_STATUS` value
/// and Tjmax. Only the readout field counts.
pub fn readout_temp(status: u64, tjmax: i32) -> i32 {
    tjmax - ((status >> READOUT_SHIFT) & 0x7F) as i32
}

/// The threshold field for a target temperature, in the 7-bit
/// implied-negative form (offset from Tjmax), which is how the threshold
/// fields of `IA32_THERM_INTERRUPT` / `IA32_PACKAGE_THERM_INTERRUPT` work. A
/// target at or above Tjmax is offset zero.
pub fn threshold(target_celsius: i32, tjmax: i32) -> u64 {
    // A target at or above Tjmax is offset zero; a target far below
    // clamps to the 7-bit field (at most 127 below Tjmax).
    if target_celsius >= tjmax {
        0
    } else {
        // clamp the offset at 127, so a target far below Tjmax saturates
        // rather than folding the low bits of a big number into the field
        ((tjmax - target_celsius).min(127)) as u64
    }
}

/// Threshold #1, its enable, and threshold #2, its enable, in the
/// `IA32_PACKAGE_THERM_INTERRUPT` layout (volume 3, the `IA32_THERM_INTERRUPT`
/// figure and its package form): threshold #1 at bits 14:8 with its enable at
/// bit 15, threshold #2 at bits 22:16 with its enable at bit 23.
const T1_SHIFT: u32 = 8;
const T1_EN: u64 = 1 << 15;
const T2_SHIFT: u32 = 16;
const T2_EN: u64 = 1 << 23;

/// The `IA32_PACKAGE_THERM_INTERRUPT` value: threshold #1 at the passive limit
/// (the release point, passive minus the hysteresis, while capped); threshold
/// #2 at the critical limit, enabled only when the firmware gave it. Every
/// other bit is zero: no other cause raises the interrupt.
pub fn interrupt_value(l: &Limits, capped: bool, tjmax: i32) -> u64 {
    let t1 = if capped { l.passive - HYSTERESIS } else { l.passive };
    let t2 = if l.firm { (threshold(l.critical, tjmax) << T2_SHIFT) | T2_EN } else { 0 };
    (threshold(t1, tjmax) << T1_SHIFT) | T1_EN | t2
}

/// What the handler writes to `IA32_PACKAGE_THERM_STATUS`: zero. The log bits
/// (1, 3, 5, 7 for threshold #1, 9 for threshold #2, 11) stay set until a zero
/// is written to them; the status bits, the readout and the reserved bits
/// ignore it.
pub fn status_clear_value() -> u64 {
    0
}

/// The LVT thermal entry (volume 3, the local APIC LVT table): the vector in
/// bits 7:0, the delivery mode in bits 10:8 (000 fixed), the delivery status
/// in 12:11 (read-only), and the mask bit 16. Bits 31:16 (destination and
/// reserved fields in the xAPIC form) are not writable for the thermal entry:
/// the SDM says the thermal entry has no destination field and always
/// delivers to the local APIC of the core that owns it. So the value written
/// is the vector and fixed delivery only, unmasked; the routing by masking
/// the entry on every other core stays.
pub fn thermal_lvt(vector: u8) -> u64 {
    (vector as u64) & 0xFF
}

/// The value written to a core's `IA32_PERF_CTL`: the ratio in bits 15:8, every
/// other bit as it was.
pub fn perf_ctl_value(ratio: u8, current: u64) -> u64 {
    (current & !0xFF00) | ((ratio as u64) << 8)
}

/// The value written to a core's `IA32_HWP_REQUEST`: the maximum in bits 15:8,
/// every other bit as it was (minimum 7:0, desired 23:16, the energy preference
/// 31:24).
pub fn hwp_value(most: u8, current: u64) -> u64 {
    (current & !0xFF00) | ((most as u64) << 8)
}

/// The ratio to write: the base ratio while capped, the top ratio that
/// `pstate::begin` asked for while released.
pub fn ratio_for(capped: bool, base: u8, top: u8) -> u8 {
    if capped { base } else { top }
}

/// The `/proc/bramble/speed` thermal line. The temperature is read when the line
/// is asked for (never a polling loop); `None` means there is no sensor.
pub fn format_line(temp: Option<i32>, limits: &Limits, capped: bool, interrupts: u64) -> String {
    let Some(t) = temp else {
        return String::from("thermal: no package thermal sensor");
    };
    let capped = if capped { "yes" } else { "no" };
    let Limits { passive, critical, firm } = *limits;
    if firm {
        alloc::format!("thermal: package {t} C, passive {passive} C (_PSV), critical {critical} C (_CRT), capped {capped}, interrupts {interrupts}")
    } else {
        alloc::format!("thermal: package {t} C, passive {passive} C (Tjmax {critical} C), no critical limit, capped {capped}, interrupts {interrupts}")
    }
}

/// The one boot-log line for a machine with no working digital sensor: the
/// sensor path is not there. The firmware limits are not read at boot (the
/// AML is read on demand, `thermal limits`), so the line is the absence only.
/// `why` says which of the two absence cases it is - the CPUID bit clear, or
/// the bits set but the target MSR unimplemented (the emulator).
pub fn absent_note(why: &str) -> String {
    alloc::format!("thermal: no package thermal sensor ({why})")
}

/// The one boot-log line for a machine that has the sensor: Tjmax and the
/// fallback limits at boot, plus where the firmware limits come from if the
/// user asks (`thermal limits`).
pub fn armed_note(tjmax: i32, l: &Limits) -> String {
    alloc::format!("thermal: Tjmax {tjmax} C, passive {} C, no critical limit (`thermal limits` reads _PSV/_CRT)", l.passive)
}

// ---------------------------------------------------------------------------
// The machine part. Wyse-only and the kernel (no_std); the Pi builds and the
// host tests do not compile it.
// ---------------------------------------------------------------------------
#[cfg(all(feature = "wyse", target_arch = "x86_64", target_os = "none"))]
mod machine {
    use super::*;
    use crate::arch::apic;
    use crate::arch::cpuid;
    use crate::arch::pstate::{read, write};
    use crate::println;
    use core::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering::Relaxed};

    /// The fixed vector for the LVT thermal entry. 0xF0 is the timer, 0xF1 the
    /// wake, 0xF2 the shootdown, 0xF3 the call function, 0xFE the APIC error;
    /// this takes the first of the reserved 0xF4-0xFD inter-core slots.
    pub(super) const THERM_VECTOR: u8 = 0xF4;

    /// The core the package thermal interrupt is routed to: a non-zero core,
    /// the first AP on the Wyse.
    const THERM_HANDLER: usize = 1;

    static PRESENT: AtomicBool = AtomicBool::new(false);
    static TJMAX: AtomicI32 = AtomicI32::new(0);
    /// The limits, packed: passive in bits 31:16, critical in 15:0, and bit 32
    /// when the firmware gave them.
    static LIMITS: AtomicU64 = AtomicU64::new(0);
    static CAPPED: AtomicBool = AtomicBool::new(false);
    static INTERRUPTS: AtomicU64 = AtomicU64::new(0);
    /// The last temperature the handler read, in whole degrees; 0 when none.
    static LAST_TEMP: AtomicI32 = AtomicI32::new(0);
    /// The last action the handler took: 0 none, 1 cap, 2 release, 3 power
    /// off. The run loop prints the event once and clears it.
    static EVENT: AtomicU64 = AtomicU64::new(0);
    const EVENT_NONE: u64 = 0;
    const EVENT_CAP: u64 = 1;
    const EVENT_RELEASE: u64 = 2;
    const EVENT_OFF: u64 = 3;

    fn pack(l: &Limits) -> u64 {
        ((l.firm as u64) << 32) | (((l.passive as u64) & 0xFFFF) << 16) | ((l.critical as u64) & 0xFFFF)
    }

    fn unpack(v: u64) -> Limits {
        Limits { passive: ((v >> 16) & 0xFFFF) as i32, critical: (v & 0xFFFF) as i32, firm: v & 1 << 32 != 0 }
    }

    /// The limits in force: the Tjmax fallback until the firmware's are
    /// adopted, then the firmware's. Whole degrees, stored packed so the
    /// handler reads one word and a lock is never taken.
    pub(super) fn limits() -> Limits {
        unpack(LIMITS.load(Relaxed))
    }

    /// Tjmax in whole degrees: bits 23:16 of the temperature-target MSR.
    fn read_tjmax() -> i32 {
        read(TEMPERATURE_TARGET).map_or(0, |v| (v >> 16 & 0xFF) as i32)
    }

    /// The package temperature now, in whole degrees: one MSR read. None when
    /// the processor refuses it.
    pub(super) fn pkg_temp() -> Option<i32> {
        if cfg!(feature = "wyse-likedell") {
            return Some(50);
        }
        read(PKG_THERM_STATUS).map(|v| readout_temp(v, TJMAX.load(Relaxed)))
    }

    /// Whether the sensor is present and its Tjmax read: one relaxed load.
    pub(super) fn present() -> bool {
        PRESENT.load(Relaxed)
    }

    /// Ask every core to apply the cap (`on`) or release it: `pstate::cap`
    /// changes the shared generation and wakes each other core; each core's
    /// next pass of the pstate check applies it to its own PERF_CTL (or HWP
    /// request). Cost: three IPIs per state change, nothing per pass.
    fn set_cap(on: bool) {
        crate::arch::pstate::cap(on);
    }

    /// The one boot-time call for the thermal path, on core 0 before the APs
    /// start: the CPUID check and the Tjmax read, the fallback limits, and the
    /// absent line when there is no sensor. No AML: the firmware limits are
    /// read on demand (`thermal limits`). Cost: one CPUID, one MSR read when
    /// the DTS bit is set, and one line.
    pub fn boot() {
        let (eax, _, _, _) = cpuid::cpuid(6);
        // Bit 0: the digital sensor. Bit 6: the package registers 0x1B1 and
        // 0x1B2 exist; without it a read of them stops the machine.
        let like = cfg!(feature = "wyse-likedell");
        let dts_bit = like || eax & 0x41 == 0x41;
        let tjmax = if like { 105 } else if dts_bit { read_tjmax() } else { 0 };
        // A real sensor reads a plausible Tjmax (90-120 C). Zero or out of
        // range means the CPUID bits are set but the target MSR is not
        // implemented (the emulator): treat the sensor as absent rather than
        // arm thresholds from a zero target.
        let working = dts_bit && (50..=150).contains(&tjmax);
        if !working {
            let why = if dts_bit {
                "the processor gives no usable Tjmax"
            } else {
                "CPUID 06H bits 0 and 6"
            };
            println!("{}", absent_note(why));
            return;
        }
        let l = fallback_limits(tjmax);
        TJMAX.store(tjmax, Relaxed);
        LIMITS.store(pack(&l), Relaxed);
        PRESENT.store(true, Relaxed);
        println!("{}", armed_note(tjmax, &l));
    }

    /// Adopt the firmware's `_PSV`/`_CRT` (read in thread context by
    /// `shell::thermal`) when they are sane. The handler core is then sent the
    /// thermal vector itself: the sensor interrupts only when a limit is
    /// crossed, so a package already above a new limit would stay unseen. The
    /// handler reads the temperature and arms the new thresholds. Cost: one IPI.
    pub fn adopt(l: &Limits) -> bool {
        if !present() || !limits_sane(l, TJMAX.load(Relaxed)) {
            return false;
        }
        LIMITS.store(pack(l), Relaxed);
        crate::irq::x86::ipi_to(THERM_HANDLER, THERM_VECTOR)
    }

    /// Arm the handler core (the first AP): it registers the handler, opens
    /// its LVT thermal entry and sends itself the vector, which is taken when
    /// its interrupts come on: that first pass arms the thresholds and sees a
    /// package that is hot already. Every other core keeps the masked entry
    /// `apic::init_core` gave it. Called on each secondary core with
    /// interrupts off, after `irq::init_core`: the local APIC must be on (in
    /// x2APIC mode a register write faults before that) and the core's APIC id
    /// recorded, or the vector goes to another core.
    pub fn init(core: usize) {
        if !present() || core != THERM_HANDLER {
            return;
        }
        if !crate::irq::x86::install(core, THERM_VECTOR, crate::irq::Handler::Entry(handle, 0)) {
            println!("thermal: vector 0x{THERM_VECTOR:X} is taken; the limits are not watched");
            return;
        }
        unsafe { apic::write(apic::Reg::LvtThermal, thermal_lvt(THERM_VECTOR)) };
        // An idle secondary core takes interrupts only once it is marked.
        crate::smp::serve_irqs(core);
        crate::irq::x86::ipi_to(core, THERM_VECTOR);
    }

    /// The handler: runs on the handler core (never core 0), interrupts off.
    /// Reads, decides, arms the thresholds for what it decided, and reads once
    /// more: a limit crossed between the read and the arming raises nothing.
    /// Reached only when the sensor (or `adopt`, or the start) asks; about six
    /// MSR accesses. It prints nothing and allocates nothing: the event is left
    /// for core 0, which is woken.
    fn handle(_: usize) {
        INTERRUPTS.fetch_add(1, Relaxed);
        if watch().is_none() {
            // A register the processor refuses: no sensor, then. A fault here
            // would stop this core and every device interrupt it serves.
            PRESENT.store(false, Relaxed);
            unsafe { apic::write(apic::Reg::LvtThermal, apic::LVT_MASKED) };
        }
    }

    /// The handler's work; None when a sensor register was refused.
    fn watch() -> Option<()> {
        let l = limits();
        let tjmax = TJMAX.load(Relaxed);
        write(PKG_THERM_STATUS, status_clear_value()).then_some(())?;
        // Cap, then release, then settled: more turns than that is a package
        // swinging by the whole hysteresis in microseconds.
        for _ in 0..3 {
            let temp = pkg_temp()?;
            let action = decide(temp, &l, &State { capped: CAPPED.load(Relaxed) });
            let event = match action {
                Action::None => EVENT_NONE,
                Action::Cap => EVENT_CAP,
                Action::Release => EVENT_RELEASE,
                Action::PowerOff => EVENT_OFF,
            };
            if event != EVENT_NONE {
                LAST_TEMP.store(temp, Relaxed);
                EVENT.store(event, Relaxed);
            }
            match action {
                Action::None => {}
                Action::Cap | Action::Release => {
                    CAPPED.store(action == Action::Cap, Relaxed);
                    // Wakes every other core, core 0 for the message too.
                    set_cap(action == Action::Cap);
                }
                Action::PowerOff => {
                    crate::shell::request_action(&crate::shell::Action::PowerOff);
                    crate::irq::x86::wake(0);
                }
            }
            write(PKG_THERM_INTERRUPT, interrupt_value(&l, CAPPED.load(Relaxed), tjmax)).then_some(())?;
            let now = decide(pkg_temp()?, &l, &State { capped: CAPPED.load(Relaxed) });
            if now == Action::None || action == Action::PowerOff {
                break;
            }
        }
        Some(())
    }

    /// Whether the handler left an event for the run loop, one relaxed load
    /// of the event word: the run loop asks this on every pass, so it is a
    /// single load and a compare, not a swap, in the common case.
    pub fn event_pending() -> bool {
        EVENT.load(Relaxed) != EVENT_NONE
    }

    /// The event line, printed once in thread context when the run loop
    /// takes the event the handler left. Returns the line to print, or None
    /// when there is no event. Clears the event: the caller prints it.
    pub fn take_event() -> Option<String> {
        let e = EVENT.swap(EVENT_NONE, Relaxed);
        if e == EVENT_NONE {
            return None;
        }
        let l = limits();
        let t = LAST_TEMP.load(Relaxed);
        let line = match e {
            EVENT_CAP => alloc::format!(
                "thermal: package at {} C is above the passive limit {} C; performance state capped (all cores)",
                t, l.passive,
            ),
            EVENT_RELEASE => alloc::format!(
                "thermal: package at {} C fell to the release point ({} C); performance state restored (all cores)",
                t, l.passive - HYSTERESIS,
            ),
            EVENT_OFF => alloc::format!(
                "thermal: package at {} C is at or above the critical limit {} C; powering off",
                t, l.critical,
            ),
            _ => return None,
        };
        Some(line)
    }

    /// The speed-file line, read on read: one status MSR read for the current
    /// package temperature, the limits, the cap state, and the interrupt
    /// count. No sensor (the emulator): the absence line, no MSR read.
    pub fn speed_line() -> String {
        let l = limits();
        let interrupts = INTERRUPTS.load(Relaxed);
        if !present() {
            return format_line(None, &l, CAPPED.load(Relaxed), interrupts);
        }
        format_line(pkg_temp(), &l, CAPPED.load(Relaxed), interrupts)
    }

}

/// The one boot-time call for the thermal path, from core 0 before the APs
/// start. Wyse-only; a no-op on the Pi builds and the host.
#[cfg(all(feature = "wyse", target_arch = "x86_64", target_os = "none"))]
pub fn boot() {
    machine::boot()
}
#[cfg(not(all(feature = "wyse", target_arch = "x86_64", target_os = "none")))]
pub fn boot() {}

/// Adopt firmware limits read in thread context, after a sanity check.
/// Wyse-only; false on the Pi builds and the host.
#[cfg(all(feature = "wyse", target_arch = "x86_64", target_os = "none"))]
pub fn adopt(l: &Limits) -> bool {
    machine::adopt(l)
}
#[cfg(not(all(feature = "wyse", target_arch = "x86_64", target_os = "none")))]
pub fn adopt(_l: &Limits) -> bool {
    false
}

/// Arm one core's sensor, MSR threshold, APIC LVT and handler. Wyse-only; a
/// no-op on the Pi builds and the host.
#[cfg(all(feature = "wyse", target_arch = "x86_64", target_os = "none"))]
pub fn init(core: usize) {
    machine::init(core)
}
#[cfg(not(all(feature = "wyse", target_arch = "x86_64", target_os = "none")))]
pub fn init(_core: usize) {}

/// Whether the sensor is present (CPUID, Tjmax read): one relaxed load, a
/// constant false on the Pi builds and the host. The pstate cap reads it to
/// skip the wakes when there is no sensor to raise the interrupt.
#[cfg(all(feature = "wyse", target_arch = "x86_64", target_os = "none"))]
pub fn present() -> bool {
    machine::present()
}
#[cfg(not(all(feature = "wyse", target_arch = "x86_64", target_os = "none")))]
pub fn present() -> bool {
    false
}

/// The processor's temperature in thousandths of a degree, for System
/// Information: one register read. `None` without a sensor.
#[cfg(all(feature = "wyse", target_arch = "x86_64", target_os = "none"))]
pub fn milli_celsius() -> Option<u32> {
    if !machine::present() {
        return None;
    }
    machine::pkg_temp().and_then(|t| u32::try_from(t).ok()).map(|t| t * 1000)
}

/// Whether the handler left an event for the run loop: one relaxed load; false
/// on the Pi builds and the host.
#[cfg(all(feature = "wyse", target_arch = "x86_64", target_os = "none"))]
pub fn event_pending() -> bool {
    machine::event_pending()
}
#[cfg(not(all(feature = "wyse", target_arch = "x86_64", target_os = "none")))]
pub fn event_pending() -> bool {
    false
}

/// The event line the handler left for the run loop to print, once, in
/// thread context, or `None`. Wyse-only; `None` on the Pi builds and the host.
#[cfg(all(feature = "wyse", target_arch = "x86_64", target_os = "none"))]
pub fn take_event() -> Option<String> {
    machine::take_event()
}
#[cfg(not(all(feature = "wyse", target_arch = "x86_64", target_os = "none")))]
pub fn take_event() -> Option<String> {
    None
}

/// The thermal cap check, from the run loops: one relaxed load and a compare
/// per pass, the per-core `IA32_PERF_CTL` write only when the shared
/// generation moved. Wyse-only: the Pi has no pstate cap, so a no-op there
/// (inlined away; no load at all on the Pi).
#[cfg(all(feature = "wyse", target_arch = "x86_64", target_os = "none"))]
pub fn cap_check(core: usize) {
    crate::arch::pstate::cap_check(core)
}
#[cfg(not(all(feature = "wyse", target_arch = "x86_64", target_os = "none")))]
pub fn cap_check(_core: usize) {}

/// The speed-file thermal line. Wyse-only; `None` on the Pi builds and the
/// host, so the speed file simply omits it there.
#[cfg(all(feature = "wyse", target_arch = "x86_64", target_os = "none"))]
pub fn speed_line() -> Option<String> {
    Some(machine::speed_line())
}
#[cfg(not(all(feature = "wyse", target_arch = "x86_64", target_os = "none")))]
pub fn speed_line() -> Option<String> {
    None
}
