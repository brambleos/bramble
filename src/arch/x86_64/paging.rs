// x86-64 4-level page tables, the memory types they select, and the map the
// kernel starts in. Bit positions and semantics are from the Intel Software
// Developer Manual, volume 3, chapter 4 (paging) and chapter 12 (cache).
//
// Nothing here reaches into the kernel: the caller supplies the frames and the
// way to reach them, so the same code runs on the host under test and on the
// machine, before and after paging is on.
//
// What another core may see:
// - An entry is only ever read or written as one 64-bit atomic, so a page walk
//   in the processor, or a translate running beside us, sees the old entry or
//   the new one and never a mixture of the two.
// - A table is only made reachable once it can be walked: a new table is zeroed
//   before its parent entry is written, and a large page that has to make way
//   becomes a table of entries saying the same thing first. A concurrent walker
//   can thus fault, but can never be taken somewhere wrong.
// - Clearing or narrowing an entry leaves the old translation in any TLB that
//   had loaded it, so changing a present entry is flushed here and reported to
//   the other cores holding the table through a Shootdown hook. Nothing here
//   reaches into another core's TLB by itself.
// - Locking is the caller's and is required: one lock per address space, held
//   across a change and its shootdown, so two cores cannot change one table at
//   once and no core can start using a mapping between the change and the flush.
//   A Mapper is &mut, so one table has one writer at a time, but that alone
//   cannot order that writer against a fault on another core.
// - The kernel half is built once at boot before the other cores start, and
//   after that may only change with every core's TLB shot down. A user address
//   space starts from Mapper::share_kernel_from, which needs no flush because
//   no core has ever loaded the new root.

use core::sync::atomic::{AtomicU64, Ordering};

/// Entries in one 4 KiB table.
pub const ENTRIES: usize = 512;
/// First PML4 index of the kernel half. Slot 256 is reached by a *negative*
/// canonical address, `KERNEL_NEGATIVE_FIRST` and above; a table whose first
/// 256 entries are empty maps no user memory.
pub const KERNEL_FIRST: usize = ENTRIES / 2;
/// Bottom of the negative kernel half: the canonical addresses that index
/// PML4 slots 256 through 511 (Volume 3A, section 4.5).
pub const KERNEL_NEGATIVE_FIRST: u64 = 0xFFFF_8000_0000_0000;
/// First address of the non-canonical hole. A linear address in it cannot be
/// used at all: loading a table that maps it is fine, but nothing can
/// reference it, and an access to it faults rather than translating.
/// Smallest page, and the size of one table.
pub const PAGE: u64 = 0x1000;
pub const PAGE_2M: u64 = 0x20_0000;
pub const PAGE_1G: u64 = 0x4000_0000;
/// First address of the non-canonical hole: the gap between the two halves,
/// which no linear address can name.
pub const NON_CANONICAL_FIRST: u64 = 1 << 47;
/// A cheap sanity bound, well above anything the boot map builds. It is not
/// the rule about what may be mapped - the hole sits below it, so
/// [`canonical_range`] is the rule and this is only a guard against a range
/// that ran away.
pub const MAX_VA: u64 = 1 << 48;

/// Whether a linear address is canonical, so a mapping of it can be reached.
pub const fn canonical(va: u64) -> bool {
    va < NON_CANONICAL_FIRST || va >= KERNEL_NEGATIVE_FIRST
}

// Whether the cores this map runs on have CR4.PGE set, and so honour the
// global bit in an entry. Written by whoever sets the bit in CR4.
static PGE: AtomicU64 = AtomicU64::new(0);

/// Whether entries may carry the global bit on this machine. False until a
/// caller sets CR4.PGE and says so with [`cr4_pge_changed`].
pub fn global_pages_enabled() -> bool {
    PGE.load(Ordering::Acquire) != 0
}

/// Tell the page table code what CR4.PGE now is, from the code that changed
/// it. Global entries only take effect, and only need the global flush in
/// [`Mapper::flush_context`], while this says true.
pub fn cr4_pge_changed(on: bool) {
    PGE.store(on as u64, Ordering::Release);
}

/// Whether a range can be mapped at all: whole, inside one canonical half,
/// and never in or across the hole between the halves.
pub const fn canonical_range(va: u64, end: u64) -> bool {
    end > va && (end <= NON_CANONICAL_FIRST || va >= KERNEL_NEGATIVE_FIRST)
}

/// Is this address one that no linear access can name? The walk reports the
/// address it reconstructed, so a test can ask the question the hardware
/// would: an entry in the hole is a mapping that cannot fault, and a policy
/// check that prints it is printing something the MMU will never show.
pub fn first_hole_address(va: u64) -> bool {
    !canonical(va)
}

/// The address one table entry covers. Slots 256 and above of the top table
/// are the negative half, and an address there is only canonical with the top
/// bits back: multiplying the slot number out gives a value in the hole, and
/// an entry built from one can never be reached by an access (section 4.5).
pub const fn slot_base(level: usize, at: usize, parent: u64) -> u64 {
    let span = Size::span(level);
    let off = (at as u64) * span;
    if level == 4 && at >= KERNEL_FIRST {
        KERNEL_NEGATIVE_FIRST + (off - (KERNEL_FIRST as u64) * span)
    } else {
        parent + off
    }
}

// Entry bits.
pub const PRESENT: u64 = 1 << 0;
pub const WRITABLE: u64 = 1 << 1;
pub const USER: u64 = 1 << 2;
/// Page-level write through: the low bit of the PAT selector.
pub const PWT: u64 = 1 << 3;
/// Page-level cache disable: the middle bit of the PAT selector.
pub const PCD: u64 = 1 << 4;
pub const ACCESSED: u64 = 1 << 5;
pub const DIRTY: u64 = 1 << 6;
/// Page size: set on a 2 MiB or 1 GiB entry, which has no table below it.
pub const LARGE: u64 = 1 << 7;
pub const GLOBAL: u64 = 1 << 8;
/// The PAT bit of a 4 KiB entry, which is the same bit as LARGE above.
pub const PAT_4K: u64 = 1 << 7;
/// The PAT bit of a 2 MiB or 1 GiB entry.
pub const PAT_LARGE: u64 = 1 << 12;
pub const NX: u64 = 1 << 63;

/// Frame bits of a 4 KiB entry, and of a table entry.
pub const FRAME: u64 = 0x000F_FFFF_FFFF_F000;
/// Frame bits of a 2 MiB entry.
pub const FRAME_2M: u64 = 0x000F_FFFF_FFE0_0000;
/// Frame bits of a 1 GiB entry.
pub const FRAME_1G: u64 = 0x000F_FFFF_FC00_0000;
/// Everything in a 4 KiB entry that is not the address.
pub const FLAGS: u64 = NX | 0xFFF;

// Memory types as the PAT encodes them (volume 3A, table 11-10). Only these six
// may be written to IA32_PAT: encodings 02H, 03H and 08H to FFH are reserved and
// a write of one of them raises #GP, even though older tables showed 02H as UC-.
pub const MT_UC: u8 = 0x00;
pub const MT_WC: u8 = 0x01;
pub const MT_UC_MINUS: u8 = 0x07;
pub const MT_WT: u8 = 0x04;
pub const MT_WP: u8 = 0x05;
pub const MT_WB: u8 = 0x06;
/// The encodings a PAT entry may hold. Everything else faults.
pub const MT_VALID: [u8; 6] = [MT_UC, MT_WC, MT_WT, MT_WP, MT_WB, MT_UC_MINUS];

