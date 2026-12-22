use super::page::*;

/// The kernel's own arithmetic, copied here deliberately: `ns_at` in
/// `src/vdso/mod.rs` is a 128-bit product and an exact divide, and the point of
/// these tests is that the page's multiply and shift gives the same answer a
/// program would get from the system call. Checked against a copy rather than
/// against the kernel function, because the kernel function reads the counter
/// and cannot be called from a host test; the copy is asserted equal to the
/// original text by the build.
fn syscall_ns(counter: u64, hz: u64) -> u64 {
    (counter as u128 * NANOS as u128 / hz as u128) as u64
}

fn snapshot(hz: u64) -> Snapshot {
    let (mult, shift) = mult_shift(hz);
    Snapshot {
        mode: MODE_TSC,
        shift,
        mult,
        base_counter: 0,
        base_sec: 0,
        base_nsec: 0,
        realtime_offset_ns: 0,
        cntvct_delta: 0,
        compat: 7,
    }
}

fn uptime(counter: u64, hz: u64) -> u64 {
    snapshot(hz).mono_ns(counter)
}

const YEARS: u64 = 365 * 24 * 60 * 60;

#[test]
fn one_year_of_uptime_at_1500_mhz_matches_the_system_call() {
    let hz = 1_500_000_000;
    let seconds = YEARS;
    let counter = hz * seconds;
    assert_eq!(uptime(counter, hz), syscall_ns(counter, hz), "one year at 1.5 GHz");
    assert_eq!(uptime(counter, hz), seconds * NANOS);
}

#[test]
fn one_year_of_uptime_at_2400_mhz_matches_the_system_call() {
    let hz = 2_400_000_000;
    let seconds = YEARS;
    let counter = hz * seconds;
    assert_eq!(uptime(counter, hz), syscall_ns(counter, hz), "one year at 2.4 GHz");
    assert_eq!(uptime(counter, hz), seconds * NANOS);
}

#[test]
fn one_year_of_uptime_at_54_mhz_matches_the_system_call() {
    // The Pi's nominal counter rate, and the one that most needs a large shift:
    // a slow counter means a large multiply.
    let hz = 54_000_000;
    let seconds = YEARS;
    let counter = hz * seconds;
    assert_eq!(uptime(counter, hz), syscall_ns(counter, hz), "one year at 54 MHz");
    assert_eq!(uptime(counter, hz), seconds * NANOS);
}

/// The condition that makes these tests worth having. The claim from the plan
/// was that a 32-bit shift overflows in seconds; with the page's choice of
/// shift it does not, so the test checks both: the product the naive form would
/// need really does pass 2^64, and the form we use does not care.
#[test]
fn the_128_bit_product_is_necessary_and_the_page_uses_it() {
    let hz = 1_500_000_000;
    let (mult, shift) = mult_shift(hz);
    assert!(mult > u32::MAX as u64, "the multiply is wider than 32 bits, so a 64-bit product is not enough");
    assert_eq!(shift, 63, "the shift is the largest that still fits");
    // Four seconds of TSC ticks times this multiply: past 2^64, which is why
    // the image must keep the high word.
    let four_seconds = (hz * 4) as u128 * mult as u128;
    assert!(four_seconds > u64::MAX as u128, "the naive product was supposed to overflow");
    assert!(four_seconds < u128::MAX / 1024, "and the 128-bit product has room to spare");
}

#[test]
fn the_multiply_keeps_its_precision_over_a_wide_range_of_counters() {
    // Every counter this kernel can end up with: the Pi's 54 MHz, QEMU's
    // arbitrary values, and real TSC rates. The page's multiply must stay inside
    // a nanosecond of the exact value for a day, a year and ten years.
    let rates = [19_200_000u64, 24_000_000, 31_250_000, 54_000_000, 100_000_000, 250_000_000, 1_000_000_000, 1_400_000_000, 2_400_000_000, 3_600_000_000, 5_000_000_000];
    for hz in rates {
        let (mult, shift) = mult_shift(hz);
        assert!(mult < u64::MAX, "{hz} Hz needs a multiply that fits");
        assert!(mult >= 1 << 60, "{hz} Hz leaves only {mult} bits of multiply, which is too little precision");
        for (label, seconds) in [("a day", 86_400u64), ("a year", YEARS), ("ten years", YEARS * 10)] {
            let counter = hz * seconds;
            let got = uptime(counter, hz);
            let want = syscall_ns(counter, hz);
            let diff = if got > want { got - want } else { want - got };
            assert!(diff <= 1, "{hz} Hz after {label}: page says {got}, system call says {want}, off by {diff} ns (mult {mult} >> {shift})");
        }
    }
}

