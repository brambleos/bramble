//! BCS command encoders: the blitter half of "GPU instead of a CPU
//! core" for window moves, damage copies and fills.
//!
//! All three commands are in the public tables (Kaby Lake Vol 2a):
//!
//! * `XY_FAST_COPY_BLT` (opcode 42h, p.1272-1274): colour copy,
//!   same-width src/dst, no clipping, and no overlap — "The source
//!   and destination surfaces CANNOT overlap. ... For overlapping
//!   Blits, use the traditional XY_SRC_COPY_BLT" (p.1272).
//! * `XY_COLOR_BLT` (opcode 50h, p.1270-1271): solid fill; ROP F0
//!   is "the typical (and fastest)" form, copying DW6 (the pattern
//!   colour is the instruction's own dword, not the legacy PATTERN
//!   register).
//! * `XY_SRC_COPY_BLT` (opcode 53h, p.1324-1326): the overlap-safe
//!   copy — "The source and destination operands may overlap ...
//!   The BLT Engine takes care of all situations" (p.1324).  Every
//!   self-blit (scroll, move-resize redraw) goes through this.
//!
//! Tiling: every encoder pins linear surfaces (the Phase 1 front
//! buffer is linear XRGB8888); tiling returns with the compositor.
//! The fast-copy polarity caveat (p.1272: changing the tiling
//! fields between two blits needs a flush) is moot while everything
//! is linear, but `ring::Ring` keeps the hook anyway.

use super::regs::Reg;

pub const XY_COLOR_BLT: u32 = 0x50;
pub const XY_FAST_COPY_BLT: u32 = 0x42;
pub const XY_SRC_COPY_BLT: u32 = 0x53;

/// BR00: client 02h (2D processor) at 31:29, Instruction Target
/// (opcode) at **28:22** — 7 bits, not the 6-bit 28:23 field MI
/// commands use — DWord Length at 7:0 (length bias 2: total =
/// field + 2; Kaby Vol 2a p.1270/1272 tables).
pub const fn br00(opcode: u32, length: u32) -> Reg {
    (2u32 << 29) | (opcode << 22) | length
}

/// Decode a rectangle: takes the two coordinate dwords (the
/// `(Y1<<16)|X1` and `(Y2<<16)|X2` pair in command order) and
/// returns `(x1, y1, x2, y2)` — for tests and the fake engine.
pub const fn rect(dw_yx1: Reg, dw_yx2: Reg) -> (u16, u16, u16, u16) {
    (
        (dw_yx1 & 0xFFFF) as u16,
        (dw_yx1 >> 16) as u16,
        (dw_yx2 & 0xFFFF) as u16,
        (dw_yx2 >> 16) as u16,
    )
}

/// An XY_COLOR_BLT fill of `x..x+w, y..y+h` into the linear 32bpp
/// surface at GGTT `dst`, row pitch `pitch_bytes`, solid colour
/// `argb`, ROP F0.  7 dwords total (length field 05h).
pub fn color_fill(
    dst: u64,
    pitch_bytes: u32,
    x: u16,
    y: u16,
    w: u16,
    h: u16,
    argb: u32,
) -> Option<([Reg; 7], u32)> {
    if w == 0 || h == 0 || pitch_bytes & 3 != 0 {
        return None;
    }
    // DW0 21:20 "32bpp Byte Mask ... 1xb Write Alpha, x1b Write
    // RGB": 0b11 writes all channels (p.1270).
    let dw0 = br00(XY_COLOR_BLT, 0x05) | (0b11 << 20);
    // BR13: clip off, 32-bit (25:24 = 11b), ROP F0, pitch in
    // dwords for linear ("Destination Pitch in DWords", p.1270).
    let dw1 = (0b11 << 24) | (0xF0 << 16) | ((pitch_bytes >> 2) & 0xFFFF);
    let (x, y, w, h) = (x as u32, y as u32, w as u32, h as u32);
    Some((
        [
            dw0,
            dw1,
            (y << 16) | x,
            ((y + h) << 16) | (x + w),
            (dst & 0xFFFF_FFFF) as Reg,
            (dst >> 32) as Reg,
            argb,
        ],
        7,
    ))
}

