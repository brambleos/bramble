//! Control registers (CR0, CR2, CR3, CR4) and the per-core primitives
//! built on them: XCR0 access, TLB and cache invalidation, memory
//! fences, and the idle and timing machinery (`hlt`, `monitor`/`mwait`,
//! `rdtsc`/`rdtscp`/`rdpid`).
//!
//! Reads are safe; every write is `unsafe` — a bad value here drops
//! the core out of long mode, turns off its own exception handling, or
//! flushes every mapping.
//!
//! Cost notes (performance first):
//! - `hlt`/`mwait`/`monitor` are the hardware idle: the core parks at
//!   zero power instead of spinning. Waking costs one interrupt or one
//!   coherence transaction.
//! - `rdtsc`/`rdtscp`/`rdpid` are the per-core clock and core-id
//!   source: a few cycles, no bus traffic.
//! - `invlpg` drops one 4 KiB TLB entry; a `CR3` rewrite flushes the
//!   whole TLB. Use `invlpg` for per-page unmap.
//! - `clflush`/`clflushopt` + `mfence` is the display-ring DMA
//!   handoff path: flush the line, fence, hand the address to the GPU.
//!
//! CR0/CR4 bit numbers are from SDM Vol 3A, section 2.1.1
//! (order number 253668-082).
#[cfg(target_arch = "x86_64")]
use core::arch::asm;

// --- CR0 bits -------------------------------------------------------------
// The constants are host-visible so the tests can pin every bit
// position; only the asm functions are target-gated.

/// `CR0.PE` (bit 0): protected mode; locked on in long mode.
pub const CR0_PE: u64 = 1;
/// `CR0.MP` (bit 1): `wait` checks the x87 busy flag.
pub const CR0_MP: u64 = 1 << 1;
/// `CR0.EM` (bit 2): x87 emulation flag; keep it clear or `wait`
/// raises `#DE`. (SDM puts EM at bit 2, not bit 0 — bit 0 is `PE`,
/// and clearing that drops the core out of protected mode.)
pub const CR0_EM: u64 = 1 << 2;
/// `CR0.TS` (bit 3): x87 state is away; using the FPU faults so it
/// can be loaded first.
pub const CR0_TS: u64 = 1 << 3;
/// `CR0.ET` (bit 4): mathematical co-processor extension type
/// (0 = x87).
pub const CR0_ET: u64 = 1 << 4;
/// `CR0.NE` (bit 5): x87 errors raise a deliveryable exception
/// instead of the legacy trap.
pub const CR0_NE: u64 = 1 << 5;
/// `CR0.WP` (bit 16): ring 0 writes to read-only pages fault.
pub const CR0_WP: u64 = 1 << 16;
/// `CR0.AM` (bit 18): alignment checking; leave off.
pub const CR0_AM: u64 = 1 << 18;
/// `CR0.NW` (bit 29): non-temporal stores write through the cache.
pub const CR0_NW: u64 = 1 << 29;
/// `CR0.CD` (bit 30): cache disable; never set in a working kernel.
pub const CR0_CD: u64 = 1 << 30;
/// `CR0.PG` (bit 31): paging on; `CR3` is the page-table base.
pub const CR0_PG: u64 = 1 << 31;

// --- CR4 bits -------------------------------------------------------------

