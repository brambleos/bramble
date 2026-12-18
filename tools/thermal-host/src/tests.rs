//! The decision on the temperatures it was written for: a cool package, the
//! passive crossing, the hysteresis release, the critical trip, and limits that
//! must never switch the machine off. Then the register encodings, built from the
//! SDM layout, and the cap ratio choice.

use super::thermal::*;

fn lim(passive: i32, critical: i32) -> Limits {
    Limits { passive, critical, firm: true }
}

fn capped(c: bool) -> State {
    State { capped: c }
}

/// The canonical limits: passive 90, critical 100, release at 85.
fn ref_limits() -> Limits {
    lim(90, 100)
}

#[test]
fn a_cool_package_changes_nothing() {
    let l = ref_limits();
    for t in [0, 40, 79, 85, 89, 90] {
        assert_eq!(decide(t, &l, &capped(false)), Action::None, "{t} cool");
    }
}

#[test]
fn crossing_above_the_passive_limit_caps() {
    let l = ref_limits();
    // 91 is the first degree above the passive 90; up to (not including)
    // the critical 100 it caps, it never powers off.
    for t in 91..100 {
        assert_eq!(decide(t, &l, &capped(false)), Action::Cap, "{t} caps");
    }
}

#[test]
fn at_or_above_the_critical_limit_powers_off() {
    let l = ref_limits();
    assert_eq!(decide(100, &l, &capped(false)), Action::PowerOff, "at critical");
    assert_eq!(decide(101, &l, &capped(false)), Action::PowerOff, "above critical");
    // The critical trip wins even while capped: it is the final limit.
    assert_eq!(decide(100, &l, &capped(true)), Action::PowerOff, "capped at critical");
    assert_eq!(decide(140, &l, &capped(true)), Action::PowerOff, "capped well above");
}

#[test]
fn a_capped_package_stays_capped_above_the_release_point() {
    let l = ref_limits();
    // Capped at 86: above the release point (85), so it stays capped. The
    // interrupt fired, the temperature is still too warm to release.
    assert_eq!(decide(86, &l, &capped(true)), Action::None, "capped above release");
    assert_eq!(decide(90, &l, &capped(true)), Action::None, "capped at passive");
    assert_eq!(decide(99, &l, &capped(true)), Action::None, "capped near critical");
}

#[test]
fn a_capped_package_releases_at_the_release_point() {
    let l = ref_limits();
    // The release point is the passive limit minus the hysteresis band:
    // 90 - 5 = 85. At or below it, the cap comes off.
    assert_eq!(decide(85, &l, &capped(true)), Action::Release, "at release");
    assert_eq!(decide(84, &l, &capped(true)), Action::Release, "below release");
    assert_eq!(decide(50, &l, &capped(true)), Action::Release, "well cooled");
}

#[test]
fn limits_from_tjmax_never_switch_the_machine_off() {
    let l = fallback_limits(105);
    // At Tjmax the processor slows itself down: cap, stay capped, never off.
    for t in [96, 104, 105, 110] {
        assert_eq!(decide(t, &l, &capped(false)), Action::Cap, "{t}");
        assert_eq!(decide(t, &l, &capped(true)), Action::None, "{t} capped");
    }
    // The same numbers from the firmware do.
    assert_eq!(decide(105, &Limits { firm: true, ..l }, &capped(true)), Action::PowerOff);
    // And their second threshold is not armed.
    assert_eq!(interrupt_value(&l, false, 105), (10 << 8) | (1 << 15));
}

#[test]
fn the_hysteresis_band_does_not_oscillate() {
    let l = ref_limits();
    // A reading that sits in the band between the release point (85) and the
    // passive limit (90) neither caps (already capped) nor releases (still
    // above the release point): the cap holds steady.
    for t in 86..90 {
        assert_eq!(decide(t, &l, &capped(true)), Action::None, "{t} in the band");
    }
    // And from cool, the same band does not cap: it is at or below passive.
    for t in 85..91 {
        assert_eq!(decide(t, &l, &capped(false)), Action::None, "{t} cool");
    }
}

#[test]
fn the_fallback_is_tjmax_minus_the_margin() {
    for tjmax in [0, 40, 71, 100, 120] {
        let l = fallback_limits(tjmax);
        assert_eq!(l.passive, tjmax - FALLBACK_MARGIN, "passive {tjmax}");
        assert_eq!(l.critical, tjmax, "critical {tjmax}");
        // The fallback passive is below the fallback critical, so the two
        // limits stay ordered.
        assert!(l.passive < l.critical, "{tjmax}");
    }
}

#[test]
fn firmware_limits_are_sane_or_rejected() {
    let tjmax = 100;
    // passive below critical, both below Tjmax + 5: adopted.
    assert!(limits_sane(&lim(95, 100), tjmax));
    assert!(limits_sane(&lim(90, 104), tjmax));
    // passive at or above critical: rejected.
    assert!(!limits_sane(&lim(100, 100), tjmax));
    assert!(!limits_sane(&lim(105, 100), tjmax));
    // critical at or above Tjmax + 5: rejected.
    assert!(!limits_sane(&lim(90, 105), tjmax));
    assert!(!limits_sane(&lim(90, 130), tjmax));
    // zero or negative (a failed read): rejected.
    assert!(!limits_sane(&lim(0, 100), tjmax));
    assert!(!limits_sane(&lim(-5, 100), tjmax));
    assert!(!limits_sane(&lim(90, 0), tjmax));
}

// ---------------------------------------------------------------------------
// The register encodings, built from the SDM layout (vol 3, the
// IA32_THERM_STATUS / IA32_THERM_INTERRUPT figures and the LVT thermal entry;
// vol 4 for the addresses).
// ---------------------------------------------------------------------------

