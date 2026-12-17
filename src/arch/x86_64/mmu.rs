//! Paging and memory-type interface on x86_64. Entry encodings follow
//! docs/arch.md. STAGE marks the minima that stage 1 steps 4 and 7 replace:
//! the kernel runs on the UEFI firmware's identity page tables until its own
//! are built, so nothing here installs mappings yet - the readers, builders
//! and flushes are real.

use core::arch::asm;

use super::paging;
use crate::paging::ctx;
use alloc::alloc::{alloc_zeroed, dealloc};
use alloc::format;
use alloc::string::String;
use core::alloc::Layout;
use core::sync::atomic::{AtomicU64, Ordering};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Memory {
    Normal,
    NonCacheable,
    Device,
    Unmapped,
}

#[derive(Clone, Copy)]
pub struct Region {
    pub start: u64,
    pub end: u64,
    pub kind: Memory,
}

impl Region {
    pub const EMPTY: Self = Self { start: 0, end: 0, kind: Memory::Unmapped };
}

// PML4 slot 255, the last one below the canonical hole. Slot 1 (2^39) held
// QEMU's 64-bit PCI windows (the xHCI BAR at 0xC0_0000_4000), so a user root
// replaced the drivers' registers with the program's directory. Nothing the
// kernel identity-maps (RAM, BARs, at most 46 physical address bits) reaches
// slot 255, and make_user_table panics if the kernel ever maps something there.
pub const USER_BASE: u64 = 255 << 39;
pub const USER_SIZE: u64 = 1 << 30;
pub const USER_SLOTS: usize = 256;
pub const USER_SPAN: u64 = USER_SLOTS as u64 * USER_SIZE;
pub const KERNEL_SPAN: u64 = 12 << 20;

// The root slot the shared directory hangs from, and the two rules that make
// the shared slot numbering and the hardware walk agree (paging::dir_slot).
// A window at the Pi's 2^38 fails the first one: 512 GiB is one PML4 entry
// here, so the window must begin on one.
const USER_PML4: usize = (USER_BASE / (paging::ENTRIES as u64 * USER_SIZE)) as usize;
const _: () = assert!(USER_BASE.is_multiple_of(paging::ENTRIES as u64 * USER_SIZE), "the app window must start on a PML4 entry, or the shared directory's slot numbers and the walk disagree");
const _: () = assert!(matches!(paging::dir_slot(USER_BASE, USER_SIZE, USER_SLOTS), Some(s) if s == USER_PML4), "the app window must start on a PML4 entry, or the shared directory's slot numbers and the walk disagree");
const _: () = assert!(USER_SLOTS <= paging::ENTRIES, "one directory page holds the whole window");

// The paging engine's bits in the shapes the task layer stores; the software
// bits are the ignored 55..58 on both processors, so they need no translation.
pub const SW_OWNED: u64 = 1 << 55;
pub const SW_SHARED: u64 = 1 << 56;
pub const SW_COW: u64 = 1 << 57;
pub const SW_SWAP: u64 = 1 << 58;

const LEAF: u64 = paging::PRESENT | paging::USER | paging::ACCESSED;

unsafe extern "C" {
    static __kernel_start: u8;
    static __text_end: u8;
    static __kernel_end: u8;
}

fn symbol(s: &u8) -> u64 {
    s as *const u8 as u64
}

pub fn kernel_size() -> u64 {
    symbol(unsafe { &__kernel_end }) - symbol(unsafe { &__kernel_start })
}

/// The self-test probe address for "the memory below the kernel is not
/// mapped". The ARM kernel is high-mapped and probes the 2 MiB block below
/// it; the identity-mapped x86 kernel has no such block (RAM below it is
/// real RAM and is mapped). The architecturally guaranteed hole there is
/// the first page, which `paging::build_kernel_map` leaves unmapped on
/// purpose, so that is what the protection check probes here.
pub fn kernel_block() -> u64 {
    0
}

pub fn text_range() -> (u64, u64) {
    (symbol(unsafe { &__kernel_start }), symbol(unsafe { &__text_end }))
}

