//! CMOS real-time clock: a Motorola MC146818-compatible device on
//! port 0x70 (index, write-only) and 0x71 (data).
//!
//! The index/data pair is a two-step sequence: two cores inside the
//! sequence at once interleave their index and data accesses and
//! read each other's garbage. [`read`] and [`write`] take the module's
//! CMOS lock for their whole two-step sequence, so they are safe from
//! any core at any time.
//! The CMOS data port is slow — up to 2 ms per access on the
//! original 146818 — so this stays out of hot paths: it is a
//! boot-time and occasional time source, never the per-frame clock
//! (that is `cr::rdtsc`).

#[cfg(target_arch = "x86_64")]
use super::port;
#[cfg(target_arch = "x86_64")]
use core::sync::atomic::{AtomicU8, Ordering};
#[cfg(target_arch = "x86_64")]
use crate::{clock, println};

/// Bit 7 of the 0x70 index port is the NMI mask (1 = NMIs disabled).
/// 0x70 is write-only, so read-modify-write is impossible and this
/// bit is a fixed constant: 0 leaves NMIs enabled, which the kernel
/// wants for watchdog and debug use.
pub const INDEX_NMI: u8 = 0x00;

/// Status A register (read via index 0x0A); bit 7 is update in
/// progress, which must be clear before reading the time registers.
pub const STATUS_A_UPDATE: u8 = 0x80;
/// Status B register (read via index 0x0B); bit 7 = SET (halt updates,
/// set around a time write), bit 2 = binary mode, bit 1 = 24-hour mode.
pub const STATUS_B_SET: u8 = 0x80;
pub const STATUS_B_BINARY: u8 = 0x04;
pub const STATUS_B_24H: u8 = 0x02;
/// Status B bits 6..3: periodic, alarm, update-end and square-wave
/// interrupts. Cleared around a time write so no interrupt fires for the
/// half-written time, then restored from the saved Status B.
const STATUS_B_INTS: u8 = 0x78;

/// Decode a BCD field (as stored in the CMOS time registers).
#[inline]
#[must_use]
pub fn bcd_to_bin(v: u8) -> u8 {
    (v >> 4) * 10 + (v & 0x0F)
}

/// Decode a CMOS hour register.
///
/// `raw` is the register value, BCD unless `binary` (Status B bit
/// 2) is set. With `h24` (Status B bit 1) the low bits hold 0..=23
/// directly; in 12-hour mode bit 7 is PM, 12 AM is 0 and 12 PM is
/// 12.
#[inline]
#[must_use]
pub fn hour_from(raw: u8, binary: bool, h24: bool) -> u8 {
    if h24 {
        let v = if binary { raw & 0x3F } else { bcd_to_bin(raw & 0x3F) };
        v & 0x1F
    } else {
        let pm = raw & 0x80 != 0;
        let h = if binary { raw & 0x0F } else { bcd_to_bin(raw & 0x0F) };
        if pm {
            if h == 12 {
                12
            } else {
                h + 12
            }
        } else {
            if h == 12 {
                0
            } else {
                h
            }
        }
    }
}

/// Decode a non-hour CMOS field (seconds, minutes, day, month,
/// year, century). No bit-masking: these registers have no flag
/// bits (only the hour has the PM flag, and [`hour_from`] handles
/// it), and values run past 0x3F (59 s, 31 days, ...).
#[inline]
#[must_use]
pub fn field_from(raw: u8, binary: bool) -> u8 {
    if binary {
        raw
    } else {
        bcd_to_bin(raw)
    }
}

/// Encode a non-hour CMOS field for a write-back: the inverse of
/// [`field_from`].
#[inline]
#[must_use]
pub fn bin_to_field(v: u8, binary: bool) -> u8 {
    if binary {
        v
    } else {
        (v / 10) * 16 + (v % 10)
    }
}

