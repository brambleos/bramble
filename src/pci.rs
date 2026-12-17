#![allow(dead_code)] // not wired into the kernel until the Wyse drivers arrive

// Generic PCI: config access, enumeration, BAR sizing, capabilities, MSI and
// MSI-X. Allocation-free; the table holds CAP functions and the walk reports
// what it had to leave out. Every loop over data the firmware supplied is
// bounded.
//
// The 5070 takes its base, segment and bus range from the ACPI MCFG table, so
// one Ecam covers one segment. Only msi_message is Intel-specific.
//
// Multi-core. Enumeration runs once, on the core that brings the bus up, and
// the table it fills is read-only afterwards: two cores scanning the same bus
// would both size the same BARs and race on it, and there is nothing to gain.
// What runs on any core is the per-function programming - enable, disable,
// INTx disable, MSI and MSI-X. Each of those reads a register, changes it and
// writes it back, and config space has no atomic or-compare-and-swap, so two
// cores doing it at once can lose one change. Every such sequence here is
// bracketed by Config::acquire and Config::release, and the Config owns the
// lock: an ECAM window needs nothing per access, so the lock is the caller's
// &mut over the segment (the kernel keeps each MCFG window in one spinlock)
// and the bracket is empty; the legacy 0xCF8/0xCFC index and data ports are a
// two-step sequence, so that implementation locks its own accesses too, by depth
// count because the layer calls them with the bracket already held, or two cores
// interleave their pairs. A bracket costs one uncontended spinlock, tens of
// cycles, on paths that run when a driver comes up or reshuffles its queues -
// never per interrupt, per packet or per frame.
//
// No message ever defaults to a core. msi_message and Message::to_core take the
// APIC id of the core that is to answer, program_msi takes how many vectors
// that core gets, and every MSI-X entry carries its own message, so one
// function can serve four cores from one device with no core 0 in the middle.

use core::fmt::Write;
use core::ptr::{read_volatile, write_volatile};

/// Functions one scan keeps. More than this is reported, not kept.
pub const CAP: usize = 64;

const DEVICES: u8 = 32;
const FUNCTIONS: u8 = 8;
const SLOTS: usize = 6; // BAR slots in a type 0 header
const CAPABILITIES: usize = 48; // capability entries read per function

// Command register bits.
pub const COMMAND_IO: u16 = 1 << 0;
pub const COMMAND_MEMORY: u16 = 1 << 1;
pub const COMMAND_BUS_MASTER: u16 = 1 << 2;
pub const COMMAND_INTX_DISABLE: u16 = 1 << 10;
/// Both decoders, off while a BAR is sized.
const COMMAND_DECODE: u16 = COMMAND_IO | COMMAND_MEMORY;
const STATUS_CAPABILITIES: u16 = 1 << 4;

// Capability identifiers.
pub const CAPABILITY_POWER: u8 = 0x01;
pub const CAPABILITY_MSI: u8 = 0x05;
pub const CAPABILITY_EXPRESS: u8 = 0x10;
pub const CAPABILITY_MSIX: u8 = 0x11;

// MSI control bits. Only the enable bit and the message number take writes.
pub const MSI_ENABLE: u16 = 1;
const MSI_MESSAGE_NUMBER: u16 = 0b111 << 4;
const MSI_64_BIT: u16 = 1 << 7;
const MSI_MASKING: u16 = 1 << 8;

// MSI-X control bits, and the mask bit inside an entry's vector control word.
pub const MSIX_ENABLE: u16 = 1 << 15;
/// Masked as a whole, which is how a driver pauses a device's interrupts.
pub const MSIX_FUNCTION_MASK: u16 = 1 << 14;
pub const MSIX_VECTOR_MASKED: u32 = 1;

// Intel local APIC message address: the interrupt window every MSI write goes
// into, with the destination APIC id in bits 19:12 and nothing set in the
// redirection hint (bit 3) or destination mode (bit 2), so delivery is physical
// and to the one core named. Writing anywhere else reaches no interrupt
// controller at all and the device's interrupt never arrives.
pub const MSI_ADDRESS_BASE: u64 = 0xFEE0_0000;
/// Bits 19:12, the destination field, the only part of a local APIC message
/// address that varies from one core to the next.
const MSI_ADDRESS_DESTINATION: u64 = 0x000F_F000;

// Type 0 and type 1 header offsets.
const ID: u16 = 0x00;
const STATUS_COMMAND: u16 = 0x04;
const CLASS: u16 = 0x08;
const HEADER: u16 = 0x0C;
const BAR0: u16 = 0x10;
const BRIDGE_BUS: u16 = 0x18;
const BRIDGE_MEMORY: u16 = 0x20;
const BRIDGE_PREFETCH: u16 = 0x24;
const BRIDGE_PREFETCH_BASE_HIGH: u16 = 0x28;
const BRIDGE_PREFETCH_LIMIT_HIGH: u16 = 0x2C;
const CAPABILITY_POINTER: u16 = 0x34;
const INTERRUPT: u16 = 0x3C;

// One page: the smallest window a memory BAR can be given, and the alignment
// every assigned address obeys.
pub const PAGE_SIZE: u64 = 4096;

/// Config space access for one segment, dwords only.
///
/// A write takes `&mut self`, which is the proof that one core owns the window
/// for that access. Where two cores share a segment the `Config` lives behind a
/// lock and the caller holds it across a whole sequence; `acquire` and `release`
/// let the implementation take that lock itself, which is what an ECAM window
/// does not need per access and what the legacy 0xCF8/0xCFC ports do.
pub trait Config {
    fn read32(&self, bus: u8, dev: u8, func: u8, off: u16) -> u32;
    fn write32(&mut self, bus: u8, dev: u8, func: u8, off: u16, value: u32);

    /// Take the lock that covers a read-modify-write of one function's
    /// registers. Default: nothing, because the caller holds `&mut` and has
    /// taken the lock already, or because ECAM needs no lock of its own. An
    /// implementation that also locks inside `read32` and `write32` must count
    /// depth, since every sequence here calls those from inside a bracket.
    fn acquire(&mut self) {}

    /// Hand back the lock `acquire` took.
    fn release(&mut self) {}

    /// Half a dword. Config space is only really 8- and 16-bit writable, so a
    /// word write reads the dword, changes its half and writes it back.
    fn read16(&self, bus: u8, dev: u8, func: u8, off: u16) -> u16 {
        (self.read32(bus, dev, func, off & 0xFFC) >> if off & 2 == 0 { 0 } else { 16 }) as u16
    }

    fn write16(&mut self, bus: u8, dev: u8, func: u8, off: u16, value: u16) {
        let at = off & 0xFFC;
        let keep = self.read32(bus, dev, func, at);
        let value = if off & 2 == 0 {
            keep & 0xFFFF_0000 | value as u32
        } else {
            keep & 0x0000_FFFF | (value as u32) << 16
        };
        self.write32(bus, dev, func, at, value);
    }
}

/// One read-modify-write sequence, as far as the bus is concerned. The lock is
/// the `Config`'s own, so a caller that already holds the segment window for
/// itself is not charged for a second one; a 0xCF8/0xCFC implementation is where
/// the bracket really does work.
pub struct Guard<'a, C: Config + ?Sized> {
    cfg: &'a mut C,
}

impl<'a, C: Config + ?Sized> Guard<'a, C> {
    pub fn acquire(cfg: &'a mut C) -> Guard<'a, C> {
        cfg.acquire();
        Guard { cfg }
    }

    /// The config space, reachable only while the lock is held.
    pub fn config(&mut self) -> &mut C {
        self.cfg
    }
}

impl<C: Config + ?Sized> Drop for Guard<'_, C> {
    fn drop(&mut self) {
        self.cfg.release();
    }
}

/// A mapped window, for the MSI-X table and the pending-bit array. The offset
/// is from the start of the window, not a CPU address.
pub trait Mmio {
    fn read32(&self, offset: usize) -> u32;
    fn write32(&mut self, offset: usize, value: u32);
}

/// A mapped BAR read straight by the CPU; the offset is inside the BAR.
pub struct Reg(pub usize);

impl Mmio for Reg {
    fn read32(&self, offset: usize) -> u32 {
        unsafe { read_volatile((self.0 + offset) as *const u32) }
    }

    fn write32(&mut self, offset: usize, value: u32) {
        unsafe { write_volatile((self.0 + offset) as *mut u32, value) }
    }
}

/// Enhanced Configuration Access Method: one MCFG entry, base and bus range.
#[derive(Clone, Copy)]
pub struct Ecam {
    pub base: usize,
    pub bus_start: u8,
    pub bus_end: u8,
}

impl Ecam {
    pub const fn new(base: usize, bus_start: u8, bus_end: u8) -> Ecam {
        Ecam { base, bus_start, bus_end }
    }

    pub fn covers(&self, bus: u8) -> bool {
        bus >= self.bus_start && bus <= self.bus_end
    }

    /// The address of a register in the window: bus, device, function, offset.
    pub fn address(&self, bus: u8, dev: u8, func: u8, off: u16) -> usize {
        self.base
            + ((bus.wrapping_sub(self.bus_start) as usize) << 20
                | (dev as usize) << 15
                | (func as usize) << 12
                | (off & 0xFFC) as usize)
    }
}

impl Config for Ecam {
    fn read32(&self, bus: u8, dev: u8, func: u8, off: u16) -> u32 {
        if !self.covers(bus) || dev >= DEVICES || func >= FUNCTIONS {
            return 0xFFFF_FFFF; // nothing here, so the caller moves on
        }
        unsafe { read_volatile(self.address(bus, dev, func, off) as *const u32) }
    }

