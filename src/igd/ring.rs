//! BCS (Blitter Command Streamer) submission: the Gen9 legacy ring,
//! documented end to end, in contrast to execlists whose Blitter
//! side is half-silent in this PRM set.
//!
//! ## Which mode?  Legacy ring, and the PRM says so twice.
//!
//! * GFX_MODE (per-engine Graphics Mode Register, Kaby Vol 2c Pt1
//!   p.899, BCS alias 2229Ch): bit 15 Execlist Enable — "When this
//!   bit is clear, the Execlist mechanism cannot be used. The
//!   context must be loaded via MI_SET_CONTEXT and **the ring must
//!   be loaded via MMIO access**."  The register resets to 0, so
//!   out of reset the Blitter is a legacy ring engine.
//! * Kaby Vol 6 p.15: "Execlists ... cannot be used when the
//!   Execlist Enable bit in the corresponding engine's MODE
//!   register ... BLT_MODE register for the Blitter Engine ...".
//! * The whole legacy register set is fully specified: Ring Buffer
//!   Tail / Head / Start / Control at engine_base + 0x30 / 0x34 /
//!   0x38 / 0x3C, per-engine 4 KB pages (BCS 22030h/22034h/
//!   22038h/2203Ch — Kaby Vol 2c Pt2 p.761-770).
//!
//! Execlists would additionally demand the full context image, LRC
//! PDEs and the submit port pair EXECLIST0/1_CONTENTS at
//! 22250h-2225Fh / 22260h-2226Fh (Kaby Vol 2c Pt1 p.884-886); the
//! Blitter context-descriptor bitting for Broxton-class parts is
//! thin in this set.  For
//! a single-kernel, single-context compositor a legacy ring with
//! one GGTT address space loses nothing: no context switching
//! happens anyway, and the ring is the mode the hardware boots in.
//! TODO(phase-5): execlist if we ever need per-client GPU
//! isolation; cite Vol 6 p.15-19 + Vol 2c Pt1 p.899 as the gate.

use super::blt;
use super::handover::Regs;
use super::regs::Reg;

/// BCS engine MMIO page base (Kaby Vol 2c Pt2 register alias tables
/// print the Blitter unit at 22030h/22034h/22038h/2203Ch =
/// engine base 0x22000 + the standard four-Dword ring set).
pub const BCS_BASE: Reg = 0x22000;
/// Ring Buffer Tail, "Tail Offset" bits 20:3 (QWord granularity),
/// Vol 2c Pt2 p.769-770.  A write updates the parse pointer; HW
/// fetches from the previous tail to the new one.
pub const RING_TAIL: Reg = BCS_BASE + 0x030;
/// Ring Buffer Head, RO mirror of the parse pointer, p.766-768.
pub const RING_HEAD: Reg = BCS_BASE + 0x034;
/// Ring Buffer Start, "Ring Buffer Base Address" bits 31:12 =
/// GraphicsAddress[31:12] — the GGTT address, p.768-769.
pub const RING_START: Reg = BCS_BASE + 0x038;
/// Ring Buffer Control: Buffer Length "U9-1 in 4 KB pages - 1" at
/// 20:12, RBWait W1C bit 11, Semaphore Wait W1C bit 10, Automatic
/// Report Head Pointer 2:1, Ring Buffer Enable bit 0, p.763-765.
pub const RING_CTL: Reg = BCS_BASE + 0x03C;

/// Control encoding helpers.
pub const fn ctl_len(pages: u32) -> Reg {
    ((pages - 1) & 0x1FF) << 12
}
/// Vol 2c p.764: value 3 = report every 128 KB; automatic reporting
/// must be off at 4 KB granularity in ring-buffer mode ("This mode
/// must not be enabled in Ring Buffer mode of scheduling to
/// minimize the auto reports"), and we want it off entirely.
pub const CTL_AUTOREPORT_OFF: Reg = 0 << 1;
pub const CTL_ENABLE: Reg = 1;

/// Start field: GGTT page frame of the ring, [31:12].
pub const fn start_field(ggtt: u64) -> Reg {
    ((ggtt >> 12) & 0xF_FFFF) as Reg
}
/// Tail/Head field: byte offset within the ring, [20:3].
pub const fn offset_field(off: u32) -> Reg {
    off & 0x001F_FFF8
}