/// `CR4.PAE` (bit 5): 36-bit physical addresses. Set before entering
/// long mode; cannot be cleared in long mode.
pub const CR4_PAE: u64 = 1 << 5;
/// `CR4.PGE` (bit 7): global page entries survive a `CR3` write.
pub const CR4_PGE: u64 = 1 << 7;
/// `CR4.OSFXSR` (bit 9): the OS supports FXSAVE/FXRSTOR; required
/// before any SSE instruction may execute.
pub const CR4_OSFXSR: u64 = 1 << 9;
/// `CR4.OSXMMEXCPT` (bit 10): unmasked SSE exceptions raise `#XM`
/// instead of `#UD`.
pub const CR4_OSXMMEXCPT: u64 = 1 << 10;
/// `CR4.UMIP` (bit 11): ring 3 cannot read system descriptors
/// (SGDT/SIDT/SLDT/SMSW/STR).
pub const CR4_UMIP: u64 = 1 << 11;
/// `CR4.FSGSBASE` (bit 16): RDFSBASE/RDGSBASE/WRFSBASE/WRGSBASE
/// enabled.
pub const CR4_FSGSBASE: u64 = 1 << 16;
/// `CR4.PCIDE` (bit 17): process-context identifiers; the low 12
/// bits of `CR3` become the PCID, so a context switch is a `CR3`
/// write without a TLB flush.
pub const CR4_PCIDE: u64 = 1 << 17;
/// `CR4.OSXSAVE` (bit 18): XGETBV/XSAVE/XRSTOR enabled.
pub const CR4_OSXSAVE: u64 = 1 << 18;
/// `CR4.SMEP` (bit 20): executing code in user pages faults in
/// supervisor mode.
pub const CR4_SMEP: u64 = 1 << 20;
/// `CR4.SMAP` (bit 21): user data pages are inaccessible to
/// supervisor mode.
pub const CR4_SMAP: u64 = 1 << 21;

// --- reads and writes -----------------------------------------------------

#[cfg(target_arch = "x86_64")]
/// Read `CR0`.
#[inline]
#[must_use]
pub fn cr0() -> u64 {
    let v: u64;
    unsafe {
        asm!(
            "mov {v}, cr0",
            v = out(reg) v,
            options(nomem, nostack, preserves_flags)
        );
    }
    v
}

#[cfg(target_arch = "x86_64")]
/// Write `CR0`. Clearing `CR0.PG` while `CR0.PE` is set, or
/// `CR0.WP` while `CR4.CET` is set, faults.
///
/// # Safety
///
/// The caller must keep the core in a valid state: `CR0.PE` set,
/// `CR0.PG` matching the paging mode, and `CR0.WP` set before
/// `CR4.CET` (the reverse ordering faults).
#[inline]
pub unsafe fn write_cr0(v: u64) {
    unsafe {
        asm!(
            "mov cr0, {v}",
            v = in(reg) v,
            options(nostack, preserves_flags)
        );
    }
}

#[cfg(target_arch = "x86_64")]
/// Read `CR2`: the linear address that caused the most recent page
/// fault on this core. Hardware-written; there is no write.
#[inline]
#[must_use]
pub fn cr2() -> u64 {
    let v: u64;
    unsafe {
        asm!(
            "mov {v}, cr2",
            v = out(reg) v,
            options(nomem, nostack, preserves_flags)
        );
    }
    v
}

#[cfg(target_arch = "x86_64")]
/// Read `CR3`: the page-table base, plus the PCID and PCD/PWT bits.
#[inline]
#[must_use]
pub fn cr3() -> u64 {
    let v: u64;
    unsafe {
        asm!(
            "mov {v}, cr3",
            v = out(reg) v,
            options(nomem, nostack, preserves_flags)
        );
    }
    v
}

#[cfg(target_arch = "x86_64")]
/// Write `CR3` and flush this core's whole TLB — the expensive
/// context switch. With `CR4.PCIDE` set, writing a new PCID with the
/// same table base changes address spaces without the flush.
///
/// # Safety
///
/// The value must be a valid, page-aligned page-table base: the
/// flush is synchronous, so this core starts translating from the new
/// table the moment the instruction retires.
#[inline]
pub unsafe fn write_cr3(v: u64) {
    unsafe {
        asm!(
            "mov cr3, {v}",
            v = in(reg) v,
            options(nostack, preserves_flags)
        );
    }
}

#[cfg(target_arch = "x86_64")]
/// Read `CR4`.
#[inline]
#[must_use]
pub fn cr4() -> u64 {
    let v: u64;
    unsafe {
        asm!(
            "mov {v}, cr4",
            v = out(reg) v,
            options(nomem, nostack, preserves_flags)
        );
    }
    v
}

#[cfg(target_arch = "x86_64")]
/// Write `CR4`. `CR4.PAE` cannot be cleared in long mode and several
/// other bits are one-way; a bad value faults or strands the core.
///
/// # Safety
///
/// Pass the current `CR4` with only the intended bits changed; do not
/// clear `CR4.PAE` or other long-mode-locked bits.
#[inline]
pub unsafe fn write_cr4(v: u64) {
    unsafe {
        asm!(
            "mov cr4, {v}",
            v = in(reg) v,
            options(nostack, preserves_flags)
        );
    }
}