    fn write32(&mut self, bus: u8, dev: u8, func: u8, off: u16, value: u32) {
        if !self.covers(bus) || dev >= DEVICES || func >= FUNCTIONS {
            return;
        }
        unsafe { write_volatile(self.address(bus, dev, func, off) as *mut u32, value) }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum BarKind {
    /// The slot holds nothing.
    Absent,
    /// Upper half of the 64-bit memory BAR in the slot before this one.
    High,
    Io,
    Mem32,
    Mem64,
    Pref32,
    Pref64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Bar {
    pub kind: BarKind,
    /// Address firmware assigned; 0 means unassigned.
    pub addr: u64,
    /// Size in bytes, known even where no address was assigned.
    pub size: u64,
}

impl Bar {
    pub const ABSENT: Bar = Bar { kind: BarKind::Absent, addr: 0, size: 0 };

    pub fn assigned(&self) -> bool {
        self.addr != 0
    }

    pub fn memory(&self) -> bool {
        matches!(self.kind, BarKind::Mem32 | BarKind::Mem64 | BarKind::Pref32 | BarKind::Pref64)
    }

    pub fn io(&self) -> bool {
        self.kind == BarKind::Io
    }

    pub fn prefetch(&self) -> bool {
        matches!(self.kind, BarKind::Pref32 | BarKind::Pref64)
    }

    /// Bytes to map, at least one page.
    pub fn span(&self) -> u64 {
        self.size.max(4096)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Msi {
    pub offset: u8,
    /// 64-bit message address capable.
    pub wide: bool,
    /// Per-vector masking, so a mask register follows the message data.
    pub masking: bool,
    /// Vectors the function could ask for.
    pub vectors: u16,
}

impl Msi {
    /// Offset of the message data word: above the address, and above its upper
    /// half where the function has one.
    pub const fn data(&self) -> u16 {
        self.offset as u16 + if self.wide { 12 } else { 8 }
    }

    /// Offset of the per-vector mask bits, when the function has them. The
    /// pending bits sit four bytes below.
    pub const fn mask(&self) -> Option<u16> {
        if self.masking {
            Some(self.data() + 8)
        } else {
            None
        }
    }

    /// Offset of the per-vector pending bits, which only exist where the mask
    /// bits do.
    pub const fn pending(&self) -> Option<u16> {
        if self.masking {
            Some(self.data() + 4)
        } else {
            None
        }
    }

    /// Whether this function can be given a block of `count` messages starting
    /// at `first`: an address it can reach, a power-of-two block no bigger than
    /// the capability, and a first vector aligned to its own size, as the spec
    /// asks of an assigned block.
    pub fn serves(&self, first: Message, count: u8) -> bool {
        (self.wide || first.address <= u32::MAX as u64)
            && count.is_power_of_two()
            && u16::from(count) <= self.vectors
            && first.vector().is_multiple_of(count)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Msix {
    pub offset: u8,
    pub entries: u16,
    /// BAR slot holding the table, and its offset inside that BAR.
    pub table_bar: u8,
    pub table_offset: u32,
    pub pending_bar: u8,
    pub pending_offset: u32,
}

impl Msix {
    /// Bytes of table to map: four words per entry.
    pub const fn table_bytes(&self) -> usize {
        self.entries as usize * 16
    }

    /// Bytes of pending-bit array to read, one bit per entry.
    pub const fn pending_bytes(&self) -> usize {
        (self.entries as usize).div_ceil(32) * 4
    }

    /// Where entry `n` sits inside the table window.
    pub const fn entry(&self, n: usize) -> usize {
        self.table_offset as usize + n * 16
    }

    /// Whether the function has an entry `n`.
    pub const fn has(&self, n: usize) -> bool {
        n < self.entries as usize
    }
}

/// Where one message goes: the address the function writes and the data it
/// writes with, which on Intel is the APIC id of the core to answer it and the
/// vector to raise there. The fields are open so a caller using interrupt
/// remapping, or a different message form, can hand in its own pair; nothing
/// here ever fills in a core for a caller that did not say which one it wanted.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Message {
    pub address: u64,
    /// Bits 7:0 the vector, 10:8 delivery mode (000, fixed), bit 11 the
    /// redirection hint, bit 15 trigger mode (0, edge).
    pub data: u32,
}

impl Message {
    /// A message to `apic_id`'s local APIC, delivering `vector` on that core:
    /// physical destination, fixed delivery, edge triggered, no redirection
    /// hint, because the point of the exercise is the one core named.
    pub const fn to_core(apic_id: u8, vector: u8) -> Message {
        let (address, data) = msi_message(apic_id, vector);
        Message { address, data: data as u32 }
    }

    /// The core the message is aimed at, out of the destination field of a plain
    /// physical local APIC write. None whenever it is not one: interrupt
    /// remapping uses another address altogether, destination mode logical
    /// names a group and not a core, and a set redirection hint means "any
    /// core". Guessing would be worse than saying nothing.
    pub const fn core(&self) -> Option<u8> {
        if self.address & !MSI_ADDRESS_DESTINATION != MSI_ADDRESS_BASE {
            return None;
        }
        Some((self.address >> 12) as u8) // the eight bits the cast keeps are the destination field
    }

    /// The vector the message raises, as the low byte of the data word.
    pub const fn vector(&self) -> u8 {
        self.data as u8
    }

}

/// A window of address space a BAR may be placed in: start inclusive, end
/// exclusive, `prefetch` when it came from a bridge's prefetchable aperture,
/// and `owner` the table index of the bridge that reports it (`NO_OWNER` for a
/// window the caller vouches for itself). Only a function below the owning
/// bridge may be put in it - a bridge decodes its own aperture and nothing
/// above it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Hole {
    pub start: u64,
    pub end: u64,
    pub prefetch: bool,
    pub owner: usize,
}

/// The owner of a window nobody has to be below.
pub const NO_OWNER: usize = usize::MAX;

impl Hole {
    const EMPTY: Hole = Hole { start: 0, end: 0, prefetch: false, owner: NO_OWNER };

    pub const fn size(&self) -> u64 {
        self.end.saturating_sub(self.start)
    }

    /// Bytes reachable from a 32-bit BAR, which is everything below 4 GiB.
    fn size_low(&self) -> u64 {
        self.end.min(1 << 32).saturating_sub(self.start)
    }
}

/// Ranges no BAR may land on: the MCFG windows, RAM, the frame buffer and
/// every address a function was already given.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Range {
    pub start: u64,
    pub end: u64,
}

impl Range {
    const EMPTY: Range = Range { start: 0, end: 0 };

    fn overlaps(&self, start: u64, end: u64) -> bool {
        self.start < end && start < self.end
    }

    fn holds(&self, other: Hole) -> bool {
        self.start <= other.start && other.end <= self.end
    }
}

/// How many windows one pool keeps, and how many ranges it keeps out of them.
pub const MAX_HOLES: usize = 16;
pub const MAX_RESERVED: usize = 24;

/// The windows BARs may be assigned from, filled in by the boot code from the
/// apertures the bridges themselves report. Allocation-free and bounded: a
/// window that does not fit is refused, and `overflow` says the list was
/// already full.
#[derive(Clone, Copy, Debug)]
pub struct Pool {
    pub holes: [Hole; MAX_HOLES],
    pub n_holes: usize,
    pub reserved: [Range; MAX_RESERVED],
    pub n_reserved: usize,
    /// Something was offered that the lists could not hold, so the plan below
    /// is short of room rather than complete.
    pub overflow: bool,
}

impl Default for Pool {
    fn default() -> Self {
        Self::new()
    }
}

impl Pool {
    pub const fn new() -> Pool {
        Pool {
            holes: [Hole::EMPTY; MAX_HOLES],
            n_holes: 0,
            reserved: [Range::EMPTY; MAX_RESERVED],
            n_reserved: 0,
            overflow: false,
        }
    }

    /// Offer a window. False when it is empty, unaligned, already listed, or
    /// the list is full (which sets `overflow`).
    pub fn add(&mut self, hole: Hole) -> bool {
        if hole.size() < PAGE_SIZE || hole.start & (PAGE_SIZE - 1) != 0 {
            return false;
        }
        for h in self.holes[..self.n_holes].iter() {
            if h.start == hole.start && h.end == hole.end {
                return false;
            }
        }
        if self.n_holes == MAX_HOLES {
            self.overflow = true;
            return false;
        }
        self.holes[self.n_holes] = hole;
        self.n_holes += 1;
        true
    }

    /// Keep a range out of every window. An empty or negative range is
    /// ignored; a full list sets `overflow` and drops the reservation, which
    /// is why the caller reserves the few things that matter rather than all.
    pub fn reserve(&mut self, start: u64, end: u64) {
        if end <= start {
            return;
        }
        for r in self.reserved[..self.n_reserved].iter() {
            if r.start == start && r.end == end {
                return;
            }
        }
        if self.n_reserved == MAX_RESERVED {
            self.overflow = true;
            return;
        }
        self.reserved[self.n_reserved] = Range { start, end };
        self.n_reserved += 1;
    }

    /// Take `size` bytes, `align`-aligned, out of the window belonging to
    /// `owner` - or out of any unowned window when `owner` is `NO_OWNER` - and
    /// `low` when the BAR is 32-bit and must therefore stay below 4 GiB. Fills
    /// from the top of the window down, so the addresses firmware chose at the
    /// bottom are never in the way, and never across a reserved range. The
    /// window shrinks to what is left under the address handed back, so one
    /// call cannot hand out the same room twice.
    pub fn take(&mut self, owner: usize, size: u64, align: u64, low: bool) -> Option<u64> {
        let align = align.max(PAGE_SIZE);
        if !align.is_power_of_two() || size == 0 || size > align {
            return None; // a BAR is one power-of-two block, aligned to itself
        }
        for i in 0..self.n_holes {
            let hole = self.holes[i];
            if hole.owner != owner {
                continue;
            }
            let room = if low { hole.size_low() } else { hole.size() };
            if room < size {
                continue;
            }
            let top = if low { hole.end.min(1 << 32) } else { hole.end };
            let mut cut = self.holes[i];
            if let Some(at) = carve(&mut cut, top, &self.reserved[..self.n_reserved], size, align) {
                self.holes[i] = cut;
                // A 32-bit take spent part of the window below 4 GiB. What the
                // window held above it is not spent, and a later 64-bit BAR can
                // still have it, so it goes back as a window of its own.
                if low && hole.end > 1 << 32 {
                    let high = Hole { start: 1 << 32, ..hole };
                    if high.size() >= PAGE_SIZE {
                        self.add(high);
                    }
                }
                return Some(at);
            }
        }
        None
    }

    /// The largest window left for `owner`, which is what a driver logs when
    /// its BAR did not fit.
    pub fn room(&self, owner: usize) -> u64 {
        self.holes[..self.n_holes]
            .iter()
            .filter(|h| h.owner == owner)
            .map(Hole::size)
            .max()
            .unwrap_or(0)
    }
}

/// Cut `size` bytes off the top of `hole`, aligned, skipping reserved ranges.
/// None when nothing fits, with the window unchanged. The loop runs at most
/// once per reserved range, because every pass that does not succeed pulls the
/// ceiling down to the start of a range it found in the way.
fn carve(hole: &mut Hole, top: u64, reserved: &[Range], size: u64, align: u64) -> Option<u64> {
    // A zero-sized request is not a thing to place, and an alignment of zero
    // would make every address calculation below a division by zero.
    if size == 0 || align == 0 {
        return None;
    }
    let mut ceiling = top;
    let mut tries = reserved.len() + 1;
    while tries != 0 {
        tries -= 1;
        if ceiling < hole.start + size {
            return None;
        }
        let at = (ceiling - size) & !(align - 1);
        if at < hole.start {
            return None;
        }
        let mut blocked: Option<u64> = None;
        for r in reserved {
            // Any range inside the block moves the ceiling down to its start,
            // including one that starts inside the block: the address may not
            // straddle it either way. Progress is safe because the start of an
            // overlapping range is always below the ceiling that let this block
            // be proposed, so the ceiling comes down on every pass.
            if r.overlaps(at, at + size) {
                blocked = Some(match blocked {
                    Some(first) => first.min(r.start),
                    None => r.start,
                });
            }
        }
        match blocked {
            // Drop the ceiling to the start of the lowest range in the way and
            // try again under it.
            Some(start) => ceiling = start,
            None => {
                hole.end = at; // the window stops where the allocation starts
                return Some(at);
            }
        }
    }
    None
}

/// What one pass of BAR assignment did. Every memory BAR the firmware left at
/// zero is counted once, in exactly one of these.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct Assigned {
    /// Given an address that read back as written.
    pub assigned: u8,
    /// Left at zero: no window had room for it.
    pub no_room: u8,
    /// Written and not read back, so the function does not decode it there.
    pub refused: u8,
}

impl Assigned {
    pub const fn total(&self) -> u8 {
        self.assigned + self.no_room + self.refused
    }
}

/// The counts the summary line prints, in the order it prints them.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct Tally {
    pub functions: u8,
    pub usb: u8,
    pub sata: u8,
    pub sd: u8,
    pub net: u8,
    pub audio: u8,
    pub display: u8,
    pub bridge: u8,
    pub other: u8,
    /// Functions with neither MSI, MSI-X nor a legacy line the firmware routed.
    pub no_irq: u8,
    /// Memory BARs the firmware left unassigned.
    pub unassigned: u8,
}

impl Tally {
    /// Fold one function in.
    pub fn add(&mut self, f: &Function) {
        self.functions = self.functions.saturating_add(1);
        match f.category() {
            Category::Usb => self.usb = self.usb.saturating_add(1),
            Category::Sata => self.sata = self.sata.saturating_add(1),
            Category::Sd => self.sd = self.sd.saturating_add(1),
            Category::Net => self.net = self.net.saturating_add(1),
            Category::Audio => self.audio = self.audio.saturating_add(1),
            Category::Display => self.display = self.display.saturating_add(1),
            Category::Bridge => self.bridge = self.bridge.saturating_add(1),
            Category::Other => self.other = self.other.saturating_add(1),
        }
        if f.caps.msi.is_none() && f.caps.msix.is_none() && !(1..=4).contains(&f.irq_pin) {
            self.no_irq = self.no_irq.saturating_add(1);
        }
        self.unassigned =
            self.unassigned.saturating_add(f.bars.iter().filter(|b| b.memory() && !b.assigned()).count() as u8);
    }

    /// The summary line, without a trailing newline.
    pub fn write(&self, out: &mut impl Write) -> core::fmt::Result {
        write!(
            out,
            "pci: {} functions: usb {}, sata {}, sd {}, net {}, audio {}, display {}, bridge {}, other {}, no irq {}, BARs unassigned {}",
            self.functions, self.usb, self.sata, self.sd, self.net, self.audio, self.display, self.bridge, self.other,
            self.no_irq, self.unassigned
        )
    }
}

/// What the boot log groups a function under. The five device classes Stage 2
/// drives are named; a bridge and everything else are counted separately so a
/// missing device reads as zero and not as a wrong device.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Category {
    Usb,
    Sata,
    Sd,
    Net,
    Audio,
    Display,
    Bridge,
    Other,
}

#[derive(Clone, Copy, Default, Debug)]
pub struct Caps {
    pub msi: Option<Msi>,
    pub msix: Option<Msix>,
    /// Offset of the PCI Express capability, for link state and hot plug.
    pub pci_express: Option<u8>,
    /// Offset of the power management capability, for D0 to D3.
    pub power: Option<u8>,
}

const NO_CAPS: Caps = Caps { msi: None, msix: None, pci_express: None, power: None };

#[derive(Clone, Copy, Debug)]
pub struct Function {
    pub bus: u8,
    pub dev: u8,
    pub func: u8,
    pub vendor: u16,
    pub device: u16,
    pub class: u8,
    pub subclass: u8,
    pub prog: u8,
    pub revision: u8,
    /// Header type, multi-function bit kept.
    pub header: u8,
    pub irq_line: u8,
    pub irq_pin: u8,
    /// Bridge: the bus range firmware left for the link below it.
    pub secondary: u8,
    pub subordinate: u8,
    pub caps: Caps,
    pub bars: [Bar; SLOTS],
}

impl Function {
    const EMPTY: Function = Function {
        bus: 0,
        dev: 0,
        func: 0,
        vendor: 0,
        device: 0,
        class: 0,
        subclass: 0,
        prog: 0,
        revision: 0,
        header: 0,
        irq_line: 0,
        irq_pin: 0,
        secondary: 0,
        subordinate: 0,
        caps: NO_CAPS,
        bars: [Bar::ABSENT; SLOTS],
    };

