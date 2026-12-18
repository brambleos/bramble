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
#[test]
fn an_interrupt_that_is_a_tick_and_a_guard_at_once_does_both() {
    // The fault this shape replaces: the tick path used to decide the tick and
    // return, and the driver's hard deadline was simply lost — a display trial with
    // nobody left to end it.  One interrupt, two jobs, and the beat keeps its phase.
    let shot = timer::decide(1_000_000, 1_000_000, 1_000_000, 10_000);
    assert!(shot.run_guard, "the guard ran");
    assert!(shot.count, "and so did the tick");
    assert_eq!(shot.slot, 1_010_000, "the beat carries on to the next period");
    assert_eq!(shot.arm, 1_010_000, "and the guard is not left on the hardware, because it is out of its slot already");
}

#[test]
fn a_guard_due_with_no_beat_of_its_own_leaves_the_hardware_empty_for_the_callback() {
    // The trial's own rhythm: a core with no scheduler slice, only a guard.  The
    // interrupt must not leave the timer pointed at the moment it just answered, or
    // the core spins on its own deadline a thousand times a second.
    let shot = timer::decide(2_000_000, 2_000_000, 0, 0);
    assert!(shot.run_guard);
    assert!(!shot.count, "a guard is not a tick, and the idle accounting must not pretend it was");
    assert_eq!(shot.slot, 0);
    assert_eq!(shot.arm, 0, "nothing armed, which is what the callback is expected to fix by re-arming");
}

#[test]
fn an_early_wake_keeps_the_deadline_and_still_runs_the_guard() {
    // A one-shot delta too big for the count register clamps to the maximum, so the
    // interrupt arrives before the TSC deadline.  Counting that as a tick would hand
    // the scheduler time it never gave, and dropping the guard would lose a deadline.
    let shot = timer::decide(5_000_000, 4_000_000, 9_000_000, 0);
    assert!(shot.run_guard, "the guard was due four seconds ago");
    assert!(!shot.count, "the deadline has not come, so this is not a tick");
    assert_eq!(shot.slot, 9_000_000, "the nap goes back where it was");
    assert_eq!(shot.arm, 9_000_000, "and the hardware goes back to the nap, because the guard it just answered is out of its slot");
    // The same wake with the guard still in the future, which is the case the hardware
    // has to be pointed at the earlier of the two for.
    let shot = timer::decide(5_000_000, 5_500_000, 9_000_000, 0);
    assert!(!shot.run_guard, "not due");
    assert_eq!(shot.arm, 5_500_000, "the guard is sooner than the nap");
}

#[test]
fn a_beat_that_ends_leaves_the_guard_on_the_hardware() {
    // What a scheduler slice's `disarm` must not do: this is the decision it makes
    // from the same words, and the reason the trial's time limit survives one.
    let shot = timer::decide(3_000_000, 2_500_000, 3_000_000, 0);
    assert!(shot.run_guard);
    assert!(shot.count, "the last tick of a one-shot wake is still a tick");
    assert_eq!(shot.slot, 0, "the beat is over");
    assert_eq!(shot.arm, 0, "the guard came due in this same interrupt, so nothing is left armed");
    // The same interrupt one moment earlier, with the guard still in the future: the
    // hardware goes to the guard rather than to nothing, which is `disarm` with a
    // guard up.
    let shot = timer::decide(3_000_000, 3_500_000, 3_000_000, 0);
    assert_eq!(shot.arm, 3_500_000, "taking a core's own deadline down leaves its guard up");
    assert!(!shot.run_guard, "and it is not due yet");
}

#[test]
fn the_earlier_of_two_arms_ignores_the_one_that_is_nothing() {
    // The helper `program` and `disarm` share, in the case that matters: a zero slot
    // means nothing armed, not a deadline at the bottom of the counter.
    assert_eq!(timer::earlier(0, 500), 500);
    assert_eq!(timer::earlier(500, 0), 500);
    assert_eq!(timer::earlier(400, 500), 400);
    assert_eq!(timer::earlier(500, 400), 400);
    assert_eq!(timer::earlier(0, 0), 0);
}

/// What the guard costs the paths that do not use it, measured rather than claimed.
/// The load itself cannot be timed here (it is a kernel static, not a pure function),
/// so this measures the largest piece the guard adds to a timer interrupt with nothing
/// armed: `decide` and the one compare the caller does first.  A call that costs a few
/// nanoseconds is a few cycles, which is what "one load and a branch" is supposed to
/// mean; the load is of a line this core owns and writes to nobody else's.
#[test]
fn the_guard_costs_a_timer_interrupt_that_has_no_use_for_it_a_few_cycles() {
    use std::time::Instant;
    const N: u32 = 20_000_000;
    let began = Instant::now();
    let mut hits = 0u64;
    for i in 0..N {
        // Nothing armed: the common case on seven cores out of eight.
        let shot = timer::decide(u64::from(i) * 1000, 0, u64::from(i) * 1000, 10_000);
        hits += u64::from(shot.count);
    }
    let ns = began.elapsed().as_nanos() as u64 / u64::from(N);
    assert!(hits + 1 >= u64::from(N), "every call but the first, which reads as nothing armed, was a tick");
    println!("guard decision: {ns} ns per timer interrupt, nothing armed");
    assert!(ns < 20, "the guard's whole addition to an unrelated interrupt is under 20 ns, not a memory operation: {ns} ns");
}
