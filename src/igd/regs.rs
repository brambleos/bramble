//! Register addresses and field encodings for the Gemini Lake display
//! (the 5070, J5005, device 0x3184/0x3185).  No Gemini Lake PRM is
//! published, so the addresses come from the Broxton (Apollo Lake)
//! volume set, the closest public match, with Kaby Lake Part 2 for the
//! tables Broxton omits, per docs/intel-gpu.md.  Offsets are from the
//! MMIO base (BAR0).
//!
//! Citations are to the public PDF text in /tmp/prm.  Where Gemini
//! Lake differs the docs say so; everything here is marked Broxton or
//! Kaby Lake and needs the Phase-0 probe before trusting on the 5070.

/// One MMIO register index (byte offset from the 2 MB MMIO base).
pub type Reg = u32;

// ---- Pipes / transcoders -------------------------------------------------
// Transcoder timing and DDI registers live at the pipe base (Broxton
// Vol 7 p.11 "pipe A at 0x70000" family; Kaby Lake Vol 2c Pt2 p.936/947
// prints TRANS_HTOTAL_A=60000h, TRANS_DDI_FUNC_CTL_A=60400h for the
// Gen9 layout where transcoder != pipe).  Broxton collapses them:
// Broxton Vol 2b p.155 prints DDI_BUF_CTL_A=64000h and Vol 7's pipe
// tables use 0x70000-based transcoder offsets (TRANS_CONF 70008h from
// the Kaby alias table).  We use the pipe-relative set, which is what
// the Broxton plane/cursor addresses are anchored to.  The register at
// 0x70000h itself is not a configuration word on this silicon: the
// Dell dump reads it as 0000023A (line 570 of 1125) and a different
// value on every read, which is the pipe's scan line counter, and the
// pipe that runs is the one whose TRANS_CONF state bit is up.
pub const PIPE_A: Reg = 0x70000;
pub const PIPE_B: Reg = 0x71000;
pub const PIPE_C: Reg = 0x72000;
/// Transcoder block base.  Distinct from the pipe block: Kaby Vol 2c
/// Pt2 p.936-947 prints TRANS_HTOTAL_A = 60000h, TRANS_VSYNC_A =
/// 60014h and TRANS_DDI_FUNC_CTL_A = 60400h, while the scan line
/// counter, TRANS_CONF and the universal planes (0x70000h block,
/// p.531/560) sit a 0x10000 away.  Phase 1 pipes A/B/C drive their
/// matching transcoder, so trans_base = pipe_base - 0x10000.
pub const TRANS_A: Reg = 0x60000;
pub const TRANS_B: Reg = 0x61000;
pub const TRANS_C: Reg = 0x62000;
/// eDP transcoder; the address is Kaby Pt2 p.947
/// (TRANS_DDI_FUNC_CTL_EDP = 6F400h) — Broxton does not print the
/// TRANS_* tables (gap), so the probe must confirm on Gemini Lake.
/// The Wyse 5070 has no eDP panel, so Phase 1 never relies on it.
pub const TRANS_EDP: Reg = 0x6F000;
pub const fn trans_base(pipe: u8) -> Reg {
    match pipe {
        0 => TRANS_A,
        1 => TRANS_B,
        _ => TRANS_C,
    }
}
/// Timing registers, all programmed as desired-count-minus-one (Kaby
/// Vol 12 p.67, field texts Pt2 p.936-941).
pub const TRANS_HTOTAL: Reg = 0x000;
pub const TRANS_HBLANK: Reg = 0x004;
pub const TRANS_HSYNC: Reg = 0x008;
pub const TRANS_VTOTAL: Reg = 0x00C;
pub const TRANS_VBLANK: Reg = 0x010;
pub const TRANS_VSYNC: Reg = 0x014;
/// TRANS_DDI_FUNC_CTL — port, mode, bpc (Kaby Pt2 p.947/948), at
/// trans_base + 0x400.
/// Pipe block selector.  Index 3 is not a pipe — it is the eDP
/// transcoder block (Kaby Pt2 p.947 alias TRANS_DDI_FUNC_CTL_EDP =
/// 6F400h), which Gemini Lake does not populate (no eDP panel); it
/// is exposed only so `handover::read_ddi` can check the eDP path
/// and report it.  Phase 1 never touches it otherwise.
pub const fn pipe_base(pipe: u8) -> Reg {
    match pipe {
        0 => PIPE_A,
        1 => PIPE_B,
        2 => PIPE_C,
        _ => TRANS_EDP,
    }
}