    pub fn class_code(&self) -> u32 {
        (self.class as u32) << 16 | (self.subclass as u32) << 8 | self.prog as u32
    }

    pub fn id(&self) -> u32 {
        (self.device as u32) << 16 | self.vendor as u32
    }

    pub fn name(&self) -> &'static str {
        class_name(self.class, self.subclass, self.prog)
    }

    pub fn multifunction(&self) -> bool {
        self.header & 0x80 != 0
    }

    pub fn bridge(&self) -> bool {
        self.header & 0x7F == 1
    }

    /// Which line of the summary this function is counted in.
    pub fn category(&self) -> Category {
        if self.bridge() {
            return Category::Bridge;
        }
        match (self.class, self.subclass) {
            (0x0C, 0x03) | (0x0C, 0x80) | (0x0C, 0x08) => Category::Usb,
            (0x01, 0x06) => Category::Sata,
            (0x08, 0x05) => Category::Sd,
            (0x02, _) => Category::Net,
            (0x04, 0x03) => Category::Audio,
            (0x03, _) => Category::Display,
            _ => Category::Other,
        }
    }

    /// The bridge above this function, out of the bus numbers the scan
    /// recorded: the bridge whose secondary-to-subordinate range holds this
    /// bus with the highest secondary number, which is the closest one. None
    /// for a function on the root bus, because no bridge in the table reaches
    /// it - the host bridge does, and it has no window a generic scan can read.
    pub fn parent<'a>(&self, pci: &'a Pci) -> Option<&'a Function> {
        let mut best: Option<&Function> = None;
        for f in pci.iter() {
            if !f.bridge() || f.secondary > f.subordinate {
                continue;
            }
            if f.secondary <= self.bus && self.bus <= f.subordinate
                && best.is_none_or(|b| b.secondary < f.secondary)
            {
                best = Some(f);
            }
        }
        best
    }

    /// The memory windows a type 1 header reports, `(memory, prefetchable)`,
    /// per the PCI-to-PCI bridge apertures: base and limit in 1 MiB units, an
    /// inclusive limit, a 64-bit prefetchable window taking its halves from the
    /// pair above, and the whole thing disabled when the limit sits below the
    /// base or the base is zero. Both None for a type 0 header, which has no
    /// aperture to report.
    pub fn apertures(&self, cfg: &dyn Config) -> (Option<Hole>, Option<Hole>) {
        if !self.bridge() {
            return (None, None);
        }
        let (bus, dev, func) = (self.bus, self.dev, self.func);
        let memory = aperture(cfg.read32(bus, dev, func, BRIDGE_MEMORY), 0, 0, false);
        let numbers = cfg.read32(bus, dev, func, BRIDGE_PREFETCH);
        // Bits 3:2 of the prefetchable base word: 10b is a 64-bit window, and
        // only then are the two words above part of it.
        let wide = numbers & 0b0100 != 0;
        let (base_high, limit_high) = if wide {
            (
                cfg.read32(bus, dev, func, BRIDGE_PREFETCH_BASE_HIGH),
                cfg.read32(bus, dev, func, BRIDGE_PREFETCH_LIMIT_HIGH),
            )
        } else {
            (0, 0)
        };
        (memory, aperture(numbers, base_high, limit_high, true))
    }

    /// Address of an assigned memory BAR, for a driver that maps it itself.
    pub fn memory_bar(&self, slot: usize) -> Option<u64> {
        match self.bars.get(slot) {
            Some(bar) if bar.memory() && bar.assigned() => Some(bar.addr),
            _ => None,
        }
    }

    /// Interrupt source for the boot log: the best capability there is,
    /// otherwise the INTx pin.
    pub fn interrupt(&self) -> &'static str {
        if self.caps.msix.is_some() {
            "MSI-X"
        } else if self.caps.msi.is_some() {
            "MSI"
        } else if (1..=4).contains(&self.irq_pin) {
            ["INTA", "INTB", "INTC", "INTD"][self.irq_pin as usize - 1]
        } else {
            "no interrupt"
        }
    }

    /// The command register as it stands. A single read, so it needs no lock of
    /// its own, but it can be stale the moment it returns: change the register
    /// through a bracketed sequence, never from this value on its own.
    pub fn command(&self, cfg: &dyn Config) -> u16 {
        cfg.read16(self.bus, self.dev, self.func, STATUS_COMMAND)
    }

    /// Replace the command register. One write, so the call needs no lock of its
    /// own, but it drops every bit the caller did not set - and it is where the
    /// INTx disable bit goes, since the device puts the read-only half back. The
    /// read under the word write only keeps that half, so nothing is lost to a
    /// core reading the register at the same moment.
    pub fn set_command(&self, cfg: &mut dyn Config, value: u16) {
        cfg.write16(self.bus, self.dev, self.func, STATUS_COMMAND, value);
    }

    /// Switch on the decoders and bus mastering, leaving the other bits alone.
    /// Safe from any core: the read and the write back happen in one bracket, so
    /// another core enabling a different bit at the same time cannot lose either
    /// change. Costs one uncontended lock; call it once when the driver starts.
    pub fn enable(&self, cfg: &mut dyn Config, memory: bool, io: bool, bus_master: bool) {
        let want = (u16::from(memory) * COMMAND_MEMORY) | (u16::from(io) * COMMAND_IO) | (u16::from(bus_master) * COMMAND_BUS_MASTER);
        let mut guard = Guard::acquire(cfg);
        let command = self.command(guard.config());
        if command & want != want {
            self.set_command(guard.config(), command | want);
        }
    }

    /// Switch off the decoders and bus mastering. Bracketed, safe from any core.
    pub fn disable(&self, cfg: &mut dyn Config) {
        let mut guard = Guard::acquire(cfg);
        let command = self.command(guard.config());
        self.set_command(guard.config(), command & !(COMMAND_DECODE | COMMAND_BUS_MASTER));
    }

    /// INTx off, so only MSI or MSI-X can raise an interrupt. Bracketed, safe
    /// from any core, and writes the register once at most.
    pub fn disable_intx(&self, cfg: &mut dyn Config) {
        let mut guard = Guard::acquire(cfg);
        let command = self.command(guard.config());
        if command & COMMAND_INTX_DISABLE == 0 {
            self.set_command(guard.config(), command | COMMAND_INTX_DISABLE);
        }
    }

    /// Program the MSI capability to send `count` messages to one core: the
    /// vector in `first` and the ones above it, with the capability enabled and
    /// nothing masked. The destination is never implied - Message::to_core takes
    /// the APIC id of the core that is to answer - and a function whose
    /// interrupts are spread over cores wants MSI-X, where every entry carries
    /// its own message.
    ///
    /// False, with nothing written, when the function has no MSI, cannot reach
    /// the address, or cannot serve the block (Msi::serves), so the caller can
    /// fall back to INTx. Programming the capability needs no enabled decoders.
    /// The control word is read and written back inside one bracket, so two cores
    /// bringing up different functions of one device cannot lose a change; the
    /// message address, data and mask are plain writes.
    pub fn program_msi(&self, cfg: &mut dyn Config, first: Message, count: u8) -> bool {
        let Some(msi) = self.caps.msi else { return false };
        if !msi.serves(first, count) {
            return false;
        }
        let mut guard = Guard::acquire(cfg);
        self.write_msi(guard.config(), &msi, first, count);
        true
    }

    /// The writes behind program_msi, which holds the lock around them.
    fn write_msi(&self, cfg: &mut dyn Config, msi: &Msi, first: Message, count: u8) {
        let (bus, dev, func) = (self.bus, self.dev, self.func);
        let at = msi.offset as u16;
        let control = cfg.read16(bus, dev, func, at + 2);
        cfg.write32(bus, dev, func, at + 4, first.address as u32);
        if msi.wide {
            cfg.write32(bus, dev, func, at + 8, (first.address >> 32) as u32);
        }
        cfg.write16(bus, dev, func, msi.data(), first.data as u16);
        if let Some(mask) = msi.mask() {
            // All off. The block enabled below is all the function can send, so
            // the bits above it cost nothing left clear.
            cfg.write32(bus, dev, func, mask, 0);
        }
        // Enable, with Multiple Message Enable (bits 6:4) at the block asked for.
        let number = (count.trailing_zeros() as u16) << 4;
        cfg.write16(bus, dev, func, at + 2, control & !(MSI_ENABLE | MSI_MESSAGE_NUMBER) | number | MSI_ENABLE);
    }

    /// Switch the MSI capability on or off, leaving the address, the data, the
    /// block size and the mask bits as they were: the call that parks a device
    /// over a reset, or stops its messages before a shutdown. Bracketed, so it
    /// cannot undo another core's write of the same word. False without the
    /// capability, true after at most one write.
    pub fn set_msi_enable(&self, cfg: &mut dyn Config, on: bool) -> bool {
        let Some(msi) = self.caps.msi else { return false };
        let (at, bus, dev, func) = (msi.offset as u16 + 2, self.bus, self.dev, self.func);
        let mut guard = Guard::acquire(cfg);
        let control = guard.config().read16(bus, dev, func, at);
        let want = if on { control | MSI_ENABLE } else { control & !MSI_ENABLE };
        if want != control {
            guard.config().write16(bus, dev, func, at, want);
        }
        true
    }

    /// The MSI per-vector mask bits as they stand. Bit n is the n-th vector of
    /// the block the function was given. None without MSI, or without
    /// per-vector masking, which is where the whole capability is on or off.
    pub fn msi_mask(&self, cfg: &dyn Config) -> Option<u32> {
        let msi = self.caps.msi?;
        Some(cfg.read32(self.bus, self.dev, self.func, msi.mask()?))
    }

    /// Write the MSI per-vector mask bits: 1 stops a vector, 0 lets it through.
    /// One write, so it is safe from any core with no lock held here - the call
    /// a driver makes around its own queue, on the core that owns the queue.
    /// False where the function cannot mask per vector.
    pub fn set_msi_mask(&self, cfg: &mut dyn Config, mask: u32) -> bool {
        let Some(msi) = self.caps.msi else { return false };
        let Some(at) = msi.mask() else { return false };
        cfg.write32(self.bus, self.dev, self.func, at, mask);
        true
    }

    /// Vectors the function raised while they were masked, where it reports
    /// them. A plain read, safe from any core.
    pub fn msi_pending(&self, cfg: &dyn Config) -> Option<u32> {
        let msi = self.caps.msi?;
        Some(cfg.read32(self.bus, self.dev, self.func, msi.pending()?))
    }

    /// Program MSI-X entry N through a window over the BAR holding the table,
    /// unmask it and switch the capability on. The BAR must decode memory
    /// already. Every entry takes its own message, so the entries of one
    /// function can point at four different cores, which is what a multi-queue
    /// device wants: one queue and one interrupt per core, each taken by the
    /// core that owns the queue.
    ///
    /// False when the function has no MSI-X, the entry is out of range, or the
    /// table BAR was never assigned, so the caller can fall back. The table write
    /// needs no lock; the control word is bracketed.
    pub fn program_msix(&self, cfg: &mut dyn Config, table: &mut dyn Mmio, entry: usize, message: Message) -> bool {
        let Some(msix) = self.caps.msix else { return false };
        if !self.msix_ready(&msix, entry, 1) {
            return false;
        }
        write_msix_entry(table, msix.entry(entry), message);
        self.set_msix_control(cfg, MSIX_ENABLE, MSIX_FUNCTION_MASK);
        true
    }

    /// Program a run of MSI-X entries from `first`, each with its own message and
    /// so each with its own core, and switch the capability on once. This is the
    /// call for one queue per core: four messages to four APIC ids, one control
    /// read-modify-write for all four, and either every entry is programmed or
    /// none is. False when the range runs past the table or the table BAR was
    /// never assigned, with nothing written.
    pub fn program_msix_entries(&self, cfg: &mut dyn Config, table: &mut dyn Mmio, first: usize, messages: &[Message]) -> bool {
        let Some(msix) = self.caps.msix else { return false };
        if !self.msix_ready(&msix, first, messages.len()) {
            return false;
        }
        for (n, message) in messages.iter().enumerate() {
            write_msix_entry(table, msix.entry(first + n), *message);
        }
        self.set_msix_control(cfg, MSIX_ENABLE, MSIX_FUNCTION_MASK);
        true
    }

    /// Mask or unmask one MSI-X entry. One write of the entry's vector control
    /// word, so it is safe from any core and holds no lock: this is the call a
    /// driver makes per queue on the core that owns it, and msix_pending_bit
    /// shows what arrived while the vector was masked.
    pub fn set_msix_mask(&self, table: &mut dyn Mmio, entry: usize, masked: bool) -> bool {
        let Some(msix) = self.caps.msix else { return false };
        if !msix.has(entry) {
            return false;
        }
        table.write32(msix.entry(entry) + 12, u32::from(masked) * MSIX_VECTOR_MASKED);
        true
    }

    /// Mask or unmask a run of MSI-X entries together, for a driver stopping or
    /// starting its queues as a set. Plain writes, no lock.
    pub fn mask_msix_entries(&self, table: &mut dyn Mmio, first: usize, count: usize, masked: bool) -> bool {
        let Some(msix) = self.caps.msix else { return false };
        if count == 0 || first.checked_add(count).is_none_or(|end| end > msix.entries as usize) {
            return false;
        }
        for n in 0..count {
            table.write32(msix.entry(first + n) + 12, u32::from(masked) * MSIX_VECTOR_MASKED);
        }
        true
    }

    /// Mask every interrupt the function can send, or lift the mask, leaving
    /// MSI-X Enable alone. Bracketed, so it is safe from any core and cannot
    /// undo another core's enable.
    pub fn set_msix_function_mask(&self, cfg: &mut dyn Config, masked: bool) -> bool {
        self.set_msix_control(cfg, u16::from(masked) * MSIX_FUNCTION_MASK, MSIX_FUNCTION_MASK)
    }

    /// Read, change and write the MSI-X control word in one bracket. The entry
    /// count and the upper half of the dword are read-only and come back
    /// unchanged, because the write is merged with the read.
    fn set_msix_control(&self, cfg: &mut dyn Config, set: u16, clear: u16) -> bool {
        let Some(msix) = self.caps.msix else { return false };
        let (at, bus, dev, func) = (msix.offset as u16 + 2, self.bus, self.dev, self.func);
        let mut guard = Guard::acquire(cfg);
        let control = guard.config().read16(bus, dev, func, at);
        guard.config().write16(bus, dev, func, at, control & !clear | set);
        true
    }

    /// Whether `count` entries from `first` exist and the BAR holding the table
    /// was assigned, so nothing is written into a window nobody mapped.
    fn msix_ready(&self, msix: &Msix, first: usize, count: usize) -> bool {
        count != 0
            && first.checked_add(count).is_some_and(|end| end <= msix.entries as usize)
            && self.memory_bar(msix.table_bar as usize).is_some()
    }

    /// CPU address of the MSI-X table and the bytes it needs, so a driver can
    /// map it and hand the window to program_msix.
    pub fn msix_table(&self) -> Option<(u64, usize)> {
        let msix = self.caps.msix?;
        Some((self.memory_bar(msix.table_bar as usize)? + u64::from(msix.table_offset), msix.table_bytes()))
    }

    /// CPU address of the pending-bit array and the bytes to read.
    pub fn msix_pending(&self) -> Option<(u64, usize)> {
        let msix = self.caps.msix?;
        Some((self.memory_bar(msix.pending_bar as usize)? + u64::from(msix.pending_offset), msix.pending_bytes()))
    }

    /// Whether one MSI-X entry has an interrupt waiting, read out of the
    /// pending-bit array the caller mapped. None without MSI-X or past the end of
    /// the table. A plain load, so a core can watch its own vector with no lock.
    pub fn msix_pending_bit(&self, pending: &dyn Mmio, entry: usize) -> Option<bool> {
        let msix = self.caps.msix?;
        if !msix.has(entry) {
            return None;
        }
        let word = msix.pending_offset as usize + entry / 32 * 4;
        Some(pending.read32(word) >> (entry % 32) & 1 != 0)
    }

    fn log(&self, line: &mut Line) {
        let _ = write!(line, "pci {:02x}:{:02x}.{:x} {:04x}:{:04x} {}", self.bus, self.dev, self.func, self.vendor, self.device, self.name());
        if self.bridge() {
            let _ = write!(line, ", bus {:02x}-{:02x}", self.secondary, self.subordinate);
        }
        for (slot, bar) in self.bars.iter().enumerate() {
            if bar.kind == BarKind::Absent || bar.kind == BarKind::High {
                continue;
            }
            if !bar.assigned() {
                let _ = write!(line, ", BAR{slot} unassigned");
                continue;
            }
            let _ = write!(line, ", BAR{slot}");
            if bar.io() {
                let _ = write!(line, " io");
            }
            if bar.prefetch() {
                let _ = write!(line, " pref");
            }
            let _ = write!(line, " 0x{:X}", bar.addr);
            if bar.size != 0 {
                let (value, unit) = scale(bar.size);
                let _ = write!(line, " {value} {unit}");
            }
        }
        let _ = write!(line, ", {}", self.interrupt());
        // A message capability names a window of its own, so the log says where
        // it put it: an MSI-X table outside the BAR it names, or a table that
        // runs off the end of the window, is a firmware or a device-model bug
        // that is otherwise invisible until a driver writes into it.
        if let Some(msix) = self.caps.msix {
            let _ = write!(line, " table {}+{:#X}/{}", msix.table_bar, msix.table_offset, msix.entries);
            // Absent or too small, both the same news to a driver: the table is not
            // inside a window it can be reached through.
            let room = self.bars.get(msix.table_bar as usize);
            if room.is_none_or(|bar| {
                bar.kind == BarKind::Absent || msix.table_offset + msix.table_bytes() as u32 > bar.size as u32
            }) {
                let _ = write!(line, " (past the end of BAR{})", msix.table_bar);
            }
        }
    }
}