// ---------------------------------------------------------------------------
// Forcewake — the documented gap.
// ---------------------------------------------------------------------------
/// Forcewake for GT-side MMIO.  **This is the one sequence in the
/// whole display+copy path that the public register volumes do not
/// print for Broxton/Kaby**: Vol 2b/Vol 2c only reference "the
/// Force Wakeup bit" in prose.  The ring-init note says to set it
/// before first enable and to reset it afterwards, and the
/// ring-disable note polls `0x22A4[6:0] == 0x30`, a Render-unit
/// (RCS page + 0x2A4) status word.  No table names the request
/// register or the Blitter-unit twin; the page-relative guess
/// (BCS + 0x2A4, poll `[6:0] == 0x30` as for RCS) is *believed,
/// not cited*.  Phase 0 must dump 222A0h/222A4h idle-powered and
/// confirm before any write goes there.
///
/// Until then `probe` prints those offsets and this module's
/// caller wraps every MMIO sequence with `forcewake_take` /
/// `forcewake_release` — on firmware-up display the ring is
/// reachable without them at boot (UEFI used the engine moments
/// earlier), so an initial no-op here is safe on the 5070 and this
/// function documents that assumption loudly.
pub fn forcewake_take_bcs<R: Regs + ?Sized>(_r: &mut R) {
    // TODO(phase-0-probe): write the believed request word once the
    // register is confirmed; deliberately empty until then.
}
pub fn forcewake_release_bcs<R: Regs + ?Sized>(_r: &mut R) {}

// ---------------------------------------------------------------------------
// The ring itself.
// ---------------------------------------------------------------------------

/// Ring memory byte order is little-endian on the wire (x86 + GPU);
/// the writer stores dwords LE so the fake can replay them byte
///wise and so GGTT reads are native.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RingError {
    /// Not enough free space for the command (caller may submit
    /// what is pending and retry — nothing was written).
    OutOfSpace { need_dwords: u32, free_dwords: u32 },
}

/// A wrap-safe producer over one ring buffer.
///
/// `mem` is the CPU-visible window of a ring of `mem.len()` bytes
/// mapped in the GGTT at `ggtt`; the ring must be 2 KB-aligned,
/// its size a power of two between 4 KB and 2 MB (Vol 2c Pt2
/// p.764: Buffer Length is "U9-1 in 4 KB pages", max 1FFh = 512
/// pages = 2 MB, and the Tail field only reaches bit 20).
///
/// The shadow `head` is a *lower bound* on the real head — we never
/// read RING_HEAD per command (posted MMIO reads are the expensive
/// operation); `space()` uses the shadow, and the first thing a
/// full ring does is `sync_head()` (one read) before giving up.
pub struct Ring<'a> {
    mem: &'a mut [u8],
    ggtt: u64,
    tail: u32,
    head_shadow: u32,
}

impl<'a> Ring<'a> {
    pub fn new(mem: &'a mut [u8], ggtt: u64) -> Option<Self> {
        let size = mem.len();
        if !(4096..=2 * 1024 * 1024).contains(&size) || !size.is_power_of_two() || ggtt & 0xFFF != 0
        {
            return None;
        }
        Some(Self {
            mem,
            ggtt,
            tail: 0,
            head_shadow: 0,
        })
    }

    pub fn size_dwords(&self) -> u32 {
        (self.mem.len() / 4) as u32
    }

    /// Free dwords against the shadow head; 1 dword is held back so
    /// tail == head is always the empty ring, never the full one.
    pub fn space_dwords(&self) -> u32 {
        let mask = (self.mem.len() / 4 - 1) as u32;
        let head_dw = self.head_shadow / 4;
        let tail_dw = self.tail / 4;
        (head_dw.wrapping_sub(tail_dw).wrapping_sub(1)) & mask
    }

    /// Re-read RING_HEAD into the shadow (single posted read).
    pub fn sync_head<R: Regs + ?Sized>(&mut self, r: &mut R) {
        self.head_shadow = r.read(RING_HEAD) & offset_field(0xFFFF_FFFF);
    }

    /// Append raw dwords without a space check — internal and test
    /// use only after `space_dwords` was checked.
    pub fn push_dwords_unchecked(&mut self, dws: &[u32]) {
        let mask = (self.mem.len() - 1) as u32; // size is a power of two
        for dw in dws {
            let at = (self.tail & mask) as usize;
            self.mem[at..at + 4].copy_from_slice(&dw.to_le_bytes());
            self.tail = (self.tail + 4) & mask;
        }
    }

    /// Append one encoded command (its own length word).
    pub fn push_cmd<const N: usize>(&mut self, cmd: &[u32; N]) -> Result<(), RingError> {
        let need = if N.is_multiple_of(2) { N } else { N + 1 };
        let free = self.space_dwords();
        if free < need as u32 {
            return Err(RingError::OutOfSpace {
                need_dwords: need as u32,
                free_dwords: free,
            });
        }
        self.push_dwords_unchecked(cmd);
        if !N.is_multiple_of(2) {
            self.push_dwords_unchecked(&[blt::MI_NOOP]);
        }
        debug_assert_eq!(
            self.tail % 8,
            0,
            "QWord-aligned commands keep the tail aligned"
        );
        Ok(())
    }