/// Display scan line: the line the pipe is scanning now, in bits 12:0,
/// at the start of each pipe block (0x70000h/0x71000h/0x72000h).  The
/// old volumes name a "PIPECONF" at this offset with an enable in bit
/// 31 and a display mode select in 8:0 (Kaby Pt2 p.531); on this
/// silicon that reading is wrong.  The Dell dump (card 0.158.0,
/// 8086:3184) reads 0x70000 as 0000023A — line 570 of 1125 — and a
/// different value on every read while the picture is on the screen
/// and the pipe raises vblank, which is a counter, not a configuration.
/// The pipe's actual state is TRANS_CONF bit 30; the display mode
/// select the old table put here is TRANS_CONF bits 8:0.  The value
/// moves, so a reader must not cache it: one read is all the wait logic
/// gets.
pub const SCANLINE: Reg = 0x000;
/// The line field of [`SCANLINE`], bits 12:0.
pub const SCANLINE_MASK: u32 = 0x1FFF;

/// TRANS_CONF — bit 31 Transcoder Enable (RW, the request), bit 30
/// Transcoder State (RO, "indicates the actual state of the
/// transcoder", Kaby Pt2 p.945): the pipe runs when bit 30 is up, and
/// bit 30 is the truth.  Bits 8:0 are the display mode select the old
/// volumes printed in the word below this one (Vol 2b p.103: 11000b =
/// 8bpc XRGB8888).  Bit 31 "must read 1b before writing any other
/// register for this pipe" (Kaby Pt2 p.946).
pub const TRANS_CONF: Reg = 0x008;
pub const TRANS_CONF_ENABLE: u32 = 1 << 31;
pub const TRANS_CONF_STATE: u32 = 1 << 30;
/// TRANS_CONF 8:0 display mode select, 24bpp/XRGB8888 (Vol 2b p.103
/// prints the "Display Mode Select" 8:0 list; 11000b = 8bpc).
pub const TRANSCONF_MODE_8BPC: u32 = 0b1_1000;

pub const TRANS_DDI_FUNC_CTL: Reg = 0x400;

/// 13-bit high field at 28:16 and low field at 12:0 (Kaby Pt2 p.936
/// for HTOTAL, every timing register repeats it).
pub const fn timing(hi: u16, lo: u16) -> u32 {
    ((hi as u32 & 0x1FFF) << 16) | (lo as u32 & 0x1FFF)
}
pub const fn timing_hi(v: u32) -> u16 {
    ((v >> 16) & 0x1FFF) as u16
}
pub const fn timing_lo(v: u32) -> u16 {
    (v & 0x1FFF) as u16
}

// TRANS_DDI_FUNC_CTL fields, Kaby Pt2 p.948-956.
pub const TRANSDDI_ENABLE: u32 = 1 << 31;
/// 30:28: 000b none, 001b DDI B, 010b DDI C, 011b DDI D, 100b DDI E
/// (the EDP transcoder ignores it and is hardwired to DDI A).
pub const TRANSDDI_DDI_SHIFT: u32 = 28;
/// 26:24 mode: 000b HDMI, 001b DVI, 010b DP SST, 011b DP MST.
pub const TRANSDDI_MODE_SHIFT: u32 = 24;
/// 22:20 bits per colour: 000b 8, 001b 10, 010b 6, 011b 12.
pub const TRANSDDI_BPC_SHIFT: u32 = 20;
/// 17:16 sync polarity: 00b both low, 11b both high.  The Dell's DVI
/// output reads 0011b, both high.
pub const TRANSDDI_POL_SHIFT: u32 = 16;
pub const TRANSDDI_POL_MASK: u32 = 0b11 << 16;
/// 3:1 DP lane width: 000b x1, 001b x2, 011b x4.
pub const TRANSDDI_WIDTH_SHIFT: u32 = 1;
pub const TRANSDDI_WIDTH_MASK: u32 = 0b111 << 1;

/// DDI_BUF_CTL_A/B/C at 64000h/64100h/64200h (Broxton Vol 2b p.155
/// prints all three), bit 31 DDI Buffer Enable (Broxton Vol 2b p.155).
pub const DDI_BUF_CTL0: Reg = 0x64000;
pub const DDI_BUF_ENABLE: u32 = 1 << 31;
/// DDI_BUF_CTL for port index 0=A, 1=B, 2=C.  Broxton Vol 2b p.155.
pub const fn ddi_buf_ctl(port: u8) -> Reg {
    DDI_BUF_CTL0 + 0x100 * port as u32
}
/// 23:22 DDIA lane capability on Broxton (01b=x2, 10b=x4, Kaby Pt1
/// p.627; the Broxton table at Vol 2b p.155 shows field positions
/// without the Apollo Lake values — probe Phase 0).
pub const DDI_BUF_DDIA_LANES_MASK: u32 = 0b11 << 22;

