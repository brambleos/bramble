use core::cell::UnsafeCell;

use crate::cache;
use crate::cpu::{self, set_sysreg, sysreg};

const ENTRIES: usize = 512;
const L2_TABLES: usize = 6;
const GIB: u64 = 1 << 30;
const BLOCK_SIZE: u64 = 2 << 20;
// 12 MiB on every board, the same limit as the ASSERT in link.ld: a kernel past this
// window panics in `init`, before there is a picture, so the linker has to refuse it first.
const KERNEL_BLOCKS: usize = 6;
pub const KERNEL_SPAN: u64 = KERNEL_BLOCKS as u64 * BLOCK_SIZE;
const PAGE_SIZE: u64 = 4096;
const TLB_BY_PAGE_MAX: u64 = 64;
const TLBI_VA: u64 = (1 << 44) - 1;

const ATTR_DEVICE: u64 = 0;
const ATTR_NORMAL: u64 = 1;
const ATTR_NON_CACHEABLE: u64 = 2;
const MAIR: u64 = (0x00 << (8 * ATTR_DEVICE)) | (0xFF << (8 * ATTR_NORMAL)) | (0x44 << (8 * ATTR_NON_CACHEABLE));

const DESC_BLOCK: u64 = 0b01;
const DESC_TABLE: u64 = 0b11;
const DESC_PAGE: u64 = 0b11;
const DESC_TYPE: u64 = 0b11;
const USER_ACCESS: u64 = 1 << 6;
const READ_ONLY: u64 = 1 << 7;
const INNER_SHAREABLE: u64 = 0b11 << 8;
const ACCESS_FLAG: u64 = 1 << 10;
pub const SW_OWNED: u64 = 1 << 55;
pub const SW_SHARED: u64 = 1 << 56;
pub const SW_COW: u64 = 1 << 57;
pub const SW_SWAP: u64 = 1 << 58;
const PXN: u64 = 1 << 53;
const UXN: u64 = 1 << 54;
const ADDRESS: u64 = 0x0000_FFFF_FFFF_F000;

pub const USER_BASE: u64 = 0x40_0000_0000;
pub const USER_SIZE: u64 = GIB;
pub const USER_SLOTS: usize = 256;
pub const USER_SPAN: u64 = USER_SLOTS as u64 * GIB;
const USER_SLOT: usize = (USER_BASE / GIB) as usize;
const USER_SLOT_END: usize = USER_SLOT + USER_SLOTS;

const VA_BITS: u64 = 39;
const TCR_T0SZ: u64 = 64 - VA_BITS;
const TCR_T1SZ: u64 = (64 - VA_BITS) << 16;
const TCR_IRGN0_WBWA: u64 = 0b01 << 8;
const TCR_ORGN0_WBWA: u64 = 0b01 << 10;
const TCR_SH0_INNER: u64 = 0b11 << 12;
const TCR_EPD1: u64 = 1 << 23;

const SCTLR_M: u64 = 1 << 0;
const SCTLR_C: u64 = 1 << 2;
const SCTLR_SA: u64 = 1 << 3;
const SCTLR_I: u64 = 1 << 12;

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

#[repr(C, align(4096))]
struct Table([u64; ENTRIES]);

struct Tables {
    l1: Table,
    l2: [Table; L2_TABLES],
    kernel: [Table; KERNEL_BLOCKS],
}

struct TableCell(UnsafeCell<Tables>);
unsafe impl Sync for TableCell {}

struct CoreTables(UnsafeCell<[Table; crate::smp::MAX_CORES - 1]>);
unsafe impl Sync for CoreTables {}

static CORE_L1: CoreTables = CoreTables(UnsafeCell::new([const { Table([0; ENTRIES]) }; crate::smp::MAX_CORES - 1]));

static TABLES: TableCell = TableCell(UnsafeCell::new(Tables {
    l1: Table([0; ENTRIES]),
    l2: [const { Table([0; ENTRIES]) }; L2_TABLES],
    kernel: [const { Table([0; ENTRIES]) }; KERNEL_BLOCKS],
}));