/// One IA32_PACKAGE_THERM_STATUS value: the readout in 22:16, status and log
/// bits in 11:0. Bits 15:12 are reserved and read zero: there is no valid bit.
fn status(readout: u32, low: u64) -> u64 {
    ((readout as u64 & 0x7F) << 16) | (low & 0xFFF)
}

#[test]
fn the_readout_is_bits_22_16_and_needs_no_valid_bit() {
    assert_eq!(readout_temp(status(40, 0), 100), 60);
    assert_eq!(readout_temp(status(0, 0), 100), 100);
    assert_eq!(readout_temp(status(0x7F, 0), 100), -27);
    // No status, log or reserved bit changes the temperature.
    assert_eq!(readout_temp(status(40, 0xFFF), 100), 60);
    assert_eq!(readout_temp(status(40, 0) | !0x7F_0000, 100), 60);
}

#[test]
fn the_threshold_encode_is_tjmax_minus_the_target() {
    let tjmax = 100;
    // target 90 -> 10 degrees of offset in the 7-bit field.
    assert_eq!(threshold(90, tjmax), 10);
    // target at or above Tjmax -> 0.
    assert_eq!(threshold(100, tjmax), 0);
    assert_eq!(threshold(120, tjmax), 0);
    // far below the target clamps to the 7-bit field.
    assert_eq!(threshold(-100, tjmax), 0x7F);
}

#[test]
fn the_interrupt_value_has_the_two_thresholds_and_enables() {
    let tjmax = 100;
    let l = lim(90, 100);
    // Not capped: #1 at passive (10 below), #2 at critical (0 below), enables 15/23.
    let v = interrupt_value(&l, false, tjmax);
    assert_eq!(v & 0xFF, 0); // nothing in the low byte
    assert_eq!((v >> 8) & 0x7F, 10, "threshold #1 at passive");
    assert_eq!(v & (1 << 15), 1 << 15, "enable #1");
    assert_eq!((v >> 16) & 0x7F, 0, "threshold #2 at critical");
    assert_eq!(v & (1 << 23), 1 << 23, "enable #2");
    // Nothing else set: the other bits are the status LOG bits and reserved.
    assert_eq!(v & !((0x7F << 8) | (1 << 15) | (0x7F << 16) | (1 << 23)), 0);
    // Capped: #1 moves to the release point, passive - 5 (15 below).
    let vc = interrupt_value(&l, true, tjmax);
    assert_eq!((vc >> 8) & 0x7F, 15, "threshold #1 at release");
    assert_eq!((vc >> 16) & 0x7F, 0, "threshold #2 still critical");
}

#[test]
fn the_status_clear_writes_zero_everywhere() {
    // The log bits are cleared by a zero; the rest ignore the write.
    assert_eq!(status_clear_value(), 0);
}

#[test]
fn the_lvt_thermal_value_is_the_vector_only() {
    // The thermal LVT entry: vector in 7:0, fixed delivery 10:8 = 000, mask
    // clear; no destination field (bits 31:16 reserved for this entry).
    let v = thermal_lvt(0xF4);
    assert_eq!(v, 0xF4);
    assert_eq!(v & 0xFF, 0xF4);
    assert_eq!(v & 0x700, 0);
    assert_eq!(v & (1 << 16), 0, "unmasked");
    assert_eq!(v >> 8, 0, "no bits above the vector");
}

#[test]
fn the_cap_changes_only_its_own_field() {
    assert_eq!(ratio_for(true, 15, 28), 15);
    assert_eq!(ratio_for(false, 15, 28), 28);
    assert_eq!(perf_ctl_value(15, 0), 15 << 8);
    assert_eq!(perf_ctl_value(15, 0x1_0000_1C01), 0x1_0000_0F01);
    // HWP: minimum 8, maximum 28, desired 0, energy preference 0x80.
    assert_eq!(hwp_value(15, 0x8000_1C08), 0x8000_0F08);
}

#[test]
fn the_speed_line_shows_the_state() {
    let l = ref_limits();
    let cool = format_line(Some(45), &l, false, 0);
    assert!(cool.contains("45 C"), "{cool}");
    assert!(cool.contains("passive 90 C"), "{cool}");
    assert!(cool.contains("critical 100 C"), "{cool}");
    assert!(cool.contains("capped no"), "{cool}");
    let hot = format_line(Some(95), &l, true, 3);
    assert!(hot.contains("capped yes"), "{hot}");
    assert!(hot.contains("interrupts 3"), "{hot}");
    // Limits from Tjmax do not claim to be the firmware's.
    let own = format_line(Some(45), &fallback_limits(105), false, 0);
    assert!(own.contains("passive 95 C (Tjmax 105 C), no critical limit"), "{own}");
    let none = format_line(None, &l, false, 0);
    assert!(none.contains("no package thermal sensor"), "{none}");
}

#[test]
fn the_boot_lines_name_the_limits() {
    let armed = armed_note(100, &fallback_limits(100));
    assert!(armed.contains("Tjmax 100 C"), "{armed}");
    assert!(armed.contains("passive 90 C"), "{armed}");
    assert!(armed.contains("no critical limit"), "{armed}");
    assert!(armed.contains("thermal limits"), "{armed}");

    let absent = absent_note("CPUID 06H bit 0 clear");
    assert!(absent.contains("CPUID 06H bit 0 clear"), "{absent}");
    assert!(absent.contains("no package thermal sensor"), "{absent}");

    let absent2 = absent_note("CPUID 06H bit 0 set but the temperature-target MSR is unimplemented");
    assert!(absent2.contains("unimplemented"), "{absent2}");
}