/// An XY_FAST_COPY_BLT: same-width 32-bit linear copy, `w x h`
/// pixels from src `(sx, sy)` to dst `(dx, dy)`.  10 dwords.
///
/// Refused (`None`) for everything the command forbids (p.1272-
/// 1274): empty rect; src/dst base not cache-line (64 B) aligned;
/// pitch < 4*w or not an OWord (16 B) multiple (linear rule);
/// start pixels off an OWord — at 32 bpp that is x % 4 != 0; and
/// the two rectangles overlapping when the surfaces are the same
/// base (use `src_copy` — the hardware "assumes no overlap", and a
/// wrong assumption there is memory corruption, not a fault).
///
/// Pitches must be < 32 KB: the field is 15 bits of bytes ("bit 15
/// ... must be zero", p.1274).
#[allow(clippy::too_many_arguments)]
pub fn fast_copy(
    dst: u64,
    dst_pitch: u32,
    dx: u16,
    dy: u16,
    src: u64,
    src_pitch: u32,
    sx: u16,
    sy: u16,
    w: u16,
    h: u16,
) -> Option<([Reg; 10], u32)> {
    if w == 0 || h == 0 || dst & 63 != 0 || src & 63 != 0 {
        return None;
    }
    if dst_pitch & 15 != 0 || src_pitch & 15 != 0 || dst_pitch > 0x7FFF || src_pitch > 0x7FFF {
        return None;
    }
    let (dx, dy, sx, sy, w, h) = (
        dx as u32, dy as u32, sx as u32, sy as u32, w as u32, h as u32,
    );
    if dst_pitch < w * 4 || src_pitch < w * 4 {
        return None;
    }
    if dx & 3 != 0 || sx & 3 != 0 {
        return None; // OWord start rule at 32 bpp
    }
    // Overlap, same-surface case (decidable from here; different
    // surfaces are the caller's to keep apart).
    let x_ov = !(dx >= sx + w || sx >= dx + w);
    let y_ov = !(dy >= sy + h || sy >= dy + h);
    if dst == src && x_ov && y_ov {
        return None;
    }
    // DW0: both tiling fields 00b linear (bits 21:20, 14:13).
    let dw0 = br00(XY_FAST_COPY_BLT, 0x08);
    // BR13: YF types legacy (bits 31/30 = 0), depth 26:24 = 011b
    // (32-bit), dst pitch bytes 14:0.
    let dw1 = (0b011 << 24) | (dst_pitch & 0x7FFF);
    let dw6 = (sy << 16) | sx;
    let dw7 = src_pitch & 0x7FFF;
    Some((
        [
            dw0,
            dw1,
            (dy << 16) | dx,
            ((dy + h) << 16) | (dx + w),
            (dst & 0xFFFF_FFFF) as Reg,
            (dst >> 32) as Reg,
            dw6,
            dw7,
            (src & 0xFFFF_FFFF) as Reg,
            (src >> 32) as Reg,
        ],
        10,
    ))
}