// --- extended control register (XCR0) ------------------------------------

#[cfg(target_arch = "x86_64")]
/// Read an extended control register with `xgetbv`. Only `op = 0`
/// (XCR0) exists on current parts.
///
/// # Safety
///
/// `op` must be 0, and `CR4.OSXSAVE` must be set, or the instruction
/// is `#UD`.
#[inline]
#[must_use]
pub unsafe fn xgetbv(op: u32) -> u64 {
    let lo: u32;
    let hi: u32;
    unsafe {
        asm!(
            "xgetbv",
            in("ecx") op,
            out("eax") lo,
            out("edx") hi,
            options(nomem, nostack, preserves_flags)
        );
    }
    ((hi as u64) << 32) | lo as u64
}

#[cfg(target_arch = "x86_64")]
/// Write an extended control register with `xsetbv`. XCR0 accepts
/// only the bits the part enumerates in `CPUID.(EAX=0DH)`; anything
/// else is `#UD`, so the hardware validates the value.
///
/// # Safety
///
/// `op` must be 0, `CR4.OSXSAVE` must be set, and `value` must set
/// only bits the part enumerates in CPUID leaf 0x0D.
#[inline]
pub unsafe fn xsetbv(op: u32, value: u64) {
    unsafe {
        asm!(
            "xsetbv",
            in("ecx") op,
            in("eax") value as u32,
            in("edx") (value >> 32) as u32,
            options(nomem, nostack, preserves_flags)
        );
    }
}

// --- TLB and cache --------------------------------------------------------

#[cfg(target_arch = "x86_64")]
/// Invalidate the TLB entry for the 4 KiB page containing `addr`
/// with `invlpg`. Cheaper than a `CR3` rewrite (which flushes
/// everything): only this page is dropped, so a per-page unmap is one
/// `invlpg` plus a fence.
///
/// # Safety
///
/// `addr` must be a valid linear address in the caller's address
/// space; the invalidation applies to this core's TLB only.
#[inline]
pub unsafe fn invlpg(addr: u64) {
    unsafe {
        asm!(
            "invlpg [{}]",
            in(reg) addr as *const u8,
            options(nostack, preserves_flags)
        );
    }
}

#[cfg(target_arch = "x86_64")]
/// Write back and invalidate the entire cache hierarchy with
/// `wbinvd`. Costs a full sweep of the cache contents to memory;
/// the 5070's small caches make it quick, but it is a
/// boot/teardown tool, not a runtime one.
///
/// # Safety
///
/// Ring 0 only, and every cached line is written back: any
/// memory-mapped device must tolerate a full flush of the caches.
#[inline]
pub unsafe fn wbinvd() {
    unsafe {
        asm!("wbinvd", options(nostack, preserves_flags));
    }
}

#[cfg(target_arch = "x86_64")]
/// Invalidate the cache line containing `addr` with `clflush`. A
/// dirty line is written back first. Globally visible only after a
/// following `mfence`.
///
/// # Safety
///
/// `addr` must be a valid, cacheable, 64-byte-aligned linear address.
#[inline]
pub unsafe fn clflush(addr: *const u8) {
    unsafe {
        asm!(
            "clflush [{}]",
            in(reg) addr,
            options(nostack, preserves_flags)
        );
    }
}

#[cfg(target_arch = "x86_64")]
/// The `clflushopt` flavour: the line is invalidated without the
/// stronger ordering of a plain `clflush`, so it is cheaper on the
/// store path. This is the right choice for handing a buffer to the
/// display DMA, where the GPU is the only reader.
///
/// # Safety
///
/// `addr` must be a valid, cacheable, 64-byte-aligned linear address.
#[inline]
pub unsafe fn clflushopt(addr: *const u8) {
    unsafe {
        asm!(
            "clflushopt [{}]",
            in(reg) addr,
            options(nostack, preserves_flags)
        );
    }
}

// --- fences and idle ------------------------------------------------------

