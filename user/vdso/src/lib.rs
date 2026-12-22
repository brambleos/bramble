//! The Bramble vDSO image (plan 3.3): the code that answers a clock read
//! without a system call.
//!
//! This crate is not linked against anything, is not run by the kernel, and is
//! never executed in kernel mode. It is a single page of position-independent
//! machine code plus the data page that follows it, built by `make vdso`,
//! embedded in the kernel, and mapped read-only at a fixed address in every
//! program. A C library that finds `AT_SYSINFO_EHDR` in its auxiliary vector
//! looks up the symbols below in the image's own dynamic symbol table and
//! calls them directly.
//!
//! # Rules this file must keep
//!
//! - No relocations at runtime. Everything is reached PC-relative, the image is
//!   linked at zero and mapped wherever the kernel likes, and the build asserts
//!   that the result needs no relocation record. That rules out taking the
//!   address of a function the usual way, hence the `adr`/`lea` below to find
//!   the data page from inside this one.
//! - No writes. The mapping is read-only; the data page is written only by the
//!   kernel, through the same physical frame at another address.
//! - Never crash the caller. If anything is not exactly as expected - the mode
//!   says there is no fast path, the clock is one we do not answer, the
//!   seqlock will not hold still, the pointer is null - do the system call here
//!   and return its answer, as Linux's own image does. Returning `-ENOSYS` is
//!   not enough: musl then does the system call itself, but glibc hands the
//!   program a failed clock_gettime, and GLib ends the program for that.
//! - No floating point, no allocations, no libcalls.

#![no_std]
// The page module is shared with the kernel, so it carries definitions this file does
// not need: the clock modes it does not check and the offsets it reads by name.
#![allow(dead_code)]

// The page layout and the arithmetic are shared with the kernel and with the
// host tests, compiled from the same text, so the three cannot drift.
#[path = "../../../src/vdso/page.rs"]
mod page;

use page::{CLOCK_BOOTTIME, CLOCK_MONOTONIC, CLOCK_MONOTONIC_COARSE, CLOCK_MONOTONIC_RAW, CLOCK_REALTIME, CLOCK_REALTIME_COARSE, MODE_NONE, MAGIC, NANOS, VERSION};

/// The system call each entry point falls back to: clock_gettime and gettimeofday.
#[cfg(target_arch = "x86_64")]
const CALLS: (usize, usize) = (228, 96);
#[cfg(target_arch = "aarch64")]
const CALLS: (usize, usize) = (113, 169);

#[cfg(target_arch = "x86_64")]
#[inline(always)]
unsafe fn syscall(nr: usize, a: usize, b: usize) -> isize {
    let r: isize;
    unsafe { core::arch::asm!("syscall", inlateout("rax") nr as isize => r, in("rdi") a, in("rsi") b, lateout("rcx") _, lateout("r11") _, options(nostack)) };
    r
}

#[cfg(target_arch = "aarch64")]
#[inline(always)]
unsafe fn syscall(nr: usize, a: usize, b: usize) -> isize {
    let r: isize;
    unsafe { core::arch::asm!("svc #0", in("x8") nr, inlateout("x0") a as isize => r, in("x1") b, options(nostack)) };
    r
}

/// The page carries the layout version; a mismatch means the kernel and the
/// image were built from different text, which the build rules are supposed to
/// prevent and which the caller survives by doing the system call.


/// The data page, found from the address of this image's own code.
///
/// `self_pc` is any address inside the code page; masking it gives the page the
/// image was mapped at, and the data page is the one after it. This is a
/// PC-relative reference on both architectures, which is why it needs no
/// relocation - the alternative, taking the address of a global function in
/// Rust, compiles to a GOT load and would put a dynamic relocation back into
/// the image.
#[cfg(target_arch = "x86_64")]
#[inline(always)]
fn self_pc() -> usize {
    let pc: usize;
    unsafe {
        core::arch::asm!("lea {pc}, [rip + {f}]", pc = out(reg) pc, f = sym __vdso_clock_gettime, options(nostack, nomem))
    };
    pc
}