/// MSI address and data for a local APIC: the message is a memory write that the
/// interrupt controller turns into an interrupt, and `apic_id` says which core
/// takes it, so it is never left out. Intel SDM volume 3, "Message Address
/// Register Format": bits 31:20 hold 0xFEE, bits 19:12 the destination APIC id,
/// bit 3 the redirection hint and bit 2 destination mode, both 0 here.
pub const fn msi_message(apic_id: u8, vector: u8) -> (u64, u16) {
    (MSI_ADDRESS_BASE | (apic_id as u64) << 12, vector as u16)
}

/// Functions in the order the scan found them, one entry per function.
pub struct Pci {
    pub list: [Function; CAP],
    pub count: usize,
    /// The scan ran out of room in the table, so the list is not the whole
    /// machine.
    pub overflow: bool,
}

impl Default for Pci {
    fn default() -> Self {
        Self::new()
    }
}

impl Pci {
    pub const fn new() -> Pci {
        Pci { list: [Function::EMPTY; CAP], count: 0, overflow: false }
    }

    pub fn len(&self) -> usize {
        self.count
    }

    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    /// The functions found so far. Written as a `take` over the whole array
    /// rather than a slice of `count` on purpose: a table read while `init` is
    /// still filling it - which is what took the boot down the first time, and
    /// what the compiler folded to a `CAP` bound the second - must print a wrong
    /// answer, not stop the boot. There is no indexing here to panic.
    pub fn iter(&self) -> core::iter::Take<core::slice::Iter<'_, Function>> {
        let n = if self.count > CAP { CAP } else { self.count };
        self.list.iter().take(n)
    }

    pub fn get(&self, index: usize) -> Option<&Function> {
        if index < self.count && index < CAP {
            Some(&self.list[index])
        } else {
            None
        }
    }

    /// First function with this class, subclass and programming interface.
    pub fn find(&self, class: u8, subclass: u8, prog: u8) -> Option<&Function> {
        self.iter().find(|f| f.class == class && f.subclass == subclass && f.prog == prog)
    }

    pub fn find_id(&self, vendor: u16, device: u16) -> Option<&Function> {
        self.iter().find(|f| f.vendor == vendor && f.device == device)
    }

    pub fn find_where(&self, mut pred: impl FnMut(&Function) -> bool) -> Option<&Function> {
        self.iter().find(|f| pred(f))
    }

    /// Enumerate every function reachable from `bus_start`, down as far as
    /// `bus_end`, following PCI-to-PCI bridges at the numbers firmware left.
    /// Buses go in ascending order and a bridge only reaches upward, so a bus
    /// is scanned once and a bridge loop cannot repeat the walk.
    ///
    /// Run this once, at boot, on the core that brings the bus up, and share the
    /// table it fills by reference: the walk writes into the config space it is
    /// sizing, so two cores scanning one bus would corrupt each other's sizes,
    /// and there is nothing to gain from the second one scanning the same tree.
    /// The per-function programming calls after it are the ones built to run on
    /// any core.
    pub fn scan(&mut self, cfg: &mut dyn Config, bus_start: u8, bus_end: u8) {
        let mut reach = [0u64; 4];
        set(&mut reach, bus_start);
        for bus in bus_start..=bus_end {
            if self.overflow {
                return;
            }
            if !get(&reach, bus) {
                continue;
            }
            self.scan_bus(cfg, bus, bus_start, bus_end, &mut reach);
        }
    }

    fn scan_bus(&mut self, cfg: &mut dyn Config, bus: u8, bus_start: u8, bus_end: u8, reach: &mut [u64; 4]) {
        for dev in 0..DEVICES {
            let Some(first) = probe(cfg, bus, dev, 0) else { continue };
            let multi = first.multifunction();
            if self.push(first).is_none() {
                return;
            }
            if multi {
                for func in 1..FUNCTIONS {
                    if let Some(f) = probe(cfg, bus, dev, func)
                        && self.push(f).is_none()
                    {
                        return;
                    }
                }
            }
            if !first.bridge() {
                continue;
            }
            // A switch may hold several bridges for one link, so one secondary
            // bus can be offered twice; the range is the one firmware left,
            // kept inside the MCFG entry.
            let (from, to) = (first.secondary.max(bus_start), first.subordinate.min(bus_end));
            if to >= from {
                for below in from..=to {
                    set(reach, below);
                }
            }
        }
    }

    /// Append a function. None once the table is full, and then it stays full.
    pub fn push(&mut self, f: Function) -> Option<usize> {
        if self.count >= CAP {
            self.overflow = true;
            return None;
        }
        self.list[self.count] = f;
        self.count += 1;
        Some(self.count - 1)
    }

    /// One line per function for the boot log.
    pub fn log_lines(&self, out: &mut dyn FnMut(&str)) {
        let mut line = Line::new();
        for f in self.iter() {
            line.reset();
            f.log(&mut line);
            if let Some(text) = line.text() {
                out(text);
            }
        }
    }

    /// The counts for the summary line.
    pub fn tally(&self) -> Tally {
        let mut t = Tally::default();
        for f in self.iter() {
            t.add(f);
        }
        if self.overflow {
            t.other = t.other.saturating_add(1); // the log says "and more"
        }
        t
    }

    /// The summary line, in the same buffer shape as the per-function lines.
    pub fn log_summary(&self, out: &mut dyn FnMut(&str)) {
        let mut line = Line::new();
        let _ = self.tally().write(&mut line);
        if self.overflow {
            let _ = write!(line, ", more than {}", CAP);
        }
        if let Some(text) = line.text() {
            out(text);
        }
    }

    /// Add every bridge's own memory windows to `pool`, each owned by the
    /// bridge, and drop the ones the bridge above does not cover - an aperture
    /// below a bridge that does not decode it would take a BAR no interrupt or
    /// access could ever reach. The root bus needs no covering: a bridge on it
    /// is the machine's door to the host bridge, whose own range is what the
    /// firmware wrote into the bridge.
    ///
    /// Two passes over the table, and two config reads per bridge: once at
    /// boot, before anything is claimed.
    pub fn fill_pool(&self, cfg: &dyn Config, pool: &mut Pool) -> usize {
        for (index, f) in self.iter().enumerate() {
            let (memory, prefetch) = f.apertures(cfg);
            for hole in [memory, prefetch].into_iter().flatten() {
                let hole = Hole { owner: index, ..hole };
                pool.add(self.clamp_used(cfg, index, hole));
            }
        }
        // Keep a window only when the bridge above it holds the whole lot, or
        // when there is no bridge above it. A bridge with a broken range is
        // dropped rather than trusted, so the outcome is an unassigned BAR and
        // a line in the log, never a device nobody can reach.
        let mut keep = 0;
        for i in 0..pool.n_holes {
            let hole = pool.holes[i];
            if hole.owner == NO_OWNER || self.covers_above(cfg, hole) {
                pool.holes[keep] = hole;
                keep += 1;
            }
        }
        if keep != pool.n_holes {
            pool.overflow = true;
            pool.n_holes = keep;
        }
        pool.holes[..pool.n_holes].iter().filter(|h| h.owner != NO_OWNER).count()
    }

    /// Lower a window to start below everything already placed inside it: every
    /// memory BAR the firmware assigned to a function or a bridge below `owner`,
    /// and every aperture a bridge below it reports. Filling what is left from
    /// the top then cannot land on a window another function is answering, and
    /// no list of reserved ranges has to be kept to make that true.
    ///
    /// One pass over the table per window, with the parent lookup and at most
    /// two config reads per candidate bridge: a few hundred steps, once, at
    /// boot, before the first driver looks at anything.
    fn clamp_used(&self, cfg: &dyn Config, owner: usize, hole: Hole) -> Hole {
        let mut end = hole.end;
        for f in self.iter() {
            let below = f.parent(self).and_then(|p| self.index_of(p)) == Some(owner);
            if !below {
                continue;
            }
            let mut lowest = u64::MAX;
            for bar in f.bars.iter() {
                if bar.memory() && bar.assigned() && bar.addr >= hole.start && bar.addr < end {
                    lowest = lowest.min(bar.addr);
                }
            }
            // A bridge below is a whole window somebody else owns.
            let (memory, prefetch) = f.apertures(cfg);
            for above in [memory, prefetch].into_iter().flatten() {
                if above.start >= hole.start && above.start < end {
                    lowest = lowest.min(above.start);
                }
            }
            if lowest != u64::MAX {
                end = end.min(lowest);
            }
        }
        Hole { end, ..hole }
    }

    /// Whether the bridge above `hole`'s owner reports a window that holds it.
    fn covers_above(&self, cfg: &dyn Config, hole: Hole) -> bool {
        let Some(owner) = self.get(hole.owner) else {
            return false;
        };
        let Some(parent) = owner.parent(self) else {
            return true; // on the root bus: the host bridge decodes what it wrote
        };
        let parent_index = self.index_of(parent).unwrap_or(NO_OWNER);
        if parent_index == NO_OWNER {
            return true; // not in the table, so nothing to check it against
        }
        let (memory, prefetch) = parent.apertures(cfg);
        [memory, prefetch]
            .into_iter()
            .flatten()
            .any(|above| Range { start: above.start, end: above.end }.holds(hole))
    }

    /// Where a function sits in the table, for a `Hole` owner and for the
    /// claimed set. Identity is by address: every `&Function` a caller holds
    /// points into this table, and a copy of one does not.
    pub fn index_of(&self, f: &Function) -> Option<usize> {
        let step = core::mem::size_of::<Function>();
        let base = core::ptr::addr_of!(self.list[0]) as usize;
        let at = f as *const Function as usize;
        if at < base || !(at - base).is_multiple_of(step) {
            return None;
        }
        let index = (at - base) / step;
        if index < self.count {
            Some(index)
        } else {
            None
        }
    }

    /// Give an address to every memory BAR the firmware left at zero, out of
    /// the window of the bridge above the function, and write it into config
    /// space. Bounded two ways: nothing is placed outside the aperture the
    /// bridge itself reports, and every address is read back, so a function
    /// that will not decode it keeps the BAR clear.
    ///
    /// Run once at boot with the table this scan filled, before anything is
    /// claimed: it is the only part of the pass that writes BARs.
    pub fn assign(&mut self, cfg: &mut dyn Config, pool: &mut Pool) -> Assigned {
        let mut out = Assigned::default();
        for index in 0..self.count {
            let owner = match self.list[index].parent(self).and_then(|p| self.index_of(p)) {
                // A bridge that reports no window at all, or a function on the
                // root bus, has nothing to take from. The window a BAR may land
                // in is the one of the bridge *above it*: taking one from the
                // shared pool when that bridge is switched off would put the
                // BAR somewhere nobody decodes it, and with no window in the
                // machine at all the pool is empty and there is nothing to
                // take. The BAR stays where the firmware left it either way.
                Some(parent) if self.list[parent].apertures(cfg) == (None, None) => {
                    let left = self.list[index].bars.iter().filter(|b| b.memory() && !b.assigned()).count();
                    out.no_room = out.no_room.saturating_add(left as u8);
                    continue;
                }
                Some(parent) => parent,
                None => {
                    let left = self.list[index].bars.iter().filter(|b| b.memory() && !b.assigned()).count();
                    out.no_room = out.no_room.saturating_add(left as u8);
                    continue;
                }
            };
            for slot in 0..SLOTS {
                let bar = self.list[index].bars[slot];
                if !bar.memory() || bar.assigned() || bar.size == 0 {
                    continue;
                }
                let align = bar.size.next_power_of_two().max(PAGE_SIZE);
                let low = !matches!(bar.kind, BarKind::Mem64 | BarKind::Pref64);
                let Some(at) = pool.take(owner, bar.size.max(align), align, low) else {
                    out.no_room = out.no_room.saturating_add(1);
                    continue;
                };
                if place(cfg, &mut self.list[index], slot, at) {
                    out.assigned = out.assigned.saturating_add(1);
                } else {
                    out.refused = out.refused.saturating_add(1);
                }
            }
        }
        out
    }
}