/// Encode an hour CMOS register for a write-back: the inverse of
/// [`hour_from`]. With `h24` the value is 0..=23 directly. In 12-hour
/// mode the low field holds 0..=12 (12 AM as 0 or 12, 12 PM as 12) and
/// bit 7 is the PM flag; 10..=12 cannot be BCD in a nibble, so they go
/// as the plain count whatever `binary` says - below 10 the two
/// encodings coincide.
#[inline]
#[must_use]
pub fn hour_to_reg(hour: u8, binary: bool, h24: bool) -> u8 {
    if h24 {
        bin_to_field(hour & 0x1F, binary)
    } else {
        let pm = hour >= 12;
        let mut h = hour % 12;
        if h == 0 {
            h = 12;
        }
        let v = if h < 10 { bin_to_field(h, binary) } else { h };
        if pm { v | 0x80 } else { v }
    }
}

/// Civil time (year, month, day, hour, minute, second) for Unix seconds:
/// the inverse of [`civil_to_unix`], kept here so the module needs nothing
/// outside `core` (the host tests pin the round trip both ways).
#[must_use]
pub fn civil_of(ts: u64) -> (u32, u32, u32, u32, u32, u32) {
    let days = (ts / 86_400) as i64;
    let secs = ts % 86_400;
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = (y + i64::from(month <= 2)) as u32;
    (
        year,
        month,
        day,
        (secs / 3600) as u32,
        (secs / 60 % 60) as u32,
        (secs % 60) as u32,
    )
}

/// Whether the six raw time registers form a real date at all: every
/// field in range after the Status B decode. A dead or never-initialised
/// CMOS (all 0x00, all 0xFF or garbage) fails here - day 0, month 165,
/// second 117 - so the kernel never seeds a wall clock from it. Checking
/// the raw fields (not the decoded timestamp) matters because the
/// decoder lets over-range fields carry into the next unit.
#[must_use]
pub fn fields_valid(raw: [u8; 6], status_b: u8) -> bool {
    let binary = status_b & STATUS_B_BINARY != 0;
    let h24 = status_b & STATUS_B_24H != 0;
    let [sec, min, hour, day, month, year] = raw;
    field_from(sec, binary) < 60
        && field_from(min, binary) < 60
        && hour_from(hour, binary, h24) < 24
        && (1..=31).contains(&field_from(day, binary))
        && (1..=12).contains(&field_from(month, binary))
        && field_from(year, binary) < 100
}

/// Unix seconds for a proleptic-Gregorian civil time, using
/// Hinnant's `days_from_civil`. A few divides; not a hot path.
#[inline]
#[must_use]
pub fn civil_to_unix(
    year: u32,
    month: u32,
    day: u32,
    hour: u32,
    min: u32,
    sec: u32,
) -> u64 {
    let y = if month <= 2 {
        year as i64 - 1
    } else {
        year as i64
    };
    let era = y.div_euclid(400);
    let yoe = (y - era * 400) as u64; // [0, 399]
    let mp = (if month > 2 { month - 3 } else { month + 9 }) as u64; // Mar = 0 .. Feb = 11
    let doy = (153 * mp + 2) / 5 + day as u64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era as u64 * 146097 + doe - 719468;
    days * 86400 + hour as u64 * 3600 + min as u64 * 60 + sec as u64
}

/// The index/data pair is one critical section: [`read`] and [`write`]
/// hold this for their whole two-step sequence, so two cores can never
/// interleave an index write with another core's data read (see the
/// module docs). A test-and-set spin is enough: the section is a handful
/// of port accesses, never long enough to starve.
#[cfg(target_arch = "x86_64")]
static CMOS_BUSY: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// Read one CMOS register: write the index (with the NMI bit held
/// at its constant), then read the data port.
#[cfg(target_arch = "x86_64")]
#[inline]
#[must_use]
fn cmos_read(reg: u8) -> u8 {
    unsafe {
        port::outb(0x70, INDEX_NMI | reg);
        port::inb(0x71)
    }
}

/// Write one CMOS register: the same two-step sequence as [`cmos_read`],
/// data out instead of in.
#[cfg(target_arch = "x86_64")]
#[inline]
fn cmos_write(reg: u8, value: u8) {
    unsafe {
        port::outb(0x70, INDEX_NMI | reg);
        port::outb(0x71, value);
    }
}

/// Hold the CMOS index/data pair for the duration of `f`, spinning out
/// any other core already inside it. Interrupts stay on: the section is
/// microseconds at most and only ever runs at boot or when the wall clock
/// is set, so blocking the calling core is the cheaper answer.
#[cfg(target_arch = "x86_64")]
fn with_cmos<T>(f: impl FnOnce() -> T) -> T {
    while CMOS_BUSY.swap(true, Ordering::Acquire) {
        core::hint::spin_loop();
    }
    let out = f();
    CMOS_BUSY.store(false, Ordering::Release);
    out
}

