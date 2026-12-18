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

/// Where a shared task directory may be hung from the root, and where.
///
/// The shared memory layer hands the arch one directory page whose slots are
/// numbered from the bottom of the app window (`task.rs::index` computes slot
/// `(va - USER_BASE) / 1 GiB`), so the arch may only place that page where
/// the processor's own index for the level below the root *is* the shared
/// slot number. Index `k` of that level covers `base + k * gib`, and one root
/// entry spans `ENTRIES * gib`, so the two agree exactly when `base` is a
/// whole number of root entries and the window does not cross one. On arm64
/// the level below the root spans the whole address space, so any 1 GiB base
/// qualifies; on x86-64 one root entry covers 512 GiB, so a window based at
/// 2^38 starts half-way into root slot 0 and every slot number is off by 256
/// — the walk reads directory entry 256 where the writer wrote entry 0, an
/// app page faults forever on a mapping that is plainly there. This is the
/// rule that keeps the two halves of the port honest; `None` means the base
/// cannot be used at this level and the caller must move it, not translate
/// addresses on every fault.
pub const fn dir_slot(base: u64, gib: u64, slots: usize) -> Option<usize> {
    let span = (ENTRIES as u64) * gib;
    if gib == 0 || span == 0 || slots == 0 || slots > ENTRIES {
        return None;
    }
    let (end, over) = base.overflowing_add((slots as u64) * gib);
    if over || !base.is_multiple_of(span) || !canonical_range(base, end) {
        return None;
    }
    Some((base / span) as usize)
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
///
/// # Safety
///
/// Nothing, in this build: the real one writes a model-specific register, which is
/// why the real one is unsafe and takes the caller's word that paging is ours.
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
    /// The change would have changed the kernel half after programs had already
    /// cloned it: adding a root entry, or taking an entry out. See
    /// [`ctx::kernel_half_is_closed`] and [`Mapper::unmap`].
    Closed,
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
/// translations: Intel SDM volume 3A, 4.10.4.1, with the CR3 format table making
/// every bit above the physical-address width reserved. Reserved means what it
/// says - with CR4.PCIDE clear, a `MOV to CR3` carrying bit 63 is a general
/// protection fault, not a hint an old core overlooks, so nothing sets this
/// from a switch on its own. It is set in exactly two places,
/// both in `ctx::switch`, both behind the row's tagged byte, which
/// `mmu::boot_contexts` only ever raises when CPUID.01H:ECX[17] and the live CR4
/// bit agree: the kernel context, which is never cold, and a hit whose token and
/// root still match the page. Every other load - cold, stale, a shootdown, a step off - goes
/// with the bit clear, which is what lets an id be reused for another root.
pub const CR3_NO_FLUSH: u64 = 1 << 63;

/// Build a CR3 value: a root frame, a context id, and whether loading it may
/// keep what is already cached for that context.
pub const fn cr3_for(root: u64, pcid: u16, no_flush: bool) -> u64 {
    // Asking to keep the translations of no context is asking for whatever PCID 0
    // holds, which on a tagged core is not this program's. Ids start at
    // PCID_FIRST and the kernel uses PCID_KERNEL, so a legal hint always
    // names one of them; caught by the suite, free on the machine (the board
    // profile builds without debug assertions).
    debug_assert!(pcid != 0 || !no_flush, "bit 63 with no context id keeps somebody else's translations");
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
    use core::sync::atomic::{AtomicU64, Ordering};

    /// Nothing to flush off Intel, but the *decision* about which flush to do is
    /// the part under test, so the host build writes down what it was asked
    /// instead of doing it. Zero cost on the target, where the real functions
    /// below are the same three signatures.
    pub static LAST_CR3: AtomicU64 = AtomicU64::new(0);
    pub static RELOADS: AtomicU64 = AtomicU64::new(0);
    pub static INVLPGS: AtomicU64 = AtomicU64::new(0);
    /// `invpcid` calls and the last operand type, so the suite can assert that a
    /// machine whose config says the instruction is absent never ran it: a `#UD` is
    /// not a thing a test can catch, and a Goldmont part with PCID and no INVPCID is
    /// the real machine this port boots.
    pub static INVPCIDS: AtomicU64 = AtomicU64::new(0);
    pub static INVPCID_KIND: AtomicU64 = AtomicU64::new(0);
    /// What [`reload_cr3`] records for "reload the table this core already
    /// has", which is not a value the caller could ever have passed.
    pub const RELOADED_CURRENT: u64 = !0;

    /// Host stand-in for the TLB flush of one page: counted, and nothing else,
    /// because the suite has no translations to lose.
    ///
    /// # Safety
    ///
    /// None in this build. The real one is unsafe because it touches the TLB of the
    /// calling core, which is only correct for an address the caller is unmapping.
    #[inline]
    pub unsafe fn invlpg(_va: u64) {
        INVLPGS.fetch_add(1, Ordering::Relaxed);
    }

    /// Host stand-in for loading a CR3: remembers the value and counts the write,
    /// which is what the suite asserts.
    ///
    /// # Safety
    ///
    /// None in this build. The real one loads a page table, so the caller owes it a
    /// frame that is a root table, mapped, and not about to be freed.
    #[inline]
    pub unsafe fn reload_cr3(cr3: u64) {
        LAST_CR3.store(cr3, Ordering::Relaxed);
        RELOADS.fetch_add(1, Ordering::Relaxed);
    }

    /// Host stand-in for the address-space flush, which this build cannot do and
    /// the suite does not need.
    ///
    /// # Safety
    ///
    /// None in this build. The real one takes an operand the processor decodes as a
    /// linear address and a context id, and a wrong pair can bring the machine down.
    #[inline]
    pub unsafe fn invpcid(kind: u64, _operand: u64) {
        INVPCID_KIND.store(kind, Ordering::Relaxed);
        INVPCIDS.fetch_add(1, Ordering::Relaxed);
    }

    /// Host stand-in for re-loading the CR3 the core is already running, to drop
    /// translations without changing tables.
    ///
    /// # Safety
    ///
    /// None in this build. The real one is unsafe because it flushes the whole
    /// context it is running in, including the mapping the next instruction fetch
    /// needs if the caller has taken that away already.
    #[inline]
    pub unsafe fn reload_current() {
        LAST_CR3.store(RELOADED_CURRENT, Ordering::Relaxed);
        RELOADS.fetch_add(1, Ordering::Relaxed);
    }
}

/// Flush one context and leave no global mapping behind either: `invpcid` of
/// the global kind, which is what a context switch has to use once CR4.PGE is
/// on, since neither a PCID flush nor a CR3 reload takes global entries then.
/// There is no fallback that does this job - a global flush without the instruction
/// means turning PGE off - so the caller owes the config's answer, and nothing in
/// the kernel calls it today.
pub fn flush_context_global() {
    debug_assert!(ctx::invpcid_allowed(), "dropping global mappings needs invpcid, and this machine said it has none");
    unsafe { tlb::invpcid(INVPCID_GLOBAL, 0) };
}

/// The cheapest full flush of one context: `invpcid` of its id when PCID is in
/// use, which leaves the global mappings and the other contexts alone, and a CR3
/// reload otherwise - and the reload drops global entries too only while CR4.PGE
/// is clear, which is the state [`global_pages_enabled`] reports. With PGE on, a
/// caller that must lose globals wants [`flush_context_global`].
pub fn flush_context(cr3: u64) {
    let pcid = cr3 & PCID_MASK;
    if pcid != 0 && ctx::invpcid_allowed() {
        unsafe { tlb::invpcid(INVPCID_PCID, pcid) };
    } else {
        // Reload what this core has loaded, never `cr3` itself: without a
        // context id the TLB holds only the loaded context, so this drops
        // exactly what a flush of `cr3` must, and writing `cr3` would move
        // the core onto the table being edited (a half-built map while
        // build_kernel_map runs). This is also the arm taken where the config
        // withholds `invpcid`, and there the write is the only flush there is: it
        // drops the loaded context's non-global entries and every paging-structure
        // cache, which is more than an id-named flush would have done and never
        // less than the caller asked for.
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
    /// Whether this is the table every core runs, whose kernel half programs
    /// have already copied: see [`Mapper::boot_root`].
    guard_half: bool,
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
    /// Name the table every core runs, so a change to it is checked against the
    /// programs that already copied it: see [`ctx::kernel_half_is_closed`] and
    /// [`Mapper::live_kernel_root`].
    pub const fn boot_root(mut self) -> Self {
        self.guard_half = true;
        self
    }

    pub fn new(be: &'a mut B, root: u64, gigabyte: bool) -> Self {
        Mapper {
            be,
            root,
            gigabyte,
            guard_half: false,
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
            guard_half: false,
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

    /// Make the top-level entry `i` name a page-directory-pointer table, without
    /// mapping anything. Returns true when it had to create one.
    ///
    /// This is the pre-population primitive. Every program's root is a copy of
    /// this table's top level, so a root entry that appears later is a kernel
    /// mapping the clones never see, and [`Mapper::descend`] refuses to make one
    /// after the first clone. A driver that maps a BAR the boot table had no slot
    /// for therefore has to find its slot already there, and the boot code that
    /// knows what the firmware assigned calls this for those slots while nothing
    /// has cloned yet. Once a clone exists this refuses, so it cannot be used to
    /// slip past that rule: it is the same write, seen from the side that is safe.
    pub fn ensure_root_table(&mut self, i: usize, prot: Prot) -> Result<bool> {
        if i >= ENTRIES {
            return Err(Error::OutOfRange);
        }
        let e = self.read(self.root, i);
        if e & PRESENT != 0 {
            if e & LARGE != 0 {
                // A 1 GiB page in the root: there is no table to add, and a later
                // 4 KiB map inside it is refused by `descend` anyway.
                return Err(Error::Mapped);
            }
            return Ok(false);
        }
        if self.guard_half && ctx::kernel_half_is_closed() {
            return Err(Error::Closed);
        }
        let f = self.be.take().ok_or(Error::NoFrames)?;
        self.zero_table(f);
        self.write(self.root, i, f | prot.path());
        Ok(true)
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
                if self.guard_half && here == 4 && ctx::kernel_half_is_closed() {
                    // Every live root copied this table's top level once, and
                    // this kernel is low-half: slot 0 is the image, the heap and
                    // the RAM, slot 1 the BARs at 0xC0_0000_0000, and 256.. the
                    // negative mappings. So a new *root* entry - any slot - is a
                    // kernel mapping that exists for the boot table and for no
                    // program, and it shows up later as a fault loop in whatever
                    // touches it. Growth inside a slot that is already there is
                    // still allowed, because those tables are shared and every
                    // clone sees the new leaf: that is what `map_device` extending
                    // a window and a trampoline split do. If the kernel ever has
                    // to claim a whole new slot at runtime, the answer is to
                    // pre-populate it at boot, before any program can clone, not
                    // to weaken this. The error is the whole answer, and the only
                    // builds that reach here on purpose are the host suite's, which
                    // assert on it, so nothing shouts over them in a debug build.
                    return Err(Error::Closed);
                }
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
        if self.guard_half {
            // A boot-root mapper does not clear top-level entries at all, clone
            // or no clone. Every root that has ever run holds a copy of this
            // table's top level, so clearing slot 0 (image, heap, RAM), slot 1
            // (the BARs) or a negative slot would leave those clones pointing at
            // a table frame the allocator is free to hand out as a data page -
            // and data a program can write is a page table to a walker. The one
            // slot a program owns, the window's, is not the kernel's to clear
            // either: the engine writes it in each clone and refuses to build
            // one if the boot table has anything in it.
            //
            // Refusing on a closed-half check instead would make the rule
            // depend on whether any program has run yet, which is a rule that
            // gets discovered at the worst possible moment; and this kernel adds
            // to the kernel half and never subtracts from it. Whoever writes an
            // `iounmap` needs the shootdown that makes removal safe first, plus
            // a way to retire or rebuild every program's clone with it.
            return Err(Error::Closed);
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
    ] {
        m.remap_section(range, prot)?;
    }
    for &device in p.devices {
        m.remap_section(device, Prot::DEVICE)?;
    }
    // After the devices, not before: firmware may report the graphics window as
    // memory-mapped I/O, and the later mapping wins. Uncached, every pixel is a
    // bus write of its own (about 43 ns on the 5070, 89 ms for a full screen).
    m.remap_section(p.fb.unwrap_or((0, 0)), Prot::FRAMEBUFFER)?;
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
        (!p.is_null()).then_some(p as u64)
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
/// Give every top-level slot that a physical address can name its page-directory-
/// pointer table, while nothing has cloned the kernel half yet. Returns
/// `(already there, created, refused)`; each creation costs one 4 KiB frame and
/// nothing else, and slots beyond the cap are reported as refused.
///
/// Why: every program's root is a copy of the boot table's top level, so a root
/// entry that appears later exists for the kernel and for no program - and once
/// that is a rule, `descend` has to enforce it, which means a driver mapping a
/// BAR in a slot the firmware left empty meets [`Error::Closed`] after the first
/// program has run. `map_device` of the audio controller's registers in
/// `finish()` is exactly that case, and it is after ready, and after a shell.
/// Claiming the slots here costs a few dozen frames once, on core 0, on the way
/// to ready, and buys the rule its exception-free answer.
///
/// The cap is 128 slots (2^46, which is as far as this kernel's identity map and
/// its comments say physical addresses reach). Above that a driver gets the
/// `Closed` answer and somebody reads this comment instead of a frozen desktop.
pub fn prepopulate_kernel_pdpts() -> (usize, usize, usize) {
    prepopulate_with(&mut HeapBackend)
}

/// The same, with the caller's frame source. The boot code's is the heap, because
/// it runs after the heap is the heap; the suite's is its own table allocator, so
/// the counting and the refusal can be checked without a machine under them.
pub fn prepopulate_with<B: Backend>(be: &mut B) -> (usize, usize, usize) {
    let root = super::entry::KERNEL_CR3.load(Ordering::Acquire) & FRAME;
    if root == 0 {
        return (0, 0, 0);
    }
    // CPUID.8000_0008H EAX[7:0] is the physical address width. A BAR in slot 1
    // means at least 40 bits, so the width is what says how many slots to claim;
    // a processor that will not say gets the cap.
    let bits = super::cpu::cpuid(0x8000_0008, 0).0 & 0xFF;
    let want = if bits == 0 || bits > 46 { 128 } else { 1usize << bits.saturating_sub(39) };
    let slots = want.min(128).min(KERNEL_FIRST);
    let mut m = Mapper::new(be, root, false).boot_root();
    let (mut kept, mut made, mut refused) = (0usize, 0usize, 0usize);
    for i in 0..slots {
        match m.ensure_root_table(i, Prot::DATA) {
            Ok(true) => made += 1,
            Ok(false) => kept += 1,
            // A 1 GiB page already in the slot is not a failure: there is
            // nothing to add, and nothing smaller can go there anyway.
            Err(Error::Mapped) => kept += 1,
            Err(_) => refused += 1,
        }
    }
    m.tlb_sync();
    (kept, made, refused)
}

/// Change the caching type of kernel pages that are already mapped, and report
/// what the first one became.  For a buffer whose reader is not a coherent bus
/// master, which the display engine is (`docs/intel-gpu.md` section 3: the two
/// public volumes say only that plane fetches are non-coherent, so the writing
/// side has to be told).  Mapping ordinary memory write-combining is what makes
/// a compositor's stores reach the panel without a flush per byte; the boot path
/// already maps the framebuffer the same way, in [`boot_map`].
///
/// Two things this costs, both once per buffer and neither on a running path:
/// splitting a large mapping into 2 MiB ones, which the mapper does by itself,
/// and one round of TLB maintenance for every core that holds the table, which
/// `replace_range` follows with its own sync.  Mapping kernel pages of a new
/// type while other cores are up is only safe because the range belongs to the
/// caller alone: nothing else reads it, and a stale translation on another core
/// cannot be observed by anything that is not the caller.
pub fn set_cache(range: (u64, u64), prot: Prot) -> Result<Cache> {
    let root = super::entry::KERNEL_CR3.load(Ordering::Acquire);
    if root == 0 {
        return Err(Error::NoFrames);
    }
    let (start, end) = (align_up(range.0, PAGE), align_up(range.1, PAGE));
    if start >= end || start < PAGE {
        return Err(Error::Misaligned);
    }
    let mut be = HeapBackend;
    // The live kernel root, as `map_device` uses it.  A program's own root
    // cloned the kernel half when it started and is not touched, which is why
    // the pages have to be ones ring 3 cannot name.
    let mut m = Mapper::new(&mut be, root, false).boot_root();
    m.remap_section((start, end), prot)?;
    let got = m.translate(start).ok_or(Error::NoFrames)?;
    Ok(got.cache())
}

pub fn map_device(va: u64, pa: u64, len: u64) -> Result<()> {
    let root = super::entry::KERNEL_CR3.load(Ordering::Acquire);
    if root == 0 {
        return Err(Error::NoFrames);
    }
    if va & (PAGE - 1) != 0 || pa & (PAGE - 1) != 0 || len == 0 || len > !0u64 - PAGE {
        return Err(Error::Mapped);
    }
    let mut be = HeapBackend;
    // The live kernel root: adding a mapping below an existing root entry is
    // what this does, and `boot_root` is the check that a new root entry - a
    // kernel mapping no program would ever see - is not what it turns into.
    let mut m = Mapper::new(&mut be, root, false).boot_root();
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


// ---------------------------------------------------------------------------
// Per-core address-space contexts (stage 3: one page table per program)
// ---------------------------------------------------------------------------
//
// Every program gets a root table that clones the kernel half of the boot table
// once (`build_root`) and hangs its own directory from one slot, so the roots
// differ only in the user half. With process-context ids the processor tags
// each translation with the id of the context that loaded it, so two programs
// can be cached in the TLB at once and a switch is one write to CR3 that drops
// nothing; without them the same roots are still right, and the switch is a
// write that drops the user half only, because the kernel half is global.
//
// Cloning the kernel half once, rather than rewriting it on every switch the
// way the first cut of this file did, is what makes the kernel half read-only
// in practice: `Mapper::unmap` refuses to take anything out of it, because a
// program that cloned it would keep pointing at a frame the allocator is free
// to hand out as a data page. It also means a kernel-half mapping added after a
// program started is invisible to that program, which is fine while the only
// kernel-half growth is `map_device` of something ring 3 cannot reach anyway.
//
// The rules, in order of how badly they would hurt if broken:
//
// - No root is freed while any core's CR3 may hold it. `cur` is the claim - the
//   promise of what the core is about to load - and it is published *before* the
//   write, so the only record of the silicon is `loaded`, written by whoever made
//   the write, and `pinned` is the pair a release has to read. The gap between the
//   claim and the write is a handful of instructions wide and an interrupt makes it
//   as wide as the handler: take it as a window that always opens, and note that
//   the walk that dies in it is the interrupt entry's read of the TSS, not a user
//   fetch, so the fault lands before any handler of ours runs and the core triples
//   out. The kernel text surviving in the TLB as global is what makes the failure
//   look like a GDT problem rather than a missing page table.
// - An id belongs to one core and one directory at a time. Ids come from a
//   per-core ring, are never shared between cores, and a core taking an id
//   clears its own entry that held it - but never the root that entry names if the
//   core is claiming it or standing on it, which is the same two words per row. A
//   cold context is loaded with bit 63 of
//   CR3 clear, which asks the processor to drop that id's translations as part
//   of the load, so a recycled id needs no flush of its own and no id is ever
//   retired by burning one. Those two facts together are also what lets
//   `task::Space::drop` hand back a dying program's pages without a shootdown:
//   translations of theirs can only be cached under an id, and the next user of
//   that id on that core flushes them as it loads. Break either fact - share an
//   id between cores, or load a freshly taken id with bit 63 set - and that
//   missing flush becomes a use-after-free that nothing else catches.
// - Translations for a directory are kept across a switch only while nothing
//   has been taken away in it. Each directory page carries a generation, a
//   birth token and its own root frame in three entries the shared layer never
//   writes; an entry that disagrees with the page is treated as cold. That is
//   what makes it safe for the layer to free and reuse directory pages without
//   telling this module, and the token is why a recycled page cannot be run
//   from the previous owner's table.
// - Removing a mapping must reach every core that could be running the
//   directory. The cores say so in their own row, each is handed the range,
//   one interrupt announces the lot, and the frames that went with the mapping
//   wait in a quarantine until they answer. The unmapping core does not wait
//   for the answer as it takes the mapping out - a removal costs it a few
//   stores, one flush and one interrupt, and the frames go back the next time
//   the quarantine is drained. It does not wait for any of it, not even when the
//   quarantine is full: the caller's `mmu::reclaim` moves the overflow to a
//   per-core deferred list - five hundred and twelve frames in `.bss`, with as
//   much more as it needs behind it on a chain of heap receipts at 8 bytes a
//   frame - and tries both again on the next removal. The static list alone is
//   about 6 MiB a core may owe, which is less than one big window's double
//   buffer, so the chain behind it is what lets a large removal lose nothing: a
//   page is given up only when the machine cannot spare the one frame per 508
//   that a receipt costs, and the loss is printed. The alternative to waiting at
//   all - a core spinning on an answer that is slow because some driver kept its
//   interrupts masked - is the
//   freeze this kernel's whole rule set exists to avoid. No core outside the
//   mask it was announced to is ever involved, and a core that is not running
//   the directory answers without flushing, because the generation already marks
//   its cached entries cold.
// - A root table is this module's memory and stays its memory. Freed tables
//   wait in a ring here for the next program rather than going back to the
//   allocator, because a frame the allocator can hand out as a data page is a
//   frame some other core still has in a cache entry it has not checked yet.
// - The kernel half is built at boot and shared by pointer, not by copy, so it
//   is the same tables in every root and never needs re-copying. Adding a
//   mapping inside an existing kernel-half root entry stays legal at any time
//   (that is `map_device`, and the tables below a root entry are shared);
//   creating a new kernel-half root entry once a program has cloned one would
//   leave that program with a smaller kernel than everybody else, so
//   [`kernel_half_is_closed`] makes it an error and a panic.
pub mod ctx {
    use super::{FRAME, GLOBAL, PAGE, PRESENT, USER, WRITABLE, cr3_for, flush_plan, global_pages_enabled, tlb};
    use core::sync::atomic::{AtomicBool, AtomicU16, AtomicU64, AtomicU8, AtomicUsize, Ordering};

    /// Root tables held for reuse: one per program slot the task layer has, so
    /// a busy machine reuses tables instead of allocating and freeing one per
    /// exec. 4 KiB each.
    const ROOT_RING_N: usize = 64;

    // The one thing a test shape must never be allowed to become: a shipped
    // quarantine. A board build with `small-rings` on would hold 32 frames rather
    // than 1024 per core and start losing pages on the first busy unmap. Any board
    // build is freestanding and this file is only compiled two ways - into a kernel
    // image, or into the host suite - so "not a host operating system" is the same
    // set of builds as "some board feature is on", and it is a well-known cfg, so it
    // does not cost the kernel build an `unexpected_cfgs` warning for naming features
    // the host crate does not declare.
    #[cfg(all(
        feature = "small-rings",
        not(any(target_os = "macos", target_os = "linux", target_os = "windows"))
    ))]
    compile_error!("small-rings is a host-test shape and cannot be built into a board kernel");

    /// Rows for this many cores. A core beyond the last row runs untagged,
    /// which is the fallback rather than a failure.
    pub const MAX_CORES: usize = 8;
    /// Contexts one core keeps translations for. More programs than this on
    /// one core cost one flush per program per round; the cache is a speed.
    pub const CACHE: usize = 8;
    /// Ranges a core will accept before the sender sets the full flag.
    pub const RING: usize = 4;
    /// One call to [`hold`] carries at most this many frames, which is what fits a
    /// batch: a caller with more chunks them.
    pub const QUARANTINE_CHUNK: usize = BATCH_FRAMES;
    /// Directories one core can be told to let go of and has not yet let go of: two,
    /// because a core can be stepped off one program and come back to it, and a third
    /// case frees nothing but an atomic and a root table.
    pub const PARK_SLOTS: usize = 2;

    /// Quarantine batches a core may have outstanding before it starts losing pages,
    /// and frames in each: 1024 frames of 4 KiB is the most a core may hold for
    /// removals it has announced. Four deferred batches of the same size sit behind
    /// them, so a core that unmaps in a burst is not stopped by a quiet machine
    /// taking its interrupts late, and the most one core can hold is about 6 MiB.
    ///
    /// `small-rings` is the same engine at a twentieth of the size, so the host
    /// suite can test what happens when these are full. The shipped numbers cannot
    /// be filled by a test without taking 1024 frames out of the pool and eight
    /// announcements out of a four-slot box, and a test that does that disturbs
    /// every test that runs after it. Same code, same rules, countable sizes, and a
    /// test binary of its own so it cannot reach the rest of the suite. No board
    /// build sets it, which the compile_error! above is there to keep true.
    #[cfg(not(feature = "small-rings"))]
    pub const BATCHES: usize = 8;
    #[cfg(not(feature = "small-rings"))]
    pub const BATCH_FRAMES: usize = 128;
    #[cfg(not(feature = "small-rings"))]
    pub const DEFER_SLOTS: usize = 4;
    #[cfg(feature = "small-rings")]
    pub const BATCHES: usize = 2;
    #[cfg(feature = "small-rings")]
    pub const BATCH_FRAMES: usize = 16;
    #[cfg(feature = "small-rings")]
    pub const DEFER_SLOTS: usize = 1;
    /// Frames in one deferred batch, and the most one call will hold at a time.
    pub const DEFER_FRAMES: usize = BATCH_FRAMES;

    /// The id the kernel runs under. Zero is a flush-everything encoding on
    /// some silicon, so no live context gets it.
    pub const PCID_KERNEL: u16 = 1;
    pub const PCID_FIRST: u16 = 2;
    pub const PCID_LAST: u16 = 0xFFF;

    /// What a core does about contexts, for the one boot line that says it.
    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    pub enum Path {
        /// No context ids: one CR3 write per switch, flushing the user half.
        Untagged = 0,
        /// Ids, and global pages to go with them: a warm switch is free.
        Tagged = 1,
    }

    /// What one switch costs, so the caller can report it and the tests can
    /// prove which path they just exercised.
    #[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
    pub struct Decision {
        /// The value to write to CR3. Zero means it did not work: no frames.
        pub cr3: u64,
        pub pcid: u16,
        /// Whether that write drops translations.
        pub flush: bool,
        /// Whether it built the root table.
        pub built: bool,
        /// Whether this core had the context already.
        pub hit: bool,
    }

    /// Per-core counters for the stress line.
    #[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
    pub struct Stats {
        pub switches: u64,
        pub hits: u64,
        pub cold: u64,
        pub builds: u64,
        pub recycled: u64,
        pub shootdowns: u64,
        pub answered: u64,
        pub quarantined: u64,
        pub kept: u64,
        /// Single-address flushes this core has done, and whole-context ones.
        /// Off the processor they are only counters, which is exactly what
        /// makes them testable; on it they are the `invlpg` and the CR3 write.
        pub flush_pages: u64,
        pub flush_full: u64,
        /// Root tables given back after their directory page was recycled.
        pub reclaimed: u64,
    }

    /// The machine, as this module is allowed to see it. Frames come from and
    /// go back to the caller, `page_of` says how to reach one (its own address
    /// on the machine, somewhere inside a test buffer on the host), `kernel_cr3`
    /// is the boot table, and `ipi` announces a removal to the named cores.
    pub struct Hooks {
        pub take: fn() -> Option<u64>,
        pub give: fn(u64),
        pub page_of: fn(frame: u64) -> *mut u64,
        pub kernel_cr3: fn() -> u64,
        pub ipi: fn(mask: u64),
    }

    /// Which three entries of a directory page this module may use, and where
    /// the window's directory hangs in a root. `mmu.rs` picks the indexes from
    /// the window size and asserts the shared layer cannot reach them.
    pub struct Config {
        pub hooks: &'static Hooks,
        pub root_slot: usize,
        pub gen_at: usize,
        pub token_at: usize,
        pub root_at: usize,
        /// Permission, not a report: set it only where `invpcid` may execute.
        /// Every flush the engine does on its own is an `invlpg` or one CR3 write,
        /// so the engine works the same either way, and the two helpers that would
        /// use the instruction (`flush_context` for one id, `flush_context_global`)
        /// ask this flag first instead of trusting CPUID at the moment of a flush.
        pub invpcid: bool,
    }

    struct Entry {
        dir: AtomicU64,
        root: AtomicU64,
        token: AtomicU64,
        rev: AtomicU64,
        pcid: AtomicU16,
        /// The id holds translations that are no longer known-good, so the next
        /// load of it must ask for the flush.
        stale: AtomicBool,
    }

    impl Entry {
        // A function rather than a constant: an entry is atomics all the way
        // down, and clippy is right that a `const` of such a type is a
        // template, not a value.
        const fn empty() -> Entry {
            Entry {
                dir: AtomicU64::new(0),
                root: AtomicU64::new(0),
                token: AtomicU64::new(0),
                rev: AtomicU64::new(0),
                pcid: AtomicU16::new(0),
                stale: AtomicBool::new(true),
            }
        }
    }

    /// One range a core has been told to drop, with the directory it belongs
    /// to so a core not running that answer can skip the work and still pay.
    struct Range {
        dir: AtomicU64,
        lo: AtomicU64,
        hi: AtomicU64,
        seq: AtomicU64,
    }

    /// Roots a row can hold over from one switch to the next: see [`Row::defer`].
    const DEFER_PER_ROW: usize = 2;

    #[repr(align(64))]
    struct Row {
        cache: [Entry; CACHE],
        next: AtomicU16,
    /// Which slot a forced eviction takes next.
    victim: AtomicUsize,
        cur: AtomicU64,
        /// What this core's CR3 held after the last load the engine reported, which
        /// is not the same thing as [`cur`]. `cur` is the claim - what the core is
        /// about to run - and it is published before the write, so across a switch
        /// (and across an interrupt taken in that window) the silicon still answers
        /// to the previous directory while `cur` names the next one. A release that
        /// reads only `cur` can therefore free a root table that is loaded right now
        /// in another core: the walk that fails is not a user fetch, it is the
        /// interrupt entry's own read of the TSS, and the machine is gone before any
        /// handler runs. Every CR3 write must be reported, and this is the word a
        /// release believes.
        loaded: AtomicU64,
        /// Roots that a stale entry named, on a directory this core was claiming or
        /// standing on, and which therefore could not be freed at the moment they were
        /// recognised as dead. Two slots: a claim and a load are the most a core can
        /// owe at once. They go to the ring at the next reported CR3 write on this row,
        /// which is the instant the core provably stopped needing them - the same
        /// switch that found them is the one that frees them.
        defer: [AtomicU64; DEFER_PER_ROW],
        cur_pcid: AtomicU16,
        ack: AtomicU64,
        path: AtomicU8,
        stats: [AtomicU64; 12],
        pend_lock: AtomicBool,
        pend: [Range; RING],
        pend_at: AtomicUsize,
        pend_full: AtomicBool,
        /// Released elsewhere, parked here until this core next switches or answers.
        park: [AtomicU64; PARK_SLOTS],
        park_at: AtomicUsize,
    }

    impl Row {
        const fn new() -> Row {
            Row {
                cache: [const { Entry::empty() }; CACHE],
                next: AtomicU16::new(PCID_FIRST),
                victim: AtomicUsize::new(0),
                cur: AtomicU64::new(0),
                loaded: AtomicU64::new(0),
                defer: [const { AtomicU64::new(0) }; DEFER_PER_ROW],
                cur_pcid: AtomicU16::new(0),
                ack: AtomicU64::new(0),
                path: AtomicU8::new(0),
                stats: [const { AtomicU64::new(0) }; 12],
                pend_lock: AtomicBool::new(false),
                pend: [const { Range { dir: AtomicU64::new(0), lo: AtomicU64::new(0), hi: AtomicU64::new(0), seq: AtomicU64::new(0) } }; RING],
                pend_at: AtomicUsize::new(0),
                pend_full: AtomicBool::new(false),
                park: [const { AtomicU64::new(0) }; PARK_SLOTS],
                park_at: AtomicUsize::new(0),
            }
        }
    }

    static ROWS: [Row; MAX_CORES] = [const { Row::new() }; MAX_CORES];

    struct Batch {
        seq: AtomicU64,
        mask: AtomicU64,
        lock: AtomicBool,
        frames: [AtomicU64; BATCH_FRAMES],
        n: AtomicUsize,
    }

    impl Batch {
        const fn empty() -> Batch {
            Batch {
                seq: AtomicU64::new(0),
                mask: AtomicU64::new(0),
                lock: AtomicBool::new(false),
                frames: [const { AtomicU64::new(0) }; BATCH_FRAMES],
                n: AtomicUsize::new(0),
            }
        }
    }

    static BATCH: [Batch; BATCHES] = [const { Batch::empty() }; BATCHES];
    /// The sequence number of the next announcement, and of the next token.
    static SEQ: AtomicU64 = AtomicU64::new(1);
    /// Tokens are even and never zero, so a directory page that reads one is a
    /// directory some address space owns, and one that reads 0 is not.
    static NEXT_TOKEN: AtomicU64 = AtomicU64::new(2);
    static CONFIG: AtomicU64 = AtomicU64::new(0);
    /// Root tables this module has taken back, waiting for the next program.
    static ROOT_LOCK: AtomicBool = AtomicBool::new(false);
    static ROOT_RING: [AtomicU64; ROOT_RING_N] = [const { AtomicU64::new(0) }; ROOT_RING_N];
    static ROOT_N: AtomicUsize = AtomicUsize::new(0);
    /// Non-zero once a program has cloned the kernel half.
    static HALF_CLOSED: AtomicU64 = AtomicU64::new(0);

    const S_SWITCH: usize = 0;
    const S_HIT: usize = 1;
    const S_COLD: usize = 2;
    const S_BUILD: usize = 3;
    const S_RECYCLED: usize = 4;
    const S_SHOOT: usize = 5;
    const S_ANSWERED: usize = 6;
    const S_QUARANTINE: usize = 7;
    const S_KEPT: usize = 8;
    const S_FLUSH_PAGE: usize = 9;
    const S_FLUSH_FULL: usize = 10;
    const S_RECLAIM: usize = 11;

    fn config() -> Option<&'static Config> {
        let p = CONFIG.load(Ordering::Acquire) as *const Config;
        (!p.is_null()).then_some(unsafe { &*p })
    }

    /// Whether this module may execute `invpcid` at all: the caller says so once,
    /// in [`Config::invpcid`], and the flush helpers obey it. A core may have PCIDs
    /// and not the instruction - every Goldmont part in the fleet is one - where the
    /// opcode is undefined, so the answer to "may I" is never "the descriptor page
    /// seemed to say so once".
    pub(crate) fn invpcid_allowed() -> bool {
        config().is_some_and(|c| c.invpcid)
    }

    /// Say what this core may do about contexts. Called by every core as it
    /// comes up, with the answer it read out of its own CR4 and CPUID; the
    /// config is written by the first caller and later callers must agree.
    pub fn init(cfg: &'static Config, core: usize, tagged: bool) {
        CONFIG.compare_exchange(0, cfg as *const Config as u64, Ordering::AcqRel, Ordering::Acquire).ok();
        if let Some(row) = ROWS.get(core) {
            row.path.store(tagged as u8, Ordering::Relaxed);
        }
    }

    /// Put the engine back the way a cold boot leaves it. `#[cfg(test)]`, so no
    /// board build compiles a line of it and nothing on a board can call it: the
    /// host suite shares one set of rows, one ring, one quarantine and one boot
    /// table across every test, and a test that measures frames can only do it
    /// from a known start.
    ///
    /// What comes back: every cache entry's root table, once each, straight to the
    /// allocator - a frame an entry holds cannot be in anybody else's hands at the
    /// same moment, so returning it is honest whatever became of the directory page
    /// it was built for; and the quarantine and the deferred lists, given back as a
    /// drain gives them back, and the root ring.
    ///
    /// What goes without being made good: a release parked on a row and never
    /// drained. The directory it names may have been freed and reused by then, and
    /// the one thing this module may never do is hand back a frame somebody else
    /// is running, so the parked entry is dropped and its root stays where it is.
    /// A test that parks a release drains it, as every test in the suite does.
    ///
    /// The pool, the boot table and CR4.PGE are the harness's, not this function's.
    #[cfg(test)]
    pub fn reset(tagged: bool) {
        let Some(c) = config() else {
            return;
        };
        // One root can sit in two rows, because the same program on two cores is
        // the ordinary case, and handing that frame back twice would put two
        // owners on one page - which is exactly the mess this function exists to
        // clear. No more distinct frames can be held than there are cache slots,
        // so the list has room for every one of them.
        let mut given = [0u64; MAX_CORES * CACHE];
        let mut n_given = 0usize;
        for row in ROWS.iter() {
            for e in row.cache.iter() {
                // Only a live entry holds a frame. A cleared one keeps its root
                // word as history, and that frame is already in the ring or the
                // allocator's hands - giving it again would put two owners on it.
                let root = e.root.load(Ordering::Relaxed);
                if e.dir.load(Ordering::Relaxed) != 0 && root != 0 && !given[..n_given].contains(&root) {
                    given[n_given] = root;
                    n_given += 1;
                    (c.hooks.give)(root);
                }
                e.dir.store(0, Ordering::Relaxed);
                e.root.store(0, Ordering::Relaxed);
                e.token.store(0, Ordering::Relaxed);
                e.rev.store(0, Ordering::Relaxed);
                e.pcid.store(0, Ordering::Relaxed);
                e.stale.store(true, Ordering::Relaxed);
            }
            for p in row.park.iter() {
                p.store(0, Ordering::Relaxed);
            }
            row.park_at.store(0, Ordering::Relaxed);
            row.cur.store(0, Ordering::Relaxed);
            row.loaded.store(0, Ordering::Relaxed);
            for slot in row.defer.iter() {
                let held = slot.swap(0, Ordering::AcqRel);
                if held == 0 {
                    continue;
                }
                // Nothing is parked or ringed across a reset and the frame is not in
                // any entry any more, so the pool - not the ring - is the only place
                // it can honestly go.
                if let Some(c) = config() {
                    (c.hooks.give)(held);
                }
            }
            row.cur_pcid.store(0, Ordering::Relaxed);
            row.next.store(PCID_FIRST, Ordering::Relaxed);
            row.victim.store(0, Ordering::Relaxed);
            row.ack.store(0, Ordering::Relaxed);
            row.pend_at.store(0, Ordering::Relaxed);
            row.pend_full.store(false, Ordering::Relaxed);
            for r in row.pend.iter() {
                r.dir.store(0, Ordering::Relaxed);
                r.lo.store(0, Ordering::Relaxed);
                r.hi.store(0, Ordering::Relaxed);
                r.seq.store(0, Ordering::Relaxed);
            }
            row.pend_lock.store(false, Ordering::Release);
            for s in row.stats.iter() {
                s.store(0, Ordering::Relaxed);
            }
            row.path.store(tagged as u8, Ordering::Relaxed);
        }
        for b in BATCH.iter() {
            while b.lock.swap(true, Ordering::Acquire) {
                core::hint::spin_loop();
            }
            let n = b.n.load(Ordering::Relaxed);
            for slot in b.frames[..n].iter() {
                let f = slot.swap(0, Ordering::Relaxed);
                if f != 0 {
                    (c.hooks.give)(f);
                }
            }
            b.n.store(0, Ordering::Release);
            b.seq.store(0, Ordering::Relaxed);
            b.mask.store(0, Ordering::Relaxed);
            b.lock.store(false, Ordering::Release);
        }
        for row in DEFERRED.iter() {
            for d in row.0.iter() {
                let n = d.n.load(Ordering::Relaxed);
                for slot in d.frames[..n].iter() {
                    let f = slot.swap(0, Ordering::Relaxed);
                    if f != 0 {
                        (c.hooks.give)(f);
                    }
                }
                d.n.store(0, Ordering::Release);
                d.seq.store(0, Ordering::Relaxed);
                d.mask.store(0, Ordering::Relaxed);
            }
        }
        // The receipts too, frames first and the page that carried them last: a reset
        // that dropped the chain would lose the backlog it was holding and the storage
        // it was held in.
        for row in CHAIN.iter() {
            let mut frame = row.head.load(Ordering::Relaxed);
            while frame != 0 {
                let p = match receipt(c, frame) {
                    p if p.is_null() => break,
                    p => p,
                };
                let (next, n) = (rc_word(p, RC_NEXT), (rc_word(p, RC_N) as usize).min(OVERFLOW_SLOTS));
                for i in 0..n {
                    let f = rc_word(p, RC_FIRST + i);
                    rc_put(p, RC_FIRST + i, 0);
                    if f != 0 {
                        (c.hooks.give)(f);
                    }
                }
                (c.hooks.give)(frame);
                frame = next;
            }
            let spare = row.spare.swap(0, Ordering::AcqRel);
            if spare != 0 {
                (c.hooks.give)(spare);
            }
            row.head.store(0, Ordering::Relaxed);
            row.tail.store(0, Ordering::Relaxed);
            row.owed.store(0, Ordering::Relaxed);
            row.chained.store(0, Ordering::Relaxed);
            row.receipts.store(0, Ordering::Relaxed);
            row.high.store(0, Ordering::Relaxed);
        }
        // Last, because the rows above went straight to the allocator: the engine
        // ends holding no frame at all, which is the state a boot starts in.
        while let Some(f) = pop_ring() {
            (c.hooks.give)(f);
        }
        QUARS_FULL.store(0, Ordering::Relaxed);
        DEFER_FULL.store(0, Ordering::Relaxed);
        FRAMES_LOST.store(0, Ordering::Relaxed);
        RECEIPTS_TAKEN.store(0, Ordering::Relaxed);
        HALF_CLOSED.store(0, Ordering::Release);
    }

    /// Move one core's id cursor. Test-only, like [`reset`]: on a board the ring
    /// is the engine's alone, and a wrap is 4093 switches away, which is a number
    /// a test of what a wrap clears cannot wait for.
    #[cfg(test)]
    pub fn set_next_id(core: usize, id: u16) {
        if let Some(row) = ROWS.get(core) {
            row.next.store(id, Ordering::Relaxed);
        }
    }

    /// The path a core is on, for the boot line and the counters.
    pub fn path_of(core: usize) -> Path {
        match ROWS.get(core) {
            Some(r) if r.path.load(Ordering::Relaxed) != 0 => Path::Tagged,
            _ => Path::Untagged,
        }
    }

    fn bump(core: usize, at: usize) {
        if let Some(row) = ROWS.get(core) {
            row.stats[at].fetch_add(1, Ordering::Relaxed);
        }
    }

    /// The per-core counters.
    pub fn stats(core: usize) -> Stats {
        let Some(row) = ROWS.get(core) else {
            return Stats::default();
        };
        let g = |i: usize| row.stats[i].load(Ordering::Relaxed);
        Stats {
            switches: g(S_SWITCH),
            hits: g(S_HIT),
            cold: g(S_COLD),
            builds: g(S_BUILD),
            recycled: g(S_RECYCLED),
            shootdowns: g(S_SHOOT),
            answered: g(S_ANSWERED),
            quarantined: g(S_QUARANTINE),
            kept: g(S_KEPT),
            flush_pages: g(S_FLUSH_PAGE),
            reclaimed: g(S_RECLAIM),
            flush_full: g(S_FLUSH_FULL),
        }
    }

    /// Read a word of a directory page. Volatile, because the shared layer
    /// writes the page with plain stores and the memory management unit walks
    /// it; and every word this module owns keeps bit 0 clear, so a speculative
    /// walk of the unused half of the page stops at an entry that is not there
    /// rather than following a generation counter as a table pointer.
    fn word(dir: u64, at: usize) -> u64 {
        unsafe { core::ptr::read_volatile((dir as usize + at * 8) as *const u64) }
    }

    fn put_word(dir: u64, at: usize, v: u64) {
        unsafe { core::ptr::write_volatile((dir as usize + at * 8) as *mut u64, v) };
    }

    /// How many times a mapping has been taken away from this directory. The
    /// numbers go up by two so the low bit stays clear.
    pub fn generation(dir: u64) -> u64 {
        word(dir, gen_at()) & !1
    }

    fn put_generation(dir: u64, rev: u64) {
        put_word(dir, gen_at(), rev & !1);
    }

    fn gen_at() -> usize {
        config().map_or(0, |c| c.gen_at)
    }

    /// Non-zero while a live address space owns this directory page, and never
    /// the same value twice. A cache entry only vouches for a root while the
    /// token matches, so a page the layer has freed and handed back to somebody
    /// else cannot run from the old table, and a table under teardown reads 0.
    fn token(dir: u64) -> u64 {
        word(dir, config().map_or(0, |c| c.token_at)) & !1
    }

    /// The root frame a directory uses, or zero when it has none yet. It lives
    /// in the directory page, so one address space has one root however many
    /// cores run it, and it goes away with the page.
    fn root_of(dir: u64) -> u64 {
        word(dir, config().map_or(0, |c| c.root_at)) & FRAME
    }

    /// Build the root for `dir` and publish it. Two cores may find the same
    /// directory cold at once; both build, the first to store its root wins, and
    /// the loser frees its table and uses the winner's.
    fn build_root(dir: u64) -> u64 {
        let Some(c) = config() else {
            return 0;
        };
        let Some(root) = claim_root(c) else {
            return 0;
        };
        let Some(page) = checked_page(c, root) else {
            (c.hooks.give)(root);
            return 0;
        };
        unsafe { core::ptr::write_bytes(page as *mut u8, 0, PAGE as usize) };
        let source = (c.hooks.kernel_cr3)() & FRAME;
        if source == 0 {
            (c.hooks.give)(root);
            return 0;
        }
        let from = match checked_page(c, source) {
            Some(p) => p as *const u64,
            None => {
                (c.hooks.give)(root);
                return 0;
            }
        };
        // The kernel half is copied once, for the life of the address space:
        // the entries name tables that are never rebuilt, so nothing here has
        // to be refreshed when the kernel grows a device window tomorrow.
        let global = global_pages_enabled();
        // EVERY kernel slot except the window's: this kernel runs
        // identity-mapped in the LOW half (text, heap and RAM in slot 0, the
        // 64-bit BARs above it), so copying only KERNEL_FIRST.. left the kernel
        // unmapped under a user root and the first switch triple-faulted
        // (orchestrator, 14 Dec). The kernel must map nothing in the window.
        if unsafe { core::ptr::read_volatile(from.add(c.root_slot)) } & PRESENT != 0 {
            (c.hooks.give)(root);
            return 0;
        }
        for i in (0..super::ENTRIES).filter(|&i| i != c.root_slot) {
            let e = unsafe { core::ptr::read_volatile(from.add(i)) };
            if e & PRESENT != 0 {
                // The bit goes on only while the cores honour it, the rule
                // `Prot::entry` follows: an entry that looks global and is not
                // is worse than one that never claimed it.
                unsafe { core::ptr::write_volatile(page.add(i), if global { e | GLOBAL } else { e }) };
            }
        }
        unsafe { core::ptr::write_volatile(page.add(c.root_slot), dir | PRESENT | WRITABLE | USER) };
        // The token goes in first, so a reader that sees a root always sees the
        // token that goes with it; of two builders the first one's stays, and
        // either will do. The root word itself decides who won: deciding on the
        // token left a gap in which the winner had claimed the directory and not
        // written its root yet, and the loser read a zero there and refused to
        // run a perfectly good program.
        let fresh = NEXT_TOKEN.fetch_add(2, Ordering::Relaxed);
        compare_and_set(dir, c.token_at, fresh);
        if let Some(theirs) = compare_and_set(dir, c.root_at, root) {
            (c.hooks.give)(root);
            return theirs & FRAME;
        }
        HALF_CLOSED.fetch_add(1, Ordering::Release);
        root
    }

    /// Hand a root table back. Only [`retire`] gets here, and only for a
    /// directory no core can run again, which is why the frame may be zeroed
    /// and reused without anybody's stale table pointing into it.
    fn free_root(root: u64) {
        if let (Some(c), true) = (config(), root != 0) {
            (c.hooks.give)(root);
        }
    }

    /// Volatile compare-and-exchange on a directory-page entry, which the
    /// shared layer owns: `AtomicU64::from_ptr` is the one way to do it without
    /// assuming the page is aligned enough for a reference.
    fn compare_and_set(dir: u64, at: usize, fresh: u64) -> Option<u64> {
        let p = (dir as usize + at * 8) as *mut u64;
        let cell = unsafe { AtomicU64::from_ptr(p) };
        cell.compare_exchange(0, fresh, Ordering::AcqRel, Ordering::Acquire).err()
    }

    /// A frame the processor can walk: the hook says it is there, and it is on a
    /// page boundary. The second half is not the hook's job to remember. A root
    /// off alignment is not a page table but an offset into one, and the walk
    /// that follows a CR3 load of it faults with the kernel itself unmapped,
    /// which is a triple fault and not an error code anybody can read.
    fn checked_page(c: &Config, frame: u64) -> Option<*mut u64> {
        if frame == 0 || frame & (PAGE - 1) != 0 {
            return None;
        }
        let p = (c.hooks.page_of)(frame);
        (!p.is_null() && (p as u64) & (PAGE - 1) == 0).then_some(p)
    }

    /// Would this core accept a new kernel-half root entry? Once a program has
    /// cloned the boot table, the answer is no: see the module note.
    pub fn kernel_half_is_closed() -> bool {
        HALF_CLOSED.load(Ordering::Acquire) != 0
    }

    /// Which of this core's cache entries still vouches for `dir`, by its own
    /// token and generation. Reads are ordered before the compare, so a bump
    /// that lands after them costs a flush rather than a stale translation.
    fn lookup(core: usize, dir: u64) -> Option<usize> {
        let row = ROWS.get(core)?;
        let want = token(dir);
        if want == 0 {
            return None;
        }
        let rev = generation(dir);
        (0..CACHE).find(|&k| {
            let e = &row.cache[k];
            e.dir.load(Ordering::Relaxed) == dir && e.token.load(Ordering::Relaxed) == want && e.rev.load(Ordering::Relaxed) == rev
        })
    }

    /// A cache slot to fill: an empty one if there is one, else the next in a
    /// rotation. Evicting is honest - the entry's id is cleared with it, and the
    /// root table stays with the directory page that owns it - and the rotation
    /// keeps one hot program from being the only one that ever pays.
    fn free_slot(core: usize) -> usize {
        let row = &ROWS[core];
        if let Some(k) = (0..CACHE).find(|&k| row.cache[k].dir.load(Ordering::Relaxed) == 0) {
            return k;
        }
        let k = (row.victim.fetch_add(1, Ordering::Relaxed) + 1) % CACHE;
        release_stale(core, &row.cache[k]);
        row.cache[k].dir.store(0, Ordering::Relaxed);
        row.cache[k].token.store(0, Ordering::Relaxed);
        k
    }

    /// Give back the root of a cache entry that no longer describes a live address
    /// space, which is everything `reclaim_dead_entry` does and the only frame the
    /// engine may take back from an entry: the tables under a root belong to the task
    /// layer, which allocates them as blocks and frees them itself.
    ///
    /// This matters because clearing an entry is the last moment anybody knows about
    /// the root it held. `reclaim_dead_entry` runs only when some core next switches
    /// to that directory address, so a directory that is dropped and never re-run at
    /// the same address - and every root the ninth program on a core pushes out, or an
    /// id coming round the ring pushes out - would otherwise be lost for the rest of
    /// the boot: one root per dead address space, with nothing left that points at it.
    /// The rule is unchanged from `reclaim_dead_entry`, so a live entry, or one whose
    /// directory is still the same address space, keeps its root exactly as today -
    /// and a root that the page still names is not taken at all, whatever its token
    /// says (see [`root_is_free`]).
    fn release_stale(core: usize, e: &Entry) {
        let dir = e.dir.load(Ordering::Relaxed);
        let held = e.token.load(Ordering::Relaxed);
        let root = e.root.load(Ordering::Relaxed);
        if dir == 0 || held == 0 || root == 0 {
            return;
        }
        let live = token(dir);
        if held == live {
            return;
        }
        // A token mismatch on the entry this core is claiming or standing on is not
        // evidence of a dead root: the caller is `free_slot` or `take_id`, on this
        // core, and the root may be the one in its CR3 right now. The entry itself
        // may go - it is a hint - but the frame goes on the row's shelf and waits for
        // the write that moves the core off it.
        if ROWS.get(core).is_some_and(|row| pinned(row, dir)) {
            if root_is_free(dir, live, root) {
                hold_root(core, root);
            }
            return;
        }
        let Some(c) = config() else {
            return;
        };
        if root_is_free(dir, live, root) {
            release_root(c, root);
            bump(core, S_RECLAIM);
        }
    }

    /// Whether a root that a stale entry named is free to be taken back.
    ///
    /// A token mismatch says the page moved on. It does not say the table is dead:
    /// the table goes back to the ring only through [`teardown`], and the ring is
    /// emptied before the heap, so a recycled root can be sitting in a live program
    /// a whole core away from the entry that still remembers it. While the page is
    /// claimed (`live != 0`) and still names this frame, the frame is that program's
    /// root and the entry is history; the word is eight bytes along from the token
    /// just read, so the check is one line of the cache the caller is already in.
    /// A page nobody has claimed (`live == 0`) answers for nothing, and the frame is
    /// the last thing anybody holds - which is the leak this and [`release_stale`]
    /// exist to close, and stays closed.
    fn root_is_free(dir: u64, live: u64, root: u64) -> bool {
        live == 0 || root_of(dir) != root
    }

    /// The next id for this core, clearing its own entry that held it. Wrapping
    /// is not a correctness event: every id handed out after the first trip
    /// round the ring is loaded cold, which flushes exactly what it needs.
    fn take_id(core: usize) -> Option<u16> {
        let row = ROWS.get(core)?;
        let mut id = row.next.load(Ordering::Relaxed);
        if id >= PCID_LAST {
            id = PCID_FIRST;
            bump(core, S_RECYCLED);
        }
        row.next.store(id.wrapping_add(1), Ordering::Relaxed);
        for e in row.cache.iter() {
            if e.dir.load(Ordering::Relaxed) != 0 && e.pcid.load(Ordering::Relaxed) == id {
                release_stale(core, e);
                e.dir.store(0, Ordering::Relaxed);
                e.token.store(0, Ordering::Relaxed);
            }
        }
        Some(id)
    }

    /// Run `dir` on `core`: what to write to CR3, and what that write costs. A
    /// `dir` of zero is the kernel, which every core loads at start-up and again
    /// when it lets go of a program. Whether this core tags its contexts at all
    /// is the row's, set by [`init`] when the core came up, and not something a
    /// caller gets to decide per switch: the flush path below reads the same
    /// bit, and the two disagreeing would mean a core that thinks it has ids
    /// loading a CR3 whose low bits are reserved.
    ///
    /// The rule for bit 63 of CR3 is one line. A context this core already ran,
    /// whose directory has not had anything taken out of it since, is loaded
    /// keeping its translations; everything else - the first sight of a
    /// directory, a recycled id, a core with no id support - is loaded asking
    /// for the flush as it goes.
    pub fn switch(core: usize, dir: u64) -> Decision {
        let Some(row) = ROWS.get(core) else {
            return Decision::default();
        };
        // Let go first, of anything this core was stepped off and has not freed:
        // the release was deferred to exactly this moment, and the directory being
        // asked for now is not one of them unless the caller is resuming the very
        // task that was parked, in which case its tables have to stay alive.
        drain_parked(core, dir);
        let tagged = row.path.load(Ordering::Relaxed) != 0;
        bump(core, S_SWITCH);
        let kernel = config().map_or(0, |c| (c.hooks.kernel_cr3)() & FRAME);
        if dir == 0 {
            // Without ids the low twelve bits of CR3 are reserved, so an
            // untagged core loads the bare table and takes the flush the write
            // costs; with them the kernel runs under its own id, which is what
            // lets a task switch keep its translations.
            let pcid = if tagged { PCID_KERNEL } else { 0 };
            row.cur.store(0, Ordering::Release);
            row.cur_pcid.store(pcid, Ordering::Relaxed);
            // The kernel context is always warm: its half of the address space
            // is global and identical in every root, so keeping what the core
            // has of it can never answer for a mapping that is not there.
            return Decision { cr3: cr3_for(kernel, pcid, tagged), pcid, flush: !tagged, ..Default::default() };
        }
        if let Some(k) = lookup(core, dir) {
            let e = &row.cache[k];
            let root = root_of(dir);
            if root != 0 {
                let pcid = if tagged { e.pcid.load(Ordering::Relaxed) } else { 0 };
                let stale = e.stale.load(Ordering::Acquire);
                e.stale.store(false, Ordering::Relaxed);
                e.root.store(root, Ordering::Relaxed);
                row.cur.store(dir, Ordering::Release);
                row.cur_pcid.store(pcid, Ordering::Relaxed);
                bump(core, S_HIT);
                return Decision { cr3: cr3_for(root, pcid, tagged && !stale), pcid, flush: !tagged || stale, hit: true, ..Default::default() };
            }
            // A directory whose root has gone (it was retired, and the token
            // check will refuse it a second time) is not a hit whatever the
            // entry says, so fall through and build it again.
        }
        cold(core, dir, tagged)
    }

    /// Load `dir` on `core` as a cold context: find or build its root, take an
    /// id, and ask the load to flush whatever the id held. `tagged` comes from
    /// the row, as [`switch`] does.
    fn cold(core: usize, dir: u64, tagged: bool) -> Decision {
        let Some(row) = ROWS.get(core) else {
            return Decision::default();
        };
        bump(core, S_COLD);
        // A dead entry for this directory must go before anything else, and it
        // must go whether or not the page now has a root: the root in the page
        // may belong to whoever got this page next.
        reclaim_dead_entry(core, dir);
        let built = root_of(dir) == 0;
        let root = if built {
            let r = build_root(dir);
            if r != 0 {
                bump(core, S_BUILD);
            }
            r
        } else {
            root_of(dir)
        };
        if root == 0 {
            return Decision::default();
        }
        let pcid = if tagged { take_id(core).unwrap_or(0) } else { 0 };
        let k = free_slot(core);
        let e = &row.cache[k];
        e.root.store(root, Ordering::Relaxed);
        e.rev.store(generation(dir), Ordering::Relaxed);
        e.token.store(token(dir), Ordering::Relaxed);
        e.pcid.store(pcid, Ordering::Relaxed);
        e.stale.store(false, Ordering::Relaxed);
        e.dir.store(dir, Ordering::Release);
        row.cur.store(dir, Ordering::Release);
        row.cur_pcid.store(pcid, Ordering::Relaxed);
        Decision { cr3: cr3_for(root, pcid, false), pcid, flush: true, built, hit: false }
    }

    /// Drop this core's entry for `dir` when the page no longer carries the
    /// token the entry was built under, and park the root table it named. The
    /// shared layer frees directory pages around exec and gives them to the
    /// next program, so an entry on a dead token is the only trace of a root
    /// nobody will load again, and a page reused by a new program must not cost
    /// the machine a table. The trace can be seen only from the core that holds
    /// the entry, and only at the next switch to that directory, so the table
    /// goes to [`park_root`] rather than back to the allocator: it stays in this
    /// module's hands, where a stale address cannot be mistaken for a new one - and
    /// only when [`root_is_free`] says the frame is really nobody's, because a page
    /// that has been claimed again may be claimed with *this* table.
    fn reclaim_dead_entry(core: usize, dir: u64) {
        let Some(row) = ROWS.get(core) else {
            return;
        };
        let live = token(dir);
        // The same guard from the other side: switching to a directory whose entry is
        // stale by its token, while this core's claim or its CR3 still names that
        // directory, means the root in the entry is the one being walked or the one
        // about to be loaded. The entries still go - a stale one is a wrong hint and
        // the new one is about to be built - and the frame goes on the shelf for the
        // write that is already on its way.
        let pinned = pinned(row, dir);
        for e in row.cache.iter() {
            let held = e.token.load(Ordering::Relaxed);
            if e.dir.load(Ordering::Relaxed) != dir || held == 0 || held == live {
                continue;
            }
            let root = e.root.load(Ordering::Relaxed);
            e.dir.store(0, Ordering::Relaxed);
            e.token.store(0, Ordering::Relaxed);
            if root == 0 || !root_is_free(dir, live, root) {
                continue;
            }
            if pinned && hold_root(core, root) {
                continue;
            }
            if let Park::Taken = park_root(root) {
                bump(core, S_RECLAIM);
            }
        }
    }

    /// Where a dropped root table went.
    enum Park {
        /// Put in the ring for the next program.
        Taken,
        /// Already in the ring, because another core noticed the same dead record
        /// first. The ring owns it: giving it to the allocator as well would put a
        /// page table and a data page on one frame.
        Held,
        /// Not parked - no room, or a frame that could not have been a table. The
        /// caller gives it back to the allocator, which is where a full ring sends
        /// a table it cannot keep.
        No,
    }

    /// A root table nobody is allowed to load any more. Up to [`ROOT_RING`] of
    /// them wait here for the next program, which takes one before it asks the
    /// allocator: the frames never leave the module, so a table some other
    /// core still has in a cache entry cannot be handed out as a data page and
    /// written under us. [`Park::Held`] is the case where two cores noticed the
    /// same dead record, and [`root_is_free`] is what keeps a live one out of here.
    fn park_root(frame: u64) -> Park {
        while ROOT_LOCK.swap(true, Ordering::Acquire) {
            core::hint::spin_loop();
        }
        // Never a frame that could not have been a table: the ring is read by
        // every core, and one bad entry in it turns the next program into a
        // triple fault. `release_root` gives such a frame back instead, and the
        // bail-out drops the lock on its way, which is not decoration - a ring
        // guarded by a stuck lock blocks every core that later frees a root.
        if frame == 0 || frame & (PAGE - 1) != 0 {
            ROOT_LOCK.store(false, Ordering::Release);
            return Park::No;
        }
        let n = ROOT_N.load(Ordering::Relaxed);
        let out = if (0..n).any(|k| ROOT_RING[k].load(Ordering::Relaxed) == frame) {
            Park::Held
        } else if n == ROOT_RING_N {
            Park::No
        } else {
            ROOT_RING[n].store(frame, Ordering::Relaxed);
            ROOT_N.store(n + 1, Ordering::Release);
            Park::Taken
        };
        ROOT_LOCK.store(false, Ordering::Release);
        out
    }

    /// A root table for a new address space: one from the ring if the ring has
    /// one, else the allocator's. The ring is emptied before the heap is
    /// touched, which is what keeps a machine with thousands of short programs
    /// from growing a table each.
    fn claim_root(c: &Config) -> Option<u64> {
        pop_ring().or_else(|| (c.hooks.take)())
    }

    /// The newest root table in the ring, out of the ring, and `None` if the ring
    /// is empty - without falling through to the allocator, which is what lets
    /// [`reset`] empty the ring without touching the heap.
    fn pop_ring() -> Option<u64> {
        while ROOT_LOCK.swap(true, Ordering::Acquire) {
            core::hint::spin_loop();
        }
        let n = ROOT_N.load(Ordering::Relaxed);
        let frame = if n == 0 { None } else { Some(ROOT_RING[n - 1].load(Ordering::Relaxed)) };
        if frame.is_some() {
            ROOT_RING[n - 1].store(0, Ordering::Relaxed);
            ROOT_N.store(n - 1, Ordering::Release);
        }
        ROOT_LOCK.store(false, Ordering::Release);
        frame
    }

    /// Frames parked and never reused, for the counters: the ring had no room for
    /// a table when it was dropped, so it went back to the allocator. A table the
    /// ring already holds goes nowhere at all - it is in the ring, and the ring is
    /// the only thing allowed to hand it out.
    fn release_root(c: &Config, frame: u64) {
        if let Park::No = park_root(frame) {
            (c.hooks.give)(frame);
        }
    }

    /// Which cores are answering for this directory right now, so a removal
    /// knows whom to tell. A core parked in the kernel with an old context
    /// cached is not in the mask: it cannot reach those translations until it
    /// switches, and the switch checks the generation.
    pub fn mask_running(dir: u64) -> u64 {
        if dir == 0 {
            return 0;
        }
        (0..MAX_CORES).fold(0u64, |m, c| m | ((ROWS[c].cur.load(Ordering::Acquire) == dir) as u64) << c)
    }

    /// The ids this core has entries for, slot by slot, zero where the slot is
    /// empty. Two live entries on one core never carry the same id, which is
    /// what the ring is for: the tests check it after every load.
    pub fn held_ids(core: usize) -> [u16; CACHE] {
        ROWS.get(core).map_or([0; CACHE], |r| {
            core::array::from_fn(|k| {
                if r.cache[k].dir.load(Ordering::Relaxed) == 0 {
                    0
                } else {
                    r.cache[k].pcid.load(Ordering::Relaxed)
                }
            })
        })
    }

    /// What this core is answering for, for the tests and the counters.
    pub fn current(core: usize) -> u64 {
        ROWS.get(core).map_or(0, |r| r.cur.load(Ordering::Acquire))
    }

    /// The id this core is running under.
    pub fn current_pcid(core: usize) -> u16 {
        ROWS.get(core).map_or(0, |r| r.cur_pcid.load(Ordering::Relaxed))
    }

    /// Drop a range from this core's own translations. `invlpg` names an
    /// address in the current context, which is what a removal in the running
    /// directory is, and past `flush_plan`'s threshold the whole context goes
    /// instead - the same instruction a no-PCID core uses for every switch.
    fn flush_here(core: usize, lo: u64, hi: u64) {
        let Some(row) = ROWS.get(core) else {
            return;
        };
        let mut va = lo & !(PAGE - 1);
        match flush_plan(hi.saturating_sub(va)) {
            // The count is what `flush_plan` weighed against a full flush; the
            // loop is cheaper below it and the whole context goes above it.
            super::Flush::Pages(n) => {
                bump(core, S_FLUSH_PAGE);
                let _ = n;
                while va < hi {
                    unsafe { tlb::invlpg(va) };
                    va += PAGE;
                }
            }
            super::Flush::Full => {
                bump(core, S_FLUSH_FULL);
                flush_context_here(row);
            }
        }
    }

    fn flush_context_here(row: &Row) {
        let tagged = row.path.load(Ordering::Relaxed) != 0;
        let pcid = row.cur_pcid.load(Ordering::Relaxed);
        if tagged && pcid != 0 {
            // Ask for the flush as part of reloading the table we already have,
            // which costs nothing extra and needs no `invpcid`.
            let cr3 = config().map_or(0, |c| (c.hooks.kernel_cr3)() & FRAME);
            let root = if row.cur.load(Ordering::Relaxed) == 0 { cr3 } else { root_of(row.cur.load(Ordering::Relaxed)) };
            unsafe { tlb::reload_cr3(cr3_for(root, pcid, false)) };
        } else {
            unsafe { tlb::reload_current() };
        }
    }

    /// A mapping has gone from the directory this core is running, at
    /// `lo .. hi`. Bump the generation so every other core treats its cached
    /// translations as cold, flush here, and hand the range to the cores that
    /// are running it. Returns the announcement's sequence number, or zero
    /// when there was nobody to tell: the frames may go back at once.
    ///
    /// The caller holds the address space's own lock, as it must for any change
    /// to a live table, and calls [`hold`] with the frames the removal freed.
    pub fn unmap(core: usize, lo: u64, hi: u64) -> (u64, u64) {
        let Some(row) = ROWS.get(core) else {
            return (0, 0);
        };
        let dir = row.cur.load(Ordering::Acquire);
        if dir == 0 {
            return (0, 0);
        }
        let rev = generation(dir) + 2;
        put_generation(dir, rev);
        flush_here(core, lo, hi);
        // Our own flush was complete, so our own entry is good for the new
        // generation and stays warm.
        if let Some(k) = (0..CACHE).find(|&k| row.cache[k].dir.load(Ordering::Relaxed) == dir) {
            row.cache[k].rev.store(rev, Ordering::Relaxed);
        }
        let targets = mask_running(dir) & !(1u64 << core.min(63));
        if targets == 0 {
            return (0, 0);
        }
        let seq = SEQ.fetch_add(1, Ordering::AcqRel) + 1;
        for c in 0..MAX_CORES {
            if targets & (1 << c) != 0 {
                publish(c, dir, lo, hi, seq);
            }
        }
        if let Some(c) = config() {
            (c.hooks.ipi)(targets);
        }
        bump(core, S_SHOOT);
        (seq, targets)
    }

    /// Leave one range in a core's box. Taking its lock is a handful of
    /// instructions, and the box is only ever held by the interrupt handler of
    /// the core it belongs to and by one unmapping core at a time.
    fn publish(core: usize, dir: u64, lo: u64, hi: u64, seq: u64) {
        let Some(row) = ROWS.get(core) else {
            return;
        };
        while row.pend_lock.swap(true, Ordering::Acquire) {
            core::hint::spin_loop();
        }
        let at = row.pend_at.load(Ordering::Relaxed);
        if at == RING {
            // The box is full: say so, and leave the ranges in it. A core that
            // is told it should flush its whole context needs no list, and the
            // list it does read is still true as far as it goes.
            row.pend_full.store(true, Ordering::Relaxed);
        } else {
            let r = &row.pend[at];
            r.dir.store(dir, Ordering::Relaxed);
            r.lo.store(lo, Ordering::Relaxed);
            r.hi.store(hi, Ordering::Relaxed);
            r.seq.store(seq, Ordering::Release);
            row.pend_at.store(at + 1, Ordering::Relaxed);
        }
        row.pend_lock.store(false, Ordering::Release);
    }

    /// The 0xF2 handler: drop what was announced and answer. A core that is not
    /// running the directory named by a range does no flush at all - its cached
    /// translations are unreachable until it switches, and the switch checks the
    /// generation - but it answers, which is what lets the frames go. Returns
    /// how many ranges it was told about.
    pub fn on_shootdown(core: usize) -> usize {
        let Some(row) = ROWS.get(core) else {
            return 0;
        };
        let mut told = [(0u64, 0u64, 0u64, 0u64); RING];
        while row.pend_lock.swap(true, Ordering::Acquire) {
            core::hint::spin_loop();
        }
        let count = row.pend_at.load(Ordering::Relaxed).min(RING);
        let full = row.pend_full.swap(false, Ordering::Relaxed);
        for r in row.pend[..count].iter() {
            let s = r.seq.load(Ordering::Relaxed);
            if s != 0 {
                r.seq.store(0, Ordering::Relaxed);
                told[count_of(&told)] = (r.dir.load(Ordering::Relaxed), r.lo.load(Ordering::Relaxed), r.hi.load(Ordering::Relaxed), s);
            }
        }
        row.pend_at.store(0, Ordering::Relaxed);
        row.pend_lock.store(false, Ordering::Release);
        let here = row.cur.load(Ordering::Relaxed);
        let mut seq = 0u64;
        let mut on_this = false;
        for &(dir, _, _, s) in told.iter() {
            if s == 0 {
                continue;
            }
            on_this |= dir == here;
            if dir != here && dir != 0 {
                // Not running it, so nothing to drop. Mark the entry cold
                // anyway: the generation check already does, and a second net
                // costs nothing here.
                for e in row.cache.iter() {
                    if e.dir.load(Ordering::Relaxed) == dir {
                        e.stale.store(true, Ordering::Release);
                    }
                }
            }
            seq = seq.max(s);
        }
        if on_this {
            if full {
                // The box overflowed, so the list is not the whole story and
                // one write to CR3 is cheaper than being wrong about it.
                bump(core, S_FLUSH_FULL);
                flush_context_here(row);
            } else {
                for &(dir, lo, hi, s) in told.iter() {
                    if s != 0 && dir == here {
                        flush_here(core, lo, hi);
                    }
                }
            }
        }
        if seq != 0 {
            if here != 0 {
                // The flush we just did (or the generation check, for a core
                // that was not running it) makes our own entry honest again.
                if let Some(k) = (0..CACHE).find(|&k| row.cache[k].dir.load(Ordering::Relaxed) == here) {
                    row.cache[k].rev.store(generation(here), Ordering::Relaxed);
                }
            }
            row.ack.fetch_max(seq, Ordering::AcqRel);
            bump(core, S_ANSWERED);
        }
        // An answer is the other moment a parked release was promised for, and the
        // core is here, with the interrupt's work already done.
        drain_parked(core, 0);
        count
    }

    /// How many live entries a batch array holds. Only ever called while
    /// filling one from the front.
    fn count_of(told: &[(u64, u64, u64, u64)]) -> usize {
        told.iter().position(|&(_, _, _, s)| s == 0).unwrap_or(told.len() - 1)
    }

    /// Hold the frames a removal freed until every core that was told has
    /// answered, so no translation left in another core's TLB can write into a
    /// page somebody else has been given. False when the quarantine is full and
    /// the caller must free them itself or wait; it is never asked to wait for a
    /// core that is not running the directory.
    pub fn hold(core: usize, seq: u64, mask: u64, frames: &[u64]) -> bool {
        if seq == 0 || mask == 0 || frames.is_empty() {
            return false;
        }
        for b in BATCH.iter() {
            while b.lock.swap(true, Ordering::Acquire) {
                core::hint::spin_loop();
            }
            let n = b.n.load(Ordering::Relaxed);
            let same = b.seq.load(Ordering::Relaxed) == seq && b.mask.load(Ordering::Relaxed) == mask;
            let free = n == 0;
            if !(same || free) || n + frames.len() > BATCH_FRAMES {
                b.lock.store(false, Ordering::Release);
                continue;
            }
            for (i, f) in frames.iter().enumerate() {
                b.frames[n + i].store(*f, Ordering::Relaxed);
            }
            b.n.store(n + frames.len(), Ordering::Release);
            b.seq.store(seq, Ordering::Relaxed);
            b.mask.store(mask, Ordering::Relaxed);
            b.lock.store(false, Ordering::Release);
            bump(core, S_QUARANTINE);
            return true;
        }
        false
    }

    /// Has every core named by `mask` answered at or past `seq`? One predicate for the
    /// quarantine and for both deferred tiers, because the rule is the same one: an
    /// answer is monotonic per core, so a core that has acknowledged a later removal has
    /// dropped this one too, and a core outside the mask never had a translation to drop.
    /// Public because a caller that relies on the rule has to be able to check it, which
    /// is what the tests do.
    pub fn answered(seq: u64, mask: u64) -> bool {
        !(0..MAX_CORES).any(|c| mask & (1 << c) != 0 && ROWS[c].ack.load(Ordering::Acquire) < seq)
    }

    /// Free whatever the quarantine is done with. Called often and cheaply -
    /// every removal, and every switch away from a program - so a batch lives
    /// about as long as an interrupt takes to be answered.
    pub fn drain(mut free: impl FnMut(u64)) -> usize {
        let mut done = 0usize;
        for b in BATCH.iter() {
            while b.lock.swap(true, Ordering::Acquire) {
                core::hint::spin_loop();
            }
            let n = b.n.load(Ordering::Acquire);
            if n == 0 {
                b.lock.store(false, Ordering::Release);
                continue;
            }
            let (seq, mask) = (b.seq.load(Ordering::Relaxed), b.mask.load(Ordering::Relaxed));
            if !answered(seq, mask) {
                b.lock.store(false, Ordering::Release);
                continue;
            }
            for slot in b.frames[..n].iter() {
                let f = slot.load(Ordering::Relaxed);
                slot.store(0, Ordering::Relaxed);
                free(f);
                done += 1;
            }
            b.n.store(0, Ordering::Release);
            b.seq.store(0, Ordering::Relaxed);
            b.mask.store(0, Ordering::Relaxed);
            b.lock.store(false, Ordering::Release);
        }
        done
    }

    /// A batch of frames waiting for room in the quarantine. Not `Copy`: an array
    /// of atomics is not, and nothing needs to copy a whole batch.
    struct Deferred {
        seq: AtomicU64,
        mask: AtomicU64,
        n: AtomicUsize,
        frames: [AtomicU64; DEFER_FRAMES],
    }

    impl Deferred {
        const fn empty() -> Self {
            Deferred {
                seq: AtomicU64::new(0),
                mask: AtomicU64::new(0),
                n: AtomicUsize::new(0),
                frames: [const { AtomicU64::new(0) }; DEFER_FRAMES],
            }
        }
    }

    /// One core's deferred list. Only that core reads or writes its own row, and
    /// never from an interrupt (`on_shootdown` frees nothing), so the atomics are
    /// there to make the stores visible to a later reader, not to lock anything.
    struct DeferRow([Deferred; DEFER_SLOTS]);

    // Built by hand in both shapes rather than repeated: an array of atomics is not
    // `Copy`, so `[Deferred::empty(); N]` is not allowed, and a const `if` cannot
    // return two different array sizes.
    #[cfg(not(feature = "small-rings"))]
    impl DeferRow {
        const fn new() -> Self {
            DeferRow([
                Deferred::empty(),
                Deferred::empty(),
                Deferred::empty(),
                Deferred::empty(),
            ])
        }
    }

    #[cfg(feature = "small-rings")]
    impl DeferRow {
        const fn new() -> Self {
            DeferRow([Deferred::empty()])
        }
    }

    const _: () = assert!(
        (DEFER_SLOTS == 4 && !cfg!(feature = "small-rings"))
            || (DEFER_SLOTS == 1 && cfg!(feature = "small-rings")),
        "DeferRow::new names four batches, or one in the test shape"
    );

    static DEFERRED: [DeferRow; MAX_CORES] = [const { DeferRow::new() }; MAX_CORES];
    static QUARS_FULL: AtomicU64 = AtomicU64::new(0);
    static DEFER_FULL: AtomicU64 = AtomicU64::new(0);
    static FRAMES_LOST: AtomicU64 = AtomicU64::new(0);

    // The backlog behind the static deferred list.
    //
    // A chunk that neither the quarantine nor the static list could take is written
    // onto a *receipt*: a frame taken from the caller's allocator, which is not one of
    // the frames being waited for and is therefore safe to write to - the rule that
    // forbids writing into a quarantined frame stops at the page it names. Four words
    // of header and 508 frame numbers fill one page exactly, so the storage is 8 bytes
    // a frame plus one frame per 508 frames deferred, 0.2%, and that frame comes back
    // to the allocator the moment its receipt drains.
    const RC_SEQ: usize = 0;
    const RC_MASK: usize = 1;
    const RC_NEXT: usize = 2;
    const RC_N: usize = 3;
    const RC_FIRST: usize = 4;
    /// Frame numbers one receipt holds.
    pub const OVERFLOW_SLOTS: usize = super::ENTRIES - RC_FIRST;
    /// Receipts one poll looks at, which is what bounds the work a removal does for a
    /// backlog that is not its own. Two is at most a thousand `give` calls - the same
    /// order as the drain of a full quarantine that every removal already pays - and a
    /// backlog deeper than that drains over several polls rather than in one call.
    const OVERFLOW_SCAN: usize = 2;

    /// One core's backlog and the counters that describe it. Only the owning core
    /// walks its own chain, exactly as with the static list, so there is no lock here
    /// and none is needed; the atomics are so a later reader, or a core that only
    /// wants the numbers, sees honest values.
    #[repr(align(64))]
    struct Chain {
        head: AtomicU64,
        tail: AtomicU64,
        /// A receipt frame taken before one is needed, so the last resort is a heap
        /// that has refused a frame twice running rather than once.
        spare: AtomicU64,
        /// Frames this core owes on the static list and the chain together, which is
        /// the one word [`poll_deferred`] reads first: owing nothing is the ordinary
        /// case, and it should cost one load of a line this core wrote last turn.
        owed: AtomicUsize,
        /// The part of `owed` that lives on receipts, and the receipts it lives in.
        chained: AtomicUsize,
        receipts: AtomicUsize,
        /// The deepest this core has ever owed, for the report.
        high: AtomicUsize,
    }

    impl Chain {
        const fn new() -> Self {
            Chain {
                head: AtomicU64::new(0),
                tail: AtomicU64::new(0),
                spare: AtomicU64::new(0),
                owed: AtomicUsize::new(0),
                chained: AtomicUsize::new(0),
                receipts: AtomicUsize::new(0),
                high: AtomicUsize::new(0),
            }
        }
    }

    static CHAIN: [Chain; MAX_CORES] = [const { Chain::new() }; MAX_CORES];
    /// Receipt pages taken from the allocator to wait a chunk on. A chunk that joins a
    /// receipt already at the tail is not a new one, so this counts pages rather than
    /// chunks. Growing is not an error; `FRAMES_LOST` is the one that matters, and this
    /// count says why it stayed at zero.
    static RECEIPTS_TAKEN: AtomicU64 = AtomicU64::new(0);

    /// One word of a receipt. Volatile, the way the directory page's own words are
    /// read: the frame is heap memory this module writes with plain stores.
    fn rc_word(p: *mut u64, at: usize) -> u64 {
        unsafe { core::ptr::read_volatile(p.add(at)) }
    }

    fn rc_put(p: *mut u64, at: usize, v: u64) {
        unsafe { core::ptr::write_volatile(p.add(at), v) };
    }

    /// A receipt frame this machine can reach, or null. A frame the hook refuses is
    /// not a receipt, and a chunk cannot sit on nothing.
    fn receipt(c: &Config, frame: u64) -> *mut u64 {
        checked_page(c, frame).unwrap_or(core::ptr::null_mut())
    }

    /// Take on debt, and pay it back. `high` is the only counter here that has to
    /// remember anything, so it is the one that reads its own sum back.
    fn owed_add(row: &Chain, n: usize, chained: bool) {
        let now = row.owed.fetch_add(n, Ordering::Relaxed) + n;
        if chained {
            row.chained.fetch_add(n, Ordering::Relaxed);
        }
        row.high.fetch_max(now, Ordering::Relaxed);
    }

    fn owed_sub(row: &Chain, n: usize, chained: bool) {
        row.owed.fetch_sub(n, Ordering::Relaxed);
        if chained {
            row.chained.fetch_sub(n, Ordering::Relaxed);
        }
    }

    /// What came of a removal's frames. The first three add to the frame count; the
    /// fourth says how much of the second one is sitting on a heap receipt rather than
    /// in `.bss`, and the last is the number a machine should never see grow.
    #[derive(Default, Debug, PartialEq, Eq)]
    pub struct Outcome {
        pub held: usize,
        pub deferred: usize,
        pub overflowed: usize,
        pub lost: usize,
    }

    /// Hold the frames a removal freed until every core named by `mask` has
    /// answered past `seq`, with nowhere to hold them being a reason to keep them,
    /// never a reason to wait. This is the whole of the waiting policy, and it is
    /// here rather than in `mmu.rs` because it is the engine's own exhaustion:
    ///
    /// 1. poll this core's backlog, which is what an answer between two removals was
    ///    for: answered batches go to `give`, unanswered ones look for batch room;
    /// 2. chunk the frames by [`DEFER_FRAMES`] and put each chunk in a quarantine
    ///    batch ([`hold`]) - up to [`BATCHES`] lock swaps and a KiB copied. A chunk
    ///    that finds no room polls once more before it moves on, because the room an
    ///    answer has just made is the cheapest place for it;
    /// 3. a chunk with no batch room goes onto this core's deferred list
    ///    ([`DEFER_SLOTS`] batches of [`DEFER_FRAMES`] frames, statically sized,
    ///    512 frames and 2 MiB per core, 4 KiB of `.bss`), keyed with the same
    ///    `(seq, mask)` so nobody can free it against the wrong range;
    /// 4. a chunk that finds the static list full goes on this core's chain of heap
    ///    receipts ([`chain_push`]), which is bounded by nothing but the frames it is
    ///    waiting for: 8 bytes a frame, one page per 508, and one allocation. Together
    ///    the tiers hold as much as a removal can free, which is why a big unmap - a
    ///    window surface is nine MiB, and double buffered - costs memory and not
    ///    pages;
    /// 5. a chunk that cannot be written down at all, because the machine refused the
    ///    frame for a receipt and had already refused the armed one, is lost: counted,
    ///    and reported by the caller. Pages nobody can prove safe are not given to
    ///    anybody, and a machine short of a few pages is still a machine - whereas a
    ///    core 0 spun on an answer that has not come is a frozen desktop, the one
    ///    failure this kernel does not allow (CLAUDE.md). A refusal that reaches here
    ///    is a heap with no 4 KiB hole and no relief to be had, which costs every
    ///    allocator in the kernel a failure, not only this one.
    ///
    /// `give` is how a finished batch reaches the allocator. Call this on the core
    /// that did the removal, in the same turn: it keys the batch on this core's last
    /// announcement, and a batch keyed on the wrong mask frees pages whose
    /// translations are still live somewhere. A release deferred to *another* core
    /// carries its own `(seq, mask)` here; the backlog is per core and does that
    /// bookkeeping only for the same core's later turns.
    pub fn hold_or_defer(
        core: usize,
        seq: u64,
        mask: u64,
        frames: &[u64],
        mut give: impl FnMut(u64),
    ) -> Outcome {
        let mut out = Outcome::default();
        if seq == 0 || mask == 0 || frames.is_empty() {
            return out;
        }
        poll_deferred(core, &mut give);
        let mut at = 0usize;
        while at < frames.len() {
            let n = (frames.len() - at).min(DEFER_FRAMES);
            let chunk = &frames[at..at + n];
            let mut held = hold(core, seq, mask, chunk);
            if !held {
                QUARS_FULL.fetch_add(1, Ordering::Relaxed);
                poll_deferred(core, &mut give);
                held = hold(core, seq, mask, chunk);
            }
            if held {
                out.held += n;
            } else if defer(core, seq, mask, chunk) {
                out.deferred += n;
            } else if chain_push(core, seq, mask, chunk) {
                out.deferred += n;
                out.overflowed += n;
            } else {
                DEFER_FULL.fetch_add(1, Ordering::Relaxed);
                out.lost += n;
                FRAMES_LOST.fetch_add(n as u64, Ordering::Relaxed);
            }
            at += n;
            // One drain per chunk is what makes the next chunk's `hold` likely to
            // work, and it is what gives an answered batch its frames back.
            drain(&mut give);
        }
        out
    }

    /// Queue a chunk this core will try again. False when every static batch is full,
    /// which is the reason to reach for a receipt rather than the reason to lose
    /// anything.
    fn defer(core: usize, seq: u64, mask: u64, frames: &[u64]) -> bool {
        debug_assert!(frames.len() <= DEFER_FRAMES, "hold_or_defer chunks by DEFER_FRAMES");
        let Some(row) = DEFERRED.get(core) else {
            return false;
        };
        let taken = |at: usize, n: usize| -> bool {
            let slot = &row.0[at];
            if n == 0 {
                slot.seq.store(seq, Ordering::Relaxed);
                slot.mask.store(mask, Ordering::Relaxed);
            }
            for (i, f) in frames.iter().enumerate() {
                slot.frames[n + i].store(*f, Ordering::Relaxed);
            }
            slot.n.store(n + frames.len(), Ordering::Release);
            if let Some(chain) = CHAIN.get(core) {
                owed_add(chain, frames.len(), false);
            }
            true
        };
        for (at, slot) in row.0.iter().enumerate() {
            let n = slot.n.load(Ordering::Relaxed);
            let same = slot.seq.load(Ordering::Relaxed) == seq && slot.mask.load(Ordering::Relaxed) == mask;
            if n == 0 || (same && n + frames.len() <= DEFER_FRAMES) {
                return taken(at, n);
            }
        }
        false
    }

    /// Put a chunk on this core's chain of receipts, on the tail if the tail was
    /// written for the same removal and has room, and on a new receipt otherwise - two
    /// removals never share one, because the earlier answer would free the later
    /// one's frames. False only when the machine cannot spare the frame: the last
    /// resort, and the only way left to lose a page.
    ///
    /// The frame for a receipt is taken from the caller's allocator, which is the one
    /// allocation this waiting policy makes. It is reachable from `mmu::reclaim` and
    /// that is safe: the same call already frees frames with `give`, so it runs with
    /// the allocator's lock not held, on a thread, outside any interrupt, and the
    /// heap's own relief is a coalesce of its free lists rather than a call back into
    /// anybody. It costs one 4 KiB page per 508 frames, and `alloc_zeroed` of a 4 KiB
    /// block is the allocator's cheapest path - the same call a root table costs.
    fn chain_push(core: usize, seq: u64, mask: u64, frames: &[u64]) -> bool {
        let Some(c) = config() else { return false };
        let Some(row) = CHAIN.get(core) else { return false };
        debug_assert!(frames.len() <= OVERFLOW_SLOTS, "a chunk is DEFER_FRAMES, well inside a receipt");
        let tail = row.tail.load(Ordering::Acquire);
        let tp = if tail == 0 {
            core::ptr::null_mut()
        } else {
            let p = receipt(c, tail);
            // A tail this core cannot reach is a chain it cannot extend without moving
            // the head, and moving the head drops every frame on it.
            if p.is_null() {
                return false;
            }
            p
        };
        if !tp.is_null()
            && rc_word(tp, RC_SEQ) == seq
            && rc_word(tp, RC_MASK) == mask
            && (rc_word(tp, RC_N) as usize) + frames.len() <= OVERFLOW_SLOTS
        {
            let n = rc_word(tp, RC_N) as usize;
            for (i, f) in frames.iter().enumerate() {
                rc_put(tp, RC_FIRST + n + i, *f);
            }
            rc_put(tp, RC_N, (n + frames.len()) as u64);
            owed_add(row, frames.len(), true);
            return true;
        }
        // A frame already armed is tried before the allocator, so that the loss path
        // below needs the heap to have refused twice in a row on this core.
        let mut frame = row.spare.swap(0, Ordering::AcqRel);
        if frame == 0 {
            frame = match (c.hooks.take)() {
                Some(f) => f,
                None => return false,
            };
        }
        let p = receipt(c, frame);
        if p.is_null() {
            (c.hooks.give)(frame);
            return false;
        }
        rc_put(p, RC_SEQ, seq);
        rc_put(p, RC_MASK, mask);
        rc_put(p, RC_NEXT, 0);
        for (i, f) in frames.iter().enumerate() {
            rc_put(p, RC_FIRST + i, *f);
        }
        // The count last, and the link after it: a walk that reads a receipt can
        // always trust the frames it is about to free to have been written first.
        rc_put(p, RC_N, frames.len() as u64);
        if tp.is_null() {
            row.head.store(frame, Ordering::Release);
        } else {
            rc_put(tp, RC_NEXT, frame);
        }
        row.tail.store(frame, Ordering::Release);
        row.receipts.fetch_add(1, Ordering::Relaxed);
        RECEIPTS_TAKEN.fetch_add(1, Ordering::Relaxed);
        owed_add(row, frames.len(), true);
        true
    }

    /// Try this core's backlog again, on purpose: the same poll [`hold_or_defer`]
    /// runs on the way in, for a caller that has just seen an answer arrive and has
    /// nothing of its own to hand over. Bounded work, no waiting: at most
    /// [`DEFER_SLOTS`] batches settled and [`OVERFLOW_SCAN`] receipts freed.
    pub fn poll(core: usize, give: impl FnMut(u64)) {
        poll_deferred(core, give);
    }

    /// Give this core back whatever it is done waiting for, and move what it is not
    /// done waiting for where it can be given back later. Bounded: [`DEFER_SLOTS`]
    /// static batches and [`OVERFLOW_SCAN`] receipts, and when this core owes nothing
    /// the whole call is one load of a line this core wrote last turn.
    ///
    /// Room appears when a core answers a shootdown, which is why this is worth doing
    /// on every removal rather than on a timer. An answered batch goes straight to
    /// `give` and not via the quarantine: the frames are owed to the allocator, and
    /// the quarantine is a wait rather than a till. That is also what stops a burst
    /// choking on its own backlog - a deferred chunk leaves the moment it may, so the
    /// static batch the next chunk wants is already free.
    fn poll_deferred(core: usize, mut give: impl FnMut(u64)) {
        let Some(chain) = CHAIN.get(core) else {
            return;
        };
        if chain.owed.load(Ordering::Relaxed) == 0 {
            return;
        }
        let Some(c) = config() else {
            return;
        };
        if let Some(row) = DEFERRED.get(core) {
            for slot in row.0.iter() {
                let n = slot.n.load(Ordering::Acquire);
                if n == 0 {
                    continue;
                }
                let (seq, mask) = (slot.seq.load(Ordering::Relaxed), slot.mask.load(Ordering::Relaxed));
                if answered(seq, mask) {
                    for f in slot.frames[..n].iter() {
                        let f = f.swap(0, Ordering::Relaxed);
                        if f != 0 {
                            give(f);
                        }
                    }
                    slot.n.store(0, Ordering::Release);
                    owed_sub(chain, n, false);
                    continue;
                }
                let mut chunk = [0u64; DEFER_FRAMES];
                for (i, at) in chunk[..n].iter_mut().enumerate() {
                    *at = slot.frames[i].load(Ordering::Relaxed);
                }
                if hold(core, seq, mask, &chunk[..n]) {
                    slot.n.store(0, Ordering::Release);
                    for f in slot.frames[..n].iter() {
                        f.store(0, Ordering::Relaxed);
                    }
                    owed_sub(chain, n, false);
                }
            }
        }
        // The chain, oldest first, at most OVERFLOW_SCAN receipts. Receipts are freed
        // from the middle rather than only off the head: each waits on its own mask,
        // and an old one held up by a slow core must not hold up a new one that has
        // been answered.
        let mut prev = 0u64;
        let mut prev_p: *mut u64 = core::ptr::null_mut();
        let mut frame = chain.head.load(Ordering::Acquire);
        let mut seen = 0usize;
        while frame != 0 && seen < OVERFLOW_SCAN {
            seen += 1;
            let p = receipt(c, frame);
            if p.is_null() {
                break;
            }
            let (seq, mask) = (rc_word(p, RC_SEQ), rc_word(p, RC_MASK));
            let n = (rc_word(p, RC_N) as usize).min(OVERFLOW_SLOTS);
            let next = rc_word(p, RC_NEXT);
            if !answered(seq, mask) {
                prev = frame;
                prev_p = p;
                frame = next;
                continue;
            }
            for i in 0..n {
                let f = rc_word(p, RC_FIRST + i);
                rc_put(p, RC_FIRST + i, 0);
                if f != 0 {
                    give(f);
                }
            }
            if prev_p.is_null() {
                chain.head.store(next, Ordering::Release);
            } else {
                // `prev_p` is a receipt this walk reached in this call, so it is
                // still ours and still writable; the link that pointed at the page
                // about to be given back is the first thing that changes.
                rc_put(prev_p, RC_NEXT, next);
            }
            if chain.tail.load(Ordering::Relaxed) == frame {
                chain.tail.store(prev, Ordering::Release);
            }
            (c.hooks.give)(frame);
            chain.receipts.fetch_sub(1, Ordering::Relaxed);
            owed_sub(chain, n, true);
            frame = next;
        }
        // Arm the next receipt while there is a chain at all, so the page is taken
        // when there is one to take rather than at the instant of need. One frame per
        // core, kept only by a core that has had to reach for the heap.
        if chain.head.load(Ordering::Relaxed) != 0
            && chain.spare.load(Ordering::Relaxed) == 0
            && let Some(f) = (c.hooks.take)()
        {
            chain.spare.store(f, Ordering::Release);
        }
    }

    /// How many frames are on the static deferred lists, which is what the tests
    /// watch. [`backlog`] adds the receipts, which is what a stress line should print
    /// next to the quarantine's own count.
    pub fn deferred() -> usize {
        DEFERRED.iter().map(|r| r.0.iter().map(|s| s.n.load(Ordering::Relaxed)).sum::<usize>()).sum()
    }

    /// Everything the waiting policy is holding outside the quarantine: the static
    /// batches, the frames on receipts, the receipt pages in use now, the deepest
    /// backlog one core has ever owed, and the receipt pages taken since the reset.
    #[derive(Clone, Copy, Default, Debug)]
    pub struct Backlog {
        pub deferred: usize,
        pub chained: usize,
        pub receipts: usize,
        pub high: usize,
        pub taken: u64,
    }

    pub fn backlog() -> Backlog {
        Backlog {
            deferred: deferred(),
            chained: CHAIN.iter().map(|r| r.chained.load(Ordering::Relaxed)).sum(),
            receipts: CHAIN.iter().map(|r| r.receipts.load(Ordering::Relaxed)).sum(),
            high: CHAIN.iter().map(|r| r.high.load(Ordering::Relaxed)).max().unwrap_or(0),
            taken: RECEIPTS_TAKEN.load(Ordering::Relaxed),
        }
    }

    /// Where the waiting policy has had to give up: batches that found the
    /// quarantine full, chunks that found the deferred list full, and the frames lost
    /// to the second of those. Never reset.
    pub fn reclaim_counts() -> (u64, u64, u64) {
        (
            QUARS_FULL.load(Ordering::Relaxed),
            DEFER_FULL.load(Ordering::Relaxed),
            FRAMES_LOST.load(Ordering::Relaxed),
        )
    }

    /// What this core's CR3 last held, as reported by the core that wrote it: the
    /// directory whose root table the silicon may still be translating through.
    pub fn loaded(core: usize) -> u64 {
        ROWS.get(core).map_or(0, |r| r.loaded.load(Ordering::Acquire))
    }

    /// Report that this core has now loaded `dir`'s root (the kernel's own for
    /// `dir` 0) into CR3. Called by whoever did the write, straight after it, and
    /// [`switch_and_load`] is the only way any of them should need to: the record
    /// may lag a switch, never run ahead of one, because a core that believes a
    /// table is loaded when it is not merely defers a release, while the opposite
    /// error frees a table somebody is standing on.
    pub fn note_loaded(core: usize, dir: u64) {
        let Some(row) = ROWS.get(core) else {
            return;
        };
        row.loaded.store(dir, Ordering::Release);
        drain_held(row, core);
    }

    /// Hand back the roots a row was holding over, which the caller has just made
    /// dead in the ordinary sense by moving this core's CR3 somewhere else: a table
    /// that could not be freed while it was the one under the core's own feet is now
    /// an ordinary dead root, and it goes where `release_stale` would have sent it.
    fn drain_held(row: &Row, core: usize) {
        for slot in row.defer.iter() {
            let held = slot.swap(0, Ordering::AcqRel);
            if held == 0 {
                continue;
            }
            if let Some(c) = config() {
                release_root(c, held);
                bump(core, S_RECLAIM);
            }
        }
    }

    /// The switch, the write and the record of both, in that order: what every
    /// caller in `mmu.rs` owes the engine. The Decision is returned unchanged so a
    /// caller can still count hits and pay the flush the answer asks for.
    pub fn switch_and_load(core: usize, dir: u64) -> Decision {
        let d = switch(core, dir);
        if d.cr3 != 0 {
            unsafe { tlb::reload_cr3(d.cr3) };
            note_loaded(core, dir);
        }
        d
    }

    /// A root that only a pinned entry remembers goes on this row's shelf instead of
    /// into the ring, and comes off it at the next reported write. False when the
    /// shelf is full, which needs three directories pinned on one row and cannot
    /// happen while `pinned` answers for at most two; a caller that gets false keeps
    /// the frame with the page, which is where a root lives anyway.
    fn hold_root(core: usize, root: u64) -> bool {
        let Some(row) = ROWS.get(core) else {
            return false;
        };
        for slot in row.defer.iter() {
            let now = slot.load(Ordering::Acquire);
            if now == root {
                return true;
            }
            if now != 0 {
                continue;
            }
            if slot.compare_exchange(now, root, Ordering::AcqRel, Ordering::Relaxed).is_ok() {
                return true;
            }
        }
        false
    }

    /// Whether this core may still be answering for `dir`: by its own claim, or by
    /// the record of what it loaded. Two directories at the most, and they are the
    /// two a release must not touch until this core has moved off them.
    fn pinned(row: &Row, dir: u64) -> bool {
        dir != 0 && (row.cur.load(Ordering::Acquire) == dir || row.loaded.load(Ordering::Acquire) == dir)
    }

    /// A root table waiting to be given to the next program.
    pub fn parked() -> usize {
        ROOT_N.load(Ordering::Acquire)
    }

    /// How many frames are waiting, for the counters and the tests.
    pub fn quarantined() -> usize {
        BATCH.iter().map(|b| b.n.load(Ordering::Relaxed)).sum()
    }

    /// The last reference to an address space has gone, and every core has been
    /// made to let go of its window: forget the cache entry, refuse any later
    /// hit on the page by clearing the token, and hand the root table back.
    /// Nothing else may free a root, and nothing else may load one after this.
    pub fn retire(core: usize, dir: u64) {
        let_go(core, dir, true);
    }

    /// [`retire`], and the same for a directory this core had parked, which is the
    /// case `queue` is false for: a drain never parks anything on another core.
    ///
    /// Every core that ran the directory got its own parking entry from [`eject`]
    /// before the first of them could drain. A second entry from here could only
    /// come late: this core saw the other one still on the directory, the other one
    /// stepped off, tore the root down, emptied its slot and answered the release,
    /// and only then did the entry arrive. Nobody was owed that answer any more, so
    /// the directory page went back to the heap with a teardown still waiting for
    /// it, which later cleared two words of another program's page and gave the
    /// ring a root read out of its data (17 Dec, mt-pthread-exit-cancel on two
    /// cores). A core seen on the directory here drains it itself, and if each of
    /// two cores saw the other, the last answer does it: `task::free_deferred`
    /// calls [`retire`] once nobody holds the directory.
    fn let_go(core: usize, dir: u64, queue: bool) {
        if dir == 0 {
            return;
        }
        // A core cannot hand back the table it is standing on: the table is
        // zeroed and reused by the next program, and an instruction fetch or an
        // interrupt in that window would fault through a map that is not there
        // any more. Step off first, which is one CR3 write and the same thing
        // a switch away costs.
        if let Some(row) = ROWS.get(core) {
            step_off(core, row, dir);
            purge(row, dir);
        }
        // A foreign row that still runs this root is a core standing on it, and a CR3
        // write on this core cannot move that one: stepping it off here would clear
        // the claim while the other core went on running the table, its own drain
        // would find nothing to step off, and the teardown below would hand back a
        // table still loaded in its CR3 for the next build_root to zero under it. Park
        // it instead, so that core's drain does the step off where it counts - the
        // same division of labour `eject` has, for the same reason. Every such row,
        // not the first one found: the release contract asks every core that was
        // running the window, and parking one of two cores standing on a table would
        // free it under the other.
        //
        // A foreign row that merely *cached* the directory gets the opposite
        // treatment, and the entry is dropped here. The root it names is the one
        // `teardown` is about to release, so an entry left behind is a reference
        // nobody counts any more, and the ring gives the frame straight back out:
        // that is how a retired root turns up as the live table of the next program,
        // a thousand instructions and one scheduler decision away from the core that
        // still has the entry. Dropping it costs that core one cold load, and it is
        // the core that did not get the release IPI: see [`purge_cached`] for why a
        // foreign hand may write this word and nothing else.
        let mut running = false;
        for (other, row) in ROWS.iter().enumerate() {
            if other == core {
                continue;
            }
            if pinned(row, dir) {
                if queue {
                    push_park(other, dir);
                }
                running = true;
            } else {
                purge_cached(row, dir);
            }
        }
        if running {
            return;
        }
        teardown(dir);
    }

    /// Stand a core off a directory, if it is standing on it: the table is about to
    /// be zeroed and handed to the next program, and an instruction fetch or an
    /// interrupt inside that window would translate through a map that is not there.
    /// One CR3 write, the same one a switch away costs, and the reason a core may
    /// never be handed back the table it is running.
    /// Move this core off `dir` and onto its kernel root, and record both. Called
    /// only from the core that owns `row`: a CR3 write executes where it is issued,
    /// so no other core can do this on its behalf, which is why `retire` parks a
    /// foreign row instead of stepping it off.
    fn step_off(core: usize, row: &Row, dir: u64) {
        if row.cur.load(Ordering::Acquire) != dir {
            return;
        }
        let tagged = row.path.load(Ordering::Relaxed) != 0;
        row.cur.store(0, Ordering::Release);
        let cr3 = config().map_or(0, |c| (c.hooks.kernel_cr3)() & FRAME);
        unsafe { tlb::reload_cr3(cr3_for(cr3, if tagged { PCID_KERNEL } else { 0 }, false)) };
        // The silicon moved, so the record moves with it and the shelf can go: this
        // is the order a parked teardown depends on - step the core off, drop the
        // record of what it held, and only then read the page and free the table.
        row.loaded.store(0, Ordering::Release);
        drain_held(row, core);
    }

    /// Forget this core's cache entries for a directory, so nothing can hit its
    /// translations or its id after its root is gone.
    fn purge(row: &Row, dir: u64) {
        for e in row.cache.iter() {
            if e.dir.load(Ordering::Relaxed) == dir {
                e.dir.store(0, Ordering::Relaxed);
                e.token.store(0, Ordering::Relaxed);
            }
        }
    }

    /// Drop a cached entry for `dir` from *another* core's row, for [`retire`].
    ///
    /// An entry has one writer, its own core, so this is a compare-and-exchange on
    /// the one word every reader gates on and not a store: if the owning core filled
    /// the slot in the meantime the word there names another directory and the CAS
    /// fails; if it re-claimed *this* one then its publish lands after ours, because
    /// it writes `dir` last and with the token it read from the page, and the entry
    /// stands as the current one - which is what it was about to build anyway.
    /// Nothing but `dir` is written. `dir == 0` reads as empty to `lookup`,
    /// `free_slot`, `held_ids` and `release_stale` alike, so the token and root
    /// words behind it are inert, and a reader that took `dir` a moment before the
    /// CAS has [`root_is_free`] in front of it. `cur` is never touched from outside:
    /// that word is a core's own answer to what its CR3 holds, and moving it from
    /// here would strand a running program with no claim.
    fn purge_cached(row: &Row, dir: u64) {
        for e in row.cache.iter() {
            if e.dir.load(Ordering::Relaxed) != dir {
                continue;
            }
            let _ = e.dir.compare_exchange(dir, 0, Ordering::AcqRel, Ordering::Relaxed);
        }
    }

    /// Refuse any later hit on this directory - the token word is what a cache entry
    /// is checked against - and give the root table back to the ring.
    ///
    /// The root is the only frame the engine owns. Everything the root's window slot
    /// names - the directory page and every table below it - belongs to the task
    /// layer's `Space` (`dir: Block`, `tables: Vec<Block>`), which frees it on drop
    /// on both ports. A walk here that handed those tables back too (gap 9, 14 Dec)
    /// freed each of them twice, once here and once in `Block::drop`, and it walked
    /// the engine's own words in the directory page (`gen_at` is a counter, and an odd
    /// one reads as a present entry) as if they were tables. Do not reintroduce it:
    /// a leak of window tables is the task layer's to fix, never the engine's.
    ///
    /// The root word is taken with one exchange: two cores that each had the
    /// directory parked may arrive here together, and a read followed by a store
    /// let both of them hand the same table back.
    fn teardown(dir: u64) {
        let Some(c) = config() else {
            return;
        };
        put_word(dir, c.token_at, 0);
        let cell = unsafe { AtomicU64::from_ptr((dir as usize + c.root_at * 8) as *mut u64) };
        let root = cell.swap(0, Ordering::AcqRel) & FRAME;
        if root != 0 {
            release_root(c, root);
        }
    }

    /// Set in a park slot while the release it names is being carried out. The
    /// slot keeps the directory's number until the last write to its page is done,
    /// because [`held_by`] is what tells `Mm::drop` whether that page may be freed:
    /// a drain that emptied the slot first left a gap in which the page went back
    /// to the heap, and the teardown then read a root table's address out of
    /// somebody else's data and the next program zeroed it (15 Dec, cseccomp). A
    /// directory is page aligned, so bit 0 is free.
    const TEARING: u64 = 1;

    /// Take a parked release for this caller alone. False when the slot is empty
    /// or somebody else is already carrying it out.
    fn claim_park(slot: &AtomicU64, dir: u64) -> bool {
        dir != 0 && dir & TEARING == 0 && slot.compare_exchange(dir, dir | TEARING, Ordering::AcqRel, Ordering::Relaxed).is_ok()
    }

    /// Stand every core running this directory off it and defer its release to that
    /// core's own next switch or next shootdown answer. Returns whether any core was
    /// running it, which is all the caller has to know: there is no wait in this
    /// call and none belongs in the caller, however long the core takes.
    ///
    /// The window in which a core runs a directory it has been told to let go of is
    /// one CR3 write wide, and once it is off, nothing on that processor can reach
    /// the tables, so their freedom can wait for a moment when the core is not busy
    /// for someone else. A parked directory is not yet torn down: its token still
    /// says valid, which is what lets a task woken before the drain pick the same
    /// root up again warm.
    ///
    /// `here` is the core making the call. Only its own row is stepped off now:
    /// the step off is a CR3 write, and a CR3 write lands on the processor that
    /// executes it. Stepping another core's row from here would clear that row's
    /// claim while the other core went on running the root, so its own drain would
    /// see nothing to step off and hand back the table still loaded in its CR3,
    /// for the next `build_root` on that core to take off the ring and zero under
    /// it (the 12-second triple fault of 14 Dec). A foreign row keeps its claim
    /// and is only parked; the drain on that core does the step off where it counts.
    /// The rows that still hold `dir`: claimed, loaded, or parked for a
    /// teardown that will read and write the directory page.
    pub fn held_by(dir: u64) -> u64 {
        if dir == 0 {
            return 0;
        }
        ROWS.iter().enumerate().fold(0u64, |m, (c, r)| {
            let parked = r.park.iter().any(|p| p.load(Ordering::Acquire) & !TEARING == dir);
            m | (((pinned(r, dir) || parked) as u64) << c)
        })
    }

    pub fn eject(here: usize, dir: u64) -> bool {
        if dir == 0 {
            return false;
        }
        let mut running = false;
        for (core, row) in ROWS.iter().enumerate() {
            if !pinned(row, dir) {
                continue;
            }
            running = true;
            if core == here {
                step_off(core, row, dir);
            }
            push_park(core, dir);
        }
        running
    }

    /// Release every directory this core has parked, here and now, on this core.
    /// For a caller about to free something the parked teardown still reads (the
    /// directory page holds the root and token words): drain first, then free.
    pub fn drain_parked_here(core: usize) {
        drain_parked(core, 0);
    }

    /// One directory this core was stepped off and has not let go of, torn down on
    /// the way out. For a caller that has a pointer of its own to clear once the
    /// memory is really free (`smp.rs` and the directory it keeps for a core); the
    /// drain `switch` and `on_shootdown` do takes them all without being asked.
    pub fn parked_release(core: usize) -> Option<u64> {
        let row = ROWS.get(core)?;
        for p in row.park.iter() {
            let d = p.load(Ordering::Acquire);
            if claim_park(p, d) {
                let_go(core, d, false);
                p.store(0, Ordering::Release);
                return Some(d);
            }
        }
        None
    }

    /// How many releases a core is holding. Two is full.
    pub fn parked_releases(core: usize) -> usize {
        ROWS.get(core).map_or(0, |r| {
            r.park.iter().filter(|p| p.load(Ordering::Relaxed) != 0).count()
        })
    }

    /// Park a release for `core`'s own drain to run on its own core. False when its
    /// slots are full and the oldest of them is a directory that core may still be
    /// standing on: the caller must then leave everything alone, because the release
    /// is the thing that cannot be honoured here, not the parking.
    fn push_park(core: usize, dir: u64) -> bool {
        let Some(row) = ROWS.get(core) else {
            teardown(dir);
            return true;
        };
        for p in row.park.iter() {
            if p.load(Ordering::Acquire) & !TEARING == dir {
                return true;
            }
        }
        for p in row.park.iter() {
            if p.compare_exchange(0, dir, Ordering::AcqRel, Ordering::Relaxed).is_ok() {
                bump(core, S_KEPT);
                return true;
            }
        }
        let at = row.park_at.fetch_add(1, Ordering::Relaxed) % PARK_SLOTS;
        let old = row.park[at].load(Ordering::Acquire);
        {
            // Two directories stepped off one core with nothing in between: the
            // older one goes now, which is what parking exists to postpone and not
            // what it exists to prevent. It may be torn down only when that core is
            // demonstrably off it, and "demonstrably" is its own claim and its own
            // record of what it loaded - both read here, neither written here. The
            // previous revision called `step_off` on this row from the releasing
            // core, which cannot do what it looks like: a CR3 write executes on the
            // core that issues it, so it moved the *caller* off its own root while
            // the core actually standing on `old` stayed on it, and the teardown
            // below handed that table to the ring under it.
            if old == 0 || pinned(row, old & !TEARING) || !claim_park(&row.park[at], old) {
                return false;
            }
            // Another row may hold it too, and then the table is that core's to
            // give back: it may be standing on it.
            if held_by(old) & !(1u64 << core) == 0 {
                teardown(old);
            }
        }
        row.park[at].store(dir, Ordering::Release);
        bump(core, S_KEPT);
        true
    }

    /// Release everything this core parked, except the directory it is about to load:
    /// a task resumed before the drain is the same task that was stepped off, and
    /// tearing its root down while `switch` hands it back would take the table out
    /// from under the CR3 write.
    fn drain_parked(core: usize, skip: u64) {
        let Some(row) = ROWS.get(core) else {
            return;
        };
        for p in row.park.iter() {
            let d = p.load(Ordering::Acquire);
            if d != 0 && d == skip {
                let _ = p.compare_exchange(d, 0, Ordering::AcqRel, Ordering::Relaxed);
                continue;
            }
            if claim_park(p, d) {
                let_go(core, d, false);
                p.store(0, Ordering::Release);
            }
        }
    }
}