/// IA32_PAT (MSR 0x277) as we want it, entry 0 in the low byte: write-back,
/// write-through, uncached-minus, uncached, write-combining, and the last three
/// repeated for the case where the PAT bit is set with PWT or PCD as well.
pub const PAT_TABLE: [u8; 8] = [MT_WB, MT_WT, MT_UC_MINUS, MT_UC, MT_WC, MT_WT, MT_UC_MINUS, MT_UC];
/// Value to write to IA32_PAT for the layout above: 0007_0401_0007_0406.
pub const IA32_PAT: u64 = u64::from_le_bytes(PAT_TABLE);
pub const MSR_PAT: u32 = 0x277;
/// Entry bits that ask for write-combining on a 4 KiB page.
pub const WC_4K: u64 = PAT_4K;
/// Entry bits that ask for write-combining on a 2 MiB or 1 GiB page.
pub const WC_LARGE: u64 = PAT_LARGE | LARGE;

/// Load [`IA32_PAT`] into this core's page attribute table (MSR 0x277).
///
/// Every core must run it before it touches a mapping whose type comes from
/// the table. The reset table is `0007_0406_0007_0406` (SDM Vol. 3A 9.1.1,
/// Table 9-1, whose INIT column is the same as the reset column), and entry 4
/// of it is write-back, so until a core has run this, `Prot::FRAMEBUFFER`
/// means PAT index 4 means **WB**: the mapping is created, the entries look
/// right, `cache_of` reads back `WriteCombine`, and every pixel write is
/// cached anyway. Entry 4 is the only one we change.
///
/// Ordering, because this changes the type of memory that may already be
/// cached: a core that has never read the affected memory has no line in the
/// old type and no TLB entry for it, and the write alone is enough. That is
/// the case here for the APs, which call it in the trampoline before paging is
/// on for them. A core that *has* read it needs the documented sequence (Intel
/// app note 317080, "Changing Page Memory Types When Using PAT", and Vol. 3A
/// ch. 12): SFENCE or another serializing instruction, the WRMSR, invalidate
/// every translation of the affected addresses (this module's `flush_context`,
/// plus the caller's shootdown for the other cores), then a serializing
/// instruction - and the lines the old type left behind need `WBINVD`, which
/// is why the BSP is better off calling this before anything is read. On the
/// 5070 the firmware's GOP writes the splash, so the BSP must not have touched
/// the frame buffer first: call it before paging is switched to these tables,
/// and the cache question is answered by there being nothing of ours cached.
///
/// No caller yet: this is wired where the BSP turns paging on and in the AP
/// start-up leg.
///
/// # Safety
///
/// `wrmsr` needs ring 0, and it changes the memory type every core running
/// later mappings will use, so it must run before this core reads a mapping
/// whose PAT index selects WC or WT - see the ordering note above.
#[cfg(target_arch = "x86_64")]
pub unsafe fn load_pat() {
    unsafe { super::msr::wrmsr(super::msr::IA32_PAT, IA32_PAT) };
}

/// Host stand-in for the [`load_pat`] above: the host suite checks the table
/// and the MSR index, not the write.
#[cfg(not(target_arch = "x86_64"))]
pub unsafe fn load_pat() {}

/// Memory type wanted for a mapping.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Cache {
    WriteBack,
    WriteThrough,
    /// Uncached with the processor's usual ordering, for shared memory.
    UncachedMinus,
    /// Uncached with strong ordering, what device registers want.
    Uncached,
    /// Write combining, for a frame buffer.
    WriteCombine,
}

/// Page size of a mapping, ordered so that the biggest is the greatest.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum Size {
    K4,
    M2,
    G1,
}

impl Size {
    pub const fn bytes(self) -> u64 {
        match self {
            Size::K4 => PAGE,
            Size::M2 => PAGE_2M,
            Size::G1 => PAGE_1G,
        }
    }

    pub const fn shift(self) -> u32 {
        match self {
            Size::K4 => 12,
            Size::M2 => 21,
            Size::G1 => 30,
        }
    }

    /// Level of the entry that holds this page: 4 is the root, 1 the innermost.
    pub const fn level(self) -> usize {
        match self {
            Size::K4 => 1,
            Size::M2 => 2,
            Size::G1 => 3,
        }
    }

    pub const fn from_level(level: usize) -> Size {
        match level {
            1 => Size::K4,
            2 => Size::M2,
            _ => Size::G1,
        }
    }

    pub const fn frame_mask(self) -> u64 {
        match self {
            Size::K4 => FRAME,
            Size::M2 => FRAME_2M,
            Size::G1 => FRAME_1G,
        }
    }

    pub const fn pat_bit(self) -> u64 {
        match self {
            Size::K4 => PAT_4K,
            _ => PAT_LARGE,
        }
    }

    /// Bytes covered by one entry of a table at this level.
    pub const fn span(level: usize) -> u64 {
        1u64 << (12 + 9 * (level as u64 - 1))
    }

    /// Everything in an entry at this level that is not the address. A 4 KiB
    /// entry has none of the bits between the flags and the address; a large
    /// page has the ones below it that are reserved or hold the PAT bit.
    pub const fn flag_mask(self) -> u64 {
        match self {
            Size::K4 => NX | 0xFFF,
            Size::M2 => NX | 0x1F_FFFF,
            Size::G1 => NX | 0x3FFF_FFFF,
        }
    }
}

impl Cache {
    /// Entry bits that ask for this type at this page size.
    pub const fn bits(self, size: Size) -> u64 {
        match self {
            Cache::WriteBack => 0,
            Cache::WriteThrough => PWT,
            Cache::UncachedMinus => PCD,
            Cache::Uncached => PCD | PWT,
            // A large page needs the LARGE bit too, which Prot::entry adds.
            Cache::WriteCombine => size.pat_bit(),
        }
    }

    /// Index of the PAT entry this type uses with the layout above.
    pub const fn index(self) -> usize {
        match self {
            Cache::WriteBack => 0,
            Cache::WriteThrough => 1,
            Cache::UncachedMinus => 2,
            Cache::Uncached => 3,
            Cache::WriteCombine => 4,
        }
    }

    pub const fn memory_type(self) -> u8 {
        match self {
            Cache::WriteBack => MT_WB,
            Cache::WriteThrough => MT_WT,
            Cache::UncachedMinus => MT_UC_MINUS,
            Cache::Uncached => MT_UC,
            Cache::WriteCombine => MT_WC,
        }
    }
}

/// PAT index an entry selects, from which PAT_TABLE gives the memory type.
pub const fn pat_index(entry: u64, size: Size) -> usize {
    let mut i = 0usize;
    if entry & PWT != 0 {
        i |= 1;
    }
    if entry & PCD != 0 {
        i |= 2;
    }
    if entry & size.pat_bit() != 0 {
        i |= 4;
    }
    i
}

/// Memory type an entry asks for.
pub const fn cache_of(entry: u64, size: Size) -> Cache {
    match pat_index(entry, size) {
        0 => Cache::WriteBack,
        1 | 5 => Cache::WriteThrough,
        2 | 6 => Cache::UncachedMinus,
        3 | 7 => Cache::Uncached,
        _ => Cache::WriteCombine,
    }
}

/// Rights and caching of a mapping, before its page size is known.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Prot {
    pub write: bool,
    pub exec: bool,
    pub user: bool,
    pub global: bool,
    pub cache: Cache,
}

impl Prot {
    pub const fn new(cache: Cache, write: bool, exec: bool) -> Self {
        Prot { write, exec, user: false, global: false, cache }
    }

