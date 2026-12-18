//! Cache maintenance: x86_64 main memory is cache-coherent for bus masters
//! (docs/arch.md), so these keep their signatures and do nothing. Anything
//! touching a UC-mapped device window is already ordered by the caller's
//! fences; `sync_code` needs no op because x86 cores snoop their own stores
//! into their own code streams.

pub fn dcache_line() -> usize {
    64
}

pub fn clean_invalidate(_addr: usize, _len: usize) {}

pub fn clean(_addr: usize, _len: usize) {}

pub fn invalidate(_addr: usize, _len: usize) {}

pub fn invalidate_icache() {}

pub fn sync_code(_addr: usize, _len: usize) {}

use core::sync::atomic::{AtomicUsize, Ordering};
#[cfg(target_arch = "x86_64")]
use core::arch::asm;

/// Flush `addr` for `len` bytes out of the processor's caches with `CLFLUSH`,
/// and say whether the instruction exists at all.  On this chip main memory is
/// coherent for bus masters, so no *device* needs this — but the display engine
/// reads its planes through the graphics translation, and the two public Intel
/// documents named in `docs/intel-gpu.md` section 3 are explicit that what is
/// known there is only the non-coherence: Vol 1A p.84 "Memory Operations
/// without Coherency" and Vol 12 p.35 "Display Plane Fetches Are Non Coherent".
/// So the one honest answer for a plane buffer the processor wrote is to write
/// it back by hand, which is what this is for.  Does nothing when the processor
/// has no `CLFLUSH` (CPUID.01H EDX[19]), so a caller that depends on it checks
/// [`clflush_line`] first and refuses without it.
///
/// Cost: one `CLFLUSH` per cache line, so a 64 KiB pointer image is 1024 of
/// them, once per image change and never per pointer move.  The write-combining
/// mapping the flip picture gets instead pays nothing per byte.
pub fn clflush(addr: usize, len: usize) -> bool {
    let line = match clflush_line() {
        0 => return false,
        n => n,
    };
    let mut a = addr & !(line - 1);
    while a < addr + len {
        // Safety: `CLFLUSH` on a line of mapped memory is architecturally
        // defined, needs no privilege, and cannot fault on a valid mapping.
        unsafe { asm!("clflush ({})", in(reg) a, options(nostack, preserves_flags, att_syntax)) };
        a += line;
    }
    fence();
    true
}

/// Bytes in a `CLFLUSH` line, or zero when the instruction is not there.  Read
/// once and kept: CPUID.01H EBX[15:8] gives the size in 8-byte units and
/// CPUID.01H EDX[19] says the instruction exists (Intel SDM Vol 2A, CPUID, the
/// table of EDX feature bits — bit 19 is `CLFSH`).  EDX of 8000_0001H is
/// reserved on Intel processors, so reading the feature bit there reads zero and
/// a real Gemini Lake is refused as having no instruction it does have.  Cached because CPUID
/// is serialising and must never sit on a hot path, which is the same rule the
/// timer module states for itself.
pub fn clflush_line() -> usize {
    static LINE: AtomicUsize = AtomicUsize::new(usize::MAX);
    let seen = LINE.load(Ordering::Relaxed);
    if seen != usize::MAX {
        return seen;
    }
    let line = if has_clflush() { flush_line() } else { 0 };
    LINE.store(line, Ordering::Relaxed);
    line
}

/// Whether the processor has `CLFLUSH`, from CPUID.01H EDX[19], read through the
/// board's own CPUID helper (which is where the rbx dance lives).
#[cfg(target_arch = "x86_64")]
fn has_clflush() -> bool {
    super::cpuid::cpuid(1).3 & (1 << 19) != 0
}

/// The flush line size from CPUID.01H EBX[15:8], in 8-byte units.
#[cfg(target_arch = "x86_64")]
fn flush_line() -> usize {
    ((super::cpuid::cpuid(1).1 >> 8) as usize & 0xff) * 8
}

/// Order the flushes against a later read of the same memory by anything that is
/// not this core.  One `MFENCE` per call, at the end.
fn fence() {
    // Safety: `MFENCE` serialises, so it is not free; the callers run once per
    // pointer image change, not once per byte or per move.
    unsafe { asm!("mfence", options(nostack, preserves_flags, att_syntax)) };
}