#[cfg(target_arch = "x86_64")]
/// `mfence`: all preceding memory operations complete before any
/// following one. Required after `clflush`/`clflushopt` for global
/// visibility; costs a memory-pipeline stall.
#[inline]
pub fn mfence() {
    unsafe {
        asm!("mfence", options(nostack, preserves_flags));
    }
}

#[cfg(target_arch = "x86_64")]
/// `sfence`: orders streaming stores (`movnt*`) with normal memory
/// operations.
#[inline]
pub fn sfence() {
    unsafe {
        asm!("sfence", options(nostack, preserves_flags));
    }
}

#[cfg(target_arch = "x86_64")]
/// `lfence`: serialises the front end, so no load before it can be
/// observed after it. Use after self-modifying writes.
#[inline]
pub fn lfence() {
    unsafe {
        asm!("lfence", options(nostack, preserves_flags));
    }
}

#[cfg(target_arch = "x86_64")]
/// `pause`: a short stall for spin loops. It breaks long dependency
/// chains and gives a contending core a head start; a few cycles when
/// taken, and it removes the 20–100 cycle loop penalty it guards.
#[inline]
pub fn pause() {
    unsafe {
        asm!("pause", options(nomem, nostack, preserves_flags));
    }
}

#[cfg(target_arch = "x86_64")]
/// `hlt`: halt this core until an interrupt or NMI arrives. The core
/// draws no power while parked; waking costs one interrupt round
/// trip.
///
/// # Safety
///
/// Ring 0 only, and external interrupts must be enabled (and a real
/// one pending or imminent), or the core sleeps forever.
#[inline]
pub unsafe fn hlt() {
    unsafe {
        asm!("hlt", options(nostack));
    }
}

#[cfg(target_arch = "x86_64")]
/// `cli`: mask external interrupts on this core. Deliberately not
/// `nomem`: the compiler must not move memory accesses across a
/// `cli`/`sti` pair, or the critical section between them is void.
///
/// # Safety
///
/// The caller owns this core's interrupt state: pair with `sti` or
/// `restore_flags` so the core is not left with interrupts masked.
#[inline]
pub unsafe fn cli() {
    unsafe {
        asm!("cli", options(nostack, preserves_flags));
    }
}

#[cfg(target_arch = "x86_64")]
/// `sti`: unmask external interrupts on this core. Not `nomem`
/// either: stores before the `cli` must land before interrupts are
/// masked, and nothing may slip into the gap before the `sti`.
///
/// # Safety
///
/// Wakes any interrupts that piled up while masked; the caller must
/// be able to run its handlers.
#[inline]
pub unsafe fn sti() {
    unsafe {
        asm!("sti", options(nostack, preserves_flags));
    }
}

#[cfg(target_arch = "x86_64")]
/// Save the full `RFLAGS` word (interrupt flag included) with
/// `pushfq` for a later [`restore_flags`]. One stack push; the
/// save/restore pair is the cheap critical-section idiom — no lock,
/// and nothing else runs on this core between them.
#[inline]
#[must_use]
pub fn save_flags() -> u64 {
    let flags: u64;
    unsafe {
        asm!(
            "pushfq",
            "pop {flags}",
            flags = out(reg) flags,
            options(preserves_flags)
        );
    }
    flags
}

#[cfg(target_arch = "x86_64")]
/// Restore a `RFLAGS` word saved by [`save_flags`] with
/// `push`/`popfq`, putting the interrupt flag back to its saved
/// state. The caller keeps the other flag bits consistent with its
/// own.
///
/// # Safety
///
/// `flags` must come from [`save_flags`] on this same core: the
/// restore overwrites the whole flag word, including the condition
/// codes the surrounding code may rely on.
#[inline]
pub unsafe fn restore_flags(flags: u64) {
    unsafe {
        asm!(
            "push {}",
            "popfq",
            in(reg) flags,
            options()
        );
    }
}

// --- timing and core identity ---------------------------------------------

#[cfg(target_arch = "x86_64")]
/// Read the time-stamp counter with `rdtsc`. Per-core and free-
/// running; see the `cpuid` module for the frequency and for the
/// invariant (non-stop) mode that makes it a clock. A few cycles,
/// no bus traffic.
#[inline]
#[must_use]
pub fn rdtsc() -> u64 {
    let lo: u32;
    let hi: u32;
    unsafe {
        asm!(
            "rdtsc",
            out("eax") lo,
            out("edx") hi,
            options(nomem, nostack, preserves_flags)
        );
    }
    ((hi as u64) << 32) | lo as u64
}