/// The self-test probe address for "the guard below the stack is not
/// mapped": the real guard page of the calling core's stack, unmapped by
/// KernelMap.holes (link-wyse.ld lays the stacks out, ap.rs knows where).
/// Cost: one #PF through the fixup table, once per self-test run.
pub fn stack_guard() -> u64 {
    super::ap::stack_guard(super::cpu::core_id())
}

/// STAGE (step 4): build kernel tables from the board map with
/// paging::Mapper and load CR3. The firmware already maps everything
/// identity, so the boot path is correct without it and enabled() reports
/// that honestly - paging is on, just not ours.
pub fn init(_regions: &[Region]) {}

pub fn enabled() -> bool {
    true
}

/// STAGE (step 4): extend our own tables. Firmware identity already covers
/// the machine, so the full span reports as mapped.
pub fn map_ram(start: u64, end: u64) -> u64 {
    end.max(start)
}

pub fn table_entry(table: u64) -> u64 {
    table | paging::PRESENT | paging::WRITABLE | paging::USER
}

pub fn user_page(addr: u64, writable: bool, executable: bool) -> u64 {
    // U/S must be set or every access from ring 3 is a protection fault on
    // the task's own pages; the Pi's user_page sets the EL0 bit likewise.
    let mut d = LEAF | paging::WRITABLE | paging::USER | (addr & paging::FRAME);
    if !writable {
        d &= !paging::WRITABLE;
    }
    if executable {
        d &= !paging::NX;
    } else {
        d |= paging::NX;
    }
    d
}

pub fn uncached(entry: u64) -> u64 {
    (entry & !(paging::PWT | paging::PCD | paging::PAT_4K)) | paging::PWT | paging::PCD
}

pub fn is_uncached(entry: u64) -> bool {
    entry & (paging::PWT | paging::PCD | paging::PAT_4K) == (paging::PWT | paging::PCD)
}

pub fn user_none(addr: u64) -> u64 {
    (addr & paging::FRAME) | paging::PRESENT | paging::ACCESSED | paging::NX
}

pub fn page_frame(entry: u64) -> Option<u64> {
    (entry & paging::PRESENT != 0 && entry & paging::LARGE == 0).then_some(entry & paging::FRAME)
}

pub fn page_readable(entry: u64) -> bool {
    entry & (paging::PRESENT | paging::USER) == paging::PRESENT | paging::USER
}

pub fn with_frame(entry: u64, frame: u64) -> u64 {
    (entry & !paging::FRAME) | (frame & paging::FRAME)
}

pub fn page_writable(entry: u64) -> bool {
    page_readable(entry) && entry & paging::WRITABLE != 0
}

pub fn page_executable(entry: u64) -> bool {
    entry & paging::NX == 0
}

pub fn page_young(entry: u64) -> bool {
    entry & paging::ACCESSED != 0
}

pub fn young(entry: u64) -> u64 {
    entry | paging::ACCESSED
}

pub fn old(entry: u64) -> u64 {
    entry & !paging::ACCESSED
}

pub fn read_only(entry: u64) -> u64 {
    entry & !paging::WRITABLE
}

pub fn next_table(entry: u64) -> Option<u64> {
    (entry & paging::PRESENT != 0 && entry & paging::LARGE == 0).then_some(entry & paging::FRAME)
}

pub fn user_frame(entry: u64, write: bool) -> Option<u64> {
    (page_readable(entry) && (!write || entry & paging::WRITABLE != 0)).then_some(entry & paging::FRAME)
}

/// The context engine lives in [`paging::ctx`]; this file owns the machine it
/// runs on: where the window hangs, which three directory entries it borrows,
/// where its frames come from, and how a removal reaches the other cores. The
/// notes there carry the rules; what follows is the binding.
///
/// The window is 256 slots of one gigabyte, so the directory page has 256
/// entries the shared layer owns and 256 it never touches. The engine's record
/// goes in the first three of the rest, which the assert below is the only
/// thing standing between it and a kernel that grew a bigger window.
const DIR_GEN: usize = 256;
const DIR_TOKEN: usize = 257;
const DIR_ROOT: usize = 258;
const _: () = assert!(USER_SLOTS <= DIR_GEN && DIR_ROOT < paging::ENTRIES, "the context engine's record entries must be past the window the shared layer owns");

