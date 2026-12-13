//! Stream format word, buffer descriptor lists, DMA position buffer and
//! the stream reset state machine.
//!
//! The format word follows spec 3.7.1 (PCM Format Structure) and the
//! stream descriptor FMT register, spec 3.3.41. Buffer descriptor list
//! entries follow spec 3.6.2/3.6.3: 16 bytes each, a 64-bit 128-byte
//! aligned address, a 32-bit byte length of at least one Word, and an
//! Interrupt-on-Completion flag in bit 0. The DMA position buffer follows
//! spec 3.6.1: 128-byte aligned, one Dword per stream at offset 2*n,
//! holding the stream's position in its cyclic buffer. Stream reset
//! follows spec 3.3.35: assert SRST with RUN clear, read the 1 back,
//! clear SRST, read the 0 back, then program and run.

use crate::hda::regs::{
    sd_bdpl, sd_bdpu, sd_cbl, sd_ctl, sd_fmt, sd_lvi, SD_CTL_DEIE, SD_CTL_FEIE, SD_CTL_IOCE,
    SD_CTL_RUN, SD_CTL_SRST,
};
use crate::hda::{Dma, Regs};

/// Required alignment of BDL, CORB, RIRB and position buffers (spec 3.6,
/// 4.4.1.1, 4.4.2).
pub const BUF_ALIGN: usize = 128;

// --- Format word (spec 3.7.1) ---------------------------------------------

/// Stream type non-PCM (spec 3.7.1, bit 15).
pub const FMT_TYPE_NON_PCM: u16 = 1 << 15;
/// Sample base rate 44.1 kHz (spec 3.7.1, bit 14; 0 is 48 kHz).
pub const FMT_BASE_44: u16 = 1 << 14;

/// Decoded PCM stream format (spec 3.7.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Fmt {
    /// True for 44.1 kHz base, false for 48 kHz.
    pub base44: bool,
    /// Sample rate multiplier field: 0..3 selects x1..x4 (MULT field).
    pub mult: u8,
    /// Sample rate divisor: 1..8 (DIV field).
    pub div: u8,
    /// Bits per sample: 8, 16, 20, 24 or 32 (BITS field).
    pub bits: u8,
    /// Channels per sample block: 1..16 (CHAN field).
    pub chans: u8,
}

/// Encode a format word (spec 3.7.1). Returns `None` for field values the
/// specification reserves.
pub const fn fmt_encode(f: &Fmt) -> Option<u16> {
    if f.mult > 3 || f.div == 0 || f.div > 8 || f.chans == 0 || f.chans > 16 {
        return None;
    }
    let bits = match f.bits {
        8 => 0u16,
        16 => 1,
        20 => 2,
        24 => 3,
        32 => 4,
        _ => return None,
    };
    Some(
        (f.base44 as u16) * FMT_BASE_44
            + ((f.mult as u16) << 11)
            + ((f.div as u16 - 1) << 8)
            + (bits << 4)
            + (f.chans as u16 - 1),
    )
}

/// Decode a format word (spec 3.7.1). Reserved encodings decode to the
/// nearest defined value; callers should validate with [`fmt_valid`].
pub const fn fmt_decode(v: u16) -> Fmt {
    let bits = match (v >> 4) & 0x7 {
        0 => 8,
        1 => 16,
        2 => 20,
        3 => 24,
        4 => 32,
        _ => 0,
    };
    Fmt {
        base44: v & FMT_BASE_44 != 0,
        mult: ((v >> 11) & 0x7) as u8,
        div: (((v >> 8) & 0x7) as u8) + 1,
        bits,
        chans: ((v & 0xF) as u8) + 1,
    }
}

/// True when every field of a format word is a defined encoding (spec
/// 3.7.1 reserves only MULT 100b..111b and BITS 101b..111b; every DIV and
/// CHAN value 000b..111b is defined).
pub const fn fmt_valid(v: u16) -> bool {
    (v >> 11) & 0x7 <= 3 && ((v >> 4) & 0x7) <= 4
}

/// Sample rate in Hz for a format word, or 0 when a field is reserved
/// (spec 3.7.1: rate = base * (MULT+1) / DIV).
pub const fn fmt_rate(v: u16) -> u32 {
    if ((v >> 11) & 0x7) > 3 {
        return 0;
    }
    let base: u32 = if v & FMT_BASE_44 != 0 { 44_100 } else { 48_000 };
    let mult = ((v >> 11) & 0x7) as u32 + 1;
    let div = ((v >> 8) & 0x7) as u32 + 1;
    base * mult / div
}

