//! plan 3.3: the fast time call.
//!
//! Every `clock_gettime` a program makes used to be a system call. musl looks
//! for a vDSO in the auxv before it does that, so offering one - two pages
//! mapped read-only into every task, code in the first and a seqlock-protected
//! time page in the second - turns the common time read into a counter read
//! and a multiply.
//!
//! # One time source
//!
//! [`counter`] is the kernel's own reading: on x86 `rdtsc`, which is what
//! [`crate::timer::now`] returns and what LAPIC deadlines are computed from;
//! on aarch64 `CNTPCT_EL0`, likewise what [`crate::timer::now`] and the timer
//! interrupt use. The image reads the counter an unprivileged task can reach -
//! `rdtsc`, or `CNTVCT_EL0`, which `init_user()` already permits - and puts it
//! in that same domain with the published `cntvct_delta`. A program that reads
//! the time from the page and then sleeps until that instant therefore
//! compares the kernel's counter against the kernel's counter, and the only
//! disagreement left is the sub-nanosecond truncation of the multiply, which
//! the host tests bound at one year of uptime.
//!
//! # Update rule
//!
//! No periodic writer, and nothing on core 0 in particular. The monotonic
//! clock is a pure function of the counter, so the page is written at boot,
//! when the wall clock is stepped, and when the system call path notices the
//! counter relationship has moved.
//!
//! # What is not here
//!
//! No clock is invented. The ids and values are the ones `src/syscall.rs`
//! already answers; anything the page does not know returns -ENOSYS from the
//! image and musl does the system call as before.

pub mod page;

use crate::console::log_line;
use crate::task::PAGE;
use crate::sync::SpinLock;
use crate::vdso::page::{MODE_CNTVCT, MODE_NONE, MODE_TSC, Page, Snapshot, VERSION};
use alloc::alloc::{alloc_zeroed, Layout};
use alloc::format;
use alloc::string::String;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};

pub use page::{CLOCK_BOOTTIME, CLOCK_MONOTONIC, CLOCK_MONOTONIC_COARSE, CLOCK_MONOTONIC_RAW, CLOCK_REALTIME, CLOCK_REALTIME_COARSE};

/// Where the two pages are mapped in every task: the last two pages of the
/// window, derived rather than written down.
///
/// Nothing here is a literal. The window moves (2^38 over a 1 GiB stack region on
/// x86_64 today, and the paging work is taking it to 2^39 over a 256 GiB span,
/// with aarch64 elsewhere again) so it is computed from `USER_BASE` and `USER_SPAN`, the two numbers the
/// address-space code itself uses to decide what is mappable. Any fixed address
/// would either fall outside a moved window and fault on the first clock read,
/// or collide with whatever the window grows to cover.
///
/// The top of the span, and not the bottom, because the bottom is where the
/// program image, the interpreter and the heap live, and just above the top is
/// where a stack grows down to. `Space::window` admits a mapping whose end is
/// `USER_END`, and the VMA recorded for these pages in `Task::load` is what
/// keeps a high `mmap` from being handed them. The image is linked at zero and
/// position-independent, so this address is ours to choose, not the linker's.
pub const BASE: u64 = crate::mmu::USER_BASE + crate::mmu::USER_SPAN - 2 * PAGE;
/// The data page, always the page after the code.
pub const DATA: u64 = BASE + PAGE;

/// The prelinked image, built by `make vdso` for this arch and validated by
/// `scripts/vdso-check.py`. Embedded whole: the kernel does not parse it, it
/// copies page zero and maps it, exactly as a program will see it.
/// Where the image for this arch came from, decided by `build.rs`: the artifact
/// `make vdso` wrote, or an empty stand-in in the output directory. Nothing else
/// in the tree needs the path, and the module must not care which of the two it
/// got - a program's clock is answered either way.
pub const IMAGE: &[u8] = include_bytes!(env!("VDSO_IMAGE"));