    /// All of RAM: write-back, writable, never executable.
    pub const RAM: Prot = Prot::new(Cache::WriteBack, true, false);
    /// Kernel code: read-only and executable.
    pub const TEXT: Prot = Prot::new(Cache::WriteBack, false, true);
    /// Read-only data: neither writable nor executable.
    pub const RODATA: Prot = Prot::new(Cache::WriteBack, false, false);
    /// Writable data and bss: writable, never executable.
    pub const DATA: Prot = Prot::new(Cache::WriteBack, true, false);
    /// Device registers: strongly uncached, never executable.
    pub const DEVICE: Prot = Prot::new(Cache::Uncached, true, false);
    /// Frame buffer: write combining, never executable.
    pub const FRAMEBUFFER: Prot = Prot::new(Cache::WriteCombine, true, false);

    pub const fn user(mut self) -> Self {
        self.user = true;
        self
    }

    /// Ask for the global bit. It only means anything once CR4.PGE is set,
    /// which this module does not do; see [`Prot::entry`] and the note on
    /// [`Mapper::flush_context`].
    pub const fn global(mut self) -> Self {
        self.global = true;
        self
    }

    /// The entry for a page of this size, without its address.
    ///
    /// The global bit goes in only while [`global_pages_enabled`] says CR4.PGE
    /// is set, which nothing in this tree does today (`cr.rs:64` declares the
    /// bit and has no writer). With PGE clear the processor ignores the bit,
    /// so writing it would leave an entry that looks like it outlives a flush
    /// and in fact does not; with PGE set, a global entry is exactly the one
    /// thing a [`Mapper::flush_context`] CR3 reload leaves behind. Either way
    /// the bit and the flush have to agree, so the entry follows the core.
    pub fn entry(self, size: Size) -> u64 {
        self.entry_with(size, global_pages_enabled())
    }

    /// The same bits with the global gate as an argument, which is how a
    /// caller wiring CR4.PGE reasons about the entry, and how the host tests
    /// check both sides of the gate without a core to change.
    pub const fn entry_with(self, size: Size, pge: bool) -> u64 {
        PRESENT
            | self.cache.bits(size)
            | if self.write { WRITABLE } else { 0 }
            | if self.user { USER } else { 0 }
            | if self.global && pge { GLOBAL } else { 0 }
            | if self.exec { 0 } else { NX }
            | if matches!(size, Size::K4) { 0 } else { LARGE }
    }

    /// What an entry above the mapping has to say for this one to work.
    pub const fn path(self) -> u64 {
        PRESENT | WRITABLE | if self.user { USER } else { 0 }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Error {
    /// The frame allocator was empty.
    NoFrames,
    /// An address or length was not a whole number of pages of the size asked for.
    Misaligned,
    /// An address or length left the canonical window.
    OutOfRange,
    /// Something is already mapped where the new mapping would go.
    Mapped,
    /// 1 GiB pages were asked for on a processor reported without them.
    NotSupported,
    /// A table broke one of the rules [`Mapper::kernel_only`] checks.
    Policy,
}

pub type Result<T> = core::result::Result<T, Error>;

/// One mapping: where it starts, how big it is and its entry bits.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Map {
    pub virt: u64,
    pub frame: u64,
    pub size: Size,
    pub entry: u64,
}

impl Map {
    pub const fn bytes(self) -> u64 {
        self.size.bytes()
    }

    pub const fn end(self) -> u64 {
        self.virt + self.size.bytes()
    }

    /// Where a virtual address inside this mapping lands.
    pub const fn phys(self, va: u64) -> u64 {
        self.frame + (va - self.virt)
    }

    pub const fn writable(self) -> bool {
        self.entry & WRITABLE != 0
    }

    pub const fn exec(self) -> bool {
        self.entry & NX == 0
    }

    pub const fn user(self) -> bool {
        self.entry & USER != 0
    }

    pub const fn global(self) -> bool {
        self.entry & GLOBAL != 0
    }

    pub const fn accessed(self) -> bool {
        self.entry & ACCESSED != 0
    }

    pub const fn dirty(self) -> bool {
        self.entry & DIRTY != 0
    }

    pub const fn cache(self) -> Cache {
        cache_of(self.entry, self.size)
    }
}

/// Where the mapper gets its frames and how it reaches them. On the machine the
/// kernel is identity mapped, so a frame's address is the pointer to it.
pub trait Backend {
    /// Take a frame to use as a table. The mapper zeroes it before use.
    fn take(&mut self) -> Option<u64>;

    /// Hand back a frame that is no longer part of the tree.
    fn give(&mut self, frame: u64);

    /// Address of the frame's first entry. It must be 8-byte aligned, and stay
    /// the same for a frame's whole life: the mapper treats it as 512 atomics.
    fn page(&self, frame: u64) -> *mut u64;
}

/// Frames taken from the start of a fixed list of physical ranges and never
/// given back, which is all the start-up tables need.
pub struct Bump<'a> {
    ranges: &'a [(u64, u64)],
    at: usize,
    next: u64,
    stop: u64,
}

impl<'a> Bump<'a> {
    pub const fn new(ranges: &'a [(u64, u64)]) -> Self {
        Bump { ranges, at: 0, next: 0, stop: 0 }
    }

    /// Move on to the next range with room for a frame. The first 4 KiB are
    /// skipped, so a frame is never the null page.
    fn more(&mut self) -> bool {
        while self.at < self.ranges.len() {
            let (start, end) = self.ranges[self.at];
            self.at += 1;
            let start = start.max(PAGE).next_multiple_of(PAGE);
            let end = end & !(PAGE - 1);
            if start < end {
                self.next = start;
                self.stop = end;
                return true;
            }
        }
        false
    }
}

impl Backend for Bump<'_> {
    fn take(&mut self) -> Option<u64> {
        loop {
            if self.next != 0 && self.next.checked_add(PAGE)? <= self.stop {
                let frame = self.next;
                self.next += PAGE;
                return Some(frame);
            }
            if !self.more() {
                return None;
            }
        }
    }

    fn give(&mut self, _frame: u64) {}

    fn page(&self, frame: u64) -> *mut u64 {
        frame as usize as *mut u64
    }
}

fn index(va: u64, level: usize) -> usize {
    ((va >> (12 + 9 * (level as u64 - 1))) & 0x1FF) as usize
}

const fn align_up(v: u64, size: u64) -> u64 {
    v.saturating_add(size - 1) & !(size - 1)
}

/// Protection of an existing entry, so a split can repeat it below.
pub const fn prot_of(entry: u64, size: Size) -> Prot {
    Prot {
        write: entry & WRITABLE != 0,
        exec: entry & NX == 0,
        user: entry & USER != 0,
        global: entry & GLOBAL != 0,
        cache: cache_of(entry, size),
    }
}

// ---------------------------------------------------------------------------
// Sharing a table between cores: context ids, flushes, shootdowns
// ---------------------------------------------------------------------------

/// Bits 11:0 of CR3 hold the process context id when CR4.PCIDE is set.
pub const PCID_MASK: u64 = 0xFFF;
/// Bit 63 of the value written to CR3 asks for a load that keeps this context's
/// translations. Ignored with PCID off, so a context switch may set it always
/// and let a machine without PCID do the full flush it would have done anyway.
pub const CR3_NO_FLUSH: u64 = 1 << 63;

/// Build a CR3 value: a root frame, a context id, and whether loading it may
/// keep what is already cached for that context.
pub const fn cr3_for(root: u64, pcid: u16, no_flush: bool) -> u64 {
    root | ((pcid as u64) & PCID_MASK) | if no_flush { CR3_NO_FLUSH } else { 0 }
}