// ---- Planes ---------------------------------------------------------------
// Universal plane register block: Broxton Vol 7 p.13 (four planes per
// pipe A/B, three for pipe C, fixed Z-order, plane 1 bottom) and the
// Kaby Pt2 alias tables p.560-624 for addresses: PLANE_CTL_1_A =
// 70180h, _2_A = 70280h, _3_A = 70380h, _1_B = 71180h, so the stride
// is +0x100 per plane and +0x1000 per pipe.  In-block offsets from the
// same tables: STRIDE +8 (70188h), POS +0xC (7018Ch), SIZE +0x10
// (70190h), SURF +0x1C (7019Ch), OFFSET +0x24 (701A4h), LEFT_SURF
// +0x30 (701B0h), SURFLIVE +0x3C (701BCh), WM +0xC0 (Broxton Vol 2b
/// p.148-151 prints 70240h for plane 1 pipe A and 70140h for the
// cursor, i.e. ctl + 0xC0), WM1 +0x180, WM2 +0x240, BUF_CFG +0xFC.
pub const PLANE_BASE: Reg = 0x180;
pub const PLANE_STRIDE_REG: Reg = 0x008;
pub const PLANE_POS_REG: Reg = 0x00C;
pub const PLANE_SIZE_REG: Reg = 0x010;
pub const PLANE_KEYVAL: Reg = 0x014;
pub const PLANE_KEYMSK: Reg = 0x018;
pub const PLANE_SURF_REG: Reg = 0x01C;
pub const PLANE_KEYMAX: Reg = 0x020;
pub const PLANE_OFFSET_REG: Reg = 0x024;
pub const PLANE_LEFT_SURF: Reg = 0x030;
pub const PLANE_SURFLIVE_REG: Reg = 0x03C;
pub const PLANE_WM0: Reg = 0x0C0;
pub const PLANE_WM1: Reg = 0x180;
pub const PLANE_WM2: Reg = 0x240;
pub const PLANE_WM_TRANS: Reg = 0x0E8;
pub const PLANE_BUF_CFG: Reg = 0x0FC;

/// `plane` is 1-based (PLANE_CTL_1_A is plane 1).
pub const fn plane_base(pipe: u8, plane: u8) -> Reg {
    pipe_base(pipe) + PLANE_BASE + 0x100 * (plane as u32 - 1)
}

// PLANE_CTL fields (Kaby Pt2 p.560-566; Broxton prints the same
// field set with per-plane addresses only in the WM table).
pub const PLANE_CTL_ENABLE: u32 = 1 << 31;
/// 27:24 source pixel format.
pub const PLANE_CTL_FORMAT_SHIFT: u32 = 24;
pub const PLANE_CTL_FORMAT_MASK: u32 = 0xF << 24;
/// RGB32 8:8:8:8 (XRGB/BGRX by bit 20).
pub const PLANE_FMT_RGBX8888: u32 = 0b0100;
/// RGB 16-bit 5:6:5.
pub const PLANE_FMT_RGB565: u32 = 0b1110;
/// NV12 planar YUV 4:2:0.
pub const PLANE_FMT_NV12: u32 = 0b0001;
/// 20: RGB color order; 0b = BGRX (X:R:G:B from MSB), 1b = RGBX
/// (Kaby Pt2 p.565).
pub const PLANE_CTL_BGRX: u32 = 0 << 20;
pub const PLANE_CTL_RGBX: u32 = 1 << 20;
/// 12:10 tiled surface: 000b linear (Kaby Pt2 p.566).
pub const PLANE_CTL_LINEAR: u32 = 0b000 << 10;
/// 9: async address update — stays 0: surface writes latch at the
/// start of vertical blank (Kaby Pt2 p.566-567).
pub const PLANE_CTL_ASYNC: u32 = 1 << 9;
/// 5:4 alpha mode: 00b ignored, 10b enabled with software pre-
/// multiply, 11b enabled with hardware pre-multiply (Kaby Pt2 p.567).
pub const PLANE_CTL_ALPHA_SHIFT: u32 = 4;
/// 22:21 key enable (colour key), 00b disabled.
pub const PLANE_CTL_KEY_DISABLE: u32 = 0 << 21;

