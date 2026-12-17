//! Interrupt status decode and write-1-to-clear acknowledgements.
//!
//! INTCTL/INTSTS layout and the stream bit ordering follow spec 3.3.14 and
//! 3.3.15: bit 31 GIE/GIS, bit 30 CIE/CIS (response, response overrun and
//! wake events), bits 29:0 SIE/SIS with input streams first, then output
//! streams, then bidirectional streams. Stream descriptor STS bits follow
//! spec 3.3.36 (FIFORDY, DESE, FIFOE, BCIS); DESE, FIFOE and BCIS are
//! write-1-to-clear. RIRB status bits follow spec 3.3.30 (RIRBOIS, RINTFL,
//! both write-1-to-clear) and GSTS.FSTS spec 3.3.10 (write-1-to-clear).

use crate::hda::regs::{
    INTCTL_CIE, INTCTL_GIE, INTCTL_SIE, INTSTS_CIS, INTSTS_GIS, INTSTS_SIS, SD_STS_BCIS, SD_STS_DESE,
    SD_STS_FIFOE, SD_STS_FIFORDY,
};

/// Decoded INTSTS (spec 3.3.15).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IntSts {
    /// Global interrupt status: OR of all status bits.
    pub gis: bool,
    /// Controller interrupt status: response, response overrun or wake.
    pub cis: bool,
    /// Per-stream status bits as they sit in the register: bit n is stream
    /// descriptor n, and there is nothing to shift.
    pub sis: u32,
}

/// Decode a raw INTSTS register value (spec 3.3.15).
/// SIS occupies bits 29:0 - the stream's descriptor index *is* its bit - so the
/// field comes back as it was read. Shifting it down from 16 reads bits 29:16
/// as if they were the whole field and reports an empty register whenever the
/// enabled streams are the low-numbered ones, which is every stream on a
/// controller with few inputs.
pub const fn intsts_decode(v: u32) -> IntSts {
    IntSts {
        gis: v & INTSTS_GIS != 0,
        cis: v & INTSTS_CIS != 0,
        sis: v & INTSTS_SIS,
    }
}

/// Encode an INTCTL value from the enable bits (spec 3.3.14).
/// `sie` is the per-stream enable mask, bit n for stream descriptor n, which is
/// where the register keeps it: bits 29:0, not bits 29:16.
pub const fn intctl_encode(gie: bool, cie: bool, sie: u32) -> u32 {
    (gie as u32) * INTCTL_GIE + (cie as u32) * INTCTL_CIE + (sie & INTCTL_SIE)
}

/// Which interrupt source a stream bit belongs to, given the controller's
/// stream counts (spec 3.3.14 ordering: inputs, outputs, bidirectional).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamKind {
    In,
    Out,
    Bidi,
}

/// Map a (kind, index) pair to its bit position in SIE/SIS (spec 3.3.14).
/// Returns `None` when the index is beyond the controller's stream count.
pub const fn stream_bit_pos(
    kind: StreamKind,
    index: u32,
    in_streams: u32,
    out_streams: u32,
) -> Option<u32> {
    match kind {
        StreamKind::In if index < in_streams => Some(index),
        StreamKind::Out if index < out_streams => Some(in_streams + index),
        StreamKind::Bidi => Some(in_streams + out_streams + index),
        _ => None,
    }
}

/// Decoded stream descriptor STS (spec 3.3.36).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SdSts {
    /// FIFO ready (read only).
    pub fifordy: bool,
    /// Descriptor error: fatal, RUN cleared by hardware.
    pub dese: bool,
    /// FIFO error: overrun (input) or underrun (output).
    pub fifoe: bool,
    /// Buffer completion interrupt status: an IOC descriptor finished.
    pub bcis: bool,
}

/// Decode a raw stream STS byte (spec 3.3.36).
pub const fn sd_sts_decode(v: u8) -> SdSts {
    SdSts {
        fifordy: v & SD_STS_FIFORDY != 0,
        dese: v & SD_STS_DESE != 0,
        fifoe: v & SD_STS_FIFOE != 0,
        bcis: v & SD_STS_BCIS != 0,
    }
}

/// Write-1-to-clear value for the error and completion bits that should be
/// acknowledged, given a decoded STS (spec 3.3.36). Only DESE, FIFOE and
/// BCIS are clearable; FIFORDY is not.
pub const fn sd_sts_ack(sts: SdSts) -> u8 {
    (sts.dese as u8) * SD_STS_DESE
        + (sts.fifoe as u8) * SD_STS_FIFOE
        + (sts.bcis as u8) * SD_STS_BCIS
}

/// Acknowledge every settable stream status bit in one write (spec 3.3.36).
pub fn sd_sts_clear_write(regs: &mut impl crate::hda::Regs, sts_off: u32, sts: SdSts) {
    let ack = sd_sts_ack(sts);
    if ack != 0 {
        regs.write8(sts_off, ack);
    }
}

/// Decode the RIRB status byte (spec 3.3.30).
pub const fn rirb_sts_decode(v: u8) -> (bool /*ois*/, bool /*rintfl*/) {
    (v & 0x4 != 0, v & 0x1 != 0)
}

/// Write-1-to-clear value for RIRB status acknowledgement (spec 3.3.30).
pub const fn rirb_sts_ack(ois: bool, rintfl: bool) -> u8 {
    ((ois as u8) << 2) | (rintfl as u8)
}

/// Acknowledge GSTS.FSTS after a flush completed (spec 3.3.10): write 1 to
/// bit 1.
pub const fn gsts_fsts_ack() -> u16 {
    0x2
}

/// Decode INTCTL (spec 3.3.14).
pub const fn intctl_decode(v: u32) -> (bool, bool, u32) {
    (v & INTCTL_GIE != 0, v & INTCTL_CIE != 0, v & INTSTS_SIS)
}