/// Frame holding the mapped code page, or 0 before [`init`] or after a failure.
static CODE: AtomicU64 = AtomicU64::new(0);
/// Frame holding the data page. Its address never changes, which is what lets
/// every task map the same frame and one publish reach them all.
static DATAPAGE: AtomicU64 = AtomicU64::new(0);
/// MODE_* of the page, mirrored so the boot and syscall paths can ask without
/// touching the page.
static MODE: AtomicU32 = AtomicU32::new(MODE_NONE);
/// Writers serialise here; readers never take this, they use the seqlock.
static WRITE: SpinLock<()> = SpinLock::new(());

/// The kernel's counter reading - literally the function deadlines are built
/// from, so the two cannot be in different domains.
#[inline(always)]
pub fn counter() -> u64 {
    crate::timer::now()
}

/// Nanoseconds for a given counter reading, exactly, the way the kernel has
/// always done it. The trap path uses this; the image uses the multiply and
/// shift the host tests tie back to it.
pub fn ns_at(counter: u64) -> u64 {
    (counter as u128 * page::NANOS as u128 / crate::timer::freq().max(1) as u128) as u64
}

/// The counter the image will read, converted into [`counter`]'s domain. Used
/// only to measure the relationship between the two at publish time.
#[cfg(target_arch = "x86_64")]
#[inline(always)]
fn user_counter() -> u64 {
    counter()
}

#[cfg(target_arch = "aarch64")]
#[inline(always)]
fn user_counter() -> u64 {
    // CNTVCT_EL0 is what EL0 may read. The delta against the physical counter
    // the kernel uses is measured rather than assumed to be zero, because a
    // hypervisor may give the two different offsets. The processor layer keeps
    // its sysreg accessor to itself, so this one read is written out.
    let v: u64;
    // SAFETY: reading a counter register has no side effects and touches no memory.
    unsafe {
        core::arch::asm!("mrs {v}, cntvct_el0", v = out(reg) v, options(nomem, nostack, preserves_flags))
    };
    v
}

/// True when the TSC is invariant: CPUID.8000_0007H EDX bit 8, the public
/// statement that the counter runs at a constant rate, keeps running in low
/// power states, and reads the same on every core. Without all three there is
/// no single multiply-and-shift that is correct across cores and across idle,
/// so there is no fast path.
/// The same answer, with the reason, for the boot line. Split out because the
/// reason is the part a reader needs when the answer is no.
#[cfg(target_arch = "x86_64")]
fn counter_reason() -> (bool, &'static str) {
    let seen = crate::cpu::cpuid(0x8000_0000, 0).0 >= 0x8000_0007;
    let invtsc = seen && crate::cpu::cpuid(0x8000_0007, 0).3 & (1 << 8) != 0;
    if invtsc {
        return (true, "invariant");
    }
    // QEMU's TCG never sets the bit and never changes the rate either: there are
    // no P-states to scale into, no idle state that stops the counter, and one
    // emulator thread per core reading the same clock. A simulation build takes
    // that as the same guarantee, because otherwise the x86_64 fast path could
    // never be run at all - and it says so in the boot line, in the same words,
    // so a sim measurement can never be mistaken for a hardware one. A release
    // image on real silicon gets no such pass: the bit is the requirement.
    if cfg!(feature = "qemu") {
        return (true, "sim: TCG does not advertise the bit and does not scale the counter");
    }
    (false, if seen { "CPUID.8000_0007H EDX bit 8 clear" } else { "no extended CPUID leaves" })
}

#[cfg(target_arch = "aarch64")]
fn counter_reason() -> (bool, &'static str) {
    (true, "cntvct enabled for EL0")
}

/// A leaked, zeroed page with `bytes` copied into it. Leaked on purpose: it is
/// mapped into every address space until shutdown.
fn frame_with(bytes: &[u8]) -> Option<u64> {
    let layout = Layout::from_size_align(PAGE as usize, PAGE as usize).ok()?;
    // SAFETY: PAGE-sized and PAGE-aligned, never freed, and written before any
    // task can map it.
    let ptr = unsafe { alloc_zeroed(layout) };
    if ptr.is_null() {
        return None;
    }
    // SAFETY: ptr is valid for PAGE bytes; bytes is truncated to that.
    unsafe { core::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr, bytes.len().min(PAGE as usize)) };
    Some(ptr as u64)
}