/// One bridge aperture window: the base and limit word (offset 0x20 for
/// memory, 0x24 for prefetchable), the two upper-half words of a 64-bit
/// prefetchable window (0, 0 otherwise), and whether it is the prefetchable
/// one. Base is bits 15:4 in 1 MiB units, limit bits 31:16 with the same
/// granularity and an inclusive end. None when the window is off, which is how
/// firmware leaves an aperture it has no use for: base and limit both zero, a
/// limit below the base, or a base in the first megabyte, which no PCI memory
/// window ever is.
fn aperture(numbers: u32, base_high: u32, limit_high: u32, prefetch: bool) -> Option<Hole> {
    // Base is bits 15:4 and limit bits 31:16, both address bits 31:20 in 1 MiB
    // units: the limit half needs no shift, its field sits where the address
    // bits are. The limit is inclusive, so the window ends one unit after it -
    // added here rather than to the folded address, so a full low half carries
    // into the upper one instead of ORing a bit into it.
    let low_base = u64::from(numbers & 0xFFF0) << 16;
    let low_end = (u64::from(numbers & 0xFFF0_0000) | 0x000F_FFFF) + 1;
    let start = u64::from(base_high) << 32 | low_base;
    let end = (u64::from(limit_high) << 32).wrapping_add(low_end);
    // Base and limit both zero is how firmware leaves an aperture off, and a
    // window reaching into the first megabyte is not a PCI memory window.
    if numbers & 0xFFF0_0000 == 0 && low_base == 0 {
        return None;
    }
    if start < 1 << 20 || end <= start {
        return None;
    }
    Some(Hole { start, end, prefetch, owner: NO_OWNER })
}