/// INVPCID operand types, Intel SDM volume 2A, INVPCID.
pub const INVPCID_ADDR: u64 = 0; // one linear address in one context
pub const INVPCID_PCID: u64 = 1; // every non-global translation in one context
pub const INVPCID_ALL: u64 = 2; // every non-global translation, all contexts
pub const INVPCID_GLOBAL: u64 = 3; // everything, global mappings included

/// The three instructions that drop translations. Off 64-bit Intel they do
/// nothing, so the decisions about which to use are testable on the host.
#[cfg(target_arch = "x86_64")]
pub mod tlb {
    /// Drop the translation of one address, which invalidates a 2 MiB or 1 GiB
    /// entry as happily as a 4 KiB one: it is the entry covering the address.
    ///
    /// # Safety
    /// The address is only read by the memory management unit.
    #[inline]
    pub unsafe fn invlpg(va: u64) {
        unsafe { core::arch::asm!("invlpg [{}]", in(reg) va, options(nostack, preserves_flags)) };
    }

    /// Full flush: reload the root. Writing the value already in CR3 flushes
    /// just the same, which is what makes this useful.
    ///
    /// # Safety
    /// Writes CR3, so the value must be a table this core may load. It also
    /// costs the core every translation it had, global ones included.
    #[inline]
    pub unsafe fn reload_cr3(cr3: u64) {
        unsafe { core::arch::asm!("mov cr3, {}", in(reg) cr3, options(nostack, preserves_flags)) };
    }

    /// Full flush of the table this core has loaded: CR3 read and written
    /// back. Never switches tables, whatever the caller was editing.
    ///
    /// # Safety
    /// Costs the core every non-global translation it had.
    #[inline]
    pub unsafe fn reload_current() {
        unsafe {
            core::arch::asm!("mov {t}, cr3", "mov cr3, {t}", t = out(reg) _, options(nostack, preserves_flags))
        };
    }

    /// Invalidate with a context id, which needs no interrupt and no reload.
    ///
    /// # Safety
    /// Needs CR4.PCIDE and CR4.PCE set and CPUID.(7:EBX)[10]. The operand is a
    /// linear address with the context id in its low 12 bits for INVPCID_ADDR,
    /// or a context id for INVPCID_PCID.
    #[inline]
    pub unsafe fn invpcid(kind: u64, operand: u64) {
        unsafe { core::arch::asm!("invpcid {}, [{}]", in(reg) kind, in(reg) &operand, options(preserves_flags)) };
    }
}

#[cfg(not(target_arch = "x86_64"))]
pub mod tlb {
    /// Nothing to flush off Intel.
    #[inline]
    pub unsafe fn invlpg(_va: u64) {}
    /// Nothing to flush off Intel.
    #[inline]
    pub unsafe fn reload_cr3(_cr3: u64) {}
    /// Nothing to flush off Intel.
    #[inline]
    pub unsafe fn invpcid(_kind: u64, _operand: u64) {}
    /// Nothing to flush off Intel.
    #[inline]
    pub unsafe fn reload_current() {}
}

/// The cheapest full flush of one context: `invpcid` of its id when PCID is in
/// use, which leaves the global mappings and the other contexts alone, and a CR3
/// reload otherwise - and the reload drops global entries too only while CR4.PGE
/// is clear, which is the state [`global_pages_enabled`] reports. With PGE on, a
/// caller that must lose globals wants [`flush_context_global`].
/// Flush one context and leave no global mapping behind either: `invpcid` of
/// the global kind, which is what a context switch has to use once CR4.PGE is
/// on, since neither a PCID flush nor a CR3 reload takes global entries then.
pub fn flush_context_global() {
    unsafe { tlb::invpcid(INVPCID_GLOBAL, 0) };
}

pub fn flush_context(cr3: u64) {
    let pcid = cr3 & PCID_MASK;
    if pcid != 0 {
        unsafe { tlb::invpcid(INVPCID_PCID, pcid) };
    } else {
        // Reload what this core has loaded, never `cr3` itself: without a
        // context id the TLB holds only the loaded context, so this drops
        // exactly what a flush of `cr3` must, and writing `cr3` would move
        // the core onto the table being edited (a half-built map while
        // build_kernel_map runs).
        unsafe { tlb::reload_current() };
    }
}

/// What one core should do about a range it did not walk entry by entry.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Flush {
    /// One `invlpg` per 4 KiB page from the start of the range.
    Pages(usize),
    /// [`flush_context`]: everything goes, and comes back on demand.
    Full,
}

/// Past this many entries, one `invlpg` each costs more than a full flush and
/// the walks that follow it. An `invlpg` on Gemini Lake retires in something like
/// 25 cycles, so 32 of them are near 800, against a few hundred for reloading
/// CR3 plus the entries the core then has to refill; under that a full flush
/// would throw away far more than the change is worth. The common cases never
/// get near it: one page out is one `invlpg`, and so is a whole 2 MiB page,
/// because either way one entry changed.
pub const FULL_FLUSH: usize = 32;

/// Choose the local flush for a byte range, counting whole pages.
pub const fn flush_plan(len: u64) -> Flush {
    let pages = len / PAGE + !len.is_multiple_of(PAGE) as u64;
    if pages > FULL_FLUSH as u64 {
        Flush::Full
    } else {
        Flush::Pages(pages as usize)
    }
}

/// How to tell the other cores that a mapping they may hold has changed. The
/// kernel side of this is the local APIC: send the interrupt, wait for the
/// acks, and only then reuse the frame the mapping referred to, because an old
/// translation on another core writes through the mapping whatever has since
/// been done to the entry.
pub trait Shootdown {
    /// Drop the translations of `start .. start + len` on the cores named by the
    /// bit mask, which never includes this one. A core may answer with a wider
    /// flush than the range asked for; [`flush_plan`] says when that is the
    /// cheaper answer, and a hook is free to use it or its own rule.
    fn flush(&self, cores: u64, start: u64, len: u64);
}

/// One core's TLB as this mapper can see and count it.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Tlb {
    /// The core running this code.
    pub core: u8,
    /// Bit mask of the cores that may hold a translation from this table: the
    /// address space's active-core mask, including this core.
    pub mask: u64,
    /// Single-entry flushes done here.
    pub invlpg: u64,
    /// Full flushes done here.
    pub full: u64,
    /// Ranges reported to the other cores.
    pub told: u64,
    /// Ranges that needed reporting and had no hook to report them with, which
    /// must stay zero: build the mapper with [`Mapper::shared`] whenever the
    /// mask holds a core other than this one.
    pub lost: u64,
}

/// The flushes and the freed tables remembered until an operation ends, so
/// that unmapping a long range costs one choice of local flush and one
/// shootdown rather than one interrupt per page, and no table goes back to the
/// allocator before every core holding it has been flushed.
#[derive(Clone, Copy)]
struct Deferred {
    va: [u64; FULL_FLUSH],
    n: usize,
    full: bool,
    lo: u64,
    hi: u64,
    freed: [u64; FULL_FLUSH],
    nf: usize,
}

impl Deferred {
    const EMPTY: Deferred = Deferred {
        va: [0; FULL_FLUSH],
        n: 0,
        full: false,
        lo: u64::MAX,
        hi: 0,
        freed: [0; FULL_FLUSH],
        nf: 0,
    };