/// MODE_* this arch publishes, decided once in [`init`].
pub fn mode() -> u32 {
    MODE.load(Ordering::Relaxed)
}

/// Frames of the two pages, or None when there is no fast path to map.
pub fn frames() -> Option<(u64, u64)> {
    let code = CODE.load(Ordering::Relaxed);
    let data = DATAPAGE.load(Ordering::Relaxed);
    (code != 0 && data != 0 && mode() != MODE_NONE).then_some((code, data))
}

/// Set up the pages. False means nothing was offered and every program keeps
/// making the system call it made before.
///
/// One line about the fast path, on the console and in the ring, so that which
/// path a board took is visible on the serial console during a boot test and in
/// dmesg after it: the first thing to look for when the clock is not what the
/// design said.
fn note(s: &str) {
    crate::println!("{s}");
    log_line(s);
}

pub fn init() -> bool {
    if CODE.load(Ordering::Relaxed) != 0 {
        return mode() != MODE_NONE;
    }
    // The build step produces one page of file; anything else means the image
    // is missing or was built wrong, which is not the hardware's fault and is
    // not something to map.
    if IMAGE.len() > PAGE as usize || IMAGE.len() < 64 || &IMAGE[..4] != b"\x7fELF" {
        note("vdso: no usable image built, programs will use the system call");
        return false;
    }
    let (counter_ok, why) = counter_reason();
    if !counter_ok {
        note(&format!("vdso: counter is not usable for a shared multiply ({why}), fast clock path off"));
        return false;
    }
    let mode = if cfg!(target_arch = "x86_64") {
        MODE_TSC
    } else if crate::timer::freq() > 0 {
        MODE_CNTVCT
    } else {
        MODE_NONE
    };
    if mode == MODE_NONE {
        return false;
    }
    MODE.store(mode, Ordering::Relaxed);
    let (Some(code), Some(data)) = (frame_with(IMAGE), frame_with(&[])) else {
        note("vdso: out of memory for the vDSO pages, fast clock path off");
        MODE.store(MODE_NONE, Ordering::Relaxed);
        return false;
    };
    CODE.store(code, Ordering::Relaxed);
    DATAPAGE.store(data, Ordering::Relaxed);
    publish();
    let s = snapshot();
    // On the console, not only in the ring: this is the line that says whether a
    // board got the fast path at all, and the Wyse's user programs are the only
    // way to measure it, so a boot where the pages were never published should
    // not look like a boot where they were.
    note(&format!(
        "vdso: {} at {BASE:#x}, {} Hz, mult {:#x} shift {} {}, counter {}, image {} bytes {}",
        if mode == MODE_TSC { "tsc" } else { "cntvct" },
        crate::timer::freq(),
        s.as_ref().map_or(0, |s| s.mult),
        s.as_ref().map_or(0, |s| s.shift),
        if s.is_some() { "published" } else { "seq lock busy" },
        why,
        IMAGE.len(),
        summary(IMAGE)
    ));
    // Condition 1 of the design, at the rate this board actually runs at rather
    // than only in a host test: a year of counter ticks through the multiply and
    // shift a program will use, against the same year from an exact divide. A
    // product that overflowed would saturate and read as a clock in the year 5874;
    // a shift chosen too small shows up as the error. Worth one line in every boot
    // log, because both failures are otherwise invisible until a program drifts.
    if let Some(s) = snapshot() {
        let year = 31_536_000u128;
        let ticks = (crate::timer::freq() as u128).checked_mul(year);
        if let Some(ticks) = ticks.and_then(|t| u64::try_from(t).ok()) {
            let exact = (page::NANOS as u128) * year;
            let via_page = page::ns_from_delta(ticks, s.mult, s.shift);
            crate::console::log_line(&format!(
                "vdso: a year of ticks at {} Hz through the page's multiply is {} ns, {} ns from exact",
                crate::timer::freq(),
                via_page,
                via_page.abs_diff(exact as u64)
            ));
        }
    }
    true
}