unsafe extern "C" {
    static __kernel_start: u8;
    static __text_end: u8;
    static __rodata_end: u8;
    static __stack_guard: u8;
    static __stack_bottom: u8;
    static __kernel_end: u8;
}

fn symbol(s: &u8) -> u64 {
    s as *const u8 as u64
}

pub fn kernel_size() -> u64 {
    symbol(unsafe { &__kernel_end }) - symbol(unsafe { &__kernel_start })
}

pub fn kernel_block() -> u64 {
    symbol(unsafe { &__kernel_start }) & !(BLOCK_SIZE - 1)
}

fn descriptor(addr: u64, kind: Memory) -> u64 {
    match kind {
        Memory::Normal => addr | (ATTR_NORMAL << 2) | INNER_SHAREABLE | ACCESS_FLAG | PXN | UXN | DESC_BLOCK,
        Memory::NonCacheable => {
            addr | (ATTR_NON_CACHEABLE << 2) | INNER_SHAREABLE | ACCESS_FLAG | PXN | UXN | DESC_BLOCK
        }
        Memory::Device => addr | (ATTR_DEVICE << 2) | ACCESS_FLAG | PXN | UXN | DESC_BLOCK,
        Memory::Unmapped => 0,
    }
}

static L2_USED: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);

pub fn map_ram(start: u64, end: u64) -> u64 {
    let tables = unsafe { &mut *TABLES.0.get() };
    let (start, end) = (start.next_multiple_of(BLOCK_SIZE), end & !(BLOCK_SIZE - 1));
    let mut at = start;
    while at < end {
        let gib = (at / GIB) as usize;
        if gib >= ENTRIES || (USER_SLOT..USER_SLOT_END).contains(&gib) {
            break;
        }
        let stop = ((gib as u64 + 1) * GIB).min(end);
        let entry = tables.l1.0[gib];
        if entry == 0 && at.is_multiple_of(GIB) && stop - at == GIB {
            tables.l1.0[gib] = descriptor(at, Memory::Normal);
        } else if entry == 0 || entry & DESC_TYPE == DESC_TABLE {
            let l2 = if entry == 0 {
                let used = L2_USED.load(core::sync::atomic::Ordering::Relaxed);
                if used >= L2_TABLES {
                    break;
                }
                L2_USED.store(used + 1, core::sync::atomic::Ordering::Relaxed);
                let t = &mut tables.l2[used];
                t.0 = [0; ENTRIES];
                tables.l1.0[gib] = t as *const Table as u64 | DESC_TABLE;
                t
            } else {
                unsafe { &mut *((entry & ADDRESS) as *mut Table) }
            };
            let mut b = at;
            while b < stop {
                let i = ((b % GIB) / BLOCK_SIZE) as usize;
                if l2.0[i] != 0 {
                    flush_tlb();
                    return b;
                }
                l2.0[i] = descriptor(b, Memory::Normal);
                b += BLOCK_SIZE;
            }
        } else {
            break;
        }
        at = stop;
    }
    flush_tlb();
    at.min(end).max(start)
}

fn kernel_page(addr: u64) -> u64 {
    let start = symbol(unsafe { &__kernel_start });
    let text_end = symbol(unsafe { &__text_end });
    let rodata_end = symbol(unsafe { &__rodata_end });
    let guard = symbol(unsafe { &__stack_guard });
    let stack = symbol(unsafe { &__stack_bottom });
    let normal = addr | (ATTR_NORMAL << 2) | INNER_SHAREABLE | ACCESS_FLAG | UXN | DESC_PAGE;
    if addr < start || (guard..stack).contains(&addr) {
        0
    } else if addr < text_end {
        normal | READ_ONLY
    } else if addr < rodata_end {
        normal | READ_ONLY | PXN
    } else {
        normal | PXN
    }
}

fn kind_at(regions: &[Region], addr: u64) -> Memory {
    regions
        .iter()
        .find(|r| r.start <= addr && addr < r.end)
        .map_or(Memory::Unmapped, |r| r.kind)
}