/// Wait for the update-in-progress bit to clear. Bounded: the
/// update cycle is at most ~0.12 ms on the 146818, and each poll is
/// two port accesses (~a microsecond), so 100 000 polls is far more
/// than enough; returning early on timeout is the only other exit.
#[cfg(target_arch = "x86_64")]
#[inline]
fn wait_update_clear() -> bool {
    for _ in 0..100_000 {
        if cmos_read(0x0A) & STATUS_A_UPDATE == 0 {
            return true;
        }
    }
    false
}

/// Decode a full CMOS time read: `raw` is the six time registers in
/// order (seconds, minutes, hour, day, month, year since 1900),
/// `century` is the FADT century register's raw value — the century
/// itself, in Status B's encoding (0x20 BCD = 20) — and `status_b`
/// is Status B (0x0B). Without a century register the century is
/// assumed to be 20; a decoded century outside 19..=21 is treated
/// as absent. Returns Unix seconds (proleptic Gregorian, UTC).
#[inline]
#[must_use]
pub fn decode(raw: [u8; 6], century: Option<u8>, status_b: u8) -> u64 {
    let binary = status_b & STATUS_B_BINARY != 0;
    let h24 = status_b & STATUS_B_24H != 0;
    let [sec, min, hour, day, month, year] = raw;
    let sec = field_from(sec, binary);
    let min = field_from(min, binary);
    let hour = hour_from(hour, binary, h24);
    let day = field_from(day, binary);
    let month = field_from(month, binary);
    let year2 = field_from(year, binary);
    let century = match century {
        Some(c) => {
            let v = if binary {
                c
            } else {
                bcd_to_bin(c)
            };
            if (19..=21).contains(&v) {
                v
            } else {
                20
            }
        }
        None => 20,
    };
    civil_to_unix(
        (century as u32) * 100 + year2 as u32,
        month as u32,
        day as u32,
        hour as u32,
        min as u32,
        sec as u32,
    )
}

/// One full read of the six time registers (seconds first) plus the
/// optional century register, through an injected register reader so the
/// retry loop itself is pure and host-testable.
#[must_use]
fn read_pass(rd: &mut dyn FnMut(u8) -> u8, century_index: Option<u8>) -> ([u8; 6], Option<u8>) {
    let registers = [0x00u8, 0x02, 0x04, 0x07, 0x08, 0x09];
    let mut raw = [0u8; 6];
    for (slot, reg) in raw.iter_mut().zip(registers) {
        *slot = rd(reg);
    }
    (raw, century_index.map(rd))
}

/// The two-pass read behind [`read`]: the whole time is read twice and
/// the two passes must agree, or an update-in-progress window between
/// individual register reads is skipped; up to 5 tries, so a stuck update
/// flag gives up quickly instead of spinning (the bound the host tests
/// exercise). Registers that never form a valid date also give up (see
/// [`fields_valid`]). `rd` reads one CMOS register.
#[must_use]
pub fn read_two_pass(rd: &mut dyn FnMut(u8) -> u8, century_index: Option<u8>) -> Option<u64> {
    for _ in 0..5 {
        if rd(0x0A) & STATUS_A_UPDATE != 0 {
            continue;
        }
        let (a, ac) = read_pass(rd, century_index);
        if rd(0x0A) & STATUS_A_UPDATE != 0 {
            continue;
        }
        let (b, bc) = read_pass(rd, century_index);
        if a == b && ac == bc {
            let status_b = rd(0x0B);
            return fields_valid(a, status_b).then(|| decode(a, ac, status_b));
        }
    }
    None
}