/// Encoded PLANE_CTL for one of our RGB formats, `enable` per plane
/// state.  Kaby Pt2 p.560-566.
pub const fn plane_ctl(fmt: u32, order_bit: u32, alpha: u32, enable: bool) -> u32 {
    (if enable { PLANE_CTL_ENABLE } else { 0 })
        | (fmt << PLANE_CTL_FORMAT_SHIFT)
        | (order_bit << 20)
        | PLANE_CTL_LINEAR
        | (alpha << PLANE_CTL_ALPHA_SHIFT)
        | PLANE_CTL_KEY_DISABLE
}

/// PLANE_STRIDE: linear stride in 64-byte cache lines, field 9:0
/// (Kaby Pt2 p.604: "For Linear memory, this field specifies the
/// stride in chunks of 64 bytes").  The byte stride must be a
/// multiple of 64.
pub const PLANE_STRIDE_MAX: u32 = 0x3FF;
pub const fn plane_stride(line64: u32) -> u32 {
    line64 & PLANE_STRIDE_MAX
}
pub const fn plane_stride_bytes(v: u32) -> u32 {
    (v & PLANE_STRIDE_MAX) * 64
}

/// PLANE_POS: 27:16 Y, 12:0 X, pixels/lines from the pipe source
/// origin (Kaby Pt2 p.597-599).
pub const fn plane_pos(x: u16, y: u16) -> u32 {
    (((y as u32) & 0xFFF) << 16) | ((x as u32) & 0x1FFF)
}
/// PLANE_SIZE: 27:16 height minus one, 12:0 width minus one (Kaby
/// Pt2 p.600-601).
pub const fn plane_size(w: u16, h: u16) -> u32 {
    ((((h - 1) as u32) & 0xFFF) << 16) | (((w - 1) as u32) & 0x1FFF)
}
pub const fn plane_w(v: u32) -> u16 {
    ((v & 0x1FFF) + 1) as u16
}
pub const fn plane_h(v: u32) -> u16 {
    (((v >> 16) & 0xFFF) + 1) as u16
}
/// PLANE_SURF: bits 31:12 are the surface GraphicsAddress[31:12] —
/// 4 KB-aligned, 32-bit GGTT space (Kaby Pt2 p.607-609 "Plane Surface
/// Base Address", address fields 31:12).
pub const fn plane_surf(addr: u32) -> u32 {
    addr & 0xFFFFF000
}

// ---- Cursor ---------------------------------------------------------------
// Broxton Vol 2b prints no CUR_* tables (docs/intel-gpu.md flags it);
// offsets are Kaby Vol 2c Pt1: CUR_CTL 70080h (p.386), CUR_BASE
// 70084h (p.384), CUR_POS 70088h (p.393), CUR_FBC_CTL 700A0h,
// CURSURFLIVE 700ACh, all +0x1000 for pipe B, +0x2000 for pipe C.
// There is no CUR_SIZE register in this generation — the box size
// comes from the CUR_CTL mode field (Kaby Pt1 p.388-390).
pub const CUR_CTL: Reg = 0x080;
pub const CUR_BASE: Reg = 0x084;
pub const CUR_POS: Reg = 0x088;
pub const CUR_FBC_CTL: Reg = 0x0A0;
pub const CURSURFLIVE: Reg = 0x0AC;
/// CUR_CTL bit 31 Cursor Enable; mode field 5:0 (Kaby Pt1 p.388-390).
pub const CURSOR_ENABLE: u32 = 1 << 31;
/// 64x64 32bpp ARGB (Kaby Pt1 p.389 value 100111b).
pub const CURSOR_MODE_ARGB64: u32 = 0b100111;
/// CUR_BASE: 31:12 = GraphicsAddress[31:12] — 4 KB aligned (Kaby Pt1
/// p.384-386).
pub const fn cur_base(addr: u32) -> u32 {
    addr & 0xFFFFF000
}
/// CUR_POS: 31 Y sign, 27:16 Y magnitude, 15 X sign, 12:0 X
/// magnitude (Kaby Pt1 p.393-395).
pub const fn cur_pos(x: i16, y: i16) -> u32 {
    let ysign = if y < 0 { 1 << 31 } else { 0 };
    let xsign = if x < 0 { 1 << 15 } else { 0 };
    ysign
        | (((y.unsigned_abs() as u32) & 0xFFF) << 16)
        | xsign
        | ((x.unsigned_abs() as u32) & 0x1FFF)
}
/// CUR_FBC_CTL: bit 31 FBC enable (Kaby Pt1 p.396-397); Phase 1
/// leaves the cursor FBC off (write 0).
pub const CURSOR_FBC_ENABLE: u32 = 1 << 31;
/// The cursor plane's own level-0 watermark, at the cursor control register
/// plus 0xC0 like every other plane's: Broxton Vol 2b p.1085-1088 prints the
/// set with addresses and names 0x70140 for the cursor, 0x70240 for plane 1.
/// `trial` reads it and refuses the cursor half when it names no blocks,
/// because giving the cursor some is the buffer redistribution the manual
/// sequences as shrink, wait a vertical blank, grow (Vol 7 p.67) and the
/// minimum-configuration path is explicitly without a cursor (Vol 7 p.68).
pub const CUR_WM: Reg = CUR_CTL + 0xC0;

