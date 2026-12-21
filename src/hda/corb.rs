//! Verb encoding, CORB ring management and RIRB parsing.
//!
//! Command layout (spec 7.1.2, Figure 52): bits 31:28 are the codec
//! address (CAd; 15 is the broadcast address), bit 27 is the indirect
//! addressing flag (0 = direct), bits 26:20 the node id, and bits 19:0 the
//! verb and payload. Two verb shapes exist (spec 7.3.3 tables):
//!
//! - 12-bit verb encodings with an 8-bit payload, e.g. Get Parameter F00h,
//!   Set Power State 705h, Function Reset 7FFh. The 12-bit encoding sits
//!   in bits 19:8.
//! - 4-bit verb encodings with a 16-bit payload, e.g. Set Converter Format
//!   2h, Set Amplifier Gain/Mute 3h. The 4-bit verb sits in bits 19:16 and
//!   the 16-bit payload in bits 15:0.
//!
//! CORB pointer semantics follow the worked example in spec 4.4.1.4: the
//! write pointer holds the index of the last command written, the read
//! pointer the index of the last command fetched, commands are written
//! starting at (CORBWP + 1) mod entries (so the first command after
//! initialisation lands in entry 1), and the engine is idle when
//! CORBRP == CORBWP. RIRB semantics follow spec 4.4.2: the hardware
//! increments the write pointer before each 8-byte response write (so the
//! first response lands in entry 1), the read pointer is kept by software,
//! and entries are read up to and including the write pointer.

use crate::hda::regs::{
    CORBCTL, CORBCTL_RUN, CORBLBASE, CORBRP, CORBRP_RST, CORBSIZE, CORBUBASE, CORBWP, RIRBCTL,
    RIRBCTL_DMAEN, RIRBCTL_RINTCTL, RIRBLBASE, RIRBUBASE, RIRBWP, RIRBWP_RST, RIRBSTS,
    RIRBSTS_OIS, RIRBSTS_RINTFL, RIRBSIZE, RINTCNT,
};
use crate::hda::{Dma, Regs};

// --- Verb encodings (spec 7.3.3) -----------------------------------------

/// Get Parameter, 12-bit, payload = parameter id (spec 7.3.3.1).
pub const GET_PARAMETER: u16 = 0xF00;
/// Connection Select get (spec 7.3.3.2).
pub const CONN_SEL_GET: u16 = 0xF01;
/// Connection Select set (spec 7.3.3.2).
pub const CONN_SEL_SET: u16 = 0x701;
/// Get Connection List Entry (spec 7.3.3.3).
pub const GET_CONN_LIST: u16 = 0xF02;
/// SDI Select get (spec 7.3.3.12).
pub const SDI_SEL_GET: u16 = 0xF04;
/// SDI Select set (spec 7.3.3.12).
pub const SDI_SEL_SET: u16 = 0x704;
/// Power State get (spec 7.3.3.10).
pub const PWR_GET: u16 = 0xF05;
/// Power State set (spec 7.3.3.10).
pub const PWR_SET: u16 = 0x705;
/// Converter Stream/Channel get (spec 7.3.3.11).
pub const CONV_CTRL_GET: u16 = 0xF06;
/// Converter Stream/Channel set (spec 7.3.3.11).
pub const CONV_CTRL_SET: u16 = 0x706;
/// Pin Widget Control get (spec 7.3.3.13).
pub const PIN_CTRL_GET: u16 = 0xF07;
/// Pin Widget Control set (spec 7.3.3.13).
pub const PIN_CTRL_SET: u16 = 0x707;
/// Unsolicited Response get (spec 7.3.3.14).
pub const UNSOL_GET: u16 = 0xF08;
/// Unsolicited Response set (spec 7.3.3.14).
pub const UNSOL_SET: u16 = 0x708;
/// Pin Sense get (spec 7.3.3.15).
pub const PIN_SENSE: u16 = 0xF09;
/// Pin Sense execute (impedance trigger, spec 7.3.3.15).
pub const PIN_SENSE_EXEC: u16 = 0x709;
/// EAPD/BTL get (spec 7.3.3.16).
pub const EAPD_GET: u16 = 0xF0C;
/// EAPD/BTL set (spec 7.3.3.16).
pub const EAPD_SET: u16 = 0x70C;
/// Configuration Default get (spec 7.3.3.31).
pub const CONFIG_DEFAULT: u16 = 0xF1C;
/// Implementation Identification get (spec 7.3.3.30).
pub const IMPL_ID: u16 = 0xF20;
/// Stripe Control get (spec 7.3.3.32).
pub const STRIPE_GET: u16 = 0xF24;
/// Stripe Control set (spec 7.3.3.32).
pub const STRIPE_SET: u16 = 0x724;
/// Converter Channel Count get (spec 7.3.3.35).
pub const CONV_CHCNT_GET: u16 = 0xF2D;
/// Converter Channel Count set (spec 7.3.3.35).
pub const CONV_CHCNT_SET: u16 = 0x72D;
/// ELD Data get (spec 7.3.3.34).
pub const ELD_GET: u16 = 0xF2F;
/// Function Reset, execute (spec 7.3.3.33).
pub const FUNC_RESET: u16 = 0x7FF;

