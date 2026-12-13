//! Paging and memory-type interface on x86_64. Entry encodings follow
//! docs/arch.md. STAGE marks the minima that stage 1 steps 4 and 7 replace:
//! the kernel runs on the UEFI firmware's identity page tables until its own
//! are built, so nothing here installs mappings yet - the readers, builders
//! and flushes are real.

use core::arch::asm;

use super::paging;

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

pub const USER_BASE: u64 = 0x40_0000_0000;
pub const USER_SIZE: u64 = 1 << 30;
pub const USER_SLOTS: usize = 256;
pub const USER_SPAN: u64 = USER_SLOTS as u64 * USER_SIZE;
pub const KERNEL_SPAN: u64 = 12 << 20;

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
    super::ap::stack_guard(super::cpu::core_id() as usize)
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
    let mut d = LEAF | paging::WRITABLE | (addr & paging::FRAME);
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

/// A core's root table. Every core runs the same kernel PML4 today: the
/// kernel half is shared by construction, and the per-core user window
/// arrives with its own slot in the PML4 when processes do (a clone then,
/// not this shared value).
pub fn make_core_table(_core: usize) -> u64 {
    super::entry::KERNEL_CR3.load(core::sync::atomic::Ordering::Relaxed)
}

/// Load the core's root. Today every core already runs the one kernel CR3,
/// so this only has to be correct for a future per-core user window; until
/// then a reload with the current value is the honest reading of the seam.
pub fn use_core_table(table: u64) {
    if table != 0 {
        unsafe { super::paging::tlb::reload_cr3(table) };
    }
}

/// STAGE (step 4): copy the task's PML4 slots. Nothing is in user mode yet.
pub fn set_user_window(_dir: u64) -> bool {
    false
}

pub fn flush_tlb() {
    unsafe {
        asm!("mov rax, cr3", "mov cr3, rax", out("rax") _, options(nostack, preserves_flags));
    }
}

pub fn flush_tlb_range(va: u64, len: u64) {
    let first = va & !(paging::PAGE - 1);
    let end = va.saturating_add(len);
    let mut at = first;
    while at < end {
        flush_tlb_local(at);
        at += paging::PAGE;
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
