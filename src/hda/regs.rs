//! Controller register offsets and field decodes.
//!
//! Offsets and bit fields follow the Intel High Definition Audio
//! Specification Rev 1.0a, section 3.3 ("High Definition Audio Controller
//! Register Set"). All multi-bit fields are documented with their spec
//! section so a reader can check any constant against the specification.

/// Global Capabilities, 16-bit, read only (spec 3.3.2).
pub const GCAP: u32 = 0x00;
/// Minor version, 8-bit, read only; always 0 for spec 1.0 (spec 3.3.3).
pub const VMIN: u32 = 0x02;
/// Major version, 8-bit, read only; always 1 for spec 1.0 (spec 3.3.4).
pub const VMAJ: u32 = 0x03;
/// Output payload capability, words per 48 kHz frame (spec 3.3.5).
pub const OUTPAY: u32 = 0x04;
/// Input payload capability, words per 48 kHz frame (spec 3.3.6).
pub const INPAY: u32 = 0x06;
/// Global Control, 16-bit (spec 3.3.7).
pub const GCTL: u32 = 0x08;
/// Wake Enable, 16-bit, cleared only by power-on reset (spec 3.3.8).
pub const WAKEEN: u32 = 0x0C;
/// State Change Status, 16-bit, write-1-to-clear (spec 3.3.9).
pub const STATESTS: u32 = 0x0E;
/// Global Status, 16-bit (spec 3.3.10).
pub const GSTS: u32 = 0x10;
/// Output stream payload capability (spec 3.3.11).
pub const OUTSTRMPAY: u32 = 0x18;
/// Input stream payload capability (spec 3.3.12).
pub const INSTRMPAY: u32 = 0x1A;
/// Interrupt Control, 32-bit (spec 3.3.14).
pub const INTCTL: u32 = 0x20;
/// Interrupt Status, 32-bit (spec 3.3.15).
pub const INTSTS: u32 = 0x24;
/// Wall clock counter, 32-bit, read only (spec 3.3.16).
pub const WALCLK: u32 = 0x30;
/// Stream Synchronization, 32-bit (spec 3.3.17).
pub const SSYNC: u32 = 0x38;

/// CORB lower base address, 32-bit; bits 6:0 hardwired 0 for 128-byte
/// alignment (spec 3.3.18).
pub const CORBLBASE: u32 = 0x40;
/// CORB upper base address, 32-bit (spec 3.3.19).
pub const CORBUBASE: u32 = 0x44;
/// CORB write pointer, 16-bit; bits 7:0 entry index, the doorbell (spec
/// 3.3.20).
pub const CORBWP: u32 = 0x48;
/// CORB read pointer, 16-bit; bit 15 reset, bits 7:0 last fetched entry
/// (spec 3.3.21).
pub const CORBRP: u32 = 0x4A;
/// CORB control, 8-bit; bit 1 CORBRUN, bit 0 CMEIE (spec 3.3.22).
pub const CORBCTL: u32 = 0x4C;
/// CORB status, 8-bit; bit 0 CMEI, write-1-to-clear (spec 3.3.23).
pub const CORBSTS: u32 = 0x4D;
/// CORB size, 8-bit; bits 7:4 capability mask, bits 1:0 selection (spec
/// 3.3.24).
pub const CORBSIZE: u32 = 0x4E;

/// RIRB lower base address, 32-bit; bits 6:0 hardwired 0 (spec 3.3.25).
pub const RIRBLBASE: u32 = 0x50;
/// RIRB upper base address, 32-bit (spec 3.3.26).
pub const RIRBUBASE: u32 = 0x54;
/// RIRB write pointer, 16-bit; bit 15 reset, bits 14:8 last written entry
/// in two-Dword units (spec 3.3.27).
pub const RIRBWP: u32 = 0x58;
/// Response interrupt count, 16-bit; bits 7:0, 0 means 256 (spec 3.3.28).
pub const RINTCNT: u32 = 0x5A;
/// RIRB control, 8-bit; bit 2 RIRBOIC, bit 1 RIRBDMAEN, bit 0 RINTCTL
/// (spec 3.3.29).
pub const RIRBCTL: u32 = 0x5C;
/// RIRB status, 8-bit; bit 2 RIRBOIS, bit 0 RINTFL, both
/// write-1-to-clear (spec 3.3.30).
pub const RIRBSTS: u32 = 0x5D;
/// RIRB size, 8-bit; bits 7:4 capability mask, bits 1:0 selection (spec
/// 3.3.31).
pub const RIRBSIZE: u32 = 0x5E;

/// DMA position lower base address, 32-bit; bits 6:1 reserved, bit 0 enables
/// position reporting (spec 3.3.32).
pub const DPLBASE: u32 = 0x70;
/// DMA position upper base address, 32-bit (spec 3.3.33).
pub const DPUBASE: u32 = 0x74;