/// Set Converter Format, 4-bit verb, 16-bit payload = format word
/// (spec 7.3.3.8).
pub const SET_STREAM_FMT: u8 = 0x2;
/// Get Converter Format, 4-bit verb (spec 7.3.3.8).
pub const GET_STREAM_FMT: u8 = 0xA;
/// Set Amplifier Gain/Mute, 4-bit verb, 16-bit payload (spec 7.3.3.7).
pub const SET_AMP: u8 = 0x3;
/// Get Amplifier Gain/Mute, 4-bit verb, 16-bit payload (spec 7.3.3.7).
pub const GET_AMP: u8 = 0xB;
/// Set Processing Coefficient, 4-bit verb (spec 7.3.3.6).
pub const SET_PROC_COEF: u8 = 0x4;

/// Broadcast codec address (spec 7.1.2).
pub const CAD_BROADCAST: u8 = 15;

/// Encode a 12-bit-verb command with an 8-bit payload.
///
/// `verb` must fit 12 bits (spec 7.3.3 encodings such as F00h..7FFh).
pub const fn cmd(cad: u8, nid: u8, verb: u16, payload: u8) -> u32 {
    ((cad as u32) << 28) | ((nid as u32) << 20) | ((verb as u32 & 0xFFF) << 8) | payload as u32
}

/// Encode a 4-bit-verb command with a 16-bit payload.
pub const fn cmd_wide(cad: u8, nid: u8, verb: u8, payload: u16) -> u32 {
    ((cad as u32) << 28) | ((nid as u32) << 20) | ((verb as u32 & 0xF) << 16) | payload as u32
}

/// Which verb of a batch the answer numbered `seq` is for. A codec answers every
/// verb, in the order they were sent (spec 4.4.1.3), so the answers are counted
/// and the count is the name. `mark` is the number of the batch's first verb plus
/// one, so that zero means no batch; `n` is how many verbs it had.
pub const fn answer_of(mark: u64, n: u64, seq: u64) -> Option<usize> {
    if mark == 0 || seq + 1 < mark || seq + 1 - mark >= n {
        None
    } else {
        Some((seq + 1 - mark) as usize)
    }
}

/// Decode the codec address field of a command (spec 7.1.2).
pub const fn cmd_cad(c: u32) -> u8 {
    ((c >> 28) & 0xF) as u8
}
/// Decode the node id field of a command (spec 7.1.2).
pub const fn cmd_nid(c: u32) -> u8 {
    ((c >> 20) & 0x7F) as u8
}
/// Decode the 20-bit verb-and-payload field of a command.
pub const fn cmd_verb_payload(c: u32) -> u32 {
    c & 0xF_FFFF
}

/// Ring entry count from a CORBSIZE/RIRBSIZE select field (spec 3.3.24,
/// 3.3.31): 00 = 2 entries, 01 = 16 entries, 10 = 256 entries, 11
/// reserved.
pub const fn ring_entries(size_reg: u8) -> Option<usize> {
    match size_reg & 0x3 {
        0 => Some(2),
        1 => Some(16),
        2 => Some(256),
        _ => None,
    }
}

/// True when the capability mask (bits 7:4 of a size register) includes
/// `entries` (spec 3.3.24, 3.3.31).
pub const fn ring_cap_supported(size_reg: u8, entries: usize) -> bool {
    let cap = size_reg >> 4;
    match entries {
        2 => cap & 0x1 != 0,
        16 => cap & 0x2 != 0,
        256 => cap & 0x4 != 0,
        _ => false,
    }
}