/// Move one memory BAR to `at`, and believe it only if the function answers
/// with that address: write, read back, and put a zero on the register when the
/// read says something else, so a BAR that was not moved reads unassigned
/// rather than half-moved. `false` without a write at all when the address is
/// not one this BAR could decode - above 4 GiB for a 32-bit BAR, or not aligned
/// to the window - because that is a caller's mistake, not a device's.
///
/// Cost: one write bracket with decoding off across it, four config accesses at
/// most, and the table's own BAR record on success. Boot time only, unless a
/// driver moves a window on purpose.
pub fn place(cfg: &mut dyn Config, f: &mut Function, slot: usize, at: u64) -> bool {
    let Some(bar) = f.bars.get(slot) else { return false };
    if !bar.memory() {
        return false;
    }
    // A 32-bit BAR has no word above the one it lives in, so it cannot answer
    // anywhere above 4 GiB, and an address not aligned to the window is not a
    // window boundary at all.
    let wide = matches!(bar.kind, BarKind::Mem64 | BarKind::Pref64);
    let align = bar.size.max(PAGE_SIZE).next_power_of_two();
    if (!wide && at >> 32 != 0) || at & (align - 1) != 0 {
        return false;
    }
    if !write_bar(cfg, f, slot, at) {
        write_bar(cfg, f, slot, 0);
        return false;
    }
    f.bars[slot].addr = at;
    true
}

/// Write one BAR and its upper half, then read it back. One bracket, decoding
/// off for the duration, because a half-written BAR must not answer a memory
/// access as anything.
fn write_bar(cfg: &mut dyn Config, f: &Function, slot: usize, at: u64) -> bool {
    let (bus, dev, func) = (f.bus, f.dev, f.func);
    let off = BAR0 + slot as u16 * 4;
    let wide = matches!(f.bars[slot].kind, BarKind::Mem64 | BarKind::Pref64);
    let mut guard = Guard::acquire(cfg);
    let cfg = guard.config();
    let command = cfg.read16(bus, dev, func, STATUS_COMMAND);
    cfg.write16(bus, dev, func, STATUS_COMMAND, command & !COMMAND_DECODE);
    cfg.write32(bus, dev, func, off, at as u32 & !0xF);
    if wide {
        cfg.write32(bus, dev, func, off + 4, (at >> 32) as u32);
    }
    let back = cfg.read32(bus, dev, func, off);
    let high = if wide { cfg.read32(bus, dev, func, off + 4) } else { 0 };
    cfg.write16(bus, dev, func, STATUS_COMMAND, command);
    let want_high = if wide { (at >> 32) as u32 } else { 0 };
    back & !0xF == at as u32 & !0xF && high == want_high
}