/// First stream descriptor block (spec 3.3.35 onwards).
pub const SD_BASE0: u32 = 0x80;
/// Distance between stream descriptor blocks (spec 3.3.35 onwards).
pub const SD_STRIDE: u32 = 0x20;

// --- GCTL bits (spec 3.3.7) ---------------------------------------------

/// Controller Reset, RWS; write 0 to enter reset, 1 to leave (spec 3.3.7).
pub const GCTL_CRST: u16 = 1 << 0;
/// Flush Control, RW; write 1 to initiate a flush (spec 3.3.7).
pub const GCTL_FCNTRL: u16 = 1 << 1;
/// Accept Unsolicited Response Enable, RW (spec 3.3.7).
pub const GCTL_UNSOL: u16 = 1 << 8;

// --- GSTS bits (spec 3.3.10) ---------------------------------------------

/// Flush Status, RW1C (spec 3.3.10).
pub const GSTS_FSTS: u16 = 1 << 1;

// --- INTCTL / INTSTS bits (spec 3.3.14, 3.3.15) --------------------------

/// Global Interrupt Enable (spec 3.3.14).
pub const INTCTL_GIE: u32 = 1 << 31;
/// Controller Interrupt Enable (spec 3.3.14).
pub const INTCTL_CIE: u32 = 1 << 30;
/// Stream Interrupt Enable mask, bits 29:0 (spec 3.3.14): one bit per stream
/// descriptor, in descriptor order, input streams first, then output, then
/// bidirectional - a controller with thirty descriptors has thirty enables. The
/// field is where it sits, not shifted up from bit 16.
pub const INTCTL_SIE: u32 = 0x3FFF_FFFF;
/// Global Interrupt Status (spec 3.3.15).
pub const INTSTS_GIS: u32 = 1 << 31;
/// Controller Interrupt Status (spec 3.3.15).
pub const INTSTS_CIS: u32 = 1 << 30;
/// Stream Interrupt Status mask, bits 29:0, same order and same width as
/// `INTCTL_SIE` (spec 3.3.15). Read-only; a stream's bit is cleared by writing 1 to
/// its SDnSTS status, not to this register alone.
pub const INTSTS_SIS: u32 = 0x3FFF_FFFF;

// --- CORBCTL / CORBSTS bits (spec 3.3.22, 3.3.23) ------------------------

/// Enable CORB DMA engine (spec 3.3.22).
pub const CORBCTL_RUN: u8 = 1 << 1;
/// CORB memory error interrupt enable (spec 3.3.22).
pub const CORBCTL_CMEIE: u8 = 1 << 0;
/// CORB memory error indication, write-1-to-clear (spec 3.3.23).
pub const CORBSTS_CMEI: u8 = 1 << 0;
/// CORB read pointer reset (spec 3.3.21).
pub const CORBRP_RST: u16 = 1 << 15;

// --- RIRBCTL / RIRBSTS bits (spec 3.3.29, 3.3.30) ------------------------

/// Response overrun interrupt control (spec 3.3.29).
pub const RIRBCTL_OIC: u8 = 1 << 2;
/// RIRB DMA enable (spec 3.3.29).
pub const RIRBCTL_DMAEN: u8 = 1 << 1;
/// Response interrupt control: interrupt after RINTCNT responses (spec
/// 3.3.29).
pub const RIRBCTL_RINTCTL: u8 = 1 << 0;
/// Response overrun interrupt status, write-1-to-clear (spec 3.3.30).
pub const RIRBSTS_OIS: u8 = 1 << 2;
/// Response interrupt flag, write-1-to-clear (spec 3.3.30).
pub const RIRBSTS_RINTFL: u8 = 1 << 0;
/// RIRB write pointer reset (spec 3.3.27).
pub const RIRBWP_RST: u16 = 1 << 15;

/// DPLBASE position-buffer enable (spec 3.3.32).
pub const DPLBASE_EN: u32 = 1 << 0;

/// Decode GCAP (spec 3.3.2) into output, input and bidirectional stream
/// counts plus the 64-bit addressing support bit.
pub const fn gcap(v: u16) -> GcapInfo {
    GcapInfo {
        out_streams: (v >> 12) & 0xF,
        in_streams: (v >> 8) & 0xF,
        bidi_streams: (v >> 3) & 0x1F,
        nsdo: (v >> 1) & 0x3,
        addr64: (v & 1) != 0,
    }
}

/// Decoded Global Capabilities (spec 3.3.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GcapInfo {
    /// Number of output streams, 0..15.
    pub out_streams: u16,
    /// Number of input streams, 0..15.
    pub in_streams: u16,
    /// Number of bidirectional streams, 0..30.
    pub bidi_streams: u16,
    /// Number of SDO signal pairs (spec 3.3.2, NSDO field).
    pub nsdo: u16,
    /// 64-bit addressing supported for BDL, data and command buffers.
    pub addr64: bool,
}
// --- Stream descriptor block (spec 3.3.35 onwards) -----------------------
//
// Block n sits at SD_BASE0 + SD_STRIDE * n. The register set orders streams
// as: all input streams first, then output streams, then bidirectional
// streams (the same order the SIE/SIS bits use, spec 3.3.14).