#[cfg(target_arch = "x86_64")]
/// Read the TSC and this core's index: `(tsc, aux)`. The timestamp is
/// taken with `rdtscp`, which is serialising — every earlier
/// instruction has retired and no later one has started — so it
/// marks a true point in time, at the cost of the pipeline drain that
/// entails. The auxiliary value is `IA32_TSC_AUX` read straight
/// after: the core index the boot code wrote to the MSR (see the
/// `msr` module).
#[inline]
#[must_use]
pub fn rdtscp() -> (u64, u32) {
    let lo: u32;
    let hi: u32;
    unsafe {
        asm!(
            "rdtscp",
            out("eax") lo,
            out("edx") hi,
            options(nomem, nostack, preserves_flags)
        );
    }
    let tsc = ((hi as u64) << 32) | lo as u64;
    (tsc, tsc_aux())
}

#[cfg(target_arch = "x86_64")]
/// Read the `IA32_TSC_AUX` MSR: this core's index.
#[inline]
#[must_use]
fn tsc_aux() -> u32 {
    const IA32_TSC_AUX: u32 = 0xC0000103;
    let v: u32;
    unsafe {
        asm!(
            "rdmsr",
            in("ecx") IA32_TSC_AUX,
            out("eax") v,
            options(nomem, nostack, preserves_flags)
        );
    }
    v
}

#[cfg(target_arch = "x86_64")]
/// Read `IA32_TSC_AUX` with `rdpid` — the core index without a full
/// MSR read, and serialising like `rdtscp`.
///
/// # Safety
///
/// The RDPID feature must be present (CPUID 0x80000001 `ecx` bit 4,
/// `cpuid::Features::rdpid`), or the instruction is `#UD`.
#[inline]
#[must_use]
pub unsafe fn rdpid() -> u64 {
    let lo: u32;
    let hi: u32;
    unsafe {
        // The assembler gates `rdpid` behind a target feature the bare
        // target does not enable, so encode it by hand: 0F 01 F0 /1.
        asm!(
            ".byte 0x0F, 0x01, 0xF0, 0xF1",
            out("eax") lo,
            out("edx") hi,
            options(nomem, nostack, preserves_flags)
        );
    }
    ((hi as u64) << 32) | lo as u64
}

// --- hardware idle (MONITOR / MWAIT) --------------------------------------

#[cfg(target_arch = "x86_64")]
/// `monitor`: arm the hardware idle monitor on the cache line
/// containing `addr` (RCX extensions 0, RDX `hints`). From here
/// until the matching `mwait`, a store to that line wakes the
/// `mwait`. Costs a few cycles plus a read of the armed line.
///
/// # Safety
///
/// The line must be valid, cacheable memory and `hints` is an
/// implementation-defined hint (pass 0); only call it as part of a
/// loop that re-checks the wait condition before each `mwait`.
#[inline]
pub unsafe fn monitor(addr: *const u8, hints: u64) {
    unsafe {
        asm!(
            "monitor",
            in("rax") addr,
            in("rcx") 0u64,
            in("rdx") hints,
            options(nostack)
        );
    }
}

#[cfg(target_arch = "x86_64")]
/// `mwait`: park this core until an interrupt arrives or a store
/// hits the line armed by [`monitor`]. No power is drawn while
/// parked; the wake cost is one coherence transaction or one
/// interrupt, whichever comes first. `hint` is a wake-latency hint
/// (0 = unspecified), `extensions` is reserved (0).
///
/// # Safety
///
/// Ring 0 only. The caller must have armed [`monitor`], must be
/// prepared for the wake to come through an interrupt, and must not
/// leave other cores waiting on this core while it is parked.
#[inline]
pub unsafe fn mwait(hint: u32, extensions: u32) {
    unsafe {
        asm!(
            "mwait",
            in("eax") hint,
            in("ecx") extensions,
            options(nostack)
        );
    }
}