/// What the system call answers for the wall clock, from the kernel's own
/// accounting. The page gives the same number as monotonic plus the published
/// offset, which is how `set_ns` keeps the two paths equal.
pub fn realtime_ns() -> u64 {
    crate::clock::now_ns()
}

/// Write the current time base into the page under the seqlock. Cheap enough to
/// call from a wall-clock step.
pub fn publish() {
    let frame = DATAPAGE.load(Ordering::Relaxed);
    if frame == 0 {
        return;
    }
    let _guard = WRITE.lock();
    // Take the counter first and derive the base from that same reading, so the
    // triple (base_counter, base_sec, base_nsec) is exact at publish time and
    // the multiply only ever has to cover the interval since then.
    let delta = apart();
    let c0 = counter();
    let mono = ns_at(c0);
    let (mult, shift) = page::mult_shift(crate::timer::freq().max(1));
    // SAFETY: DATAPAGE names the leaked PAGE-sized frame this module owns, and
    // WRITE serialises every writer, so nothing else writes while we alias it.
    let p = unsafe { &mut *(frame as *mut Page) };
    let (base, busy) = page::seq_begin(unsafe { core::ptr::read_volatile(&p.seq) });
    unsafe { core::ptr::write_volatile(&mut p.seq, busy) };
    core::sync::atomic::fence(Ordering::Release);
    p.magic = page::MAGIC;
    p.version = VERSION;
    p.compat = page::COMPAT_CLOCK_GETTIME | page::COMPAT_GETTIMEOFDAY | page::COMPAT_TIME;
    p.mode = mode();
    p.shift = shift;
    p.mult = mult;
    p.counter_hz = crate::timer::freq();
    p.coarse_ns = page::COARSE_MASK + 1;
    p.base_counter = c0;
    p.base_sec = mono / page::NANOS;
    p.base_nsec = mono % page::NANOS;
    p.realtime_offset_ns = crate::clock::offset();
    p.cntvct_delta = delta;
    core::sync::atomic::fence(Ordering::Release);
    unsafe { core::ptr::write_volatile(&mut p.seq, page::seq_end(base)) };
}

/// Read a consistent snapshot, or None if the page will not hold still or says
/// there is no fast path. Sixty-four tries is generous - the only writers are
/// a boot publish and a wall-clock step - and giving up means the caller does
/// the system call it would have done anyway.
pub fn snapshot() -> Option<Snapshot> {
    let frame = DATAPAGE.load(Ordering::Relaxed);
    if frame == 0 {
        return None;
    }
    // SAFETY: the frame is this module's, PAGE-sized and alive as long as the
    // kernel; volatile reads are how a seqlock reader takes the fields.
    let p = unsafe { &*(frame as *const Page) };
    for _ in 0..64 {
        let seq = unsafe { core::ptr::read_volatile(&p.seq) };
        if seq & 1 != 0 {
            continue;
        }
        core::sync::atomic::fence(Ordering::Acquire);
        let s = Snapshot {
            mode: unsafe { core::ptr::read_volatile(&p.mode) },
            shift: unsafe { core::ptr::read_volatile(&p.shift) },
            mult: unsafe { core::ptr::read_volatile(&p.mult) },
            base_counter: unsafe { core::ptr::read_volatile(&p.base_counter) },
            base_sec: unsafe { core::ptr::read_volatile(&p.base_sec) },
            base_nsec: unsafe { core::ptr::read_volatile(&p.base_nsec) },
            realtime_offset_ns: unsafe { core::ptr::read_volatile(&p.realtime_offset_ns) },
            cntvct_delta: unsafe { core::ptr::read_volatile(&p.cntvct_delta) },
            compat: unsafe { core::ptr::read_volatile(&p.compat) },
        };
        core::sync::atomic::fence(Ordering::Acquire);
        if unsafe { core::ptr::read_volatile(&p.seq) } == seq && s.mode != MODE_NONE {
            return Some(s);
        }
    }
    None
}