fn uniform(regions: &[Region], start: u64, end: u64) -> Option<Memory> {
    let block = kernel_block();
    if start < block + KERNEL_SPAN && block < end {
        return None;
    }
    for r in regions.iter().filter(|r| r.start < r.end) {
        if r.start <= start && end <= r.end {
            return Some(r.kind);
        }
        if r.start < end && start < r.end {
            return None;
        }
    }
    Some(Memory::Unmapped)
}

pub fn init(regions: &[Region]) {
    let tables = unsafe { &mut *TABLES.0.get() };
    let block = kernel_block();
    assert!(symbol(unsafe { &__kernel_end }) <= block + KERNEL_SPAN, "kernel image is larger than its window");
    for (k, table) in tables.kernel.iter_mut().enumerate() {
        for (i, page) in table.0.iter_mut().enumerate() {
            *page = kernel_page(block + k as u64 * BLOCK_SIZE + i as u64 * PAGE_SIZE);
        }
    }
    let mut used = 0;
    for (gib, entry) in tables.l1.0.iter_mut().enumerate() {
        let start = gib as u64 * GIB;
        *entry = match uniform(regions, start, start + GIB) {
            Some(kind) => descriptor(start, kind),
            None => {
                assert!(used < L2_TABLES, "memory map needs more than {L2_TABLES} second-level tables");
                let l2 = &mut tables.l2[used];
                used += 1;
                for (i, entry) in l2.0.iter_mut().enumerate() {
                    let addr = start + i as u64 * BLOCK_SIZE;
                    *entry = if (block..block + KERNEL_SPAN).contains(&addr) {
                        &tables.kernel[((addr - block) / BLOCK_SIZE) as usize] as *const Table as u64 | DESC_TABLE
                    } else {
                        descriptor(addr, kind_at(regions, addr))
                    };
                }
                l2 as *const Table as u64 | DESC_TABLE
            }
        };
    }
    assert!(tables.l1.0[USER_SLOT..USER_SLOT_END].iter().all(|&e| e == 0), "the memory map covers the app window at {USER_BASE:#x}");
    L2_USED.store(used, core::sync::atomic::Ordering::Relaxed);

    let ips = (sysreg!(id_aa64mmfr0_el1) & 0x7).min(5);
    let tcr = TCR_T0SZ | TCR_T1SZ | TCR_IRGN0_WBWA | TCR_ORGN0_WBWA | TCR_SH0_INNER | TCR_EPD1 | (ips << 32);

    let start = symbol(unsafe { &__kernel_start }) as usize;
    let end = symbol(unsafe { &__kernel_end }) as usize;
    cpu::dsb_sy();
    cache::invalidate(start, end - start);
    unsafe {
        set_sysreg!(mair_el1, MAIR);
        set_sysreg!(tcr_el1, tcr);
        set_sysreg!(ttbr0_el1, &tables.l1 as *const Table as u64);
        core::arch::asm!("isb", "tlbi vmalle1", "dsb ish", "isb", options(nostack, preserves_flags));
    }
    cache::invalidate_icache();

    let sctlr = sysreg!(sctlr_el1) | SCTLR_M | SCTLR_C | SCTLR_SA | SCTLR_I;
    unsafe { set_sysreg!(sctlr_el1, sctlr) };
    cpu::isb();
    crate::sync::mmu_on();
}

pub fn enabled() -> bool {
    sysreg!(sctlr_el1) & (SCTLR_M | SCTLR_C | SCTLR_I) == SCTLR_M | SCTLR_C | SCTLR_I
}

pub fn text_range() -> (u64, u64) {
    (symbol(unsafe { &__kernel_start }), symbol(unsafe { &__text_end }))
}

pub fn stack_guard() -> u64 {
    symbol(unsafe { &__stack_guard })
}

pub fn table_entry(table: u64) -> u64 {
    table | DESC_TABLE
}