/// Errors from ring operations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RingError {
    /// No free entry: the ring is full between CORBWP and CORBRP.
    Full,
    /// A size register holds a reserved selection or an unsupported
    /// capability.
    BadSize,
}
// --- CORB ring -------------------------------------------------------------

/// Software state of the CORB ring. The ring itself lives in DMA memory at
/// `virt` with bus address `phys`.
#[derive(Debug, Clone, Copy)]
pub struct Corb {
    /// Virtual address used to reach the ring through [`Dma`].
    pub virt: usize,
    /// Bus address programmed into CORBLBASE/CORBUBASE.
    pub phys: u64,
    /// Entry count: 2, 16 or 256 (spec 3.3.24).
    pub entries: usize,
    /// Index of the last command written (the CORBWP value to ring).
    pub wp: u8,
}

impl Corb {
    /// A ring of `entries` entries (2, 16 or 256) at the given addresses.
    pub const fn new(virt: usize, phys: u64, entries: usize) -> Option<Self> {
        match entries {
            2 | 16 | 256 => Some(Corb {
                virt,
                phys,
                entries,
                wp: 0,
            }),
            _ => None,
        }
    }

    const fn mask(&self) -> u8 {
        (self.entries - 1) as u8
    }

    /// Free entries given the hardware read pointer (spec 4.4.1.4: the
    /// difference between CORBWP and CORBRP gives the space available;
    /// entry 0 is the sentinel skipped after initialisation).
    pub const fn free(&self, rp: u8) -> usize {
        ((rp.wrapping_sub(self.wp).wrapping_sub(1)) & self.mask()) as usize
    }

    /// Write one verb into the first free entry and advance the software
    /// write pointer. No register access: ring the doorbell with
    /// [`Corb::doorbell`] once a batch is queued.
    pub fn push(&mut self, dma: &mut impl Dma, rp: u8, verb: u32) -> Result<(), RingError> {
        if self.free(rp) == 0 {
            return Err(RingError::Full);
        }
        let idx = (self.wp + 1) & self.mask();
        dma.write32(self.virt, idx as usize * 4, verb);
        self.wp = idx;
        Ok(())
    }

    /// Ring the doorbell: publish the software write pointer to the
    /// controller. One call per batch, however many verbs were pushed.
    pub fn doorbell(&mut self, regs: &mut impl Regs) {
        regs.write16(CORBWP, self.wp as u16);
    }

    /// Program the base and size registers and start the engine. Must run
    /// with the engine stopped (CORBRUN = 0) and after [`corb_rp_reset`].
    pub fn program(&self, regs: &mut impl Regs, size_sel: u8) {
        regs.write32(CORBLBASE, self.phys as u32 & !0x7F);
        regs.write32(CORBUBASE, (self.phys >> 32) as u32);
        regs.write8(CORBSIZE, size_sel);
        let ctl = regs.read8(CORBCTL);
        regs.write8(CORBCTL, ctl | CORBCTL_RUN);
    }
}

/// Reset the CORB read pointer per spec 3.3.21: write 1 to bit 15 and read
/// the 1 back, then write 0 and read the 0 back. The engine must be
/// stopped. Each verification is a single read; this never loops.
pub fn corb_rp_reset(regs: &mut impl Regs) -> Result<(), RingError> {
    regs.write16(CORBRP, CORBRP_RST);
    if regs.read16(CORBRP) & CORBRP_RST == 0 {
        return Err(RingError::BadSize);
    }
    regs.write16(CORBRP, 0);
    if regs.read16(CORBRP) & CORBRP_RST != 0 {
        return Err(RingError::BadSize);
    }
    Ok(())
}

/// Hardware read pointer: index of the last command fetched (spec 3.3.21).
pub fn corb_rp(regs: &mut impl Regs) -> u8 {
    (regs.read16(CORBRP) & 0xFF) as u8
}

// --- RIRB ring --------------------------------------------------------------

/// One RIRB entry (spec 3.6.5, 4.4.2.1): the 32-bit response plus the
/// controller-appended extended word carrying the codec address (SDI line)
/// and the solicited/unsolicited flag.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Response {
    /// Response data from the codec.
    pub resp: u32,
    /// Codec address (SDI line the response arrived on).
    pub codec: u8,
    /// True for unsolicited responses (Resp_Ex bit 4).
    pub unsolicited: bool,
}