const FRAME_PAGE: Layout = match Layout::from_size_align(paging::PAGE as usize, paging::PAGE as usize) {
    Ok(l) => l,
    Err(_) => unreachable!(),
};

/// A page for a root table. Zeroing is not needed (the builder zeroes) but it
/// is what the allocator's cheap path does, and it costs nothing extra here.
fn ctx_take() -> Option<u64> {
    let p = unsafe { alloc_zeroed(FRAME_PAGE) };
    (!p.is_null()).then_some(p as u64)
}

fn ctx_give(frame: u64) {
    // These are the frames that were mapped in somebody's address space thirty
    // microseconds ago, which is the release an operator most needs to trace, so the
    // site is stamped here rather than left at whatever the freeing core last said.
    crate::heap::free_site(crate::heap::site::QUARANTINE);
    // `dealloc` promises the pointer matches the layout, and FRAME_PAGE is an
    // 4096-byte 4096-aligned one: handing it a frame that is not on a boundary
    // is not a leak, it is undefined behaviour in the allocator. Drop the frame
    // - it is lost, and the pool is smaller by one - rather than corrupt the
    // heap, and let the caller that asked for a page get a refusal instead.
    if frame != 0 && frame & (paging::PAGE - 1) == 0 {
        unsafe { dealloc(frame as *mut u8, FRAME_PAGE) };
    }
}

/// On this machine a frame is its own address, and the identity map covers all
/// of RAM, so every frame the allocator hands out is reachable. Null for the
/// shapes that cannot be a page, which is the check the engine wants.
fn ctx_page_of(frame: u64) -> *mut u64 {
    if frame == 0 || frame & (paging::PAGE - 1) != 0 {
        return core::ptr::null_mut();
    }
    frame as *mut u64
}

fn ctx_kernel_cr3() -> u64 {
    super::entry::KERNEL_CR3.load(Ordering::Relaxed) & paging::FRAME
}

/// One interrupt per core that needs it, aimed by kernel core index. The
/// engine's mask is usually one bit; the alternative, a broadcast, costs every
/// idle core a flush it has no use for.
fn ctx_ipi(mask: u64) {
    for core in 0..ctx::MAX_CORES {
        if mask & (1u64 << core) != 0 {
            crate::irq::x86::ipi_to(core, crate::irq::x86::VEC_SHOOTDOWN);
        }
    }
}

static CTX_HOOKS: ctx::Hooks = ctx::Hooks {
    take: ctx_take,
    give: ctx_give,
    page_of: ctx_page_of,
    kernel_cr3: ctx_kernel_cr3,
    ipi: ctx_ipi,
};

/// The window this port uses: the task directory hangs from root slot
/// [`USER_PML4`], and the engine's record is the top of the directory page.
pub static CTX_CONFIG: ctx::Config = ctx::Config {
    hooks: &CTX_HOOKS,
    root_slot: USER_PML4,
    gen_at: DIR_GEN,
    token_at: DIR_TOKEN,
    root_at: DIR_ROOT,
    invpcid: false,
};

/// Bit set for each core that reached the engine with context ids on. Written
/// once per core, at the moment that core starts using its root table.
static TAGGED: AtomicU64 = AtomicU64::new(0);
/// Bit set for each core that has told the engine who it is.
static IN_USE: AtomicU64 = AtomicU64::new(0);

fn core_index() -> usize {
    super::cpu::core_id() % ctx::MAX_CORES
}

fn tagged(core: usize) -> bool {
    TAGGED.load(Ordering::Relaxed) & (1u64 << core) != 0
}

/// Does this silicon tag TLB entries with a process context id. The real Wyse
/// (and every Goldmont and later part) says yes; TCG says no, so the kernel
/// must work either way and measure nothing off the answer. CPUID.01H:ECX[17],
/// and the live CR4 bit, which is the half that matters: a core that has not
/// turned it on cannot use it whatever the descriptor page says.
pub fn pcid_supported() -> bool {
    super::cpu::cpuid(1, 0).1 & (1 << 17) != 0 && super::cr::cr4() & super::cr::CR4_PCIDE != 0
}