/// 16-bit Words per sample block for a format word: bits * channels / 16,
/// used to check stream payload against OUTSTRMPAY/INSTRMPAY (spec 3.3.11,
/// 3.3.12).
pub const fn fmt_words(v: u16) -> u16 {
    let bits = match (v >> 4) & 0x7 {
        0 => 8u16,
        1 => 16,
        2 => 20,
        3 => 24,
        4 => 32,
        _ => return 0,
    };
    let chans = (v & 0xF) + 1;
    bits * chans / 16
}
// --- Buffer descriptor list (spec 3.6.2, 3.6.3) ----------------------------

/// One buffer descriptor list entry (spec 3.6.3, Table 50).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Bdle {
    /// 64-bit buffer address; must be 128-byte aligned.
    pub addr: u64,
    /// Buffer length in bytes; at least one Word (2 bytes).
    pub len: u32,
    /// Interrupt on Completion flag (entry bit 0).
    pub ioc: bool,
}

/// Validate a BDLE against the specification's constraints (spec 3.6.3):
/// 128-byte aligned address, length of at least one Word and an even
/// number of bytes.
pub const fn bdle_valid(e: &Bdle) -> bool {
    e.addr.is_multiple_of(BUF_ALIGN as u64) && e.len >= 2 && e.len.is_multiple_of(2)
}

/// Write one BDLE into the BDL at `idx` (spec 3.6.3 layout: address,
/// length, flags with IOC in bit 0).
pub fn bdle_write(dma: &mut impl Dma, virt: usize, idx: usize, e: &Bdle) {
    let off = idx * 16;
    dma.write32(virt, off, e.addr as u32);
    dma.write32(virt, off + 4, (e.addr >> 32) as u32);
    dma.write32(virt, off + 8, e.len);
    dma.write32(virt, off + 12, e.ioc as u32);
}

/// A built buffer descriptor list: `entries` entries (spec 3.6.2 requires
/// at least two, at most 256), 128-byte aligned, at `virt`/`phys`.
#[derive(Debug, Clone, Copy)]
pub struct Bdl {
    /// Virtual address used to reach the list through [`Dma`].
    pub virt: usize,
    /// Bus address programmed into BDPL/BDPU.
    pub phys: u64,
    /// Number of entries; LVI is entries - 1 (spec 3.3.39).
    pub entries: usize,
}

impl Bdl {
    /// A list of `entries` entries (2..=256).
    pub const fn new(virt: usize, phys: u64, entries: usize) -> Option<Self> {
        if entries >= 2 && entries <= 256 {
            Some(Bdl {
                virt,
                phys,
                entries,
            })
        } else {
            None
        }
    }

    /// Last Valid Index for the stream descriptor (spec 3.3.39: LVI must be
    /// at least 1, i.e. at least two entries).
    pub const fn lvi(&self) -> u8 {
        (self.entries - 1) as u8
    }
}

// --- DMA position buffer (spec 3.6.1) ---------------------------------------

/// Read the DMA position (bytes into the cyclic buffer) for register-set
/// stream `idx` from the position buffer (spec 3.6.1: Dword 2*n). This is
/// the play position source; never poll LPIB for it.
pub fn pos_read(dma: &mut impl Dma, virt: usize, idx: usize) -> u32 {
    dma.read32(virt, idx * 8)
}

// --- Stream reset state machine (spec 3.3.35) --------------------------------

/// Budget for SRST read-backs. The specification gives no bound for stream
/// sequencing; conservative host-side default, same rationale as
/// [`crate::hda::reset`].
pub const T_SRST_US: u64 = 1_000;

/// Phases of the stream reset sequence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SdPhase {
    /// Assert SRST with RUN clear.
    Enter,
    /// Waiting for SRST to read back 1.
    WaitSrst1,
    /// Clear SRST.
    Leave,
    /// Waiting for SRST to read back 0.
    WaitSrst0,
    /// Stream is out of reset and ready to program.
    Done,
    /// A wait exceeded its budget.
    TimedOut,
}

/// Which wait exceeded its budget.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SdTimeout {
    Srst1,
    Srst0,
}

/// Outcome of one [`SdReset::step`] call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SdStep {
    /// The machine advanced; call again.
    Progress,
    /// The stream is out of reset and ready to program.
    Done,
    /// A bounded wait expired.
    TimedOut(SdTimeout),
}

/// Resumable stream reset for the descriptor at register-set index `idx`.
#[derive(Debug, Clone, Copy)]
pub struct SdReset {
    idx: u32,
    phase: SdPhase,
    since_us: u64,
}