/// Mark a bus reachable.
fn set(reach: &mut [u64; 4], bus: u8) {
    reach[bus as usize / 64] |= 1u64 << (bus as usize % 64);
}

fn get(reach: &[u64; 4], bus: u8) -> bool {
    reach[bus as usize / 64] & (1u64 << (bus as usize % 64)) != 0
}

/// Write one MSI-X entry whole: address low, address high, data, vector control
/// cleared so the entry can fire. Four plain writes to one 16-byte slot, which
/// nothing else touches, so no lock is taken and the order does not matter - a
/// masked entry cannot send a message on a half-written address.
fn write_msix_entry(table: &mut dyn Mmio, at: usize, message: Message) {
    table.write32(at, message.address as u32);
    table.write32(at + 4, (message.address >> 32) as u32);
    table.write32(at + 8, message.data);
    table.write32(at + 12, 0);
}

/// Read one function: identity, class, interrupt, BARs and capabilities. None
/// when nothing answers at this address.
pub fn probe(cfg: &mut dyn Config, bus: u8, dev: u8, func: u8) -> Option<Function> {
    let id = cfg.read32(bus, dev, func, ID);
    let vendor = id as u16;
    if vendor == 0xFFFF {
        return None;
    }
    let class = cfg.read32(bus, dev, func, CLASS);
    let header = cfg.read32(bus, dev, func, HEADER);
    let status = (cfg.read32(bus, dev, func, STATUS_COMMAND) >> 16) as u16;
    let interrupt = cfg.read32(bus, dev, func, INTERRUPT);
    let mut f = Function {
        bus,
        dev,
        func,
        vendor,
        device: (id >> 16) as u16,
        class: (class >> 24) as u8,
        subclass: (class >> 16) as u8,
        prog: (class >> 8) as u8,
        revision: class as u8,
        header: (header >> 16) as u8,
        irq_line: interrupt as u8,
        irq_pin: (interrupt >> 8) as u8,
        secondary: 0,
        subordinate: 0,
        caps: NO_CAPS,
        bars: [Bar::ABSENT; SLOTS],
    };
    if f.bridge() {
        let numbers = cfg.read32(bus, dev, func, BRIDGE_BUS);
        f.secondary = (numbers >> 8) as u8;
        f.subordinate = (numbers >> 16) as u8;
    } else {
        f.bars = size_bars(cfg, bus, dev, func);
    }
    if status & STATUS_CAPABILITIES != 0 {
        f.caps = capabilities(cfg, bus, dev, func);
    }
    Some(f)
}

/// Size every BAR the standard way: decoders off, all ones in, mask back out,
/// address back in. What firmware assigned survives the scan. The whole thing
/// is one sequence and holds the config lock across it, because it leaves the
/// function not decoding for the duration.
fn size_bars(cfg: &mut dyn Config, bus: u8, dev: u8, func: u8) -> [Bar; SLOTS] {
    let mut guard = Guard::acquire(cfg);
    size_bars_locked(guard.config(), bus, dev, func)
}

fn size_bars_locked(cfg: &mut dyn Config, bus: u8, dev: u8, func: u8) -> [Bar; SLOTS] {
    let mut bars = [Bar::ABSENT; SLOTS];
    let command = cfg.read16(bus, dev, func, STATUS_COMMAND);
    // Only devices that answer with decoding on are taken through it. The
    // upper half of the dword is status and read-only, so a word write back is
    // merged with what the register holds.
    let sized = command & COMMAND_DECODE != 0;
    if sized {
        cfg.write16(bus, dev, func, STATUS_COMMAND, command & !COMMAND_DECODE);
    }
    let mut slot = 0;
    while slot < SLOTS {
        let at = BAR0 + slot as u16 * 4;
        let raw = cfg.read32(bus, dev, func, at);
        // What a slot *is* comes from the sizing write, not from its value. A
        // firmware that assigned nothing leaves a zero in a BAR that is
        // perfectly present, and the zero is exactly the case this scan exists
        // to fix, so reading zero and moving on would drop the one BAR worth
        // reporting. The read-back keeps its low bits, which is where the type
        // lives.
        cfg.write32(bus, dev, func, at, 0xFFFF_FFFF);
        let sized = cfg.read32(bus, dev, func, at);
        // The type bits come from the firmware's value when there is one, and
        // from the sizing write when there is not; a device that has the slot
        // leaves them read-only, so both answer the same question.
        let typed = if raw == 0 { sized } else { raw };
        let io = typed & 1 != 0;
        let fixed = if io { 0b0011 } else { 0b1111 };
        // PCI r3.0 6.2.2: an unimplemented BAR is hardwired to zero, so it reads
        // zero back from a sizing write. One that is implemented but unassigned
        // keeps its read-only type bits, so it answers with the size mask and
        // those bits in it - and that is the case worth taking, because it is
        // the case this scan exists to fix. A slot that answers with every bit
        // set is a BAR the size of the address space, which is the same nothing;
        // both cases fall out of the size below, so the type bits stay here.
        if sized == 0 {
            cfg.write32(bus, dev, func, at, raw); // nothing is here
            slot += 1;
            continue;
        }
        // A 64-bit BAR needs the slot after it, so in the last slot it is a
        // 32-bit window as far as this scan is concerned.
        let wide = !io && typed & 0b0110 == 0b0100 && slot + 1 < SLOTS;
        let prefetch = !io && typed & 0b1000 != 0;
        let mut mask = u64::from(sized & !fixed);
        let mut addr = u64::from(raw & !fixed);
        if wide {
            let keep = cfg.read32(bus, dev, func, at + 4);
            cfg.write32(bus, dev, func, at + 4, 0xFFFF_FFFF);
            mask |= u64::from(cfg.read32(bus, dev, func, at + 4)) << 32;
            addr |= u64::from(keep) << 32;
            cfg.write32(bus, dev, func, at + 4, keep); // back to the upper half
        }
        cfg.write32(bus, dev, func, at, raw); // back to the address firmware chose
        // Complement inside the width the BAR has. A 32-bit BAR that answers
        // all ones has no window to size, so the size stays 0.
        let size = if wide {
            (!mask).wrapping_add(1)
        } else if mask == u64::from(u32::MAX) {
            0
        } else {
            (!mask as u32).wrapping_add(1) as u64
        };
        if size == 0 {
            cfg.write32(bus, dev, func, at, raw); // a BAR with no window behind it
            slot += 1 + wide as usize;
            continue;
        }
        bars[slot] = Bar {
            kind: match (io, wide, prefetch) {
                (true, _, _) => BarKind::Io,
                (false, true, true) => BarKind::Pref64,
                (false, true, false) => BarKind::Mem64,
                (false, false, true) => BarKind::Pref32,
                (false, false, false) => BarKind::Mem32,
            },
            addr,
            size,
        };
        if wide {
            bars[slot + 1] = Bar { kind: BarKind::High, addr: 0, size: 0 };
            slot += 2;
        } else {
            slot += 1;
        }
    }
    if sized {
        cfg.write16(bus, dev, func, STATUS_COMMAND, command);
    }
    bars
}

/// Walk the capability list. The count is capped and a repeated offset ends
/// it, because firmware or a broken device can point the next pointer back.
fn capabilities(cfg: &mut dyn Config, bus: u8, dev: u8, func: u8) -> Caps {
    let mut caps = Caps::default();
    let mut offset = (cfg.read32(bus, dev, func, CAPABILITY_POINTER) & 0xFF) as u8 & 0xFC;
    let mut visited: u64 = 0; // one bit per dword offset in 0x40..0x100
    for _ in 0..CAPABILITIES {
        if offset < 0x40 {
            break; // the list lives in the second half of the header
        }
        let bit = 1u64 << (offset >> 2);
        if visited & bit != 0 {
            break;
        }
        visited |= bit;
        let head = cfg.read32(bus, dev, func, offset as u16);
        let control = (head >> 16) as u16;
        match head as u8 {
            CAPABILITY_MSI => caps.msi = Some(Msi {
                offset,
                wide: control & 1 << 7 != 0,
                masking: control & 1 << 8 != 0,
                vectors: 1u16 << ((control >> 1) & 0b111),
            }),
            CAPABILITY_MSIX => {
                let table = cfg.read32(bus, dev, func, offset as u16 + 4);
                let pending = cfg.read32(bus, dev, func, offset as u16 + 8);
                caps.msix = Some(Msix {
                    offset,
                    entries: (control & 0x7FF) + 1,
                    table_bar: (table & 7) as u8,
                    // Bits 2:0 name the BAR; the offset is the rest, QWORD
                    // aligned, so bit 3 and the top nibble are part of it.
                    table_offset: table & !7,
                    pending_bar: (pending & 7) as u8,
                    pending_offset: pending & !7,
                });
            }
            CAPABILITY_EXPRESS => caps.pci_express = Some(offset),
            CAPABILITY_POWER => caps.power = Some(offset),
            _ => {}
        }
        offset = ((head >> 8) & 0xFC) as u8;
        if offset == 0 {
            break;
        }
    }
    caps
}