// ---- Interrupts -----------------------------------------------------------
// Master block (Kaby Vol 2c Pt2 p.8-11; Broxton Vol 2b omits the
// table and its pending-bit meanings, docs/intel-gpu.md flags it).
pub const MASTER_INT_CTL: Reg = 0x44200; // RW enable bit31, RO pending 30:0
pub const MASTER_INT_IMR: Reg = 0x44204; // R/W, 1 masks the category
pub const MASTER_INT_IIR: Reg = 0x44208; // write-1-clear
pub const MASTER_INT_IER: Reg = 0x4420C; // R/W enable (Vol 2c Pt2 p.11)
pub const MASTER_ENABLE: u32 = 1 << 31;
/// Pending/enable bit positions (Kaby Pt2 p.9-11, Broxton Vol 2b
/// p.158 shows the same layout minus the GT_* tables).
pub const DE_PIPE_A_PENDING: u32 = 1 << 16;
pub const DE_PIPE_B_PENDING: u32 = 1 << 17;
pub const DE_PIPE_C_PENDING: u32 = 1 << 18;
pub const DE_PORT_PENDING: u32 = 1 << 19;
pub const DE_REFRESH_PENDING: u32 = 1 << 20;
pub const GTT_PENDING: u32 = 1 << 21;
pub const DE_PCH_PENDING: u32 = 1 << 23;
pub const AUD_PENDING: u32 = 1 << 24;
pub const PCU_PENDING: u32 = 1 << 30;

pub const fn pending_bit(pipe: u8) -> u32 {
    match pipe {
        0 => DE_PIPE_A_PENDING,
        1 => DE_PIPE_B_PENDING,
        _ => DE_PIPE_C_PENDING,
    }
}

/// DE_PIPE_INTERRUPT per pipe: A at 44400h, B at 44410h, C at 44420h
/// (Broxton Vol 2b p.159).
pub const DE_PIPE_INT: Reg = 0x44400;
/// ISR +0, IMR +4 (1 = masked), IIR +8 (write-1-clear), IER +0xC.
pub const DE_INT_ISR: Reg = 0;
pub const DE_INT_IMR: Reg = 4;
pub const DE_INT_IIR: Reg = 8;
pub const DE_INT_IER: Reg = 0xC;
pub const fn de_pipe_int(pipe: u8) -> Reg {
    DE_PIPE_INT + 0x10 * pipe as u32
}
/// Bit positions from the Broxton DE_PIPE_ISR_A table (Vol 2b
/// p.159-160).
pub const DE_VBLANK: u32 = 1 << 0;
pub const DE_VSYNC: u32 = 1 << 1;
pub const DE_SCANLINE: u32 = 1 << 2;
pub const DE_FLIP1: u32 = 1 << 3;
pub const DE_FLIP2: u32 = 1 << 4;
pub const DE_FLIP3: u32 = 1 << 5;
pub const DE_FLIP4: u32 = 1 << 6;
pub const DE_FAULT1: u32 = 1 << 7;
pub const DE_FAULT2: u32 = 1 << 8;
pub const DE_FAULT3: u32 = 1 << 9;
pub const DE_FAULT4: u32 = 1 << 10;
pub const DE_CURSOR_FAULT: u32 = 1 << 11;
pub const DE_DPST: u32 = 1 << 12;
pub const DE_UNDERRUN: u32 = 1 << 31;