impl SdReset {
    /// A fresh sequence for the descriptor at register-set index `idx`.
    pub const fn new(idx: u32) -> Self {
        SdReset {
            idx,
            phase: SdPhase::Enter,
            since_us: 0,
        }
    }

    /// Current phase.
    pub const fn phase(&self) -> SdPhase {
        self.phase
    }

    /// Advance by one step; at most one register read per step. `now_us` is
    /// a monotonic microsecond timestamp from the caller.
    pub fn step<R: Regs>(&mut self, regs: &mut R, now_us: u64) -> SdStep {
        let base = sd_ctl(self.idx);
        match self.phase {
            SdPhase::Enter => {
                // RUN must be clear before SRST is asserted (spec 3.3.35);
                // clearing it here keeps the caller from having to.
                let v = regs.read32(base);
                regs.write32(base, (v & !SD_CTL_RUN) | SD_CTL_SRST);
                self.enter(SdPhase::WaitSrst1, now_us);
                SdStep::Progress
            }
            SdPhase::WaitSrst1 => {
                let v = regs.read32(base);
                if v & SD_CTL_SRST != 0 {
                    self.enter(SdPhase::Leave, now_us);
                    SdStep::Progress
                } else if now_us - self.since_us > T_SRST_US {
                    self.phase = SdPhase::TimedOut;
                    SdStep::TimedOut(SdTimeout::Srst1)
                } else {
                    SdStep::Progress
                }
            }
            SdPhase::Leave => {
                regs.write32(base, 0);
                self.enter(SdPhase::WaitSrst0, now_us);
                SdStep::Progress
            }
            SdPhase::WaitSrst0 => {
                let v = regs.read32(base);
                if v & SD_CTL_SRST == 0 {
                    self.phase = SdPhase::Done;
                    SdStep::Done
                } else if now_us - self.since_us > T_SRST_US {
                    self.phase = SdPhase::TimedOut;
                    SdStep::TimedOut(SdTimeout::Srst0)
                } else {
                    SdStep::Progress
                }
            }
            SdPhase::Done | SdPhase::TimedOut => SdStep::Progress,
        }
    }

    fn enter(&mut self, phase: SdPhase, now_us: u64) {
        self.phase = phase;
        self.since_us = now_us;
    }
}

/// Values programmed into a stream descriptor after its reset completed.
#[derive(Debug, Clone, Copy)]
pub struct SdSetup {
    /// Link stream tag (spec 3.3.35, STRM field).
    pub tag: u8,
    /// Cyclic buffer length in bytes (spec 3.3.38).
    pub cbl: u32,
    /// Last valid index (spec 3.3.39).
    pub lvi: u8,
    /// Stream format word (spec 3.3.41, 3.7.1).
    pub fmt: u16,
    /// BDL bus address (spec 3.3.42, 3.3.43).
    pub bdl_phys: u64,
    /// Interrupt on completion enable (spec 3.3.35).
    pub ioce: bool,
}

/// Program a stream descriptor after its reset completed (spec 3.3.35
/// onwards). CBL, LVI and the BDL pointers may only be written while RUN is
/// 0, which the reset sequence guarantees. Error interrupts (DEIE, FEIE)
/// are enabled alongside IOCE so descriptor and FIFO errors surface.
pub fn apply_setup<R: Regs>(regs: &mut R, idx: u32, s: &SdSetup) {
    let ctl =
        (((s.tag & 0xF) as u32) << 20) | SD_CTL_DEIE | SD_CTL_FEIE | ((s.ioce as u32) * SD_CTL_IOCE);
    regs.write32(sd_ctl(idx), ctl);
    regs.write32(sd_cbl(idx), s.cbl);
    regs.write16(sd_lvi(idx), s.lvi as u16);
    regs.write16(sd_fmt(idx), s.fmt);
    regs.write32(sd_bdpl(idx), (s.bdl_phys as u32) & !0x7F);
    regs.write32(sd_bdpu(idx), (s.bdl_phys >> 32) as u32);
}

/// Set RUN for the descriptor at register-set index `idx` (spec 3.3.35).
pub fn run<R: Regs>(regs: &mut R, idx: u32) {
    let base = sd_ctl(idx);
    let v = regs.read32(base);
    regs.write32(base, v | SD_CTL_RUN);
}

/// Clear RUN for the descriptor at register-set index `idx` (spec 3.3.35).
pub fn stop<R: Regs>(regs: &mut R, idx: u32) {
    let base = sd_ctl(idx);
    let v = regs.read32(base);
    regs.write32(base, v & !SD_CTL_RUN);
}