/// What the boot log calls a class code.
pub fn class_name(class: u8, subclass: u8, prog: u8) -> &'static str {
    match (class, subclass, prog) {
        (0x00, _, _) => "Unclassified device",
        (0x01, 0x00, _) => "SCSI storage controller",
        (0x01, 0x01, _) => "IDE controller",
        (0x01, 0x04, _) => "RAID controller",
        (0x01, 0x06, 0x01) => "SATA controller (AHCI)",
        (0x01, 0x06, _) => "SATA controller",
        (0x01, 0x07, _) => "Serial attached SCSI controller",
        (0x01, 0x08, _) => "NVM Express controller",
        (0x01, _, _) => "Mass storage controller",
        (0x02, 0x00, _) => "Ethernet controller",
        (0x02, 0x01, _) => "Token ring controller",
        (0x02, 0x03, _) => "InfiniBand controller",
        (0x02, _, _) => "Network controller",
        (0x03, 0x00, _) => "VGA compatible controller",
        (0x03, 0x01, _) => "XGA controller",
        (0x03, 0x02, _) => "3D controller",
        (0x03, _, _) => "Display controller",
        (0x04, 0x00, _) => "Multimedia video controller",
        (0x04, 0x01, _) => "Multimedia audio controller",
        (0x04, 0x02, _) => "Computer telephony device",
        (0x04, 0x03, _) => "HD Audio",
        (0x04, _, _) => "Multimedia controller",
        (0x05, 0x00, _) => "RAM memory",
        (0x05, 0x01, _) => "Flash memory",
        (0x05, _, _) => "Memory controller",
        (0x06, 0x00, _) => "Host bridge",
        (0x06, 0x01, _) => "ISA bridge",
        (0x06, 0x02, _) => "EISA bridge",
        (0x06, 0x03, _) => "MicroChannel bridge",
        (0x06, 0x04, _) => "PCI bridge",
        (0x06, 0x05, _) => "PCI-to-PCMCIA bridge",
        (0x06, 0x07, _) => "CardBus bridge",
        (0x06, 0x08, _) => "Host/PCI bridge",
        (0x06, _, _) => "Bridge",
        (0x07, 0x00, _) => "Serial controller",
        (0x07, 0x01, _) => "Parallel port",
        (0x07, 0x02, _) => "Multiport serial controller",
        (0x07, 0x03, _) => "Modem",
        (0x07, 0x05, _) => "GPIB controller",
        (0x07, 0x06, _) => "Smart card reader",
        (0x07, _, _) => "Communication controller",
        (0x08, 0x00, _) => "Interrupt controller",
        (0x08, 0x01, _) => "DMA controller",
        (0x08, 0x02, _) => "Timer",
        (0x08, 0x03, _) => "Real time clock",
        (0x08, 0x04, _) => "Hot plug controller",
        (0x08, 0x05, _) => "SD host controller",
        (0x08, _, _) => "System peripheral",
        (0x09, 0x00, _) => "Keyboard controller",
        (0x09, 0x01, _) => "Digitizer",
        (0x09, 0x02, _) => "Mouse controller",
        (0x09, _, _) => "Input device controller",
        (0x0A, 0x00, _) => "Docking station",
        (0x0A, _, _) => "Docking station",
        (0x0B, 0x10, _) => "RISC processor",
        (0x0B, 0x20, _) => "MIPS processor",
        (0x0B, 0x30, _) => "Alpha processor",
        (0x0B, 0x40, _) => "ARM processor",
        (0x0B, _, _) => "Processor",
        (0x0C, 0x00, _) => "FireWire (IEEE 1394)",
        (0x0C, 0x01, _) => "ACCESS bus controller",
        (0x0C, 0x02, _) => "SSA bus controller",
        (0x0C, 0x03, 0x00) => "USB controller (UHCI)",
        (0x0C, 0x03, 0x10) => "USB controller (OHCI)",
        (0x0C, 0x03, 0x20) => "USB 2 controller (EHCI)",
        (0x0C, 0x03, 0x30) => "USB 3 controller (xHCI)",
        (0x0C, 0x03, 0x80) => "USB 3 controller (xHCI with legacy support)",
        (0x0C, 0x03, _) => "USB controller",
        (0x0C, 0x04, _) => "Fibre Channel controller",
        (0x0C, 0x05, _) => "SMBus",
        (0x0C, 0x06, _) => "InfiniBand controller",
        (0x0C, 0x08, _) => "USB4 host controller",
        (0x0C, 0x09, _) => "I3C host controller",
        (0x0C, _, _) => "Serial bus controller",
        (0x0D, 0x00, _) => "Infrared controller",
        (0x0D, 0x01, _) => "Consumer infrared device",
        (0x0D, 0x10, _) => "Wireless controller",
        (0x0D, 0x11, _) => "Bluetooth device",
        (0x0D, _, _) => "Wireless controller",
        (0x0E, _, _) => "Intelligent I/O controller",
        (0x0F, 0x01, _) => "Video controller",
        (0x0F, _, _) => "Satellite communication controller",
        (0x10, 0x00, _) => "Network and computing encryption",
        (0x10, _, _) => "Encryption controller",
        (0x11, _, _) => "Signal processing controller",
        (0x12, 0x00, _) => "Math coprocessor",
        (0x12, _, _) => "Processing accelerator",
        (0x13, _, _) => "Non-essential instrumentation",
        _ => "Unknown device",
    }
}

/// A log line built in place: too long a line is cut, never wrapped.
struct Line {
    buf: [u8; 192],
    len: usize,
}

impl Write for Line {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        let take = s.len().min(self.buf.len() - self.len);
        self.buf[self.len..self.len + take].copy_from_slice(&s.as_bytes()[..take]);
        self.len += take;
        Ok(())
    }
}

impl Line {
    fn new() -> Line {
        Line { buf: [0; 192], len: 0 }
    }

    fn reset(&mut self) {
        self.len = 0;
    }

    fn text(&self) -> Option<&str> {
        let mut end = self.len;
        while end > 0 {
            if let Ok(text) = core::str::from_utf8(&self.buf[..end]) {
                return Some(text);
            }
            end -= 1; // a cut line may end mid-character
        }
        None
    }
}

/// One MCFG segment allocation, as the ACPI table describes it: where the
/// configuration space of a bus range sits in memory. A plain struct so the
/// choice below can be checked without an ACPI parser in front of it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Mcfg {
    pub base: u64,
    pub segment: u16,
    pub start_bus: u8,
    pub end_bus: u8,
}

impl Mcfg {
    /// The allocation a boot scan should use: segment 0, the one segment a
    /// single-root-complex machine enumerates, and within it the first entry
    /// with a window the firmware actually mapped. `None` when the table names
    /// no address at all, which is a firmware bug - the drivers then report
    /// their own refusals, and the log says why.
    ///
    /// A board with several segments (a server with two root complexes) wants
    /// them all; the Wyse 5070 has one, and one walk of buses 0 to 255 reaches
    /// every device on it. The bus range is still honoured: a second allocation
    /// that covers another range is not walked by the first.
    pub fn boot(list: &[Mcfg]) -> Option<&Mcfg> {
        let mapped = |s: &Mcfg| s.base != 0 && s.start_bus <= s.end_bus;
        list.iter().find(|s| s.segment == 0 && mapped(s)).or_else(|| list.iter().find(|s| mapped(s)))
    }

    /// Does this allocation answer for a bus?
    pub fn covers(&self, bus: u8) -> bool {
        self.base != 0 && bus >= self.start_bus && bus <= self.end_bus
    }
}

/// One claimed function, as the board's `pci::claim` hands it out. `Copy`, so a
/// driver can keep it in a static beside the controller it belongs to, and the
/// table entry travels with it: `claim.function` is the scan's own record, so a
/// driver that wants a BAR's size or a capability's offset never pays for a
/// lookup or a second search.
///
/// The board half adds what only a live bus can answer - `Claim::bar`,
/// `Claim::window`, `Claim::command`, `Claim::bus_master`, `Claim::park` - and
/// the `pci::release` that gives the function back.
#[derive(Clone, Copy)]
pub struct Claim {
    /// The table entry, as the scan filled it.
    pub function: &'static Function,
    /// Which entry of the table the claim is for, which is its identity: the
    /// board keeps the claim flags and the window state beside it.
    pub(crate) index: usize,
}

impl Claim {
    /// The table index, which is what the claims are keyed by.
    pub const fn index(&self) -> usize {
        self.index
    }

    /// Bus, device and function, for a log line.
    pub const fn bdf(&self) -> (u8, u8, u8) {
        (self.function.bus, self.function.dev, self.function.func)
    }

    /// An I/O BAR as a port number and a size. Ports are not memory: they go
    /// through `crate::port` (`In`/`Out`), and a port that answers nothing
    /// raises no fault for the kernel to recover from, so this reports the
    /// address the firmware assigned and no more.
    pub fn io_bar(&self, slot: usize) -> Option<(u16, u32)> {
        let bar = self.function.bars.get(slot)?;
        if !bar.io() || !bar.assigned() {
            return None;
        }
        Some((bar.addr as u16, bar.size as u32))
    }

    /// The best interrupt source the function has, as the boot log words it:
    /// `msi-x`, `msi`, `irq gsi N`, or `no interrupt`.
    pub fn interrupt(&self) -> &'static str {
        self.function.interrupt()
    }
}

/// A size as the log wants it: 64 KiB, 4 MiB, 480 B.
fn scale(size: u64) -> (u64, &'static str) {
    const UNITS: [(&str, u64); 4] = [("GiB", 1 << 30), ("MiB", 1 << 20), ("KiB", 1 << 10), ("B", 1)];
    for (unit, step) in UNITS {
        if size >= step && size.is_multiple_of(step) {
            return (size / step, unit);
        }
    }
    (size, "B")
}

// The board half, and the only part of this file a driver reaches for besides
// the types above: the table the scan filled, the claims, and the interrupts.
// It lives in the Intel layer because it is the page table, the I/O APIC and
// the local APIC that make it work, and it is compiled only for the Wyse -
// which is also why the host tests include this file without it.
// The names are for the Stage 2 drivers, and an unwired one is the usual state
// halfway through the port, so the import list stays whole rather than growing
// a gate per line.
// `target_os = "none"` is what separates a kernel build from a host check crate
// that includes this file by path: the kernel gets the bus, the claims and the
// vectors from src/arch/x86_64/pci_cfg.rs, and a host check keeps the layer
// above and brings its own stand-in, which is how the same driver front ends
// build on either side. This module is compiled only for the Wyse board.
#[cfg(target_os = "none")]
#[allow(unused_imports)] // the Stage 2 drivers, agents 13 to 19, name these
pub use crate::pci_cfg::{
    alloc_msi, bus_info, BusInfo, claim, count, disable_msi, enable_msi, enable_msi_any, enable_msix, enable_msix_any,
    find, find_class, find_id, find_where, has_dmar, init, intx_gsi, is_claimed, map_window, mask_intx,
    msi_supported, msix_entries, msix_window, remapping, release, route_intx, summary_line, table, unclaimed,
    with_config,
};
