//! Pure-value checks for the timer maths. The boundaries that matter on the
//! machine: a converted count must never fire early (round up), must never
//! be zero (that stops the timer), and the frequency must come from the
//! leaf that actually answered.

use super::timer;

// ---- delta to LAPIC counts -------------------------------------------------

#[test]
fn an_exact_delta_converts_to_an_exact_count() {
    // 1 GHz TSC, 1 MHz LAPIC, divide 1: one millisecond is 1000 counts.
    assert_eq!(timer::delta_to_counts(1_000_000_000, 1_000_000, 1, 0, 1_000_000), 1000);
    // Divide 16 sets the rate to 62.5 kHz: the same millisecond is 62.5
    // counts, which rounds up to 63.
    assert_eq!(timer::delta_to_counts(1_000_000_000, 1_000_000, 16, 0, 1_000_000), 63);
    // A real machine's shape: 1.92 GHz TSC against a 24 MHz bus at /16,
    // a 1.5 MHz count rate: one millisecond is 1500 counts.
    assert_eq!(timer::delta_to_counts(1_920_000_000, 24_000_000, 16, 100, 100 + 1_920_000), 1500);
}

#[test]
fn a_delta_that_is_not_a_whole_count_rounds_up_and_never_fires_early() {
    // 1 GHz TSC, 3 MHz LAPIC: 500 TSC ticks are 1.5 counts, so 2.
    assert_eq!(timer::delta_to_counts(1_000_000_000, 3_000_000, 1, 0, 500), 2);
    // One TSC tick is far below one count: still 1, never 0.
    assert_eq!(timer::delta_to_counts(1_000_000_000, 1_000_000, 1, 0, 1), 1);
    // Rounding up means the interrupt is at or after the deadline, so the
    // re-arm in on_irq only ever has time left, never less.
    let (tsc_hz, lapic_hz) = (1_000_000_000u64, 7_000_000u64);
    for delta in 1..1000u64 {
        let counts = timer::delta_to_counts(tsc_hz, lapic_hz, 1, 0, delta);
        let fires_at = counts as u128 * tsc_hz as u128 / lapic_hz as u128;
        assert!(fires_at >= delta as u128, "delta {delta} fired at {fires_at}");
    }
}

#[test]
fn a_delta_longer_than_one_count_run_clamps_to_the_maximum() {
    // u32 counts at a 1 MHz rate with a 1 GHz TSC is 4294.967 seconds of
    // wait; a four-second delta is long but fits in 4 million counts.
    assert_eq!(timer::delta_to_counts(1_000_000_000, 1_000_000, 1, 0, 4_000_000_000), 4_000_000);
    // The boundary: a delta whose rounded-up count is exactly u32::MAX
    // fits, and one count more clamps (on_irq then re-arms the remainder).
    assert_eq!(timer::delta_to_counts(1_000_000_000, 1_000_000, 1, 0, 4_294_967_295_000), u32::MAX);
    assert_eq!(timer::delta_to_counts(1_000_000_000, 1_000_000, 1, 0, 4_294_967_295_001), u32::MAX);
}

#[test]
fn a_deadline_already_in_the_past_arms_one_count_and_never_zero() {
    // Zero would stop the timer rather than fire it, so both the past and
    // the now-itself give the minimum live count.
    assert_eq!(timer::delta_to_counts(1_000_000_000, 1_000_000, 1, 5000, 5000), 1);
    assert_eq!(timer::delta_to_counts(1_000_000_000, 1_000_000, 1, 5000, 4999), 1);
    assert_eq!(timer::delta_to_counts(1_000_000_000, 1_000_000, 1, u64::MAX, u64::MAX), 1);
}

#[test]
fn an_unmeasured_rate_degrades_to_the_maximum_count_rather_than_zero() {
    // Before the HPET window measures lapic_hz there is nothing to convert
    // with; the maximum count is the longest wait available and on_irq
    // re-arms, which is correct if slow.
    assert_eq!(timer::delta_to_counts(1_000_000_000, 0, 1, 0, 1_000_000), u32::MAX);
    assert_eq!(timer::delta_to_counts(0, 1_000_000, 1, 0, 1_000_000), u32::MAX);
    // A divide of 0 is not a legal prescaler but must not divide by zero.
    assert_eq!(timer::delta_to_counts(1_000_000_000, 1_000_000, 0, 0, 1_000_000), 1000);
}

// ---- the divide choice -----------------------------------------------------

#[test]
fn the_divide_follows_the_measured_count_rate() {
    // A 24 MHz bus needs no prescaler; anything faster than a u32 run can
    // cover in a useful window does.
    assert_eq!(timer::choose_divide(24_000_000), 1);
    // A rate up to one full u32 run per second of wait needs no prescaler,
    // even at 2.5 GHz (a 1.7 s run); only past that does /16 kick in.
    assert_eq!(timer::choose_divide(u32::MAX as u64), 1);
    assert_eq!(timer::choose_divide(2_500_000_000), 1);
    assert_eq!(timer::choose_divide(u32::MAX as u64 + 1), 16);
    assert_eq!(timer::choose_divide(5_000_000_000), 16);
}