/// `invpcid`, CPUID.07H:EBX[10], and only with PCIDs on, which the instruction
/// requires. Nothing in the flush path needs it - every invalidation here is
/// an `invlpg` or one CR3 write - so it is probed for the boot line and for the
/// day a batch of ranges wants `INVPCID_ADDRESS_LIST`.
pub fn invpcid_supported() -> bool {
    pcid_supported() && super::cpu::cpuid(7, 0).1 & (1 << 10) != 0 && super::cr::cr4() & super::cr::CR4_PGE != 0
}

/// This core's turn at the engine: say who it is, and record whether it will
// run tagged. Called by the boot path on core 0 and by `use_core_table` on
/// every core that comes after, before that core takes an interrupt or a task.
pub fn boot_contexts() {
    let core = core_index();
    let t = pcid_supported() && paging::global_pages_enabled();
    ctx::init(&CTX_CONFIG, core, t);
    if t {
        TAGGED.fetch_or(1u64 << core, Ordering::Release);
    }
    IN_USE.fetch_or(1u64 << core, Ordering::Release);
    // The kernel context, under the id the kernel always uses. Nothing here
    // allocates: an empty window is the kernel's own, and the load is the one
    // CR3 write this core takes before it has a heap.
    let d = ctx::switch_and_load(core, 0);
    if d.cr3 == 0 {
        // The engine has nothing to hand out before the heap exists, and the table the
        // core is already running on is the boot one, so the load and the record say
        // the same thing: this core answers for the kernel root and nobody's program.
        unsafe { paging::tlb::reload_cr3(ctx_kernel_cr3()) };
    }
    ctx::note_loaded(core, 0);
}

/// One boot line about the extended processor state, for the Stage 3 FPU decision.
///
/// Reads CPUID leaf 0DH at runtime, so the same line answers the question on any machine,
/// the 5070 included: `hw` and `avx` say what the silicon has, `osxsave` whether the OS
/// claimed it, `mask` the components the CPU would accept, `area` and `all` the save-area
/// size now and fully enabled, and `opt`/`c`/`s` XSAVEOPT, XSAVEC and XSAVES.
///
/// It reports and decides nothing: the kernel enables no XSAVE today, so with `osxsave 0` a
/// user process cannot reach AVX at all (a VEX instruction raises #UD with XCR0 bit 2 clear)
/// and the 512-byte FXSAVE image in a task frame is the complete state. If a boot ever says
/// `osxsave 1` with a bit above 1 in `mask`, that sentence stopped being true.
///
/// The component table prints `n:offset+size` from leaf 0DH subleaf `n`, in Intel's register
/// order. QEMU's TCG model answers those subleaves with the two words the other way round (it
/// puts the AVX component at `0x100+0x240`, where the offset has to be 576 and the size 512),
/// so the pairs are shown as reported rather than checked: nothing uses them yet, and nothing
/// should hardcode them later. IA32_XSS (MSR 0DA0H, Intel SDM vol. 4) is read only when the
/// reader is allowed to: XSAVES is CPUID.(EAX=07H,ECX=0H):ECX[6], mirrored by leaf 0DH.1
/// EAX[3], and `rdmsr` of 0DA0H raises #GP unless CR4.OSXSAVE is set, so both are asked.
pub fn xsave_line() -> String {
    use core::fmt::Write;
    let mut s = String::new();
    let max = super::cpu::cpuid_max();
    let cr4 = super::cr::cr4();
    let ecx1 = super::cpu::cpuid(1, 0).2;
    let d1 = super::cpu::cpuid(0x0D, 1);
    let osxsave = cr4 & super::cr::CR4_OSXSAVE != 0;
    let _ = write!(
        s,
        "mmu: xsave: hw {} avx {} osxsave {} cr4 {:#x}",
        u8::from(ecx1 & (1 << 26) != 0),
        u8::from(ecx1 & (1 << 28) != 0),
        u8::from(osxsave),
        cr4
    );
    if max < 0x0D {
        let _ = write!(s, " | no leaf 0dh (max {:#x})", max);
        return s;
    }
    let d0 = super::cpu::cpuid(0x0D, 0);
    let _ = write!(
        s,
        " | mask {:#x} area {} all {} | opt {} c {} s {} xgetbv1 {} optarea {}",
        d0.0,
        d0.1,
        d0.2,
        u8::from(d1.0 & 1 != 0),
        u8::from(d1.0 & 2 != 0),
        u8::from(d1.0 & 8 != 0),
        u8::from(d1.0 & 4 != 0),
        d1.1
    );
    if osxsave {
        let _ = write!(s, " | xcr0 {:#x}", unsafe { super::cr::xgetbv(0) });
    }
    // MSR 0DA0H IA32_XSS (Intel SDM vol. 4), XSAVES at CPUID.(EAX=07H,ECX=0H):ECX[6]
    // mirrored by leaf 0DH.1 EAX[3], and the read needs CR4.OSXSAVE - a `rdmsr` of an
    // existing MSR still faults #GP when that is clear. 0A8H was read here before,
    // guarded by CPUID.7:0 EBX bit 6, which is FSGSBASE: no such MSR on Goldmont Plus,
    // so the real Wyse took #GP in devices::init (14 Dec card) and QEMU let it pass.
    if osxsave && d1.0 & 8 != 0 {
        let _ = write!(s, " xss {:#x}", unsafe { super::msr::rdmsr(0x0DA0) });
    }
    let _ = write!(s, " | comps");
    for n in 2..10u32 {
        let c = super::cpu::cpuid(0x0D, n);
        if c.0 | c.1 != 0 {
            let _ = write!(s, " {}:{:#x}+{:#x}", n, c.0, c.1);
        }
    }
    s
}