pub fn user_page(addr: u64, writable: bool, executable: bool) -> u64 {
    let mut d = addr | (ATTR_NORMAL << 2) | INNER_SHAREABLE | ACCESS_FLAG | USER_ACCESS | PXN | DESC_PAGE;
    if !writable {
        d |= READ_ONLY;
    }
    if !executable {
        d |= UXN;
    }
    d
}

pub fn uncached(entry: u64) -> u64 {
    (entry & !(7 << 2)) | (ATTR_NON_CACHEABLE << 2)
}

pub fn is_uncached(entry: u64) -> bool {
    (entry >> 2) & 7 == ATTR_NON_CACHEABLE
}

pub fn user_none(addr: u64) -> u64 {
    addr | (ATTR_NORMAL << 2) | INNER_SHAREABLE | ACCESS_FLAG | PXN | UXN | DESC_PAGE
}

pub fn page_frame(entry: u64) -> Option<u64> {
    (entry & DESC_TYPE == DESC_PAGE).then_some(entry & ADDRESS)
}

pub fn page_readable(entry: u64) -> bool {
    entry & USER_ACCESS != 0
}

pub fn with_frame(entry: u64, frame: u64) -> u64 {
    (entry & !ADDRESS) | (frame & ADDRESS)
}

pub fn page_writable(entry: u64) -> bool {
    entry & USER_ACCESS != 0 && entry & READ_ONLY == 0
}

pub fn page_executable(entry: u64) -> bool {
    entry & UXN == 0
}

pub fn page_young(entry: u64) -> bool {
    entry & ACCESS_FLAG != 0
}

pub fn young(entry: u64) -> u64 {
    entry | ACCESS_FLAG
}

pub fn old(entry: u64) -> u64 {
    entry & !ACCESS_FLAG
}

pub fn read_only(entry: u64) -> u64 {
    entry | READ_ONLY
}

pub fn next_table(entry: u64) -> Option<u64> {
    (entry & DESC_TYPE == DESC_TABLE).then_some(entry & ADDRESS)
}

pub fn user_frame(entry: u64, write: bool) -> Option<u64> {
    let usable = entry & DESC_TYPE == DESC_PAGE && entry & USER_ACCESS != 0 && !(write && entry & READ_ONLY != 0);
    usable.then_some(entry & ADDRESS)
}

fn l1_of(core: usize) -> &'static mut Table {
    if core == 0 {
        unsafe { &mut (*TABLES.0.get()).l1 }
    } else {
        unsafe { &mut (*CORE_L1.0.get())[core - 1] }
    }
}

pub fn make_core_table(core: usize) -> u64 {
    let kernel = unsafe { &(*TABLES.0.get()).l1.0 };
    let own = l1_of(core);
    own.0.copy_from_slice(kernel);
    own.0[USER_SLOT..USER_SLOT_END].fill(0);
    cpu::dsb_sy();
    own as *const Table as u64
}

pub fn use_core_table(table: u64) {
    unsafe {
        set_sysreg!(ttbr0_el1, table);
        core::arch::asm!("isb", "tlbi vmalle1", "dsb nsh", "isb", options(nostack, preserves_flags));
    }
}

/// Frames a removal set free. The Pi's TLB is flushed inner-shareable by the
/// window write and every `tlbi` here, so no other core can be holding a
/// translation into a page this one has taken out: they go back at once, and
/// the seam exists so the shared layer asks the same question of both.
pub fn reclaim(frames: &mut [u64]) {
    const FRAME: core::alloc::Layout = match core::alloc::Layout::from_size_align(PAGE_SIZE as usize, PAGE_SIZE as usize) {
        Ok(l) => l,
        Err(_) => unreachable!(),
    };
    crate::heap::free_all(frames, FRAME);
}

/// The arm64 twins of the x86-64 report: nothing is waited for here, so every number
/// is zero. Two constant returns, so the shared speed line does not need a `cfg`.
pub fn reclaim_state() -> (usize, usize, usize, u64, u64) {
    (0, 0, 0, 0, 0)
}

/// As above: no quarantine, no backlog, no chunks, nothing lost.
pub fn reclaim_backlog() -> (usize, usize, u64) {
    (0, 0, 0)
}