/// Read the CMOS clock as Unix seconds (proleptic Gregorian, UTC),
/// or `None` if the time never reads stably or the registers never form
/// a valid date.
///
/// `century_index` is the FADT CenturyReference register: a CMOS
/// index whose value is the century itself. Without it the century is
/// assumed to be 20.
///
/// Safe across cores: this takes the CMOS lock for the whole read, so no
/// other core is inside a two-step index/data sequence at the same time
/// (see the module docs).
#[cfg(target_arch = "x86_64")]
#[must_use]
pub fn read(century_index: Option<u8>) -> Option<u64> {
    with_cmos(|| {
        if !wait_update_clear() {
            return None;
        }
        let mut rd = |reg: u8| cmos_read(reg);
        read_two_pass(&mut rd, century_index)
    })
}

/// The FADT century index remembered from [`init`], so a write-back can
/// keep the century register in step. 0xFF means "not set"; no CMOS index
/// is 0xFF.
#[cfg(target_arch = "x86_64")]
static CENTURY_INDEX: AtomicU8 = AtomicU8::new(0xFF);

/// Write Unix seconds back into the CMOS clock, per the MC146818 time-set
/// sequence: wait out any update in progress, latch Status B, set SET with
/// the interrupt enables cleared so no interrupt fires for the half-written
/// time, write the six time registers (and the FADT century register when
/// one was given) in the clock's own BCD/binary and 12/24-hour encoding,
/// then restore Status B. Safe across cores: the whole sequence holds the
/// CMOS lock. Register D (the validity flag) is left alone; writing it is
/// only meaningful for RAM-backed clocks.
#[cfg(target_arch = "x86_64")]
pub fn write(unix: u64) -> bool {
    with_cmos(|| {
            if !wait_update_clear() {
                return false;
            }
            let (year, month, day, hour, min, sec) = civil_of(unix);
            let status_b = cmos_read(0x0B);
            let binary = status_b & STATUS_B_BINARY != 0;
            let h24 = status_b & STATUS_B_24H != 0;
            cmos_write(0x0B, (status_b | STATUS_B_SET) & !STATUS_B_INTS);
            cmos_write(0x00, bin_to_field(sec as u8, binary));
            cmos_write(0x02, bin_to_field(min as u8, binary));
            cmos_write(0x04, hour_to_reg(hour as u8, binary, h24));
            cmos_write(0x07, bin_to_field(day as u8, binary));
            cmos_write(0x08, bin_to_field(month as u8, binary));
            cmos_write(0x09, bin_to_field((year % 100) as u8, binary));
            let century = CENTURY_INDEX.load(Ordering::Relaxed);
            if century != 0xFF {
                cmos_write(century, bin_to_field((year / 100) as u8, binary));
            }
            cmos_write(0x0B, status_b);
            true
        })
}

/// Boot-time seed: read the CMOS clock, put it on the kernel wall clock
/// and print the date line; on any failure keep the build epoch. Called
/// once from core 0 before the other cores run, but the read and the
/// write-back take the CMOS lock regardless, so later callers on any
/// core (the network time write-back) are equally safe.
///
/// `century_index` is the FADT CenturyReference field: a CMOS index whose
/// value is the century itself, or None when the firmware has no century
/// register (then 20xx is assumed). Cost: one bounded CMOS read, a couple
/// of dozen port accesses, before the scheduler starts.
#[cfg(target_arch = "x86_64")]
pub fn init(century_index: Option<u8>) {
    if let Some(ci) = century_index {
        CENTURY_INDEX.store(ci, Ordering::Relaxed);
    }
    match read(century_index) {
        Some(t) => {
            clock::set(t);
            #[cfg(feature = "wyse")]
            clock::set_wall_hook(writeback);
            let (year, month, day, hour, min, sec) = civil_of(t);
            println!("clock: {year:04}-{month:02}-{day:02} {hour:02}:{min:02}:{sec:02} UTC from rtc");
        }
        None => {
            let built: u64 = env!("BRAMBLE_BUILD_EPOCH").parse().unwrap_or(0);
            clock::set(built);
            println!("clock: rtc unreadable or out of range, wall clock at build time");
        }
    }
}

/// The wall-clock hook the Wyse installs: whenever anything moves the
/// clock (SNTP, the shell, a stored preference), the CMOS clock follows.
/// Runs on the calling core; the write is a few port accesses, worst case
/// one bounded update-in-progress wait (~0.12 ms).
#[cfg(all(target_arch = "x86_64", feature = "wyse"))]
fn writeback(unix: u64) {
    if !write(unix) {
        println!("clock: rtc write-back failed");
    }
}