#[cfg(target_arch = "aarch64")]
#[inline(always)]
fn self_pc() -> usize {
    let pc: usize;
    unsafe {
        core::arch::asm!("adr {pc}, {f}", pc = out(reg) pc, f = sym kernel_clock_gettime, options(nostack, nomem))
    };
    pc
}

/// A snapshot of the data page that was taken without the writer interrupting,
/// plus the counter reading that goes with it.
struct Reading {
    snap: page::Snapshot,
    counter: u64,
}

/// Read the page under its seqlock. Returns None when there is no fast path or
/// when the page changed while we were reading it, in which case the caller
/// falls back to the system call rather than returning a time that is neither
/// the old one nor the new one.
///
/// The order matters: fields first, then the counter, then the sequence check
/// again. `lfence`/`isb` before the counter keeps a speculative read from
/// handing back a value from outside the critical section.
fn read_page() -> Option<Reading> {
    let data = (self_pc() & !(0x1000 - 1)) + 0x1000;
    // SAFETY: the kernel maps the data page immediately after the code page of
    // this image, read-only, in this program's address space; that is where
    // AT_SYSINFO_EHDR points. It is never freed while we are running.
    let p = unsafe { &*(data as *const page::Page) };
    if unsafe { core::ptr::read_volatile(&p.magic) } != MAGIC {
        return None;
    }
    for _ in 0..64 {
        let seq = unsafe { core::ptr::read_volatile(&p.seq) };
        if seq & 1 != 0 {
            continue;
        }
        core::sync::atomic::fence(core::sync::atomic::Ordering::Acquire);
        barrier();
        let snap = page::Snapshot {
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
        if snap.mode == MODE_NONE || unsafe { core::ptr::read_volatile(&p.version) } != VERSION {
            return None;
        }
        let counter = counter();
        barrier();
        core::sync::atomic::fence(core::sync::atomic::Ordering::Acquire);
        if unsafe { core::ptr::read_volatile(&p.seq) } == seq {
            return Some(Reading { snap, counter });
        }
    }
    None
}

/// Stop a speculative counter read from being used as if it were inside the
/// sequence-lock window.
#[cfg(target_arch = "x86_64")]
#[inline(always)]
fn barrier() {
    unsafe { core::arch::asm!("lfence", options(nostack, nomem)) };
}

#[cfg(target_arch = "aarch64")]
#[inline(always)]
fn barrier() {
    unsafe { core::arch::asm!("isb", options(nomem, nostack)) };
}

/// The counter the kernel's own clock runs on. `CNTVCT_EL0` is the virtual
/// counter, which `init_user()` already lets EL0 read; the published
/// `cntvct_delta` puts it in the same domain as the physical counter the kernel
/// uses for deadlines, so a program and the scheduler agree on what "now" is.
#[cfg(target_arch = "x86_64")]
#[inline(always)]
fn counter() -> u64 {
    let lo: u32;
    let hi: u32;
    unsafe {
        core::arch::asm!("rdtsc", lateout("eax") lo, lateout("edx") hi, options(nomem, preserves_flags))
    };
    ((hi as u64) << 32) | lo as u64
}

#[cfg(target_arch = "aarch64")]
#[inline(always)]
fn counter() -> u64 {
    let v: u64;
    unsafe {
        core::arch::asm!("mrs {v}, cntvct_el0", v = out(reg) v, options(nomem, nostack, preserves_flags))
    };
    v
}

/// The time for `clock`, or None when the fast path does not answer that one.
/// Coarse clocks are truncated here, exactly as the system call truncates them,
/// so a program cannot tell which path it came from.
fn now(clock: i32) -> Option<u64> {
    let r = read_page()?;
    match clock {
        CLOCK_REALTIME | CLOCK_REALTIME_COARSE | CLOCK_MONOTONIC | CLOCK_MONOTONIC_RAW | CLOCK_MONOTONIC_COARSE | CLOCK_BOOTTIME => {}
        _ => return None,
    }
    r.snap.at(clock, r.counter)
}

/// Write a `struct timespec`. A null pointer is answered with -EINVAL by the
/// caller; anything else that faults is the program's own bug, and the fault is
/// delivered to it as it would be from any other store.
unsafe fn put_timespec(ts: *mut u64, ns: u64) {
    unsafe {
        core::ptr::write_volatile(ts, ns / NANOS);
        core::ptr::write_volatile(ts.add(1), ns % NANOS);
    }
}

/// `clock_gettime`, under both names a C library may ask for. See
/// [`__vdso_time`] for why both, on both architectures.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn __vdso_clock_gettime(clock: i32, ts: *mut u64) -> i32 {
    unsafe { fast(clock, ts) }
}