/// DE_PORT_INTERRUPT at 44440h (Broxton Vol 2b p.161).
pub const DE_PORT_INT: Reg = 0x44440;
/// Bit positions (Broxton Vol 2b p.161-162): 0 AUX Channel A done,
/// 1 GMBUS, 3/4/5 DDI A/B/C hotplug, 25/26/27 AUX done B/C/D, 30 MIPI
/// A; everything else reserved.  Gemini Lake has no AUX A — the eDP
/// port uses the PPT instead (docs/intel-gpu.md).
pub const PORT_AUX_A: u32 = 1 << 0;
pub const PORT_GMBUS: u32 = 1 << 1;
pub const PORT_HP_A: u32 = 1 << 3;
pub const PORT_HP_B: u32 = 1 << 4;
pub const PORT_HP_C: u32 = 1 << 5;
pub const PORT_AUX_B: u32 = 1 << 25;
pub const PORT_AUX_C: u32 = 1 << 26;
pub const DE_ALL_PORT: u32 = PORT_AUX_A
    | PORT_GMBUS
    | PORT_HP_A
    | PORT_HP_B
    | PORT_HP_C
    | PORT_AUX_B
    | PORT_AUX_C
    | (1 << 30);

// ---- GGTT -----------------------------------------------------------------
// The aperture alias starts at BAR0 + 8 MB (Broxton Vol 2b p.457 and
// Vol 4 p.1).  GGTT VA space is 4 GB of 4 KB pages, i.e. 2^20 PTEs of
// 8 bytes; PTE format from Kaby Vol 5 p.75 (client HAW = 39): bits
// (HAW-1):12 physical address, bit 0 Present, bits 11:1 ignored —
// cacheability comes from MOCS, not the GGTT PTE.
pub const GGTT_APERTURE_OFF: Reg = 0x80_0000;
pub const GGTT_PTE_COUNT: usize = 1 << 20;
pub const GGTT_PTE_PRESENT: u64 = 1;
pub const GGTT_PTE_ADDR_MASK: u64 = 0x0000_007F_FFFF_F000; // HAW=39
/// GGTT VA range reserved for the null page (Broxton Vol 4 p.2).
pub const GGTT_NULL_BASE: u32 = 0x0017_0000;
pub const GGTT_NULL_END: u32 = 0x0017_FFFF;

pub const fn ggtt_pte(phys: u64) -> u64 {
    (phys & GGTT_PTE_ADDR_MASK) | GGTT_PTE_PRESENT
}
pub const fn gtt_entry_off(entry: usize) -> usize {
    entry * 8
}

// ---- Power domains --------------------------------------------------------
// Every transcoder/plane/pipe table carries `Power: PG1` or `PG2`
// (Kaby Vol 2c Pt2 p.936-956, Broxton Vol 2b plane/DE tables).  The
// wells themselves are driven through the Punit side-band with no
// public register table in this volume set (docs/intel-gpu.md), so we
// only record which domain a read needs and treat "on" as a
// precondition the caller proves.  Phase 0 probes this live.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PowerDomain {
    /// Display transcoders + planes (Kaby Vol 12 p.103-104, PG2).
    Pipe,
    /// Always-on display registers (PG1).
    AlwaysOn,
    /// Power well 1, required before any display init (Broxton Vol 7
    /// p.26 step 1).
    Well1,
}

/// Power domain for a handover / flip read at `reg`.  Planes and
/// transcoder registers (0x60000-0x72FFF) are PG2; everything else we
/// touch (interrupts 0x44xxx, clocks 0x46000, fuses, stolen bases) is
/// PG0/PG1 and always readable (Kaby Vol 2c Pt2 p.9-11 PG0 for the
/// master interrupt registers).
pub const fn power_domain(reg: Reg) -> PowerDomain {
    // Pipe/transcoder registers live at 0x60000-0x6FFFF and
    // 0x70000-0x7FFFF; everything else we touch is PG0/PG1.
    let top = reg >> 16;
    if top == 0x6 || top == 0x7 {
        PowerDomain::Pipe
    } else {
        PowerDomain::AlwaysOn
    }
}

/// Vol 7 p.68 safe pre-OS configuration (Broxton Vol 7, "Display
/// buffer and watermark programming prior to OS boot"): 160 blocks
/// per pipe, level-0 watermarks of 2 lines / 160 blocks, higher
/// levels disabled.  Used when we take over a plane and must not
/// starve it before the real watermark maths lands in Phase 2.
pub const SAFE_PLANE_WM0: u32 = 0x8000_80A0;
pub const SAFE_BUF_CFG_A: u32 = 0x009F_0000;
pub const SAFE_BUF_CFG_B: u32 = 0x013F_00A0;
pub const SAFE_BUF_CFG_C: u32 = 0x01DF_0140;