/// The line the boot prints: which path each core took, in one place, because
/// a machine that quietly fell back to a flush per switch would look identical
/// everywhere else. `t` is a core that tags its contexts, `u` one that does not,
/// and between them sits one flush per switch.
pub fn context_line() -> String {
    let use_mask = IN_USE.load(Ordering::Relaxed);
    let tag_mask = TAGGED.load(Ordering::Relaxed) & use_mask;
    let mut cores = String::new();
    for core in 0..ctx::MAX_CORES {
        if use_mask & (1u64 << core) != 0 {
            cores.push(if tag_mask & (1u64 << core) != 0 { 't' } else { 'u' });
            cores.push((b'0' + core as u8) as char);
            cores.push(' ');
        }
    }
    let what = if use_mask == 0 {
        "unclaimed"
    } else if tag_mask == 0 {
        // Every core takes the flush per switch, which is the fallback and not
        // a fault: say it plainly rather than as a mixture.
        "untagged"
    } else if tag_mask == use_mask {
        "tagged"
    } else {
        "mixed"
    };
    format!(
        "paging: contexts {what} on [{}] pcid {} pge {} invpcid {}",
        cores.trim_end(),
        pcid_supported(),
        paging::global_pages_enabled(),
        invpcid_supported(),
    )
}

/// The engine's counters for one core, for the stress line and the tests.
pub fn context_stats(core: usize) -> ctx::Stats {
    ctx::stats(core)
}