#[unsafe(export_name = "__kernel_clock_gettime")]
pub unsafe extern "C" fn kernel_clock_gettime(clock: i32, ts: *mut u64) -> i32 {
    unsafe { __vdso_clock_gettime(clock, ts) }
}

#[inline(always)]
unsafe fn fast(clock: i32, ts: *mut u64) -> i32 {
    if !ts.is_null()
        && let Some(ns) = now(clock)
    {
        unsafe { put_timespec(ts, ns) };
        return 0;
    }
    unsafe { syscall(CALLS.0, clock as usize, ts as usize) as i32 }
}

/// `gettimeofday`. A timezone argument is not something the fast path can
/// answer without the kernel's timezone state, so that one is a system call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn __vdso_gettimeofday(tv: *mut i64, tz: *mut u8) -> i32 {
    unsafe { fast_timeofday(tv, tz) }
}

#[unsafe(export_name = "__kernel_gettimeofday")]
pub unsafe extern "C" fn kernel_gettimeofday(tv: *mut i64, tz: *mut u8) -> i32 {
    unsafe { __vdso_gettimeofday(tv, tz) }
}

#[inline(always)]
unsafe fn fast_timeofday(tv: *mut i64, tz: *mut u8) -> i32 {
    if tz.is_null()
        && !tv.is_null()
        && let Some(ns) = now(CLOCK_REALTIME)
    {
        unsafe {
            core::ptr::write_volatile(tv, (ns / NANOS) as i64);
            core::ptr::write_volatile(tv.add(1), (ns % 1_000_000_000 / 1_000) as i64);
        }
        return 0;
    }
    unsafe { syscall(CALLS.1, tv as usize, tz as usize) as i32 }
}

/// `time`. Returns seconds. The C library only routes here when the symbol is present.
///
/// Both `__vdso_*` and `__kernel_*` spellings are exported, on both
/// architectures. Linux grew the short names on x86_64 and kept the legacy ones
/// elsewhere, and a C library that knows both takes whichever it finds, so a page
/// that exports only one family silently leaves programs on the system call on the
/// other family's habit. The version script and `scripts/vdso-check.py` require
/// all six.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn __vdso_time(t: *mut i64) -> i64 {
    unsafe { fast_time(t) }
}

#[unsafe(export_name = "__kernel_time")]
pub unsafe extern "C" fn kernel_time(t: *mut i64) -> i64 {
    unsafe { __vdso_time(t) }
}

#[inline(always)]
unsafe fn fast_time(t: *mut i64) -> i64 {
    let sec = match now(CLOCK_REALTIME) {
        Some(ns) => (ns / NANOS) as i64,
        None => {
            let mut ts = [0u64; 2];
            unsafe { syscall(CALLS.0, CLOCK_REALTIME as usize, ts.as_mut_ptr() as usize) };
            unsafe { core::ptr::read_volatile(&ts[0]) as i64 }
        }
    };
    if !t.is_null() {
        unsafe { core::ptr::write_volatile(t, sec) };
    }
    sec
}