/// CDCLK_CTL, PG0 (Broxton Vol 2b p.148).  Decoding lives in
/// `handover::decode_cdclk`.
pub const CDCLK_CTL: Reg = 0x46000;
/// DE PLL control, PG0 (Broxton Vol 2b p.163).
pub const DE_PLL_CTL: Reg = 0x6D000;

/// The bits the Broxton table names as events (Vol 2b p.159-160):
/// 31, 12:0.  The remaining implemented bits are "Unused_Int_*".
pub const DE_EVENTS: u32 = 0x0000_1FFF | DE_UNDERRUN;

/// Decoded source pixel format from a PLANE_CTL word (field 27:24,
/// values from the Kaby Vol 2c Pt2 p.561 table; Broxton prints the
/// identical field set in Vol 2b p.176-182 without the addresses).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PixelFormat {
    /// RGB32 8:8:8:8, memory order decoded with PLANE_CTL bit 20.
    Xrgb8888,
    Rgbx8888,
    /// RGB 16-bit 5:6:5.
    Rgb565,
    /// NV12 planar YUV 4:2:0 (video overlay, Phase 4).
    Nv12,
    /// Anything else: kept raw so handover never mislabels it.
    Unknown(u32),
}

impl PixelFormat {
    pub const fn decode(ctl: u32) -> PixelFormat {
        match (ctl >> PLANE_CTL_FORMAT_SHIFT) & 0xF {
            PLANE_FMT_RGBX8888 => {
                if ctl & PLANE_CTL_RGBX != 0 {
                    PixelFormat::Rgbx8888
                } else {
                    PixelFormat::Xrgb8888
                }
            }
            PLANE_FMT_RGB565 => PixelFormat::Rgb565,
            PLANE_FMT_NV12 => PixelFormat::Nv12,
            o => PixelFormat::Unknown(o),
        }
    }
    /// Bytes per pixel for the formats we scan out.
    pub const fn bpp(self) -> u32 {
        match self {
            PixelFormat::Xrgb8888 | PixelFormat::Rgbx8888 => 4,
            PixelFormat::Rgb565 => 2,
            PixelFormat::Nv12 => 12, // 1.5 bytes per pixel * 8 for field math
            PixelFormat::Unknown(_) => 4,
        }
    }
}

/// One `PLANE_WM_*` level word (Kaby Vol 2c Pt2 p.617-618; Broxton
/// prints the matching address list in Vol 2b p.148-151): bit 31
/// Enable, 18:14 Lines (raw, ignored at level 0), 9:0 Blocks in units
/// of 8 cache lines = 1 KB of prefetch (the 512 B DBUF allocation
/// lives in PLANE_BUF_CFG instead).  `0x8000_80A0` decodes to
/// enabled / 2 lines / 160 blocks = 160 KB, which is exactly what
/// Broxton Vol 7 p.68 prescribes as the safe pre-OS level 0.
pub const fn wm_enabled(v: u32) -> bool {
    v & (1 << 31) != 0
}
pub const fn wm_lines(v: u32) -> u8 {
    ((v >> 14) & 0x1F) as u8
}
pub const fn wm_blocks(v: u32) -> u16 {
    (v & 0x3FF) as u16
}
/// Encode a level word; `blocks` must be even (Vol 7 p.67: "the
/// blocks values must be an even number").
pub const fn wm(lines: u8, blocks: u16, enable: bool) -> u32 {
    (if enable { 1 << 31 } else { 0 }) | (((lines as u32) & 0x1F) << 14) | (blocks as u32 & 0x3FF)
}

/// PLANE_BUF_CFG field decode (Kaby Vol 2c Pt2
/// p.620-623): min bytes 27:16, max blocks 11:0; Broxton Vol 7 p.66
/// confirms "Start min buffer size offset (bytes) ... bits 27:16 ...
/// Maximum number of blocks ... bits 11:0".
pub const fn buf_cfg(min_bytes: u16, max_blocks: u16) -> u32 {
    (((min_bytes as u32) & 0xFFF) << 16) | ((max_blocks as u32) & 0xFFF)
}
pub const fn buf_min_bytes(v: u32) -> u16 {
    ((v >> 16) & 0xFFF) as u16
}
pub const fn buf_max_blocks(v: u32) -> u16 {
    (v & 0xFFF) as u16
}

// ---- MMIO window ----------------------------------------------------------
use super::handover::Regs;