// ---- frequency choice ------------------------------------------------------

#[test]
fn cpuid_15h_gives_the_tsc_frequency_when_all_three_words_answer() {
    // The real Gemini Lake: a 19.2 MHz crystal. CPUID.15H answers EAX =
    // denominator, EBX = numerator, so the TSC runs at crystal * 3 / 2.
    assert_eq!(timer::cpuid15_tsc_hz(2, 3, 19_200_000), 28_800_000);
    assert_eq!(timer::cpuid15_tsc_hz(2, 1, 19_200_000), 9_600_000);
    // A 24 MHz crystal at ratio 1 is the plain FSB case.
    assert_eq!(timer::cpuid15_tsc_hz(1, 1, 24_000_000), 24_000_000);
}

#[test]
fn a_missing_cpuid_15h_word_means_the_leaf_is_absent() {
    // Crystal 0 is how a leaf reports "no crystal", with or without a ratio.
    assert_eq!(timer::cpuid15_tsc_hz(2, 3, 0), 0);
    assert_eq!(timer::cpuid15_tsc_hz(0, 0, 0), 0);
    // A ratio without a crystal is unusable even though the words are set.
    assert_eq!(timer::cpuid15_tsc_hz(2, 3, 0), 0);
    assert_eq!(timer::cpuid15_tsc_hz(0, 3, 19_200_000), 0);
    assert_eq!(timer::cpuid15_tsc_hz(2, 0, 19_200_000), 0);
}

#[test]
fn the_hpet_window_turns_counts_over_counts_into_a_frequency() {
    // A 1 GHz TSC against a 14.31818 MHz HPET: in one millisecond the TSC
    // moved 1_000_000 counts and the HPET 14_318.
    let hpet_hz = 14_318_180u64;
    assert_eq!(timer::measured_hz(1_000_000, 14_318, hpet_hz), 1_000_012_571);
    // The same window at the exact ratio gives the exact frequency.
    assert_eq!(timer::measured_hz(1000, 1000, hpet_hz), hpet_hz);
    // The LAPIC rate falls out of the same pair of reads.
    assert_eq!(timer::measured_hz(1431, 1000, hpet_hz), 20_489_315);
    // A window that measured nothing must not claim a frequency, and must
    // not divide by zero.
    assert_eq!(timer::measured_hz(1_000_000, 0, hpet_hz), 0);
    assert_eq!(timer::measured_hz(1_000_000, 1000, 0), 0);
}

#[test]
fn a_real_measurement_window_reproduces_a_known_tsc_frequency() {
    // 1.92 GHz TSC, 14.31818 MHz HPET, 1 ms: 1_920_000 TSC counts against
    // 14_318 HPET counts. The window quantises the HPET side to whole
    // counts, so the answer is good to a part in 80_000 - far more than
    // the delay loops and tick reschedules need.
    let got = timer::measured_hz(1_920_000, 14_318, 14_318_180);
    assert!(got > 1_919_800_000 && got < 1_920_200_000, "measured {got}");
}

// ---- the next-deadline rule ------------------------------------------------

#[test]
fn an_on_time_interrupt_keeps_the_phase() {
    // A 1 kHz tick at 1 GHz: 1_000_000 per period. Arriving a few ticks
    // early must not push the next one out, or the rate drifts low.
    let period = 1_000_000u64;
    assert_eq!(timer::next_deadline(10_000_000, period, 9_999_990), 11_000_000);
    assert_eq!(timer::next_deadline(11_000_000, period, 10_999_999), 12_000_000);
    // Exactly on the deadline is on time: the phase is kept, not reset.
    assert_eq!(timer::next_deadline(11_000_000, period, 11_000_000), 12_000_000);
}

#[test]
fn a_late_interrupt_skips_to_now_plus_a_period() {
    // A core that stalled past several deadlines resynchronises from now
    // rather than firing back-to-back to catch up.
    let period = 1_000_000u64;
    assert_eq!(timer::next_deadline(10_000_000, period, 15_000_000), 16_000_000);
    // A few ticks past the deadline is not yet late: the next phase point
    // is still in the future, so the phase is kept and the rate holds.
    assert_eq!(timer::next_deadline(10_000_000, period, 10_000_001), 11_000_000);
    // A full period late: skip to now + period.
    assert_eq!(timer::next_deadline(10_000_000, period, 11_000_000), 12_000_000);
}

#[test]
fn the_next_deadline_is_always_strictly_in_the_future() {
    // Whatever the phase, the result must be past now, or on_irq would arm
    // an already-expired deadline and spin on interrupts.
    let period = 1_000_000u64;
    for now in [0u64, 1, 999_999, 1_000_000, 5_000_000, u64::MAX / 2] {
        let next = timer::next_deadline(now.saturating_sub(period / 2), period, now);
        assert!(next > now, "now {now} gave next {next}");
    }
    // And it saturates rather than wrapping at the top of the counter.
    assert_eq!(timer::next_deadline(u64::MAX, period, u64::MAX), u64::MAX);
}