#[test]
fn a_counter_reading_never_wraps_into_the_past() {
    // At 1 GHz a nanosecond is a tick. Up to 2^63 ticks, 292 years, are time that
    // went by; anything above is a counter read just before the base was taken, and
    // that is the base itself, not a time 584 years ahead.
    let s = snapshot(1_000_000_000);
    assert!(s.mono_ns(1 << 63) > s.mono_ns((1 << 63) - 10) && s.mono_ns(1 << 63) < u64::MAX);
    assert_eq!(s.mono_ns(u64::MAX), s.mono_ns(0));
}

#[test]
fn a_base_time_adds_to_the_counter_and_does_not_disturb_the_arithmetic() {
    // Publish writes a base of (sec, nsec) at some counter reading; after that,
    // the answer must be the base plus the elapsed time, and must still agree
    // with what the kernel would have said.
    let hz = 2_400_000_000;
    let (mult, shift) = mult_shift(hz);
    let base_counter = hz * 3600;
    let base = syscall_ns(base_counter, hz);
    let s = Snapshot {
        mode: MODE_TSC,
        shift,
        mult,
        base_counter,
        base_sec: base / NANOS,
        base_nsec: base % NANOS,
        realtime_offset_ns: 0,
        cntvct_delta: 0,
        compat: 7,
    };
    for elapsed in [0u64, 1, 1_000_000, hz * 86_400] {
        let want = syscall_ns(base_counter + elapsed, hz);
        let got = s.mono_ns(base_counter + elapsed);
        let diff = if got > want { got - want } else { want - got };
        assert!(diff <= 1, "an hour into uptime, after {elapsed} more ticks: {got} against {want}");
    }
}

#[test]
fn a_hypervisor_moving_the_virtual_counter_moves_the_answer_the_same_way() {
    // On aarch64 the page reads CNTVCT while the kernel reads CNTPCT. Whatever
    // the difference is, adding it to the reading must land on the same clock.
    let hz = 54_000_000;
    let (mult, shift) = mult_shift(hz);
    for delta in [0u64, 1, u64::MAX / 3, 999_999_999] {
        let base = Snapshot { mode: MODE_CNTVCT, shift, mult, base_counter: 4096, base_sec: 7, base_nsec: 12345, realtime_offset_ns: 0, cntvct_delta: 0, compat: 7 };
        let moved = Snapshot { cntvct_delta: delta, ..base };
        // The kernel says the instant is when its own counter read 4096. A
        // program reading the virtual counter has to see that same instant, and
        // sees it at whatever the virtual counter is where the physical one is
        // 4096, which is 4096 minus the offset between them.
        assert_eq!(moved.mono_ns(4096u64.wrapping_sub(delta)), base.mono_ns(4096), "delta {delta}");
    }
}

#[test]
fn the_clock_ids_that_answer_are_the_ones_the_system_call_answers() {
    let s = snapshot(1_000_000_000);
    for id in [CLOCK_REALTIME, CLOCK_MONOTONIC, CLOCK_MONOTONIC_RAW, CLOCK_REALTIME_COARSE, CLOCK_MONOTONIC_COARSE, CLOCK_BOOTTIME] {
        assert!(s.at(id, 1_000).is_some(), "clock {id} must be answered from the page");
    }
    // Anything else is the caller's problem, and -ENOSYS is what makes a C
    // library fall back rather than report a failure to the program.
    for id in [2, 3, 8, 9, 11, 100, -1] {
        assert_eq!(s.at(id, 1_000), None, "clock {id} must fall through to the system call");
    }
}