    /// Kick: one posted write of RING_TAIL (bits 20:3 — byte
    /// offset, QWord granular).  The engine parses from head to
    /// the new tail.  `fence_after` is written by a batch's
    /// MI_FLUSH_DW; nothing here waits.
    pub fn commit<R: Regs + ?Sized>(&self, r: &mut R) {
        forcewake_take_bcs(r);
        r.write(RING_TAIL, offset_field(self.tail));
        forcewake_release_bcs(r);
    }

    /// Program the ring set from cold, in the order the register
    /// text requires ("Ring Buffer Tail Offsets must be properly
    /// programmed before ring is enabled. A Ring Buffer can be
    /// enabled when empty", Vol 2c Pt2 p.769).  The ring is
    /// disabled first so stale state cannot parse garbage (p.764:
    /// disabling with head == tail invalidates all loaded state).
    pub fn init_hw<R: Regs + ?Sized>(&mut self, r: &mut R) {
        forcewake_take_bcs(r);
        r.write(RING_CTL, 0);
        r.write(RING_START, start_field(self.ggtt));
        r.write(RING_HEAD, 0);
        r.write(RING_TAIL, 0);
        let pages = (self.mem.len() / 4096) as u32;
        r.write(RING_CTL, ctl_len(pages) | CTL_AUTOREPORT_OFF | CTL_ENABLE);
        self.tail = 0;
        self.head_shadow = 0;
        forcewake_release_bcs(r);
    }

    /// Append an encoded command *and* fence it: command,
    /// MI_FLUSH_DW store, MI_USER_INTERRUPT, MI_BATCH_BUFFER_END.
    /// Space is checked atomically (all-or-nothing).
    pub fn submit_fence<const N: usize>(
        &mut self,
        cmd: &[u32; N],
        fence_ggtt: u64,
        fence_value: u64,
    ) -> Result<(), RingError> {
        let (f, flen) = blt::flush_dw_store(fence_ggtt, fence_value);
        let need = N as u32 + flen + 2;
        let free = self.space_dwords();
        if free < need {
            return Err(RingError::OutOfSpace {
                need_dwords: need,
                free_dwords: free,
            });
        }
        self.push_dwords_unchecked(cmd);
        self.push_dwords_unchecked(&f);
        self.push_dwords_unchecked(&[blt::MI_USER_INTERRUPT, blt::MI_BATCH_BUFFER_END]);
        if !need.is_multiple_of(2) {
            self.push_dwords_unchecked(&[blt::MI_NOOP]);
        }
        debug_assert_eq!(self.tail % 8, 0);
        Ok(())
    }

    /// Queue a fill without committing (batched blits share one
    /// tail write).  Ends the ring stream implicitly — the caller
    /// must eventually `commit()`, and every queued op is followed
    /// by a fence only when `submit_fence` is used.
    pub fn queue<const N: usize>(&mut self, cmd: &[u32; N]) -> Result<(), RingError> {
        self.push_cmd(cmd)
    }

    /// The ring's CPU-visible bytes (for the host fake engine, and
    /// for anything that must inspect the queued commands).
    pub fn bytes(&self) -> &[u8] {
        self.mem
    }

    pub const fn tail(&self) -> u32 {
        self.tail
    }
    pub const fn head_shadow(&self) -> u32 {
        self.head_shadow
    }
    pub const fn ggtt(&self) -> u64 {
        self.ggtt
    }
}

/// Build a complete copy batch into a scratch buffer: the command,
/// then MI_FLUSH_DW storing `fence_value` to `fence_ggtt`, then
/// MI_USER_INTERRUPT (so the BCS raises its engine IRQ for the
/// completion), then MI_BATCH_BUFFER_END.  Returns the dword slice
/// length.  The fence store happens *after* the blit drains (the
/// flush waits for all pending writes, Vol 2a p.990), so the
/// fence value is the completion evidence; the user interrupt is
/// only the wakeup, never the truth.
pub fn close_copy_batch<const N: usize>(
    cmd: &[u32; N],
    out: &mut [u32],
    fence_ggtt: u64,
    fence_value: u64,
) -> usize {
    let (f, flen_) = blt::flush_dw_store(fence_ggtt, fence_value);
    let flen = flen_ as usize;
    let mut n = N + flen + 2;
    if !n.is_multiple_of(2) {
        n += 1; // one MI_NOOP pad, see push_cmd
    }
    assert!(out.len() >= n, "batch scratch too small");
    out[..N].copy_from_slice(cmd);
    out[N..N + flen].copy_from_slice(&f);
    out[N + flen] = blt::MI_USER_INTERRUPT;
    out[N + flen + 1] = blt::MI_BATCH_BUFFER_END;
    if !(N + flen + 2).is_multiple_of(2) {
        out[N + flen + 2] = blt::MI_NOOP;
    }
    n
}