/// What one context switch costs this core, measured the way the shell will
/// spend them. The `smpstress` seam: there are no programs to run yet at that
/// point in the boot, so the pass builds its own directory pages - empty ones,
/// which are programs with no mappings and everything a root table has to be -
/// and switches between them two ways:
///
/// - warm: the context this core ran last, whose generation has not moved, so
///   the load carries bit 63 and drops nothing. An untagged core has no such
///   path and pays a flush per switch, which is the number that matters there.
/// - cold: a context this core has not run since its entry was evicted, which
///   takes a fresh id and asks for the flush with the write. What a program
///   costs when it comes back after five others had the core.
///
/// Both arms go through `ctx::switch_and_load`, which is what a task switch
/// really spends: the decision, the CR3 write and the record of what the silicon
/// now holds. The record is one store to this row's own line and it is not
/// measurable here, while leaving it out would make the number a lie about the
/// path a program takes.
///
/// Nothing here retires anything: a root table is only handed back when no core
/// stands on it, which is what makes the timing loop legal at all (and the reason
/// the scratch directories' own roots can sit on the ring afterwards, unreferenced
/// by any task: `ctx::CACHE + 4` tables, taken from the pool, given back as pages). Cost with the
/// feature off: nothing, the function does not exist.
#[cfg(feature = "smpstress")]
pub fn stress_switch() {
    use crate::println;
    const N: usize = 2000;
    const SET: usize = ctx::CACHE + 4;
    boot_contexts();
    let core = core_index();
    let mut dirs = [0u64; SET];
    for d in dirs.iter_mut() {
        *d = match ctx_take() {
            Some(p) => p,
            None => return,
        };
    }
    let t = tagged(core);
    if ctx::switch_and_load(core, dirs[0]).cr3 == 0 {
        for d in dirs {
            ctx_give(d);
        }
        return;
    }
    let hz = crate::timer::freq().max(1);
    let ns = |ticks: u64| ticks.saturating_mul(1_000_000_000) / hz;

    // Warm: the same directory, over and over, with nothing removed from it.
    let t0 = crate::timer::now();
    for _ in 0..N {
        ctx::switch_and_load(core, dirs[0]);
    }
    let warm = ns(crate::timer::now().saturating_sub(t0)) / N as u64;

    // Cold: a round robin longer than the cache, so every sight of a directory
    // is one its core has forgotten and every load takes a new id.
    let t1 = crate::timer::now();
    for k in 0..N {
        ctx::switch_and_load(core, dirs[k % SET]);
    }
    let cold = ns(crate::timer::now().saturating_sub(t1)) / N as u64;

    // Back on the kernel's own root before the scratch pages go anywhere.
    ctx::switch_and_load(core, 0);
    for d in dirs {
        ctx_give(d);
    }
    let s = ctx::stats(core);
    let (full, lost) = reclaim_counts();
    println!(
        "paging: {} switch warm {} ns cold {} ns over {} each, {} hits, {} full flushes, {} builds, {} quarantined, {} full, {} lost",
        if t { "tagged" } else { "untagged" },
        warm,
        cold,
        N,
        s.hits,
        s.flush_full,
        s.builds,
        ctx::quarantined(),
        full,
        lost,
    );
}

/// The range last taken out of this core's own address space, and the cores it
/// was announced to. `flush_tlb*` writes it and `reclaim` reads it, which is
/// the order the task layer already calls them in: drop the mapping, flush,
/// then hand over the frames the drop freed.
struct Announcement {
    seq: AtomicU64,
    mask: AtomicU64,
}

static LAST: [Announcement; ctx::MAX_CORES] = [const { Announcement { seq: AtomicU64::new(0), mask: AtomicU64::new(0) } }; ctx::MAX_CORES];

fn announced(core: usize, seq: u64, mask: u64) {
    let a = &LAST[core];
    a.seq.store(seq, Ordering::Relaxed);
    a.mask.store(mask, Ordering::Relaxed);
}

/// Inside the window the programs own? A range outside it is kernel work, and
/// the kernel's own changes go through the mapper that made them, which carries
/// its own shootdown. Anything in the kernel half needs no quarantine either:
/// the frames the kernel maps are never handed to anybody else.
fn in_window(lo: u64, hi: u64) -> bool {
    lo >= USER_BASE && hi <= USER_BASE.saturating_add(USER_SPAN) && hi > lo
}

/// Frames a removal set free, handed to the engine to be freed when it is safe. The
/// waiting policy - quarantine, then this core's deferred list, then a chain of heap
/// receipts, and never a spin - is [`ctx::hold_or_defer`], with its numbers and its
/// reasoning; this function is the machine-shaped part: whose announcement to key the
/// batch on, what to print when pages are lost, and where the frames go when there is
/// nothing to wait for.
///
/// Call it on the core that did the removal, in the same turn. A release handed to
/// another core carries the `(seq, mask)` from `ctx::unmap` with it; the deferred
/// list is per core and cannot read a caller's mind.
pub fn reclaim(frames: &mut [u64]) {
    let core = core_index();
    let (seq, mask) = (LAST[core].seq.load(Ordering::Relaxed), LAST[core].mask.load(Ordering::Relaxed));
    if seq == 0 || mask == 0 || frames.is_empty() {
        crate::heap::free_all(frames, FRAME_PAGE);
        // Nothing to hold this time, which is the cheapest chance the deferred list
        // will get: an answer has usually made quarantine room since the last call.
        ctx::poll(core, ctx_give);
        ctx::drain(ctx_give);
        return;
    }
    let out = ctx::hold_or_defer(core, seq, mask, frames, ctx_give);
    if out.lost != 0 {
        let lost = ctx::reclaim_counts().2;
        if lost as usize == out.lost || lost.is_multiple_of(1024) {
            crate::println!("mmu: {} frames with nowhere to wait: {lost} pages lost", out.lost);
        }
    }
    frames.fill(0);
}