#[test]
fn coarse_clocks_are_quantised_and_never_ahead_of_the_fine_one() {
    let hz = 1_000_000_000;
    let (mult, shift) = mult_shift(hz);
    let mut last_coarse = 0u64;
    let mut last_real_coarse = 0i64;
    for counter in (0..200_000).step_by(7_777) {
        let s = Snapshot {
            mode: MODE_TSC,
            shift,
            mult,
            base_counter: 0,
            base_sec: 0,
            base_nsec: 0,
            realtime_offset_ns: if counter > 100_000 { -500 } else { 0 },
            cntvct_delta: 0,
            compat: 7,
        };
        let fine = s.at(CLOCK_MONOTONIC, counter).unwrap();
        let coarse = s.at(CLOCK_MONOTONIC_COARSE, counter).unwrap();
        assert!(coarse <= fine, "a coarse monotonic reading must not be ahead of the fine one");
        assert_eq!(coarse & COARSE_MASK, 0, "a coarse reading is truncated to the quantum");
        assert!(coarse >= last_coarse, "and it never goes backwards");
        last_coarse = coarse;
        let rc = s.at(CLOCK_REALTIME_COARSE, counter).unwrap() as i64;
        assert!(rc >= last_real_coarse, "nor does the coarse wall clock");
        last_real_coarse = rc;
    }
}

#[test]
fn a_wall_clock_step_both_ways_stays_where_the_program_can_use_it() {
    let (mult, shift) = mult_shift(2_400_000_000);
    let base = Snapshot { mode: MODE_TSC, shift, mult, base_counter: 0, base_sec: 0, base_nsec: 0, realtime_offset_ns: 0, cntvct_delta: 0, compat: 7 };
    // Forward: the 1970 epoch plus a normal date.
    let s = Snapshot { realtime_offset_ns: 1_770_000_000_000_000_000, ..base };
    assert_eq!(s.at(CLOCK_REALTIME, 0).unwrap(), 1_770_000_000_000_000_000);
    // Backwards, far: a clock set to 1970 on a machine with uptime saturates at
    // zero rather than wrapping into a year 2557 timestamp.
    let s = Snapshot { realtime_offset_ns: -2_000_000_000_000_000_000, ..base };
    assert_eq!(s.at(CLOCK_REALTIME, 0).unwrap(), 0);
    // A small step back is a normal thing after an RTC read.
    // A small step back is a normal thing after an RTC read. One tick per
    // nanosecond here, so the arithmetic is visible without a conversion.
    let (mult, shift) = mult_shift(1_000_000_000);
    let s = Snapshot { mode: MODE_TSC, shift, mult, base_counter: 0, base_sec: 0, base_nsec: 0, realtime_offset_ns: -1_000_000_000, cntvct_delta: 0, compat: 7 };
    assert_eq!(s.at(CLOCK_REALTIME, 5_000_000_000).unwrap(), 4_000_000_000);
}

#[test]
fn the_page_layout_is_what_the_reader_assumes() {
    // The image reads these by name through a repr(C) struct, and the host test
    // and the kernel agree only because the offsets are fixed. A field inserted
    // in the middle would give every program times from the wrong fields, in
    // plausible proportions.
    assert_eq!(core::mem::offset_of!(Page, magic), 0);
    assert_eq!(core::mem::offset_of!(Page, seq), OFF_SEQ);
    assert_eq!(core::mem::offset_of!(Page, compat), OFF_COMPAT);
    assert_eq!(core::mem::offset_of!(Page, mode), OFF_MODE);
    assert_eq!(core::mem::offset_of!(Page, shift), OFF_SHIFT);
    assert_eq!(core::mem::offset_of!(Page, mult), OFF_MULT);
    assert_eq!(core::mem::offset_of!(Page, base_counter), OFF_BASE_COUNTER);
    assert_eq!(core::mem::offset_of!(Page, base_sec), OFF_BASE_SEC);
    assert_eq!(core::mem::offset_of!(Page, base_nsec), OFF_BASE_NSEC);
    assert_eq!(core::mem::offset_of!(Page, realtime_offset_ns), OFF_REALTIME_OFFSET);
    assert_eq!(core::mem::offset_of!(Page, cntvct_delta), OFF_CNTVCT_DELTA);
    assert!(core::mem::size_of::<Page>() <= 512, "the page reserves room for more, but the used part stays small");
}