/// What the system call answers for a clock id, in nanoseconds, or None for an
/// id the kernel does not know. The trap path is exact arithmetic; the image
/// path is the multiply and shift that the host tests tie to it.
pub fn clock(id: u64) -> Option<u64> {
    let clock = id as i32;
    // First the page, because it is what a program reads and `Snapshot::at` is
    // the one definition of every clock here, coarse truncation included. Answering
    // the system call from the same arithmetic the image carries is what makes the
    // two paths agree by construction rather than by test.
    if let Some(s) = snapshot().filter(|s| s.compat & page::COMPAT_CLOCK_GETTIME != 0) {
        return s.at(clock, user_counter());
    }
    // Then the kernel's own copy of the same base, through the exact divide: the
    // path before the pages exist, on a board whose counter cannot be read at EL0,
    // and on a sample that a publish happened to be moving.
    let ns = match clock {
        CLOCK_REALTIME | CLOCK_REALTIME_COARSE => {
            let mono = ns_at(counter());
            let off = crate::clock::offset();
            if off < 0 {
                mono.saturating_sub((-off) as u64)
            } else {
                mono.saturating_add(off as u64)
            }
        }
        CLOCK_MONOTONIC | CLOCK_MONOTONIC_RAW | CLOCK_MONOTONIC_COARSE | CLOCK_BOOTTIME => ns_at(counter()),
        _ => return None,
    };
    Some(match clock {
        CLOCK_REALTIME_COARSE | CLOCK_MONOTONIC_COARSE => ns & !page::COARSE_MASK,
        _ => ns,
    })
}

/// Republish when the relationship between the kernel's counter and the one a
/// program can read has moved. On x86 the two are the same instruction, so this
/// is a compare against a value nothing can change; on aarch64 a hypervisor can
/// move the virtual counter under a running guest, and the only way to notice is
/// to look. Called from the trap path, which already costs a dozen times what
/// the check does.
pub fn reconcile() {
    let frame = DATAPAGE.load(Ordering::Relaxed);
    if frame == 0 || cfg!(target_arch = "x86_64") {
        return;
    }
    // SAFETY: the frame is this module's, PAGE-sized, and this reads one field;
    // a stale read only means the next call checks again.
    // SAFETY: one field of the module's own page.
    let published = unsafe { core::ptr::read_volatile(&(*(frame as *const Page)).cntvct_delta) };
    if !near(published, apart()) {
        publish();
    }
}

/// How far the counter a program reads is behind the kernel's. A reading that falls
/// between two of the kernel's own is the same counter, however long an interrupt or an
/// emulator took in between; otherwise the tightest of a few pairs tells the distance.
fn apart() -> u64 {
    let (mut width, mut best) = (u64::MAX, 0);
    for _ in 0..4 {
        let (a, u, b) = (counter(), user_counter(), counter());
        if u.wrapping_sub(a) <= b.wrapping_sub(a) {
            return 0;
        }
        if b.wrapping_sub(a) < width {
            (width, best) = (b.wrapping_sub(a), a.wrapping_sub(u));
        }
    }
    if near(best, 0) { 0 } else { best }
}

/// The two counters are read one after the other, so on real hardware their difference
/// comes out a tick or two apart each time. Within 2 us it is the same difference: taking
/// every tick for a move rewrote the page on most system calls for the time, on every core
/// at once, and programs then found the page busy.
fn near(a: u64, b: u64) -> bool {
    let d = a.wrapping_sub(b) as i64;
    d.unsigned_abs() <= (crate::timer::freq() / 500_000).max(2)
}

/// Image hash for the boot line, so the embedded page and the file it came from
/// can be tied together after the fact.
fn summary(bytes: &[u8]) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in bytes {
        h = (h ^ *b as u64).wrapping_mul(0x1000_0000_01b3);
    }
    format!("{:016x}", h)
}