/// What the engine is waiting on and what it gave up on, for `/proc/bramble/speed`:
/// `(held for an answer, deferred in .bss, deferred on heap receipts, batches that
/// found the quarantine full, frames lost)`. Four atomic reads and a walk of eight
/// static rows; the Pi has no quarantine at all, and its twin says so.
pub fn reclaim_state() -> (usize, usize, usize, u64, u64) {
    let b = ctx::backlog();
    let (full, _, lost) = ctx::reclaim_counts();
    (ctx::quarantined(), b.deferred, b.chained, full, lost)
}

/// The same numbers with the counters that say the tiers are doing their work rather
/// than sitting idle: receipt pages in use now, the deepest backlog one core has ever
/// owed, and how many receipt pages the heap has handed out since the reset.
pub fn reclaim_backlog() -> (usize, usize, u64) {
    let b = ctx::backlog();
    (b.receipts, b.high, b.taken)
}

/// How much has been given up on, for the stress line and anyone reading counts:
/// batches that found the quarantine full, and frames the deferred list could not
/// hold either. The third count (chunks refused by a full deferred list) is inside
/// `ctx::reclaim_counts` for whoever wants the ratio.
pub fn reclaim_counts() -> (u64, u64) {
    let (full, _, lost) = ctx::reclaim_counts();
    (full, lost)
}

/// The 0xF2 handler body: drop what was announced and answer. The interrupt is
/// ended by the caller, which is why this returns before the frames move.
pub fn on_shootdown() -> usize {
    ctx::on_shootdown(core_index())
}

/// How many frames are held for an answer that has not come yet.
pub fn quarantined() -> usize {
    ctx::quarantined()
}

/// A core's root table: the boot table, tagged with the kernel's own id when
/// this core has context ids on. Every core runs the same kernel half; what
/// differs is the id the entry is tagged with, and that is per-core by
/// construction in the engine.
/// Claim the kernel top level's slots for the addresses this machine can name,
/// before any program clones the kernel half. Returns what it found and what it
/// spent, for the one boot line: `(slots already there, slots created, refused)`.
/// One 4 KiB frame per created slot, on core 0, once, before ready. Without it, a
/// driver that maps a BAR in a slot the boot table left empty meets
/// `paging::Error::Closed` after the first program has run - which is the normal
/// case for a controller whose registers the firmware assigned but nobody mapped
/// yet, the Intel HDA's `finish()` among them.
pub fn prepopulate_kernel_pdpts() -> (usize, usize, usize) {
    paging::prepopulate_kernel_pdpts()
}

pub fn make_core_table(_core: usize) -> u64 {
    // The bare table, untagged: the core that loads it adds its own id, and a
    // core with no id support would fault on the reserved low bits.
    ctx_kernel_cr3()
}

/// Load the core's root, and register the core with the engine while we are
/// here: this is the first thing an AP does with its own memory management, and
/// the interrupt handler it is about to enable may need the answer.
pub fn use_core_table(table: u64) {
    // `boot_contexts` loads the kernel root under this core's id, which is the
    // table the value names: every core runs the one kernel half, and what
    // differs between them is the tag on it.
    boot_contexts();
    let _ = table;
}

