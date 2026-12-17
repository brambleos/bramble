//! Intel High Definition Audio controller and codec driver core.
//!
//! Everything here is derived from the public Intel "High Definition Audio
//! Specification", Rev 1.0a (the section numbers cited below refer to it),
//! plus the wire formats the specification defines. No vendor or operating
//! system source was used.
//!
//! Module map:
//!
//! - [`regs`]     controller register offsets and field decodes (spec 3.3).
//! - [`reset`]    the bounded controller reset state machine (spec 3.3.7,
//!   5.5.1, 5.5.3); codec addresses equal SDI line ids (spec 5.5.3.2).
//! - [`corb`]     verb encoding (spec 3.7, 7.1.2, 7.3.3), CORB ring
//!   management (spec 3.3.20..3.3.24, 4.4.1) and RIRB parsing
//!   (spec 3.3.25..3.3.31, 3.6.5, 4.4.2).
//! - [`irq`]      INTSTS / stream STS / RIRB status decode and the
//!   write-1-to-clear acknowledgements (spec 3.3.14, 3.3.15, 3.3.23,
//!   3.3.30, 3.3.36).
//! - [`stream`]   stream format word (spec 3.7.1), buffer descriptor lists
//!   (spec 3.6.2, 3.6.3), DMA position buffer (spec 3.6.1) and the stream
//!   reset state machine (spec 3.3.35).
//! - [`codec`]    codec enumeration over the verb interface (spec 5.5.3,
//!   7.2, 7.3.4), Configuration Default decode (spec 7.3.3.31), output
//!   path selection and the power-up verb list.
//!
//! # Performance model
//!
//! Per CLAUDE.md nothing here polls. Commands complete through the RIRB:
//! a batch of verbs is written to the CORB, one CORBWP doorbell is rung,
//! and completion is signalled by the response interrupt (RINTFL / CIS).
//! Playback progresses through buffer-completion interrupts (BCIS in the
//! stream STS, enabled per descriptor by IOC and IOCE). The play position
//! comes from the DMA position buffer programmed through DPLBASE
//! (spec 3.3.32, 3.6.1), never from MMIO reads of LPIB. The only bounded
//! waits are the controller and stream reset sequences the specification
//! itself prescribes, and those are resumable state machines driven by
//! elapsed time from the caller, never spins.

pub mod corb;
pub mod codec;
pub mod irq;
pub mod regs;
pub mod reset;
pub mod stream;
/// The output stream the mixer feeds, on the machine with an HD Audio
/// controller. Nothing else on the bus or in the tree knows it exists.
#[cfg(all(target_os = "none", feature = "wyse"))]
pub mod out;
#[cfg(target_os = "none")]
pub mod pci;
#[cfg(target_os = "none")]
pub mod kern;

/// Memory-mapped access to the controller register block (PCI BAR0).
///
/// Offsets are byte offsets into BAR0 as laid out in spec section 3.3.
/// Implementations must not block; on the kernel side these map to the
/// mapped register window. Register semantics that require a read-back
/// (CRST, SRST, CORBRPRST, RIRBWPRST) are handled by the state machines in
/// [`reset`] and [`stream`], not here.
pub trait Regs {
    fn read8(&mut self, off: u32) -> u8;
    fn read16(&mut self, off: u32) -> u16;
    fn read32(&mut self, off: u32) -> u32;
    fn write8(&mut self, off: u32, v: u8);
    fn write16(&mut self, off: u32, v: u16);
    fn write32(&mut self, off: u32, v: u32);
}

/// DMA-able memory for the CORB, RIRB, buffer descriptor lists and the DMA
/// position buffer (spec 3.6, 4.4.1, 4.4.2).
///
/// `alloc` returns a `(virt, phys)` pair: `virt` is what the driver uses to
/// address the buffer through the write/read helpers below, `phys` is the
/// bus address programmed into the controller's base address registers.
/// Host tests supply a fake whose `virt` indexes a plain buffer; the kernel
/// wiring will map `phys` to `virt` through its DMA allocator. All buffers
/// must be reachable by the controller's DMA engine at `phys`.
pub trait Dma {
    /// Allocate `bytes` bytes aligned to `align` (a power of two). The
    /// CORB, RIRB, BDL and position buffer all require 128-byte alignment
    /// (spec 3.6, 4.4.1.1, 4.4.2).
    fn alloc(&mut self, bytes: usize, align: usize) -> Option<(usize, u64)>;

    fn write8(&mut self, virt: usize, off: usize, v: u8);
    fn write16(&mut self, virt: usize, off: usize, v: u16);
    fn write32(&mut self, virt: usize, off: usize, v: u32);

    fn read8(&mut self, virt: usize, off: usize) -> u8;
    fn read16(&mut self, virt: usize, off: usize) -> u16;
    fn read32(&mut self, virt: usize, off: usize) -> u32;
}

/// Number of verbs the codec enumeration log holds: enough for the whole walk
/// of a codec filling the node space - the function group and root queries, two
/// or three parameters per widget, and the responses a long connection list
/// needs - with room to spare, so the enumeration of any codec the spec allows
/// is replayable from the journal and the driver can say which node it stopped
/// at when a codec does fail. Sized against the host test that walks a full
/// desktop codec (`walk_survives_a_full_desktop_codec`).
pub const VERB_JOURNAL: usize = 256;

/// Number of verbs a power-up sequence may need: the function group, every
/// widget of a chain `MAX_CHAIN` deep, the converter's format and binding, an
/// amplifier word for each end of the chain, one connection choice, the pin
/// control, EAPD, the unsolicited-response arm and its tag. Generous for any
/// legal path and small enough that the core never needs a heap for one.
pub const MAX_POWER_VERBS: usize = 40;