    fn push(&mut self, va: u64, size: Size) {
        if self.n == FULL_FLUSH {
            self.full = true;
        } else {
            self.va[self.n] = va;
            self.n += 1;
        }
        let end = va.wrapping_add(size.bytes());
        if va < self.lo {
            self.lo = va;
        }
        if end > self.hi {
            self.hi = end;
        }
    }

    fn empty(&self) -> bool {
        self.n == 0 && !self.full && self.nf == 0
    }
}

/// The addresses a kernel map is allowed to occupy, for
/// [`Mapper::kernel_only`]. Two runs, because a kernel can live in the low
/// half (identity, as at boot), the negative half, or both, and the policy
/// has to say which it is checking instead of assuming the split at 1 << 47
/// that only holds once the identity mappings are gone.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct KernelWindow {
    /// First accepted address of the low run.
    pub low_first: u64,
    /// One past the last accepted address of the low run.
    pub low_last: u64,
    /// First accepted address of the high run.
    pub high_first: u64,
}

impl KernelWindow {
    /// Nothing in the low half is the kernel's: the rule for a kernel that
    /// has moved to the negative half and torn down its identity map.
    pub const fn high_only() -> Self {
        Self { low_first: 0, low_last: 0, high_first: NON_CANONICAL_FIRST }
    }

    /// Identity from zero to `top`, plus the negative half. `top` has to
    /// cover every device window and the top of RAM; the boot builder's
    /// caller knows both, the table cannot read them back.
    pub const fn identity(top: u64) -> Self {
        Self { low_first: 0, low_last: top, high_first: KERNEL_NEGATIVE_FIRST }
    }

    /// Whether one address is the kernel's.
    pub const fn holds(&self, va: u64) -> bool {
        (va >= self.low_first && va < self.low_last) || va >= self.high_first
    }
}

/// A mapping that breaks a rule the kernel wants to be true of itself.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Bad {
    /// Something is mapped outside the window the check was given, where a
    /// user address space lives or will live.
    UserHalf,
    /// A mapping is reachable from user mode.
    User,
    /// A mapping is both writable and executable.
    WriteExec,
    /// A table was found where a page has to be, or the reverse.
    Shape,
}

/// Where [`Mapper::broken_mapping`] gave up.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Fault {
    pub virt: u64,
    pub size: Size,
    pub entry: u64,
    pub why: Bad,
}

/// A 4-level page table tree rooted at one frame.
pub struct Mapper<'a, B: Backend> {
    be: &'a mut B,
    root: u64,
    gigabyte: bool,
    pcid: u16,
    tlb: Tlb,
    pending: Deferred,
    hook: Option<&'a mut dyn Shootdown>,
}

impl<'a, B: Backend> Mapper<'a, B> {
    /// `root` is a frame the caller owns. It is used as it stands, so zero it
    /// first with `zero_table` unless it is already clear.
    ///
    /// The table is taken to be live on this core alone, so a change to it never
    /// needs telling anyone else. For a table other cores are using, which is
    /// what the kernel map becomes once all four are up, build with
    /// [`Mapper::shared`] instead.
    pub fn new(be: &'a mut B, root: u64, gigabyte: bool) -> Self {
        Mapper {
            be,
            root,
            gigabyte,
            pcid: 0,
            tlb: Tlb { core: 0, mask: 1, ..Tlb::default() },
            pending: Deferred::EMPTY,
            hook: None,
        }
    }

    /// A table that the cores in `mask` may be translating from right now. Every
    /// change that can leave a stale translation is flushed on this core and
    /// then reported to the others through `hook`. `core` is the one running
    /// this code; its bit is set in the mask whatever the caller passed.
    pub fn shared(
        be: &'a mut B,
        root: u64,
        gigabyte: bool,
        core: u8,
        mask: u64,
        hook: &'a mut dyn Shootdown,
    ) -> Self {
        Mapper {
            be,
            root,
            gigabyte,
            pcid: 0,
            tlb: Tlb { core, mask: mask | (1u64 << (core & 63)), ..Tlb::default() },
            pending: Deferred::EMPTY,
            hook: Some(hook),
        }
    }

    /// The value to load into CR3, without the no-flush hint: loading it drops
    /// what the core had cached for this context.
    pub const fn cr3(&self) -> u64 {
        cr3_for(self.root, self.pcid, false)
    }

    /// The value to load on a context switch that may keep this context's
    /// translations, which is the whole point of having a context id.
    pub const fn cr3_keep(&self) -> u64 {
        cr3_for(self.root, self.pcid, true)
    }

    /// Use context id `pcid` in CR3. Nothing here requires it: at 0 the mapper
    /// just flushes the lot, as it always did.
    pub fn set_pcid(&mut self, pcid: u16) {
        self.pcid = pcid & (PCID_MASK as u16);
    }

    pub const fn pcid(&self) -> u16 {
        self.pcid
    }

    /// Which core this runs on, for the flushes and the shootdown mask. Its bit
    /// is added to the mask, since this core is by definition using the table.
    pub fn on_core(&mut self, core: u8) {
        self.tlb.core = core;
        self.tlb.mask |= 1u64 << (core & 63);
    }

    /// The cores that may hold translations from this table. Without a hook
    /// [`Mapper::new`] there is nobody to tell, so widening the mask there only
    /// makes [`Tlb::lost`] count.
    pub fn live_on(&mut self, mask: u64) {
        self.tlb.mask = mask | (1u64 << (self.tlb.core & 63));
    }

    /// What has been flushed and reported so far.
    pub fn tlb(&self) -> Tlb {
        self.tlb
    }

    pub const fn gigabyte_pages(&self) -> bool {
        self.gigabyte
    }

    /// The root frame, which the caller owns: `cr3` is this plus context id bits.
    pub const fn root(&self) -> u64 {
        self.root
    }

    /// The frames and the accessor the mapper was built with.
    pub fn backend(&self) -> &B {
        &*self.be
    }

    pub fn backend_mut(&mut self) -> &mut B {
        &mut *self.be
    }

    pub fn zero_table(&mut self, frame: u64) {
        for i in 0..ENTRIES {
            self.write(frame, i, 0);
        }
    }

    fn entry(&self, frame: u64, i: usize) -> *mut u64 {
        self.be.page(frame).wrapping_add(i)
    }

    /// One load of one entry. Acquire, because a walker that sees a present
    /// entry must also see the table it points at already written, which the
    /// release store that made it present orders.
    fn read(&self, frame: u64, i: usize) -> u64 {
        unsafe { &*self.entry(frame, i).cast::<AtomicU64>() }.load(Ordering::Acquire)
    }

    /// One store of one entry. The frame is 4096-byte aligned, so the entry is
    /// a whole aligned 64-bit word and no other entry can be affected by it,
    /// which is what lets a concurrent walker read the same word freely.
    fn write(&mut self, frame: u64, i: usize, v: u64) {
        unsafe { &mut *self.entry(frame, i).cast::<AtomicU64>() }.store(v, Ordering::Release);
    }

    /// Remember that an entry another core may have cached changed, to be
    /// flushed when this operation is over.
    fn note(&mut self, va: u64, size: Size) {
        self.pending.push(va, size);
    }

    /// Hold an emptied table until the flush and the shootdown are over: the
    /// walkers of other cores, and their TLBs, may still be inside it until
    /// then, and a frame handed back early comes back as somebody else's table.
    fn free_table(&mut self, frame: u64) {
        if self.pending.nf == FULL_FLUSH {
            self.tlb_sync();
        }
        self.pending.freed[self.pending.nf] = frame;
        self.pending.nf += 1;
    }