/// The 2 MB MMIO half of BAR0 (Broxton Vol 2b p.457: MMIO at the bar
/// base for the first 2 MB, then 6 MB reserved, and the GGTT PTE
/// alias in the last 8 MB, i.e. GGTT_APERTURE_OFF = 8 MB; every
/// register we touch is below 2 MB — BAR0 + 1 MB covers 0x7xxxx
/// except the combo-PHY register at 0x162000, which also lives
/// inside the 2 MB half).
#[derive(Clone, Copy)]
pub struct Mmio {
    base: usize,
}

impl Mmio {
    /// # Safety
    /// `base` must be the device address of the BAR0 MMIO region, at
    /// least 2 MB mapped, device memory (uncached); the caller owns
    /// putting the device in a powered state where reads are valid.
    pub const unsafe fn new(base: usize) -> Mmio {
        Mmio { base }
    }
}

// Safety: the struct is a bare device address.  Two cores reaching the same
// MMIO register at once is the device's problem and the same on any core; the
// kernel's rule is that device registers do not need a lock held over them, and
// the ordering a caller needs is the read-back it performs itself.
unsafe impl Send for Mmio {}
unsafe impl Sync for Mmio {}

impl Regs for Mmio {
    #[cfg(target_arch = "x86_64")]
    fn read(&mut self, off: Reg) -> u32 {
        // Safety: upheld by `Mmio::new`; every caller in this module
        // passes offsets from the constants above.
        unsafe { core::ptr::read_volatile((self.base + off as usize) as *const u32) }
    }
    #[cfg(not(target_arch = "x86_64"))]
    fn read(&mut self, _off: Reg) -> u32 {
        unreachable!("Mmio is only constructed on x86_64")
    }
    #[cfg(target_arch = "x86_64")]
    fn write(&mut self, off: Reg, val: u32) {
        // Safety: as above.
        unsafe { core::ptr::write_volatile((self.base + off as usize) as *mut u32, val) }
    }
    #[cfg(not(target_arch = "x86_64"))]
    fn write(&mut self, _off: Reg, _val: u32) {
        unreachable!("Mmio is only constructed on x86_64")
    }
}

/// Borrowed window, what `Display` holds so the flip path can reach
/// the registers without every method threading two arguments.
pub struct Bus<'a> {
    pub win: &'a mut dyn Regs,
}

impl Bus<'_> {
    pub fn read(&mut self, off: Reg) -> u32 {
        self.win.read(off)
    }
    pub fn read64(&mut self, off: Reg) -> u64 {
        self.win.read64(off)
    }
    pub fn write(&mut self, off: Reg, val: u32) {
        self.win.write(off, val)
    }
    pub fn write64(&mut self, off: Reg, val: u64) {
        self.win.write64(off, val)
    }
}

// ---------------------------------------------------------------------------
// Phase-0 probe extras.  All PG0 (fusestrap/clock/power registers are
// readable without any power-well dance, Broxton Vol 2b p.457 table).
// ---------------------------------------------------------------------------
/// Display Fuses (Vol 2b p.184): pipe C disabled 1<<28, eDP
/// disabled 1<<26, pipe A disabled 1<<30, IGD disabled 1<<31, CD
/// clock limit 24:23 (0=680 MHz, 1=576, 2=384, 3=320 per the
/// Vol 2b p.148-151 CDCLK table).
pub const DFSM: Reg = 0x51000;
/// Fusestrap (Vol 2b p.185-186): CD-clock select 2:0, port presence
/// 10:5 — the public confirmation of which DDIs the board wired.
pub const SFUSE_STRAP: Reg = 0xC2000;
/// DE PLL enable handshake (Vol 2b p.153): state bits 2:0.
pub const DE_PLL_ENABLE: Reg = 0x46070;
/// DBUF control (Kaby Vol 12 p.16, offset Pt2 p.710): request
/// bit 31, hardware state bit 30.  Broxton offset unproven.
pub const DBUF_CTL: Reg = 0x45008;
/// DC state enable (Vol 2b p.146-147): dc9 allow bit 3, dynamic
/// state 1:0, hardware-owned gate bit 9.
pub const DC_STATE_EN: Reg = 0x45504;
/// Stolen-memory bases, mirrored from host bridge config space into
/// the graphics MMIO range (Broxton Vol 2b p.100-101).
pub const MBDSM: Reg = 0x1080C0;
pub const MBGSM: Reg = 0x108100;
/// Combo PHY clock-gating status (Vol 2b p.143): lanes-on 23:20,
/// common-reset bit 4, PHY state 2:0.  A is the DDI A/E PHY, BC the
/// shared B/C PHY.
pub const PORT_CL1CM_DW0_A: Reg = 0x162000;
pub const PORT_CL1CM_DW0_BC: Reg = 0x6C000;