/// Switch this core's window to a task directory: the x86 shape of the Pi's
/// TTBR0 write. With context ids and global pages the kernel half of the
/// translation survives the write and the user half belongs to the id, so a
/// context this core has run before is one CR3 write with bit 63 set and no
/// flush at all. Without them it is the same write, which costs every non-global
/// entry the core had - the kernel half stays because it is global as far as
/// the core honours that, and a no-id core reloads anyway.
///
/// False means the switch did not happen: the caller must not enter the
/// program, and the core is left on the kernel root rather than on whatever it
/// happened to run before. That is deliberate. A caller that ignored the answer
/// and entered ring 3 anyway would then be running the program in the window of
/// some *other* program, which is the one failure mode this engine must not
/// have; on the kernel root the user half is empty, so the very first fetch
/// faults and the program dies of an honest lack of memory. It takes one free
/// page to make this true, and a heap that cannot give one has bigger problems
/// than this.
pub fn set_user_window(dir: u64) -> bool {
    let core = core_index();
    ctx::drain(ctx_give);
    // A core that has just come back to a program is the core whose backlog an answer
    // has been waiting on, and one load says whether it owes anything at all. Without
    // it, frames a core deferred while it was unmapping sit there until that core
    // unmaps something again.
    ctx::poll(core, ctx_give);
    // `switch_and_load` is the whole contract: the decision, the write, and the
    // record of what the CR3 holds afterwards, in that order. A caller that did the
    // write by hand would leave the engine believing something about this core's
    // table that the core had not done yet - or had stopped doing - and a release
    // running on another core inside that gap frees a root table this core is still
    // translating through. The walk that fails is the interrupt entry's read of the
    // TSS, so it takes no line of handler code to lose the machine.
    let d = ctx::switch_and_load(core, dir);
    if d.cr3 == 0 {
        // Step back onto the kernel root: no user half, so nothing of anybody's
        // is reachable, and the row stops claiming to run `dir`.
        ctx::switch_and_load(core, 0);
        return false;
    }
    true
}

/// Let go of an address space the task layer has finished with: the root table
/// comes back, and no cache entry may answer for the page again.
/// Park this directory on every paging row that still runs it, until that
/// core's next switch or shootdown answer frees it there. Only the calling
/// core's own row is stepped back onto the kernel root now: a CR3 write lands
/// on the core that executes it, so another core's step off has to happen on
/// that core (see `ctx::eject`). The seam `smp::release` uses to end a release
/// request without waiting on anybody; the arm64 twin is a no-op because there
/// is no row cache there.
pub fn eject(dir: u64) -> bool {
    paging::ctx::eject(core_index(), dir)
}

/// Free every directory this core has parked, on this core, before the caller
/// frees what a parked teardown still reads (the directory page). One CR3 write
/// per parked root at most; nothing when the core holds none.
pub fn drain_parked_here() {
    paging::ctx::drain_parked_here(core_index());
}

/// The cores whose paging rows still hold `dir` - claim it, have it loaded,
/// or have it parked for a teardown - as a mask. Atomics only; used by the
/// release to decide who must let go before the directory page is freed.
pub fn held_by(dir: u64) -> u64 {
    paging::ctx::held_by(dir)
}

pub fn forget_root(dir: u64) {
    ctx::retire(core_index(), dir);
}

/// Everything non-global out of this address space. Inside the engine that is
/// one generation bump, one whole-context flush here, and one interrupt per
/// core running the directory; outside it, the same CR3 write it always was.
pub fn flush_tlb() {
    let core = core_index();
    if ctx::current(core) == 0 {
        flush_current();
        return;
    }
    let (seq, mask) = ctx::unmap(core, USER_BASE, USER_BASE + USER_SPAN);
    announced(core, seq, mask);
}

pub fn flush_tlb_range(va: u64, len: u64) {
    let first = va & !(paging::PAGE - 1);
    let end = va.saturating_add(len);
    if !in_window(first, end) {
        // Kernel work: the loop it always was, and no announcement to make.
        let mut at = first;
        while at < end {
            flush_tlb_local(at);
            at += paging::PAGE;
        }
        return;
    }
    let core = core_index();
    let (seq, mask) = ctx::unmap(core, first, end);
    announced(core, seq, mask);
}

fn flush_current() {
    unsafe {
        asm!("mov rax, cr3", "mov cr3, rax", out("rax") _, options(nostack, preserves_flags));
    }
}

/// Page-table stores on x86 are already ordered by TSO; the ARM's DSB+ISB
/// pair only has to stop a stale TLB fill, and the caller follows with
/// flush_tlb* before reuse.
pub fn store_barrier() {
    unsafe { asm!("mfence", options(nomem, nostack, preserves_flags)) };
}

pub fn flush_tlb_local(va: u64) {
    unsafe {
        asm!("invlpg [{0}]", in(reg) va, options(nostack, preserves_flags));
    }
}
