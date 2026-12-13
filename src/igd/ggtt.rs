//! GGTT entry writes through the aperture alias at BAR0 + 8 MB.
//!
//! Broxton Vol 2b p.457 (GTTMMADR_0_2_0_PCI): the aperture "is an
//! alias into which software is required to write Page Table Entry
//! values (PTEs).  PTEs cannot be written directly into the global
//! Graphics Translation Table memory area.  The device snoops writes
//! to this region in order to invalidate any cached translations".
//! A map or unmap is therefore an aliased write plus a read-back of
//! the same entry, which orders it ahead of the flip that will use
//! it (the read-back is the one posted-write read; it runs on the
//! pin/unpin path only, never per frame).
//!
//! PTE format from Kaby Lake Vol 5 p.75 (client HAW = 39): bits
//! (HAW-1):12 = physical address, bit 0 = Present, bits 11:1 ignored.
//! There are 2^20 entries covering the 4 GB GGTT space (Broxton Vol 4
//! p.1, GTTMMADR row: 8 MB of aperture = 2^20 PTEs x 8 B).
//!
//! 0x170000-0x17FFFF is the architecturally reserved null range
//! (Broxton Vol 4 p.2: "Software is allowed to use range x17_0000 to
//! x17_FFFF as the Null range"); `map` refuses to allocate over it
//! and the driver parks unused entries there.

use super::handover::Regs;
use super::regs;
use regs::Reg;

pub struct Ggtt {
    /// Entry -> pinned, so double-mapping a range is a bug we can
    /// assert on without a bitmap of the whole 4 GB.
    last_mapped: Option<(u32, u64)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MapError {
    NotPageAligned,
    PastEnd,
    /// Caller tried to map over the reserved null range.
    NullRange,
    /// Read-back after the alias write still says not-present — the
    /// aperture or the power well is not behaving.
    EntryNotVisible(usize),
}

impl Default for Ggtt {
    fn default() -> Ggtt {
        Ggtt::new()
    }
}

impl Ggtt {
    pub fn new() -> Ggtt {
        Ggtt { last_mapped: None }
    }

    /// GGTT entry index for a 4 KB-aligned GGTT address.
    pub const fn entry_of(ggtt_addr: u32) -> usize {
        (ggtt_addr >> 12) as usize
    }

    /// Aperture offset of an entry: the alias starts at BAR0 + 8 MB,
    /// so a window over BAR0 addresses it with this offset alone
    /// (Broxton Vol 2b p.457, "GTTADR will begin at (GTTMMADR + 8
    /// MB)").
    pub const fn pte_off(entry: usize) -> Reg {
        regs::GGTT_APERTURE_OFF + (entry as u32) * 8
    }

    /// Write a present PTE for `ggtt_addr` -> `phys`, `count_pages`
    /// consecutive pages, reading each entry back to force the
    /// posted write out before the caller can flip to it.
    pub fn map<R: Regs + ?Sized>(
        &mut self,
        r: &mut R,
        ggtt_addr: u32,
        phys: u64,
        count_pages: usize,
    ) -> Result<(), MapError> {
        if phys & 0xFFF != 0 || ggtt_addr & 0xFFF != 0 {
            return Err(MapError::NotPageAligned);
        }
        let first = Self::entry_of(ggtt_addr);
        let end = ggtt_addr as u64 + count_pages as u64 * 4096;
        if first + count_pages > regs::GGTT_PTE_COUNT || end > 1 << 32 {
            return Err(MapError::PastEnd);
        }
        if (ggtt_addr as u64..end).overlaps_null() {
            return Err(MapError::NullRange);
        }
        for i in 0..count_pages {
            let off = Self::pte_off(first + i);
            r.write64(off, regs::ggtt_pte(phys + i as u64 * 4096));
            if r.read64(off) & regs::GGTT_PTE_PRESENT == 0 {
                return Err(MapError::EntryNotVisible(first + i));
            }
        }
        self.last_mapped = Some((ggtt_addr, phys));
        Ok(())
    }

    /// Make entries not-present, read back the same way as `map`.
    /// The caller must have flipped the plane off these pages first
    /// (`flip` is the interrupt-confirmed step).
    pub fn unmap<R: Regs + ?Sized>(
        &mut self,
        r: &mut R,
        ggtt_addr: u32,
        count_pages: usize,
    ) -> Result<(), MapError> {
        let first = Self::entry_of(ggtt_addr);
        if first + count_pages > regs::GGTT_PTE_COUNT {
            return Err(MapError::PastEnd);
        }
        for i in 0..count_pages {
            let off = Self::pte_off(first + i);
            r.write64(off, 0);
            if r.read64(off) & regs::GGTT_PTE_PRESENT != 0 {
                return Err(MapError::EntryNotVisible(first + i));
            }
        }
        Ok(())
    }

    /// Last pinned range, for teardown checks.
    pub fn last_mapped(&self) -> Option<(u32, u64)> {
        self.last_mapped
    }
}

/// Helper so the null check reads like the PRM sentence.
trait NullRange {
    fn overlaps_null(self) -> bool;
}
impl NullRange for core::ops::Range<u64> {
    fn overlaps_null(self) -> bool {
        self.start <= regs::GGTT_NULL_END as u64 && self.end > regs::GGTT_NULL_BASE as u64
    }
}