    /// Do the flushes remembered since the last call, hand back the tables that
    /// emptied, then tell the other cores about the whole range at once. Called
    /// by every public operation, so one `unmap` of 1000 pages is one
    /// shootdown, not 1000, and no freed frame is released before the hook of
    /// every core that could walk it has returned.
    fn tlb_sync(&mut self) {
        let d = self.pending;
        self.pending = Deferred::EMPTY;
        if d.empty() {
            return;
        }
        if d.full {
            flush_context(self.cr3());
            self.tlb.full += 1;
        } else {
            for v in &d.va[..d.n] {
                unsafe { tlb::invlpg(*v) };
            }
            self.tlb.invlpg += d.n as u64;
        }
        for f in &d.freed[..d.nf] {
            self.be.give(*f);
        }
        let others = self.tlb.mask & !(1u64 << (self.tlb.core & 63));
        if others == 0 {
            return;
        }
        if d.n == 0 && !d.full {
            return; // emptied tables only, and no translation ever saw them
        }
        match self.hook.as_deref_mut() {
            Some(h) => {
                h.flush(others, d.lo, d.hi - d.lo);
                self.tlb.told += 1;
            }
            None => self.tlb.lost += 1,
        }
    }

    pub fn map_4k(&mut self, va: u64, pa: u64, prot: Prot) -> Result<()> {
        self.map(va, pa, Size::K4, prot)
    }

    pub fn map_2m(&mut self, va: u64, pa: u64, prot: Prot) -> Result<()> {
        self.map(va, pa, Size::M2, prot)
    }

    pub fn map_1g(&mut self, va: u64, pa: u64, prot: Prot) -> Result<()> {
        self.map(va, pa, Size::G1, prot)
    }

    /// Map one page. A larger page in the way is split first, so this can narrow
    /// part of a bigger mapping; anything already mapped exactly where the new
    /// page goes is an error. Both the split and the replacement are shootdowns.
    pub fn map(&mut self, va: u64, pa: u64, size: Size, prot: Prot) -> Result<()> {
        let r = self.map_at(va, pa, size, prot);
        self.tlb_sync();
        r
    }

    fn map_at(&mut self, va: u64, pa: u64, size: Size, prot: Prot) -> Result<()> {
        if size == Size::G1 && !self.gigabyte {
            return Err(Error::NotSupported);
        }
        let bytes = size.bytes();
        if va & (bytes - 1) != 0 || pa & (bytes - 1) != 0 {
            return Err(Error::Misaligned);
        }
        let end = va.checked_add(bytes).ok_or(Error::OutOfRange)?;
        if !canonical_range(va, end) {
            return Err(Error::OutOfRange);
        }
        let (frame, i, split) = self.descend(va, size.level(), prot.path())?;
        if !split && self.read(frame, i) & PRESENT != 0 {
            return Err(Error::Mapped);
        }
        if split {
            // The slot holds a copy of a mapping a TLB may still hold in the
            // bigger form, so this entry is a change and not a first mapping.
            self.note(va, size);
        }
        self.write(frame, i, prot.entry(size) | (pa & size.frame_mask()));
        Ok(())
    }

    /// Reach the slot for `va` at `level`, building the tables above it and
    /// splitting any large page in the way so a smaller mapping fits inside it.
    /// The flag says whether a split made the slot, in which case what is in it
    /// is only a copy of a bigger mapping and the caller may replace it.
    fn descend(&mut self, va: u64, level: usize, path: u64) -> Result<(u64, usize, bool)> {
        let mut frame = self.root;
        let mut here = 4usize;
        let mut split = false;
        while here > level {
            let i = index(va, here);
            let e = self.read(frame, i);
            if e & PRESENT == 0 {
                let f = self.be.take().ok_or(Error::NoFrames)?;
                self.zero_table(f);
                self.write(frame, i, f | path);
                frame = f;
            } else if e & LARGE != 0 {
                if here == 4 {
                    return Err(Error::Mapped); // an entry in the root is never a page
                }
                split = true;
                frame = self.split_entry(frame, i, Size::from_level(here), va & !(Size::span(here) - 1))?;
            } else {
                frame = e & FRAME;
            }
            here -= 1;
        }
        Ok((frame, index(va, level), split))
    }

    /// Break the mapping covering `va` down to `want`. Already the size asked
    /// for or smaller is not an error; nothing covering the address is.
    pub fn split(&mut self, va: u64, want: Size) -> Result<()> {
        let r = self.split_to(va, want);
        self.tlb_sync();
        r
    }

    /// `split` without the flush, so a range operation can batch its split in
    /// with the rest of its changes instead of flushing mid-way.
    fn split_to(&mut self, va: u64, want: Size) -> Result<()> {
        let here = match self.translate(va) {
            Some(m) => m,
            None => return Err(Error::Mapped),
        };
        if want >= here.size {
            return Ok(());
        }
        self.descend(va, want.level(), prot_of(here.entry, here.size).path()).map(|_| ())
    }

    /// Map [va, va + len) onto pa over whatever is already there, without
    /// disturbing the neighbours: a bigger page covering the range is split and
    /// the pages it leaves behind keep their mapping.
    pub fn replace_range(&mut self, va: u64, pa: u64, len: u64, prot: Prot, cap: Size) -> Result<()> {
        let r = self.range(va, pa, len, prot, cap, true);
        self.tlb_sync();
        r
    }

    /// Write zero over one entry that is there, which is a change every core
    /// holding the table has to be told about.
    fn clear(&mut self, va: u64, size: Size) -> Result<()> {
        let (frame, i, _) = self.descend(va, size.level(), Prot::RAM.path())?;
        if self.read(frame, i) != 0 {
            self.note(va, size);
            self.write(frame, i, 0);
        }
        Ok(())
    }

    /// Change the rights of an existing 4 KiB mapping: mprotect, read-protecting
    /// a page for copy-on-write, marking one gone for the swap device. A large
    /// mapping covering it is split first. Every core that may hold the old
    /// rights is told, because a stale writable entry is a page a core can still
    /// write through after the kernel said it may not.
    pub fn protect(&mut self, va: u64, prot: Prot) -> Result<()> {
        let page = va & !(PAGE - 1);
        let here = match self.translate(page) {
            Some(m) => m,
            None => return Err(Error::Mapped),
        };
        let pa = here.phys(page) & !(PAGE - 1);
        let r = self.range(page, pa, PAGE, prot, Size::K4, true);
        self.tlb_sync();
        r
    }

    /// Split the large page in entry `i` of a table, mapping the same memory
    /// with the same rights, and return the new table. `base` is the address the
    /// big page starts at, which is what has to leave every TLB holding it: the
    /// copies say the same thing, but a later narrowing of one of them would be
    /// shadowed by the big entry still cached above it.
    fn split_entry(&mut self, table: u64, i: usize, big: Size, base: u64) -> Result<u64> {
        let small = Size::from_level(big.level() - 1);
        let e = self.read(table, i);
        let pa = e & big.frame_mask();
        let prot = prot_of(e, big);
        let frame = match self.be.take() {
            Some(f) => f,
            None => return Err(Error::NoFrames),
        };
        self.zero_table(frame);
        for k in 0..ENTRIES {
            let phys = pa + k as u64 * small.bytes();
            self.write(frame, k, prot.entry(small) | (phys & small.frame_mask()));
        }
        self.note(base, big);
        self.write(table, i, frame | prot.path());
        Ok(frame)
    }

    /// Map [va, va + len) onto pa, using the largest pages that fit.
    pub fn map_range(&mut self, va: u64, pa: u64, len: u64, prot: Prot) -> Result<()> {
        let r = self.range(va, pa, len, prot, Size::G1, false);
        self.tlb_sync();
        r
    }