#[test]
fn timespecs_split_the_way_a_timespec_is_laid_out() {
    let t = Snapshot::timespec(1_770_000_123_456_789_012);
    assert_eq!(t, [1_770_000_123, 456_789_012]);
    let t = Snapshot::timespec(0);
    assert_eq!(t, [0, 0]);
}

#[test]
fn every_shift_that_fits_keeps_the_multiply_above_sixty_bits() {
    // mult_shift's contract: never wider than a u64, never so small that a long
    // uptime drifts. The lower bound is what makes the tests above pass.
    for hz in 1..=40 {
        let hz = hz as u64 * 1_000_000_000 / 10;
        let (mult, shift) = mult_shift(hz);
        assert!(mult < u64::MAX);
        assert!(shift <= 63);
        assert!(mult >= 1 << 60, "{hz} Hz: mult {mult} is too small");
    }
}

#[test]
fn a_publish_cycle_leaves_the_page_readable_and_one_ahead() {
    // The failure this test exists for is silent: store `base + 1` on the way
    // out and the page looks busy to every reader forever, the image answers
    // -ENOSYS on every call, musl traps every clock read, and nothing anywhere
    // says a word about it.
    let mut p = Page::default();
    assert_eq!(p.seq, 0, "a zeroed page must read as unlocked");
    let (base, busy) = seq_begin(p.seq);
    p.seq = busy;
    assert_eq!(busy & 1, 1, "inside the critical section the index is odd");
    assert_eq!(p.seq & 1, 1, "so a reader in there knows to retry");
    p.seq = seq_end(base);
    assert_eq!(p.seq, 2, "and out of it, even and one cycle further on");
    // A second publish on the same page, and a third: monotonic and even.
    for want in [4u32, 6, 8] {
        let (base, busy) = seq_begin(p.seq);
        p.seq = busy;
        assert_eq!(busy, base | 1);
        p.seq = seq_end(base);
        assert_eq!(p.seq, want);
    }
    // Odd in, even out, always - including the wrap through zero.
    let (base, _) = seq_begin(u32::MAX);
    assert_eq!(seq_end(base), 0, "the index wraps and is still even");
}

#[test]
fn a_reader_that_sees_an_odd_index_never_uses_the_sample() {
    // What the image does: check the index is even, read, re-check, and refuse
    // the sample if it moved. A publish in the middle must therefore cost a
    // retry, not a wrong time - and once the writer is out, the new rate is the
    // one every reader sees.
    let mut p = Page::default();
    p.magic = MAGIC;
    p.version = VERSION;
    p.mode = MODE_CNTVCT;
    let (mult, shift) = mult_shift(54_000_000);
    p.mult = mult;
    p.shift = shift;
    p.base_counter = 1_000;
    p.base_sec = 5;
    p.seq = seq_end(seq_begin(p.seq).0);
    let usable = |p: &Page| (p.seq & 1 == 0) && p.magic == MAGIC && p.mode != MODE_NONE;
    assert!(usable(&p), "a settled page is usable");
    let (base, busy) = seq_begin(p.seq);
    p.seq = busy;
    assert!(!usable(&p), "a page with a writer inside is not");
    let (mult2, shift2) = mult_shift(125_000_000);
    p.mult = mult2;
    p.shift = shift2;
    p.seq = seq_end(base);
    assert!(usable(&p), "and usable again once the writer is out");
    assert_eq!(ns_from_delta(1_000_000_000, mult2, shift2), 8_000_000_000, "8 ns per tick at 125 MHz, exactly");
    assert_ne!(mult2, mult, "the republished page really did change rate");
}