/// The overlap-safe twin: XY_SRC_COPY_BLT (opcode 53h, p.1324-
/// 1326), linear 32 bpp, ROP F0 (source-only: "must involve source
/// and no pattern data", p.1324), byte mask 0b11, 10 dwords.
/// Unlike fast copy the pitch fields here are in **dwords**
/// ("Destination Pitch in DWords", 2's complement, p.1326) and
/// start pixels need no OWord alignment; overlap in either
/// direction is handled by the engine.
#[allow(clippy::too_many_arguments)]
pub fn src_copy(
    dst: u64,
    dst_pitch: u32,
    dx: u16,
    dy: u16,
    src: u64,
    src_pitch: u32,
    sx: u16,
    sy: u16,
    w: u16,
    h: u16,
) -> Option<([Reg; 10], u32)> {
    if w == 0 || h == 0 || dst & 63 != 0 || src & 63 != 0 {
        return None;
    }
    if dst_pitch & 3 != 0 || src_pitch & 3 != 0 || dst_pitch > 0xFFFF * 4 || src_pitch > 0xFFFF * 4
    {
        return None;
    }
    let (dx, dy, sx, sy, w, h) = (
        dx as u32, dy as u32, sx as u32, sy as u32, w as u32, h as u32,
    );
    if dst_pitch < w * 4 || src_pitch < w * 4 {
        return None;
    }
    let dw0 = br00(XY_SRC_COPY_BLT, 0x08) | (0b11 << 20); // byte mask 32bpp full
    let dw1 = (0b11 << 24) | (0xF0 << 16) | ((dst_pitch >> 2) & 0xFFFF);
    let dw7 = (src_pitch >> 2) & 0xFFFF;
    Some((
        [
            dw0,
            dw1,
            (dy << 16) | dx,
            ((dy + h) << 16) | (dx + w),
            (dst & 0xFFFF_FFFF) as Reg,
            (dst >> 32) as Reg,
            (sy << 16) | sx,
            dw7,
            (src & 0xFFFF_FFFF) as Reg,
            (src >> 32) as Reg,
        ],
        10,
    ))
}

// ---------------------------------------------------------------------------
// MI commands — enough to close every batch with a fence and an
// interrupt, no polling anywhere (completion model from the task:
// the GGTT fence word is truth, MI_USER_INTERRUPT is the wakeup).
// ---------------------------------------------------------------------------

/// MI_NOOP: client 0, opcode 00h, rest MBZ (Vol 2a p.741, length
/// bias 1).  Padding = zero dwords; a zeroed ring parses as NOOP
/// forever, which is what `Ring::init_hw` relies on.
pub const MI_NOOP: Reg = 0x0000_0000;
/// MI_BATCH_BUFFER_END: client 0, opcode 0Ah (Vol 2a p.704).
pub const MI_BATCH_BUFFER_END: Reg = 0x0A << 23;
/// MI_USER_INTERRUPT: client 0, opcode 02h (Vol 2a p.1072).  On
/// the BCS this raises User Interrupt Pending in the engine's IIR
/// half of the GT interrupt block (which one — the gap of
/// docs/intel-gpu.md §interrupts: no GT_* tables in this public
/// set; the ring code treats the bit as opaque until probed).
pub const MI_USER_INTERRUPT: Reg = 0x02 << 23;
/// MI_FLUSH_DW: client 0, opcode 26h (Vol 2a p.990).
pub const MI_FLUSH_DW_OPCODE: u32 = 0x26;

/// Post-sync operation codes, Vol 2a p.990 field 15:14.
pub const FLUSH_NO_WRITE: u32 = 0;
pub const FLUSH_STORE_IMMEDIATE: u32 = 1; // writes the QWord of DW3:DW4
pub const FLUSH_TIMESTAMP: u32 = 3;

/// MI_FLUSH_DW, QWord variant (length field 3h, Vol 2a p.990):
/// stores `value` to GGTT `fence_ggtt` after the engine is idle
/// and caches drained.  DW1: addr[31:3] plus Destination Address
/// Type bit 2 = 1 (GGTT — we fence-map in the GGTT, and
/// "after this command is completed with a Store DWord enabled,
/// CPU access to graphics memory will be coherent", p.990); DW2
/// 15:0 = addr[47:32]; DW3/4 = immediate low/high.  Flush LLC
/// bit 9 set so the write reaches memory the CPU can see without
/// a snooop race.
pub fn flush_dw_store(fence_ggtt: u64, value: u64) -> ([Reg; 5], u32) {
    let dw0 = (MI_FLUSH_DW_OPCODE << 23) | (FLUSH_STORE_IMMEDIATE << 14) | (1 << 9) | 3;
    let dw1 = ((fence_ggtt >> 3) << 3) as Reg | (1 << 2);
    (
        [
            dw0,
            dw1,
            ((fence_ggtt >> 32) & 0xFFFF) as Reg,
            (value & 0xFFFF_FFFF) as Reg,
            (value >> 32) as Reg,
        ],
        5,
    )
}