    /// As `map_range`, but never with pages bigger than `cap`.
    pub fn map_range_max(&mut self, va: u64, pa: u64, len: u64, prot: Prot, cap: Size) -> Result<()> {
        let r = self.range(va, pa, len, prot, cap, false);
        self.tlb_sync();
        r
    }

    /// The work behind `map_range` and `replace_range`. With `replace` set, what
    /// is already mapped in the way gives way to the new mapping; without it, an
    /// address that is already mapped is an error.
    fn range(&mut self, va: u64, pa: u64, len: u64, prot: Prot, cap: Size, replace: bool) -> Result<()> {
        if len == 0 {
            return Ok(());
        }
        if !va.is_multiple_of(PAGE) || !pa.is_multiple_of(PAGE) {
            return Err(Error::Misaligned);
        }
        let end = match va.checked_add(len) {
            // A range that crosses into the hole would map the part below it
            // and then stop, so the whole call is refused rather than half
            // done. Every page size divides the hole's base, so a range can
            // end at it cleanly but cannot straddle it.
            Some(e) if canonical_range(va, e) => e,
            _ => return Err(Error::OutOfRange),
        };
        let mut at = va;
        let mut phys = pa;
        while at < end {
            let size = self.largest(at, phys, end - at, cap);
            if replace {
                match self.translate(at) {
                    None => {}
                    Some(h) if h.size > size => {
                        self.split_to(at, size)?;
                        self.clear(at, size)?;
                    }
                    Some(h) if h.size == size => self.clear(at, size)?,
                    Some(_) => self.unmap_range(at, size.bytes())?,
                }
            }
            self.map_at(at, phys, size, prot)?;
            at += size.bytes();
            phys += size.bytes();
        }
        Ok(())
    }

    /// Largest page that is aligned at both ends and fits in what is left.
    fn largest(&self, va: u64, pa: u64, room: u64, cap: Size) -> Size {
        for size in [Size::G1, Size::M2, Size::K4] {
            if size > cap || (size == Size::G1 && !self.gigabyte) {
                continue;
            }
            let bytes = size.bytes();
            if room >= bytes && va & (bytes - 1) == 0 && pa & (bytes - 1) == 0 {
                return size;
            }
        }
        Size::K4
    }

    /// Identity map a section with its own rights, taking over from whatever is
    /// mapped there now and leaving the rest of any big page alone. Rounded out
    /// to whole pages; an empty range is ignored.
    pub fn remap_section(&mut self, range: (u64, u64), prot: Prot) -> Result<()> {
        let (start, end) = (align_up(range.0.max(PAGE), PAGE), align_up(range.1, PAGE));
        if start >= end {
            return Ok(());
        }
        self.replace_range(start, start, end - start, prot, Size::M2)
    }

    /// Clear every mapping in [va, va + len), rounded out to whole 4 KiB pages.
    /// Tables that become empty are freed once this core is flushed and the
    /// others told; the memory the mappings pointed at is not, because it
    /// belongs to whoever allocated it. Clearing an address that is not mapped
    /// does nothing, and costs no flush.
    pub fn unmap(&mut self, va: u64, len: u64) -> Result<()> {
        let r = self.unmap_range(va, len);
        self.tlb_sync();
        r
    }

    fn unmap_range(&mut self, va: u64, len: u64) -> Result<()> {
        if len == 0 {
            return Ok(());
        }
        let end = match va.checked_add(len) {
            Some(e) => align_up(e, PAGE),
            None => return Err(Error::OutOfRange),
        };
        if !canonical_range(va, end) {
            return Err(Error::OutOfRange);
        }
        let mut at = va & !(PAGE - 1);
        while at < end {
            at = self.unmap_at(self.root, 4, at)?;
        }
        Ok(())
    }

    /// Clear the one thing the address lands on, note it for the flush, and
    /// return the address of the next slot after the one covering `va`: the end
    /// of the span this address falls in, never the span size, so the walk
    /// always moves forward and an empty span skips whole.
    fn unmap_at(&mut self, frame: u64, level: usize, va: u64) -> Result<u64> {
        let i = index(va, level);
        let e = self.read(frame, i);
        let span = Size::span(level);
        let base = va & !(span - 1);
        if e & PRESENT == 0 {
            return Ok(base + span);
        }
        if level == 1 || e & LARGE != 0 {
            self.write(frame, i, 0);
            self.note(base, Size::from_level(level));
            return Ok(base + span);
        }
        let child = e & FRAME;
        let next = self.unmap_at(child, level - 1, va)?;
        if self.empty(child) {
            // The parent now points at a table of zeros, or at nothing. Either
            // way a walker finds no mapping there, so the entry needs no flush:
            // it was the leaf that held the translation, and that one is noted.
            self.write(frame, i, 0);
            self.free_table(child);
            return Ok(base + span);
        }
        Ok(next)
    }

    fn empty(&self, frame: u64) -> bool {
        (0..ENTRIES).all(|i| self.read(frame, i) == 0)
    }

    /// Where a virtual address lands, or None when nothing covers it.
    pub fn translate(&self, va: u64) -> Option<Map> {
        if !canonical(va) {
            return None;
        }
        let mut frame = self.root;
        for level in [4usize, 3, 2, 1] {
            let e = self.read(frame, index(va, level));
            if e & PRESENT == 0 || (level == 4 && e & LARGE != 0) {
                return None;
            }
            let size = Size::from_level(level);
            if level == 1 || e & LARGE != 0 {
                return Some(Map { virt: va & !(size.bytes() - 1), frame: e & size.frame_mask(), size, entry: e });
            }
            frame = e & FRAME;
        }
        None
    }

    /// Call back for every mapping in the tree, lowest address first.
    pub fn walk(&self, f: &mut impl FnMut(&Map)) {
        self.walk_at(self.root, 4, 0, f);
    }

    fn walk_at(&self, frame: u64, level: usize, base: u64, f: &mut impl FnMut(&Map)) {
        for i in 0..ENTRIES {
            let e = self.read(frame, i);
            if e & PRESENT == 0 || (level == 4 && e & LARGE != 0) {
                continue;
            }
            let va = slot_base(level, i, base);
            let size = Size::from_level(level);
            let leaf = level < 4 && (level == 1 || e & LARGE != 0);
            if leaf {
                f(&Map { virt: va, frame: e & size.frame_mask(), size, entry: e });
            } else {
                self.walk_at(e & FRAME, level - 1, va, f);
            }
        }
    }

    /// A fresh root for a user address space that shares the kernel half with
    /// `source`: its entries [`KERNEL_FIRST`]..512 are copied over, the user half
    /// below them is empty, and the caller owns the result. No flush is needed,
    /// because no core has loaded the new table yet; the caller does need its own
    /// lock for it, and must not copy a source whose kernel half is still being
    /// built. The two tables then share every table below the copied entries, so
    /// a change to the kernel half is a change to both and needs the shootdown of
    /// every core running either - which is why the kernel half stays read-only
    /// after boot.
    pub fn share_kernel_from(&mut self, source: u64) -> Result<u64> {
        let root = match self.be.take() {
            Some(r) => r,
            None => return Err(Error::NoFrames),
        };
        self.zero_table(root);
        for i in KERNEL_FIRST..ENTRIES {
            let e = self.read(source, i);
            if e != 0 {
                self.write(root, i, e);
            }
        }
        Ok(root)
    }

