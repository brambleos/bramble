//! The vDSO data page: its layout, and the arithmetic that turns a raw
//! counter reading into a timespec.
//!
//! This file is the single definition of both. It is compiled three times:
//! into the kernel (`src/vdso/mod.rs`), into the user image
//! (`user/vdso/src/lib.rs`), and into the host tests
//! (`tools/vdso-host/src/lib.rs`), so the page layout and the maths cannot
//! drift between the writer, the reader and the checker. The layout is ours
//! (the shape Linux documents as the vvar/vsyscall data page, since musl
//! finds symbols by name and only reads what we point it at through the
//! auxv); the numbers below are ABI, so a program sees the same struct on
//! both arches.
//!
//! # Update rule
//!
//! There is no periodic writer. `mono` is a pure function of the counter, so
//! the only writes are calibration at boot, a wall-clock step, and a republish
//! when the counter relationship changes. Nothing happens here on a tick and
//! nothing happens here on core 0 specifically.
//!
//! # Overflow
//!
//! The multiply is 64x64 and the product is kept in 128 bits before the
//! shift, because the alternative is wrong within seconds: a 1.5 GHz TSC with
//! the usual `shift = 32` has `mult` near 2^32, and `(counter - base) * mult`
//! passes 2^64 after about four seconds of uptime. `shift` is chosen as large
//! as `mult` tolerates (up to 63), which keeps `mult` above 2^60 for every
//! realistic counter rate and so keeps the truncation error below a
//! picosecond - see the host tests for the numbers at one year of uptime.

/// ASCII "BVDS", Bramble vDSO.
pub const MAGIC: u32 = 0x4256_4553;
pub const VERSION: u32 = 1;

/// No fast path: every call in the image returns -ENOSYS and musl does the
/// system call, which is exactly what happened before the vDSO existed.
pub const MODE_NONE: u32 = 0;
/// The counter is the TSC, invariant, read with `rdtsc`.
pub const MODE_TSC: u32 = 1;
/// The counter is the virtual counter, read with `mrs cntvct_el0` at EL0 and
/// corrected by `cntvct_delta` into the kernel's physical-counter domain.
pub const MODE_CNTVCT: u32 = 2;

/// Clock ids, from the public Linux ABI this kernel presents.
pub const CLOCK_REALTIME: i32 = 0;
pub const CLOCK_MONOTONIC: i32 = 1;
pub const CLOCK_MONOTONIC_RAW: i32 = 4;
pub const CLOCK_REALTIME_COARSE: i32 = 5;
pub const CLOCK_MONOTONIC_COARSE: i32 = 6;
pub const CLOCK_BOOTTIME: i32 = 7;

pub const NANOS: u64 = 1_000_000_000;
/// `CLOCK_*_COARSE` answers are truncated to this mask rather than to the
/// tick period, so the reader never divides. It is the power of two above
/// 1 ms, so a coarse read is at most about 1 ms stale - which is the point of
/// a coarse clock - and it never goes backwards. The system call answers the
/// same way, from the same code, so the two paths cannot disagree.
pub const COARSE_MASK: u64 = (1 << 20) - 1;

/// The data page. 96 bytes of the 4 KiB page, and the rest of the offsets
/// below are asserted in the host tests.
#[repr(C)]
#[derive(Default)]
pub struct Page {
    /// MAGIC.
    pub magic: u32,
    /// VERSION.
    pub version: u32,
    /// Seqlock: odd while a writer is inside.
    pub seq: u32,
    /// Which of the entry points may use the fast path. Mirrors the Linux
    /// field's meaning so nothing has to be explained to a C library that
    /// looks for it: bit 0 clock_gettime, bit 1 gettimeofday, bit 2 time.
    pub compat: u32,
    /// MODE_*.
    pub mode: u32,
    /// Zero-extend it and you get the shift of the multiply.
    pub shift: u32,
    /// Counter ticks to nanoseconds, `mult >> shift`.
    pub mult: u64,
    /// Counter frequency, informational (the boot line prints it).
    pub counter_hz: u64,
    /// What a coarse answer is truncated to, informational.
    pub coarse_ns: u64,
    /// Counter reading at the moment `base_sec`:`base_nsec` was true.
    pub base_counter: u64,
    /// Kernel monotonic clock, seconds, at `base_counter`.
    pub base_sec: u64,
    /// ... and its nanosecond remainder.
    pub base_nsec: u64,
    /// Realtime minus monotonic. Signed, because a wall-clock step can be
    /// either way; it is added as a signed value.
    pub realtime_offset_ns: i64,
    /// What to add to a CNTVCT_EL0 read to get the kernel's counter. Zero on
    /// x86, and measured rather than assumed on aarch64.
    pub cntvct_delta: u64,
    /// Future fields, zero today.
    pub reserved: [u64; 4],
}