/// Software state of the RIRB ring. The read pointer is software-owned
/// (spec 4.4.2); the hardware write pointer is read from RIRBWP.
#[derive(Debug, Clone, Copy)]
pub struct Rirb {
    /// Virtual address used to reach the ring through [`Dma`].
    pub virt: usize,
    /// Bus address programmed into RIRBLBASE/RIRBUBASE.
    pub phys: u64,
    /// Entry count: 2, 16 or 256 (spec 3.3.31).
    pub entries: usize,
    /// Index of the last response read by software.
    pub rp: u8,
}

impl Rirb {
    /// A ring of `entries` entries (2, 16 or 256) at the given addresses.
    pub const fn new(virt: usize, phys: u64, entries: usize) -> Option<Self> {
        match entries {
            2 | 16 | 256 => Some(Rirb {
                virt,
                phys,
                entries,
                rp: 0,
            }),
            _ => None,
        }
    }

    const fn mask(&self) -> u8 {
        (self.entries - 1) as u8
    }

    /// Hardware write pointer: index of the last response written
    /// (spec 3.3.27). The pointer sits in the low byte, the same position as
    /// the CORB write/read pointers; bit 15 is the reset bit.
    pub fn read_wp(regs: &mut impl Regs) -> u8 {
        (regs.read16(RIRBWP) & 0xFF) as u8
    }

    /// Responses available to read, given the hardware write pointer.
    pub const fn available(&self, wp: u8) -> usize {
        (wp.wrapping_sub(self.rp) & self.mask()) as usize
    }

    /// Read the next response up to the hardware write pointer. Returns
    /// `None` when software has caught up.
    pub fn read(&mut self, dma: &mut impl Dma, wp: u8) -> Option<Response> {
        if self.rp == wp {
            return None;
        }
        let idx = (self.rp + 1) & self.mask();
        let resp = dma.read32(self.virt, idx as usize * 8);
        let ex = dma.read32(self.virt, idx as usize * 8 + 4);
        self.rp = idx;
        Some(Response {
            resp,
            codec: (ex & 0xF) as u8,
            unsolicited: ex & 0x10 != 0,
        })
    }

    /// Program the base, size and control registers and start the engine.
    pub fn program(&self, regs: &mut impl Regs, size_sel: u8) {
        regs.write32(RIRBLBASE, self.phys as u32 & !0x7F);
        regs.write32(RIRBUBASE, (self.phys >> 32) as u32);
        regs.write8(RIRBSIZE, size_sel);
        regs.write8(RIRBCTL, RIRBCTL_DMAEN | RIRBCTL_RINTCTL);
    }
}

/// Reset the RIRB write pointer (spec 3.3.27): the reset bit is write-only
/// and always reads 0, so this is two writes and no reads. The engine must
/// be stopped.
pub fn rirb_wp_reset(regs: &mut impl Regs) {
    regs.write16(RIRBWP, RIRBWP_RST);
    regs.write16(RIRBWP, 0);
}

/// Responses recorded since the last response interrupt (spec 3.3.28); a
/// register value of 0 means 256.
pub fn rint_count(regs: &mut impl Regs) -> u16 {
    regs.read16(RINTCNT)
}

/// True when a response interrupt is pending (RIRBSTS.RINTFL, spec 3.3.30).
pub fn rint_pending(regs: &mut impl Regs) -> bool {
    regs.read8(RIRBSTS) & RIRBSTS_RINTFL != 0
}

/// Acknowledge the response interrupt: write-1-to-clear RINTFL (and the
/// overrun status when set).
pub fn rint_ack(regs: &mut impl Regs, sts: u8) {
    let ack = sts & (RIRBSTS_RINTFL | RIRBSTS_OIS);
    if ack != 0 {
        regs.write8(RIRBSTS, ack);
    }
}

/// Unsolicited response decode (spec 3.7, Figure 7): tag in bits 31:26,
/// sub tag in bits 25:21, vendor contents in bits 20:0.
pub const fn unsol_tag(resp: u32) -> u8 {
    ((resp >> 26) & 0x3F) as u8
}
pub const fn unsol_subtag(resp: u32) -> u8 {
    ((resp >> 21) & 0x1F) as u8
}
pub const fn unsol_vendor(resp: u32) -> u32 {
    resp & 0x1F_FFFF
}