    /// The first mapping in the tree that breaks a rule the kernel wants to be
    /// true of its own map: nothing in the user half, nothing a user mode access
    /// can reach, nothing both writable and executable, and no table where a page
    /// has to be. Meant for boot, before the table is loaded, on the theory that
    /// finding out by fault is worse than finding out here. Reads only, so it can
    /// run while another core is walking the same table.
    pub fn broken_mapping(&self) -> Option<Fault> {
        self.broken_mapping_in(KernelWindow::high_only())
    }

    /// The same walk against a window the kernel actually claims. The boot
    /// map is an identity map, so the plain [`broken_mapping`] rule - nothing
    /// below 1 << 47 - rejects it outright, and the check that is meant to
    /// run at the end of boot has to know which addresses are the kernel's.
    pub fn broken_mapping_in(&self, window: KernelWindow) -> Option<Fault> {
        self.first_bad(self.root, 4, 0, window)
    }

    fn first_bad(&self, frame: u64, level: usize, base: u64, window: KernelWindow) -> Option<Fault> {
        for i in 0..ENTRIES {
            let e = self.read(frame, i);
            if e & PRESENT == 0 {
                continue;
            }
            // Through slot_base, not base + i * span: a kernel-half entry has
            // to be reported at the address that reaches it, or the fault the
            // walk prints is not the fault the MMU would take (D42).
            let va = slot_base(level, i, base);
            let size = Size::from_level(level);
            let table = e & LARGE == 0;
            if level == 4 && !table {
                return Some(Fault { virt: va, size, entry: e, why: Bad::Shape });
            }
            if level > 1 && table {
                if let Some(f) = self.first_bad(e & FRAME, level - 1, va, window) {
                    return Some(f);
                }
                continue;
            }
            let why = if !window.holds(va) {
                Bad::UserHalf
            } else if e & USER != 0 {
                Bad::User
            } else if e & WRITABLE != 0 && e & NX == 0 {
                Bad::WriteExec
            } else {
                continue;
            };
            return Some(Fault { virt: va, size, entry: e, why });
        }
        None
    }

    /// Refuse a table that [`Mapper::broken_mapping`] finds unfit. Call it on
    /// the kernel map at the end of boot, before the other cores are started,
    /// with the window that map is built in: `KernelWindow::identity` for the
    /// boot map, [`KernelWindow::high_only`] once the kernel moves into the
    /// negative half and the low identity mappings go away.
    pub fn kernel_only(&self, window: KernelWindow) -> Result<()> {
        if self.broken_mapping_in(window).is_some() {
            Err(Error::Policy)
        } else {
            Ok(())
        }
    }
}

/// What the kernel needs to say about itself and its devices, in virtual
/// addresses, which are the physical ones because everything is identity mapped.
pub struct KernelMap<'a> {
    /// RAM as the UEFI map reported it: write-back, writable, never executable.
    pub ram: &'a [(u64, u64)],
    /// Kernel code: read-only, executable.
    pub text: (u64, u64),
    /// Read-only data: no exec.
    pub rodata: (u64, u64),
    /// Data and bss, boot stacks included: writable, no exec.
    pub data: (u64, u64),
    /// Frame buffer, write combining, or None.
    pub fb: Option<(u64, u64)>,
    /// Device ranges: local APIC, I/O APIC, HPET, PCI config space, PCI BARs.
    pub devices: &'a [(u64, u64)],
    /// Ranges inside the mapped regions that must end up UNMAPPED: the
    /// guard pages below kernel stacks. A covering 2 MiB page is split
    /// and the range's 4 KiB entries are cleared, so touching a guard is
    /// a #PF like any absent page.
    pub holes: &'a [(u64, u64)],
    /// 1 GiB pages, when CPUID says the processor has them.
    pub gigabyte: bool,
}

/// Build the identity map the kernel starts in. RAM is mapped with 2 MiB pages
/// wherever one lies wholly inside a range, so a device window or a kernel
/// section can take over the pages it needs. The first page is left unmapped, so
/// a null pointer faults. Returns the value for CR3.
pub fn build_kernel_map<B: Backend>(be: &mut B, p: &KernelMap) -> Result<u64> {
    let root = match be.take() {
        Some(r) => r,
        None => return Err(Error::NoFrames),
    };
    let mut m = Mapper::new(be, root, p.gigabyte);
    m.zero_table(root);
    for &(start, end) in p.ram {
        let (start, end) = (align_up(start.max(PAGE), PAGE), align_up(end, PAGE));
        if start < end {
            m.map_range_max(start, start, end - start, Prot::RAM, Size::M2)?;
        }
    }
    for (range, prot) in [
        (p.text, Prot::TEXT),
        (p.rodata, Prot::RODATA),
        (p.data, Prot::DATA),
        (p.fb.unwrap_or((0, 0)), Prot::FRAMEBUFFER),
    ] {
        m.remap_section(range, prot)?;
    }
    for &device in p.devices {
        m.remap_section(device, Prot::DEVICE)?;
    }
    for &(start, end) in p.holes {
        let mut va = align_up(start, PAGE);
        while va < end {
            m.split(va, Size::K4)?;
            m.unmap(va, PAGE)?;
            va += PAGE;
        }
    }
    m.unmap(0, PAGE)?;
    Ok(m.cr3())
}

/// A frame source for live map changes: intermediate tables for a window
/// being mapped now come from the kernel heap, not the boot slab. The heap
/// hands out 4 KiB chunks at 4 KiB alignment for `Layout(4096, 4096)`, and
/// the identity map makes every chunk its own physical address.
struct HeapBackend;

impl Backend for HeapBackend {
    fn take(&mut self) -> Option<u64> {
        let l = core::alloc::Layout::from_size_align(PAGE as usize, PAGE as usize).ok()?;
        let p = unsafe { alloc::alloc::alloc(l) };
        (!p.is_null()).then(|| p as u64)
    }
    fn give(&mut self, frame: u64) {
        if let Ok(l) = core::alloc::Layout::from_size_align(PAGE as usize, PAGE as usize) {
            unsafe { alloc::alloc::dealloc(frame as *mut u8, l) };
        }
    }
    fn page(&self, frame: u64) -> *mut u64 {
        frame as *mut u64
    }
}

/// Map one device window into the kernel's own page table, on the core
/// that calls it: uncached, never executable, supervisor-only, identity
/// (`pa == va`, which is how every BAR in the plan is placed). It refuses
/// to change a mapping that is already there: a range whose pages all
/// answer to the walk comes back Ok having touched nothing, and only
/// absent pages are written. Table frames come from the heap, so this is
/// callable once `crate::heap` is up, from any core, any time; each page
/// written flushes this core's own translation as it goes.
///
/// Cost per 4 KiB page: one heap frame only when a new intermediate table
/// is born, otherwise three stores and an `invlpg`. A 64 KiB BAR with a
/// fresh 2 MiB slot: one frame, sixteen maps.
pub fn map_device(va: u64, pa: u64, len: u64) -> Result<()> {
    let root = super::entry::KERNEL_CR3.load(Ordering::Acquire);
    if root == 0 {
        return Err(Error::NoFrames);
    }
    if va & (PAGE - 1) != 0 || pa & (PAGE - 1) != 0 || len == 0 || len > !0u64 - PAGE {
        return Err(Error::Mapped);
    }
    let mut be = HeapBackend;
    let mut m = Mapper::new(&mut be, root, false);
    let mut at = 0u64;
    while at < len {
        let page = va + at;
        if m.translate(page).is_none() {
            m.map_4k(page, pa + at, Prot::DEVICE)?;
        }
        at += PAGE;
    }
    Ok(())
}