/// Bits of [`Page::compat`], in the order Linux defines them: the fast path can
/// be turned off for one entry point without taking the page away, and both the
/// writer and the system call read them through these names.
pub const COMPAT_CLOCK_GETTIME: u32 = 1;
pub const COMPAT_GETTIMEOFDAY: u32 = 2;
pub const COMPAT_TIME: u32 = 4;

pub const OFF_SEQ: usize = 8;
pub const OFF_COMPAT: usize = 12;
pub const OFF_MODE: usize = 16;
pub const OFF_SHIFT: usize = 20;
pub const OFF_MULT: usize = 24;
pub const OFF_BASE_COUNTER: usize = 48;
pub const OFF_BASE_SEC: usize = 56;
pub const OFF_BASE_NSEC: usize = 64;
pub const OFF_REALTIME_OFFSET: usize = 72;
pub const OFF_CNTVCT_DELTA: usize = 80;

/// Enter the seqlock. The page starts zeroed, so the first writer must leave an
/// *even* index behind when it finishes; `begin` returns the even base to come
/// back to and the odd value to store while inside the critical section.
pub const fn seq_begin(current: u32) -> (u32, u32) {
    let base = current & !1;
    (base, base | 1)
}

/// Leave the seqlock: one even step past where we came in. Storing `base + 1`
/// instead would look like a writer still inside, forever, to every reader - the
/// image would return -ENOSYS on every call and every clock read would trap
/// with nothing on the console to say so, which is the whole failure mode of a
/// half-written seqlock and is why this is a function and not arithmetic at the
/// call site.
pub const fn seq_end(base: u32) -> u32 {
    base.wrapping_add(2)
}

// The offsets are the ABI the reader in `user/vdso` works against; it cannot use
// `offset_of!` because it is compiled as a separate program. Checked here, in the
// kernel build, so that a field moving in the struct is a build error rather than
// a clock that reads as garbage in user space and silently falls through.
const _: () = {
    assert!(core::mem::offset_of!(Page, seq) == OFF_SEQ);
    assert!(core::mem::offset_of!(Page, compat) == OFF_COMPAT);
    assert!(core::mem::offset_of!(Page, mode) == OFF_MODE);
    assert!(core::mem::offset_of!(Page, shift) == OFF_SHIFT);
    assert!(core::mem::offset_of!(Page, mult) == OFF_MULT);
    assert!(core::mem::offset_of!(Page, base_counter) == OFF_BASE_COUNTER);
    assert!(core::mem::offset_of!(Page, base_sec) == OFF_BASE_SEC);
    assert!(core::mem::offset_of!(Page, base_nsec) == OFF_BASE_NSEC);
    assert!(core::mem::offset_of!(Page, realtime_offset_ns) == OFF_REALTIME_OFFSET);
    assert!(core::mem::offset_of!(Page, cntvct_delta) == OFF_CNTVCT_DELTA);
};

/// The largest `shift` whose matching `mult` still fits a u64, with the multiply
/// rounded to nearest. Rounded, not floored, so the error against a
/// true divide is symmetric and bounded by half an LSB of `mult` rather than
/// by a whole one.
pub const fn mult_shift(hz: u64) -> (u64, u32) {
    let mut shift = 63u32;
    loop {
        let scale = (1u128 << shift).wrapping_mul(NANOS as u128);
        let mult = (scale + (hz as u128 / 2)) / hz as u128;
        if mult < u64::MAX as u128 {
            return (mult as u64, shift);
        }
        if shift == 0 {
            return (u64::MAX, 0);
        }
        shift -= 1;
    }
}