/// Stream descriptor n control, 32-bit (spec 3.3.35).
pub const fn sd_ctl(n: u32) -> u32 {
    SD_BASE0 + SD_STRIDE * n
}
/// Stream descriptor n status, 8-bit (spec 3.3.36).
pub const fn sd_sts(n: u32) -> u32 {
    SD_BASE0 + SD_STRIDE * n + 3
}
/// Stream descriptor n link position in buffer, 32-bit, read only (spec
/// 3.3.37).
pub const fn sd_lpib(n: u32) -> u32 {
    SD_BASE0 + SD_STRIDE * n + 4
}
/// Stream descriptor n cyclic buffer length, 32-bit (spec 3.3.38).
pub const fn sd_cbl(n: u32) -> u32 {
    SD_BASE0 + SD_STRIDE * n + 8
}
/// Stream descriptor n last valid index, 16-bit (spec 3.3.39).
pub const fn sd_lvi(n: u32) -> u32 {
    SD_BASE0 + SD_STRIDE * n + 0x0C
}
/// Stream descriptor n FIFO size, 16-bit, read only (spec 3.3.40).
pub const fn sd_fifos(n: u32) -> u32 {
    SD_BASE0 + SD_STRIDE * n + 0x10
}
/// Stream descriptor n format, 16-bit (spec 3.3.41).
pub const fn sd_fmt(n: u32) -> u32 {
    SD_BASE0 + SD_STRIDE * n + 0x12
}
/// Stream descriptor n BDL pointer lower base, 32-bit; bits 6:0 hardwired 0
/// (spec 3.3.42).
pub const fn sd_bdpl(n: u32) -> u32 {
    SD_BASE0 + SD_STRIDE * n + 0x18
}
/// Stream descriptor n BDL pointer upper base, 32-bit (spec 3.3.43).
pub const fn sd_bdpu(n: u32) -> u32 {
    SD_BASE0 + SD_STRIDE * n + 0x1C
}

/// Stream descriptor control bits (spec 3.3.35).
pub const SD_CTL_STRM: u32 = 0xF << 20;
/// Bidirectional direction control (spec 3.3.35).
pub const SD_CTL_DIR: u32 = 1 << 19;
/// Traffic priority (spec 3.3.35).
pub const SD_CTL_TP: u32 = 1 << 18;
/// Stripe control (spec 3.3.35).
pub const SD_CTL_STRIPE: u32 = 0x3 << 16;
/// Descriptor error interrupt enable (spec 3.3.35).
pub const SD_CTL_DEIE: u32 = 1 << 4;
/// FIFO error interrupt enable (spec 3.3.35).
pub const SD_CTL_FEIE: u32 = 1 << 3;
/// Interrupt on completion enable (spec 3.3.35).
pub const SD_CTL_IOCE: u32 = 1 << 2;
/// Stream run (spec 3.3.35).
pub const SD_CTL_RUN: u32 = 1 << 1;
/// Stream reset (spec 3.3.35).
pub const SD_CTL_SRST: u32 = 1 << 0;

/// Stream descriptor status bits (spec 3.3.36).
/// FIFO ready (spec 3.3.36).
pub const SD_STS_FIFORDY: u8 = 1 << 5;
/// Descriptor error, write-1-to-clear (spec 3.3.36).
pub const SD_STS_DESE: u8 = 1 << 4;
/// FIFO error (overrun/underrun), write-1-to-clear (spec 3.3.36).
pub const SD_STS_FIFOE: u8 = 1 << 3;
/// Buffer completion interrupt status, write-1-to-clear (spec 3.3.36).
pub const SD_STS_BCIS: u8 = 1 << 2;

/// Register-set index of input stream `n` (spec 3.3.14 ordering).
pub const fn sd_index_in(n: u32) -> u32 {
    n
}
/// Register-set index of output stream `n`, given the input stream count
/// (spec 3.3.14 ordering).
pub const fn sd_index_out(n: u32, in_streams: u32) -> u32 {
    in_streams + n
}
/// Register-set index of bidirectional stream `n`, given the input and
/// output stream counts (spec 3.3.14 ordering).
pub const fn sd_index_bidi(n: u32, in_streams: u32, out_streams: u32) -> u32 {
    in_streams + out_streams + n
}

/// Bit position in INTCTL/INTSTS SIE/SIS for the stream at register-set
/// index `idx` (spec 3.3.14, 3.3.15).
pub const fn stream_bit(idx: u32) -> u32 {
    1 << idx
}