/// No row cache exists on arm64, so there is nothing to step back: the
/// IPI and the owner's `release_window` consume is the whole release.
/// The twin on x86-64 forwards to the paging context engine.
pub fn eject(_dir: u64) -> bool {
    false
}

/// Nothing is ever parked on arm64; the x86-64 twin frees this core's parked
/// directories before the caller frees their pages.
pub fn drain_parked_here() {}

/// No paging rows here: nobody holds a directory but the core running it.
pub fn held_by(_dir: u64) -> u64 {
    0
}

/// There is no root above the directory on arm64 - the shared task
/// directory *is* the page table root - so there is nothing to tear
/// down beyond what `Space::drop` already frees. The x86 twin retires
/// the paging engine's view of the root and purges the window cache.
pub fn forget_root(_dir: u64) {}

pub fn set_user_window(dir: u64) -> bool {
    let l1 = &mut l1_of(crate::smp::core_id()).0[USER_SLOT..USER_SLOT_END];
    let mut changed = false;
    for (k, entry) in l1.iter_mut().enumerate() {
        let want = if dir == 0 { 0 } else { unsafe { core::ptr::read_volatile((dir as *const u64).add(k)) } };
        if *entry != want {
            *entry = want;
            changed = true;
        }
    }
    if changed {
        unsafe { core::arch::asm!("dsb ishst", "tlbi vmalle1", "dsb nsh", "isb", options(nostack, preserves_flags)) };
    }
    changed
}

#[cfg(any(feature = "pi3", feature = "pi4"))]
pub fn write_low(addr: u64, value: u64) {
    let block = kernel_block();
    assert!((block..block + KERNEL_SPAN).contains(&addr), "{addr:#x} is outside the kernel's mapped span");
    let tables = unsafe { &mut *TABLES.0.get() };
    let page = addr & !(PAGE_SIZE - 1);
    let (k, i) = (((page - block) / BLOCK_SIZE) as usize, (((page - block) % BLOCK_SIZE) / PAGE_SIZE) as usize);
    let old = tables.kernel[k].0[i];
    tables.kernel[k].0[i] = page | (ATTR_NON_CACHEABLE << 2) | INNER_SHAREABLE | ACCESS_FLAG | UXN | PXN | DESC_PAGE;
    flush_tlb();
    unsafe { core::ptr::write_volatile(addr as *mut u64, value) };
    cpu::dsb_sy();
    tables.kernel[k].0[i] = old;
    flush_tlb();
}

pub fn flush_tlb() {
    unsafe {
        core::arch::asm!("dsb ishst", "tlbi vmalle1is", "dsb ish", "isb", options(nostack, preserves_flags));
    }
}

/// Order page-table writes made by this core before any later access or fetch
/// by it, so a changed entry cannot survive in this core's TLB.
#[inline]
pub fn store_barrier() {
    unsafe {
        core::arch::asm!("dsb ishst", "isb", options(nostack, preserves_flags));
    }
}

/// Drop one virtual address from this core's TLB alone, the local counterpart
/// of flush_tlb_range; used when a writable mapping went read-only here.
pub fn flush_tlb_local(va: u64) {
    unsafe {
        core::arch::asm!("dsb ishst", "tlbi vale1, {}", "dsb nsh", "isb", in(reg) (va >> 12) & TLBI_VA, options(nostack, preserves_flags));
    }
}

pub fn flush_tlb_range(va: u64, len: u64) {
    let pages = len.div_ceil(PAGE_SIZE);
    if pages > TLB_BY_PAGE_MAX {
        flush_tlb();
        return;
    }
    let first = (va >> 12) & TLBI_VA;
    unsafe {
        core::arch::asm!("dsb ishst", options(nostack, preserves_flags));
        for k in 0..pages {
            core::arch::asm!("tlbi vale1is, {}", in(reg) first + k, options(nostack, preserves_flags));
        }
        core::arch::asm!("dsb ish", "isb", options(nostack, preserves_flags));
    }
}