/// `delta` counter ticks in nanoseconds: the full 128-bit product, rounded, and
/// shifted.
///
/// The half-LSB that is added before the shift is not decoration. Truncating
/// instead gives an answer that is always a little low, so whenever the true
/// time is an exact number of nanoseconds - which is what a whole second looks
/// like - the result comes out one nanosecond early, and a program that reads
/// the clock at the top of a second sees `1770000122999999999`. Rounded, the
/// error is symmetric and the common exact cases land exactly. Saturates rather
/// than wrapping, so a counter read after centuries of uptime returns a large
/// time instead of an old one.
pub const fn ns_from_delta(delta: u64, mult: u64, shift: u32) -> u64 {
    let half = if shift > 0 { 1u128 << (shift - 1) } else { 0 };
    let ns = (delta as u128 * mult as u128 + half) >> shift;
    if ns > u64::MAX as u128 {
        u64::MAX
    } else {
        ns as u64
    }
}

/// A copy of the page read under the seqlock, or the values a reader should
/// use as if it had been read. `ok` is false when the sequence moved, and the
/// caller must retry or fall through to a system call.
#[derive(Clone, Copy, Default)]
pub struct Snapshot {
    pub mode: u32,
    pub shift: u32,
    pub mult: u64,
    pub base_counter: u64,
    pub base_sec: u64,
    pub base_nsec: u64,
    pub realtime_offset_ns: i64,
    pub cntvct_delta: u64,
    pub compat: u32,
}

impl Snapshot {
    /// Nanoseconds of the monotonic clock for a raw counter value. The
    /// `cntvct_delta` correction happens here, so every reader does it and no
    /// caller can forget it.
    pub const fn mono_ns(&self, counter: u64) -> u64 {
        let counter = counter.wrapping_add(self.cntvct_delta);
        // A counter read a moment before the base was taken is the base, and not a delta
        // of almost 2^64 ticks.
        let delta = counter.wrapping_sub(self.base_counter);
        let delta = if delta > 1 << 63 { 0 } else { delta };
        self.base_sec
            .saturating_mul(NANOS)
            .saturating_add(self.base_nsec)
            .saturating_add(ns_from_delta(delta, self.mult, self.shift))
    }

    /// Nanoseconds of the wall clock, which is the monotonic clock plus the
    /// published offset. A negative offset that would take the clock before
    /// the epoch answers 0 rather than wrapping into a huge future.
    pub const fn realtime_ns(&self, counter: u64) -> u64 {
        let mono = self.mono_ns(counter);
        if self.realtime_offset_ns < 0 {
            mono.saturating_sub((-self.realtime_offset_ns) as u64)
        } else {
            mono.saturating_add(self.realtime_offset_ns as u64)
        }
    }

    /// The answer for `clock`, or None when the fast path does not know it.
    /// Coarse clocks are truncated here, so the system call and the image
    /// share one definition of "coarse".
    pub const fn at(&self, clock: i32, counter: u64) -> Option<u64> {
        let ns = match clock {
            CLOCK_REALTIME | CLOCK_REALTIME_COARSE => self.realtime_ns(counter),
            CLOCK_MONOTONIC | CLOCK_MONOTONIC_RAW | CLOCK_MONOTONIC_COARSE | CLOCK_BOOTTIME => self.mono_ns(counter),
            _ => return None,
        };
        Some(match clock {
            CLOCK_REALTIME_COARSE | CLOCK_MONOTONIC_COARSE => ns & !COARSE_MASK,
            _ => ns,
        })
    }

    /// Split into the two halves of a `struct timespec`. The image writes one into
    /// the caller's buffer with this, and the kernel's system call path has its own
    /// copy of the split in `syscall.rs`, so the kernel build never reaches here -
    /// the host tests do, which is the point of keeping it next to `at`.
    #[allow(dead_code)]
    pub const fn timespec(ns: u64) -> [u64; 2] {
        [ns / NANOS, ns % NANOS]
    }
}
