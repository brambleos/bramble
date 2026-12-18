//! Phase 1, step one: read what the firmware left running, without
//! touching it.  Every field comes from a transcoder or plane that is
//! already live (docs/intel-gpu.md "Phase 1: keep the firmware mode").
//!
//! Reads go through a small `Regs` trait so the host tests can feed a
//! fake window; the kernel driver passes `regs::Mmio` over the 2 MB
//! BAR0 MMIO region.

use super::regs;
use regs::Reg;

/// A window of 32-bit MMIO registers, byte-offset addressed.
pub trait Regs {
    fn read(&mut self, off: Reg) -> u32;
    fn read64(&mut self, off: Reg) -> u64 {
        let lo = self.read(off) as u64;
        let hi = self.read(off + 4) as u64;
        lo | (hi << 32)
    }
    fn write(&mut self, off: Reg, val: u32);
    /// Default 64-bit write: low half then high half, the order an
    /// unordered PCIe write pair would take anyway.
    fn write64(&mut self, off: Reg, val: u64) {
        self.write(off, val as u32);
        self.write(off + 4, (val >> 32) as u32);
    }
}

/// The display pipe that carries the desktop, as left by firmware.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Scanout {
    /// 0 = pipe A, 1 = B, 2 = C — the first transcoder found running.
    pub pipe: u8,
    pub mode: Mode,
    pub ddi: Ddi,
    pub plane: PlaneState,
    /// Which power domain each handover read belongs to; Phase 1
    /// assumes PG1/PG2 are on because the pipe is up (Broxton Vol 7
    /// p.66-68: display init starts by powering well 1; a live
    /// transcoder implies the wells are up).  Recorded so later
    /// phases can drive the wells explicitly.
    pub power_domain: regs::PowerDomain,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Mode {
    /// Horizontal total, pixels (register field + 1 — the PRM counts
    /// "the value programmed is the desired value minus 1", Kaby
    /// Vol 12 p.67, mirrored in the Vol 2c Pt2 timing field texts).
    pub htotal: u16,
    pub hactive: u16,
    pub hsync_end: u16,
    pub vtotal: u16,
    pub vactive: u16,
    pub vsync_end: u16,
    /// Pixel clock if it could be decoded from the CD-clock select
    /// and DPLL state, else None.  Phase 1 does not invent one.
    pub dot_clock_hz: Option<u64>,
}

impl Mode {
    /// Frames per second, derived, `None` if the dot clock is unknown
    /// or the totals are zero.
    pub fn refresh_hz(&self) -> Option<u32> {
        let dot = self.dot_clock_hz?;
        let lines = self.htotal as u64 * self.vtotal as u64;
        Some((dot.checked_div(lines)?) as u32)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ddi {
    A,
    B,
    C,
    /// Transcoder running but the port field read back as something
    /// this generation does not define (Gemini Lake has only A/B/C).
    Unknown(u8),
}

/// What TRANS_DDI_FUNC_CTL says about the port (Kaby Vol 2c Pt2
/// p.947-956: DDI select 30:28, mode 26:24, bpc 22:20, lanes 3:1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Port {
    pub ddi: Ddi,
    pub mode: PortMode,
    pub bpc: u8,
    pub lanes: u8,
    pub enabled: bool,
    /// DDI_FUNC_CTL 17:16 sync polarity: true when the printed field
    /// is high (1 = active high).  The Dell's DVI output reads 0011b,
    /// both syncs high, and the probe summary says so.
    pub hsync_high: bool,
    pub vsync_high: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PortMode {
    Hdmi,
    Dvi,
    DpSst,
    DpMst,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlaneState {
    pub enabled: bool,
    pub fmt: regs::PixelFormat,
    pub stride_bytes: u32,
    pub width: u16,
    pub height: u16,
    pub x: u16,
    pub y: u16,
    /// GGTT address the hardware is actually scanning (bits 31:12 of
    /// PLANE_SURFLIVE, RO "gives the live value of the surface base
    /// address as being currently used for the plane", Kaby Vol 2c
    /// Pt2 p.612).
    pub live_ggtt: u32,
    /// Requested address (PLANE_SURF), equal unless a flip is in
    /// flight.
    pub surf_ggtt: u32,
    /// Level-0 watermarks as found (PLANE_WM at plane_base + 0xC0).
    /// Phase 1 keeps them; Vol 7 p.68 explains why they are safe.
    pub wm0: u32,
    /// PLANE_BUF_CFG as found (min bytes 27:16 / max blocks 11:0,
    /// Vol 7 p.66, Kaby Pt2 p.620-623).
    pub buf_cfg: u32,
}

/// Why there is no usable scanout.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    /// TRANS_CONF bit 30, the RO transcoder state ("indicates the
    /// actual state of the transcoder", Kaby Vol 2c Pt2 p.945), is 0
    /// for every pipe.  The word at the pipe base is not consulted:
    /// on this silicon it is the display scan line counter (Dell
    /// dump, card 0.158.0), not the "PIPECONF" the old volumes print.
    NoPipeRunning,
    /// A pipe claims to be on but its plane 1 CTL reads disabled and
    /// no other plane is on either.  Handover cannot adopt it.
    NoPlaneOn,
}

/// Read the firmware state.  Picks the first pipe whose transcoder
/// reports running: TRANS_CONF bit 30, the RO state (Kaby Vol 2c Pt2
/// p.945-946: bit 31 is the RW request, bit 30 the actual state — bit
/// 30 is the truth).  It does not consult the word at the pipe base
/// (0x70000): the old volumes name it "PIPECONF" with an enable in
/// bit 31, but the Dell dump (card 0.158.0, 8086:3184) reads it as
/// 0000023A — line 570 of 1125 — and a different value on every read,
/// which is the pipe's display scan line counter.  That reading
/// refused a machine whose picture is on the screen, and it is gone:
/// a pipe runs when its state bit is up, full stop.
pub fn read<R: Regs>(r: &mut R) -> Result<Scanout, Error> {
    for pipe in 0..3u8 {
        let conf = r.read(regs::pipe_base(pipe) + regs::TRANS_CONF);
        if conf & regs::TRANS_CONF_STATE == 0 {
            continue;
        }
        return scanout_of(r, pipe, conf);
    }
    Err(Error::NoPipeRunning)
}

/// The line the pipe is scanning now: bits 12:0 of the scan line
/// register at the pipe base (0x70000/0x71000/0x72000).  One register
/// read, no wait: the value moves between two reads while the pipe is
/// up, so it is a hint for keeping a copy off the line the scanner is
/// on, not a fact to cache.  The trial's copy and, later, the window
/// server's use it for that.  The old volumes call the register
/// "PIPECONF" with an enable in bit 31; on this silicon it is the
/// counter (Dell dump, card 0.158.0), and no bit of it is read here.
pub fn scanline<R: Regs>(r: &mut R, pipe: u8) -> u16 {
    (r.read(regs::pipe_base(pipe) + regs::SCANLINE) & regs::SCANLINE_MASK) as u16
}

/// Fill in the rest of a live pipe found by `read`.  Bit 31 "must
/// read 1b before writing any other register for this pipe" (Kaby
/// Vol 2c Pt2 p.946) — we only read, so any state is safe.
fn scanout_of<R: Regs>(r: &mut R, pipe: u8, _conf: u32) -> Result<Scanout, Error> {
    let base = regs::pipe_base(pipe);
    let trans = regs::trans_base(pipe);
    let mode = Mode {
        htotal: regs::timing_hi(r.read(trans + regs::TRANS_HTOTAL)) as u16 + 1,
        // HBLANK 12:0 is where blanking starts, i.e. active pixels
        // end; the field is programmed as the position minus one
        // (Kaby Vol 2c Pt2 p.937), so active = field + 1.
        hactive: regs::timing_lo(r.read(trans + regs::TRANS_HBLANK)) + 1,
        // TRANS_HSYNC: 28:16 is the transition start, 12:0 the end
        // (Kaby Vol 2c Pt2 p.938).
        hsync_end: regs::timing_lo(r.read(trans + regs::TRANS_HSYNC)),
        vtotal: regs::timing_hi(r.read(trans + regs::TRANS_VTOTAL)) as u16 + 1,
        vactive: regs::timing_lo(r.read(trans + regs::TRANS_VBLANK)) + 1,
        vsync_end: regs::timing_lo(r.read(trans + regs::TRANS_VSYNC)),
        // The dot clock needs the CD-clock select plus the DPLL
        // state, which Phase 0 probes (docs/intel-gpu.md "Mode
        // setting, later"); until then Phase 1 must not guess.
        // Not derivable at handover: the pixel clock is the trans-
        // coder clock, "DDI PLL output frequency divided by 5" (Kaby
        // Vol 12 p.131), and decoding the Broxton DE PLL needs the
        // live probe (docs/intel-gpu.md).  We report None rather
        // than pretend from the CD clock, which is not the dot clock
        // (Kaby Vol 12 p.131-132: CD clock feeds the display engine,
        // transcoder clocks come from the DDI PLLs).
        dot_clock_hz: None,
    };
    let ddi = read_ddi(r, pipe);
    // Plane 1 is the desktop surface: fixed Z-order with plane 1 at
    // the bottom (Broxton Vol 7 p.13).
    let p = read_plane(r, pipe, 1);
    if !p.enabled {
        // ... but a firmware that put the desktop on plane 2 is not
        // our firmware; refuse rather than guess.
        return Err(Error::NoPlaneOn);
    }
    Ok(Scanout {
        pipe,
        mode,
        ddi,
        plane: p,
        power_domain: regs::power_domain(base + regs::TRANS_CONF),
    })
}

/// TRANS_DDI_FUNC_CTL for the transcoder feeding this pipe.  On
/// Broxton the DDI is fixed per transcoder (docs/intel-gpu.md: the
/// 5070's sockets are DDI B and C on the combo PHY), but the register
/// still decodes, so decode it.  Broxton Vol 2b omits the TRANS_*
/// tables (flagged), so encodings are Kaby Vol 2c Pt2 p.947-956 at
/// pipe_base + 0x400.
pub fn read_ddi<R: Regs>(r: &mut R, pipe: u8) -> Ddi {
    // DDI A (the eDP port) hangs off the eDP transcoder, which
    // ignores the DDI-select field and instead names its input pipe
    // in EDP Input Select 14:12 — 000b pipe A, 101b pipe B, 110b
    // pipe C (Kaby Vol 2c Pt2 p.949/954).  The Wyse 5070 has no
    // internal panel, so this path should read disabled; it is here
    // because it is the only correct way to name DDI A.
    let edp = r.read(regs::TRANS_EDP + regs::TRANS_DDI_FUNC_CTL);
    if edp & regs::TRANSDDI_ENABLE != 0 {
        let input = (edp >> 12) & 0b111;
        let wants = match pipe {
            0 => 0b000,
            1 => 0b101,
            _ => 0b110,
        };
        if input == wants {
            return Ddi::A;
        }
    }
    let v = r.read(regs::trans_base(pipe) + regs::TRANS_DDI_FUNC_CTL);
    decode_ddi_sel(((v >> regs::TRANSDDI_DDI_SHIFT) & 0b111) as u8)
}

pub fn decode_ddi_sel(sel: u8) -> Ddi {
    match sel {
        // Kaby Vol 2c Pt2 p.950: 000b none, 001b DDI B, 010b DDI C,
        // 011b DDI D, 100b DDI E.  DDI A (eDP) is only reachable via
        // the eDP transcoder, whose field is ignored — the Wyse 5070
        // has no internal panel, so Ddi::A never appears here.
        0b001 => Ddi::B,
        0b010 => Ddi::C,
        o => Ddi::Unknown(o),
    }
}

/// Port details for a pipe: mode select, bpc, lanes (Kaby Vol 2c Pt2
/// p.948-956).
pub fn read_port<R: Regs>(r: &mut R, pipe: u8) -> Port {
    let v = r.read(regs::trans_base(pipe) + regs::TRANS_DDI_FUNC_CTL);
    let mode = match (v >> regs::TRANSDDI_MODE_SHIFT) & 0b111 {
        0b000 => PortMode::Hdmi,
        0b001 => PortMode::Dvi,
        0b010 => PortMode::DpSst,
        0b011 => PortMode::DpMst,
        _ => PortMode::Hdmi,
    };
    let bpc = match (v >> regs::TRANSDDI_BPC_SHIFT) & 0b111 {
        0b000 => 8,
        0b001 => 10,
        0b010 => 6,
        0b011 => 12,
        _ => 8,
    };
    // 17:16 sync polarity (p.950-951): 00b both low, 11b both high.
    let pol = (v & regs::TRANSDDI_POL_MASK) >> regs::TRANSDDI_POL_SHIFT;
    let lanes = match (v & regs::TRANSDDI_WIDTH_MASK) >> regs::TRANSDDI_WIDTH_SHIFT {
        0b000 => 1,
        0b001 => 2,
        0b011 => 4,
        _ => 1,
    };
    Port {
        ddi: decode_ddi_sel(((v >> regs::TRANSDDI_DDI_SHIFT) & 0b111) as u8),
        mode,
        bpc,
        lanes,
        enabled: v & regs::TRANSDDI_ENABLE != 0,
        hsync_high: pol & 0b10 != 0,
        vsync_high: pol & 0b01 != 0,
    }
}

/// Broxton Vol 2b p.148-151: CDCLK_CTL at 0x46000, PG0.  Field 23:22
/// DE CD2X Divider Select plus the DE PLL frequency choose the clock;
/// field 10:0 CD Frequency Decimal (U10.1) is programmed to "the CD
/// frequency, rounded to the closest 0.5, then minus one", so
/// hz = (field + 2) * 0.5 MHz (p.151 table: 0b00_1000_1111_0 = 144
/// MHz, default 0b01_0101_0000_1 = 337.5 MHz, verified for all six
/// listed encodings).
pub fn cdclk_hz<R: Regs>(r: &mut R) -> Option<u64> {
    let v = r.read(regs::CDCLK_CTL);
    let field = v & 0x7FF;
    // All-zero or all-ones reads mean the well is down or the field
    // is unprogrammed — do not invent a clock.
    if field == 0 || field == 0x7FF {
        return None;
    }
    Some(((field as u64) + 2) * 500_000)
}

/// Plane 1..4 state for one pipe, from the universal-plane block at
/// pipe_base + 0x180 + plane * 0x100 (Kaby Vol 2c Pt2 p.560-612 alias
/// tables; Broxton plane counts per pipe: Vol 7 p.13).
pub fn read_plane<R: Regs>(r: &mut R, pipe: u8, plane: u8) -> PlaneState {
    let b = regs::plane_base(pipe, plane);
    let ctl = r.read(b);
    PlaneState {
        enabled: ctl & regs::PLANE_CTL_ENABLE != 0,
        fmt: regs::PixelFormat::decode(ctl),
        stride_bytes: regs::plane_stride_bytes(r.read(b + regs::PLANE_STRIDE_REG)),
        width: regs::plane_w(r.read(b + regs::PLANE_SIZE_REG)),
        height: regs::plane_h(r.read(b + regs::PLANE_SIZE_REG)),
        x: (r.read(b + regs::PLANE_POS_REG) & 0x1FFF) as u16,
        y: ((r.read(b + regs::PLANE_POS_REG) >> 16) & 0xFFF) as u16,
        live_ggtt: r.read(b + regs::PLANE_SURFLIVE_REG) & 0xFFFF_F000,
        surf_ggtt: r.read(b + regs::PLANE_SURF_REG) & 0xFFFF_F000,
        wm0: r.read(b + regs::PLANE_WM0),
        buf_cfg: r.read(b + regs::PLANE_BUF_CFG),
    }
}

/// The flip-done / vblank enable for the scanout pipe, written per
/// the golden values in `interrupts::enable_pipe` — exposed here so
/// the driver can arm the pipe it adopted (Kaby Vol 12 p.142-143
/// describes the service loop those enables feed).
pub fn events_for(_sc: &Scanout) -> u32 {
    regs::DE_VBLANK | regs::DE_FLIP1
}
