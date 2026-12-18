//! Phase 0: the live probe.  One boot on the 5070 settles every
//! inference in docs/intel-gpu.md: every register dumped here is one
//! the docs marked "inferred from Kaby Lake / Skylake tables" or
//! "must be probed".  `probe` ONLY READS — it never writes, never
//! enables, and cannot hang: plain fetches, no polling loops.
//!
//! Output format, one register per line:
//!
//! ```text
//! <name> <offset-hex> <value-hex> <decoded>
//! ```
//!
//! `parse_dump` reads that format back, so a dump taken on the real
//! machine can be replayed as a `FakeRegs` fixture by the host tests.

use super::handover::{self, Regs};
use super::regs;
use super::ring;
use alloc::{format, vec::Vec};

/// Read everything the docs flag as unverified and print it.
pub fn probe<R: Regs + ?Sized>(r: &mut R, out: &mut impl core::fmt::Write) -> core::fmt::Result {
    // ---- fuses / straps / clocks (PG0, Vol 2b p.146-186) ----------
    let dfsm = r.read(regs::DFSM);
    line(
        out,
        "DFSM",
        regs::DFSM,
        dfsm,
        &format!(
            "pipeA={} pipeC={} eDP={} igfx={} cdclk_limit={}",
            dfsm & (1 << 30) == 0,
            dfsm & (1 << 28) == 0,
            dfsm & (1 << 26) == 0,
            dfsm & (1 << 31) == 0,
            (dfsm >> 23) & 0b11
        ),
    )?;
    let sfuse = r.read(regs::SFUSE_STRAP);
    line(
        out,
        "SFUSE_STRAP",
        regs::SFUSE_STRAP,
        sfuse,
        &format!(
            "cdclk_select={} ports={:b}",
            sfuse & 0b111,
            (sfuse >> 5) & 0b111111
        ),
    )?;
    let cdctl = r.read(regs::CDCLK_CTL);
    let dec = cdctl & 0x7FF;
    let hz = if dec == 0 || dec == 0x7FF {
        0
    } else {
        (dec as u64 + 2) * 500_000
    };
    line(
        out,
        "CDCLK_CTL",
        regs::CDCLK_CTL,
        cdctl,
        &format!(
            "cdclk={}Hz cd2x_div={} cd2x_pipe={}",
            hz,
            (cdctl >> 22) & 0b11,
            (cdctl >> 20) & 0b11
        ),
    )?;
    let pll = r.read(regs::DE_PLL_CTL);
    line(
        out,
        "DE_PLL_CTL",
        regs::DE_PLL_CTL,
        pll,
        &format!(
            "out_ratio={} pvd={} ref={} force_on={} force_off={}",
            (pll >> 18) & 0x7F,
            (pll >> 16) & 0b11,
            (pll >> 14) & 0b11,
            pll & (1 << 13) != 0,
            pll & (1 << 12) != 0
        ),
    )?;
    let pllen = r.read(regs::DE_PLL_ENABLE);
    line(
        out,
        "DE_PLL_ENABLE",
        regs::DE_PLL_ENABLE,
        pllen,
        &format!("state={}", pllen & 0b111),
    )?;
    // DBUF state doubles as the PG1-well handshake we never got a
    // public register table for; Broxton offset unproven.
    let dbuf = r.read(regs::DBUF_CTL);
    line(
        out,
        "DBUF_CTL",
        regs::DBUF_CTL,
        dbuf,
        &format!(
            "request={} state={}",
            dbuf >> 31 != 0,
            (dbuf >> 30) & 1 != 0
        ),
    )?;
    let dc = r.read(regs::DC_STATE_EN);
    line(
        out,
        "DC_STATE_EN",
        regs::DC_STATE_EN,
        dc,
        &format!(
            "dc9_allow={} dyn_state={} hw_gate={}",
            dc & 8 != 0,
            dc & 0b11,
            (dc >> 9) & 1
        ),
    )?;
    // Stolen-memory bases (Vol 2b p.100-101, MMIO mirrors).
    let mbdsm = r.read(regs::MBDSM);
    line(
        out,
        "MBDSM",
        regs::MBDSM,
        mbdsm,
        &format!("stolen_base={:08X}", mbdsm & 0xFFF0_0000),
    )?;
    let mbgsm = r.read(regs::MBGSM);
    line(
        out,
        "MBGSM",
        regs::MBGSM,
        mbgsm,
        &format!("gtt_stolen_base={:08X}", mbgsm & 0xFFF0_0000),
    )?;
    // ---- BCS ring + the forcewake gap (Vol 2c Pt2 p.761-770 ring
    // set; the +0x2A0/+0x2A4 pair is the believed forcewake slot —
    // dumping it costs nothing and answers the Phase-0 question).
    for (nm, off) in [
        ("BCS_RING_CTL", ring::RING_CTL),
        ("BCS_RING_HEAD", ring::RING_HEAD),
        ("BCS_RING_TAIL", ring::RING_TAIL),
        ("BCS_RING_START", ring::RING_START),
        ("BCS_GFX_MODE", 0x2229C),
        ("BCS_WAKE_2A0", 0x222A0),
        ("BCS_WAKE_2A4", 0x222A4),
    ] {
        let v = r.read(off);
        line(
            out,
            nm,
            off,
            v,
            &match nm {
                "BCS_GFX_MODE" => format!("execlist_en={}", v & (1 << 15) != 0),
                "BCS_RING_CTL" => {
                    format!("enable={} pages={}", v & 1 != 0, ((v >> 12) & 0x1FF) + 1)
                }
                _ => format!("offset={}", v & 0x001F_FFF8),
            },
        )?;
    }
    // Combo-PHY power/reset state (Vol 2b p.143).
    for (nm, off) in [
        ("PORT_CL1CM_DW0_A", regs::PORT_CL1CM_DW0_A),
        ("PORT_CL1CM_DW0_BC", regs::PORT_CL1CM_DW0_BC),
    ] {
        let v = r.read(off);
        line(
            out,
            nm,
            off,
            v,
            &format!(
                "lanes_on={:b} common_reset={} phy_state={}",
                (v >> 20) & 0b1111,
                v & (1 << 4) != 0,
                v & 0b111
            ),
        )?;
    }

    // ---- pipes, planes, cursors ------------------------------------
    for pipe in 0..3u8 {
        let pb = regs::pipe_base(pipe);
        let tb = regs::trans_base(pipe);
        let name = ["A", "B", "C"][pipe as usize];
        let conf = r.read(pb + regs::TRANS_CONF);
        line(
            out,
            &format!("TRANS_CONF_{name}"),
            pb + regs::TRANS_CONF,
            conf,
            &format!(
                "req={} running={}",
                conf & regs::TRANS_CONF_ENABLE != 0,
                conf & regs::TRANS_CONF_STATE != 0
            ),
        )?;
        // The pipe-base word is the scan line counter on this silicon, not
        // the "PIPECONF" the old volumes print (Dell dump, card 0.158.0):
        // line in bits 12:0, and it moves with the picture, so the decode
        // names what it is.
        let pc = r.read(pb + regs::SCANLINE);
        line(
            out,
            &format!("SCANLINE_{name}"),
            pb + regs::SCANLINE,
            pc,
            &format!("line={}", pc & regs::SCANLINE_MASK),
        )?;
        for (tn, off) in [
            ("HTOTAL", regs::TRANS_HTOTAL),
            ("HBLANK", regs::TRANS_HBLANK),
            ("HSYNC", regs::TRANS_HSYNC),
            ("VTOTAL", regs::TRANS_VTOTAL),
            ("VBLANK", regs::TRANS_VBLANK),
            ("VSYNC", regs::TRANS_VSYNC),
        ] {
            let v = r.read(tb + off);
            line(
                out,
                &format!("TRANS_{tn}_{name}"),
                tb + off,
                v,
                &format!("hi={} lo={}", regs::timing_hi(v), regs::timing_lo(v)),
            )?;
        }
        let ddi = r.read(tb + regs::TRANS_DDI_FUNC_CTL);
        line(
            out,
            &format!("TRANS_DDI_FUNC_CTL_{name}"),
            tb + regs::TRANS_DDI_FUNC_CTL,
            ddi,
            &format!(
                "en={} sel={:b} mode={:b} bpc={:b} lanes={:b}",
                ddi & regs::TRANSDDI_ENABLE != 0,
                (ddi >> regs::TRANSDDI_DDI_SHIFT) & 0b111,
                (ddi >> regs::TRANSDDI_MODE_SHIFT) & 0b111,
                (ddi >> regs::TRANSDDI_BPC_SHIFT) & 0b111,
                (ddi & regs::TRANSDDI_WIDTH_MASK) >> regs::TRANSDDI_WIDTH_SHIFT
            ),
        )?;
        let db = r.read(regs::ddi_buf_ctl(pipe));
        line(
            out,
            &format!("DDI_BUF_CTL_{name}"),
            regs::ddi_buf_ctl(pipe),
            db,
            &format!(
                "enable={} lanes={:b} idle={}",
                db & regs::DDI_BUF_ENABLE != 0,
                (db >> 22) & 0b11,
                db & (1 << 7) != 0
            ),
        )?;
        // Universal planes: A/B have four, C three (Vol 7 p.13).
        let nplanes = if pipe == 2 { 3 } else { 4 };
        for plane in 1..=nplanes {
            let b = regs::plane_base(pipe, plane as u8);
            plane_dump(out, r, pb, name, plane, b)?;
        }
        // Cursor block (Kaby Pt1 p.384-396 offsets; Broxton prints
        // no cursor tables at all — headline probe question).
        for (cn, off) in [
            ("CUR_CTL", regs::CUR_CTL),
            ("CUR_BASE", regs::CUR_BASE),
            ("CUR_POS", regs::CUR_POS),
            ("CUR_FBC_CTL", regs::CUR_FBC_CTL),
            ("CURSURFLIVE", regs::CURSURFLIVE),
        ] {
            let v = r.read(pb + off);
            let dec = match cn {
                "CUR_CTL" => format!(
                    "enable={} mode={:b}",
                    v & regs::CURSOR_ENABLE != 0,
                    v & 0b111111
                ),
                "CUR_POS" => format!(
                    "x={}{} y={}{}",
                    if v & (1 << 15) != 0 { "-" } else { "" },
                    v & 0x1FFF,
                    if v & (1 << 31) != 0 { "-" } else { "" },
                    (v >> 16) & 0xFFF
                ),
                _ => format!("addr={:08X}", v & 0xFFFF_F000),
            };
            line(out, &format!("{cn}_{name}"), pb + off, v, &dec)?;
        }
    }

    // ---- interrupts (tables printed from Broxton itself, p.159-163;
    // what the probe checks here is firmware state, not addresses) ----
    let m = r.read(regs::MASTER_INT_CTL);
    line(
        out,
        "MASTER_INT_CTL",
        regs::MASTER_INT_CTL,
        m,
        &format!(
            "enable={} pending={:08X}",
            m & regs::MASTER_ENABLE != 0,
            m & 0x7FFF_FFFF
        ),
    )?;
    for (nm, off) in [
        ("MASTER_INT_IMR", regs::MASTER_INT_IMR),
        ("MASTER_INT_IIR", regs::MASTER_INT_IIR),
        ("MASTER_INT_IER", regs::MASTER_INT_IER),
    ] {
        let v = r.read(off);
        line(out, nm, off, v, &format!("bits={:08X}", v))?;
    }
    for pipe in 0..3u8 {
        let name = ["A", "B", "C"][pipe as usize];
        for (inm, off) in [
            ("ISR", regs::DE_INT_ISR),
            ("IMR", regs::DE_INT_IMR),
            ("IIR", regs::DE_INT_IIR),
            ("IER", regs::DE_INT_IER),
        ] {
            let a = regs::de_pipe_int(pipe) + off;
            let v = r.read(a);
            line(
                out,
                &format!("DE_PIPE_{inm}_{name}"),
                a,
                v,
                &format!(
                    "vblank={} flips={:b} underrun={}",
                    v & 1 != 0,
                    (v >> 3) & 0xF,
                    v >> 31 != 0
                ),
            )?;
        }
    }
    for (inm, off) in [
        ("ISR", regs::DE_INT_ISR),
        ("IMR", regs::DE_INT_IMR),
        ("IIR", regs::DE_INT_IIR),
        ("IER", regs::DE_INT_IER),
    ] {
        let a = regs::DE_PORT_INT + off;
        let v = r.read(a);
        line(
            out,
            &format!("DE_PORT_{inm}"),
            a,
            v,
            &format!("hp={:b} aux={:b}", (v >> 3) & 0b111, (v >> 25) & 0b111),
        )?;
    }
    Ok(())
}

/// One universal plane: control, geometry, surfaces, watermarks.
fn plane_dump<R: Regs + ?Sized, W: core::fmt::Write>(
    out: &mut W,
    r: &mut R,
    _pb: regs::Reg,
    name: &str,
    plane: u32,
    b: regs::Reg,
) -> core::fmt::Result {
    let ctl = r.read(b);
    line(
        out,
        &format!("PLANE_CTL_{plane}_{name}"),
        b,
        ctl,
        &format!(
            "enable={} fmt={:b} tiled={:b} alpha_en={}",
            ctl & regs::PLANE_CTL_ENABLE != 0,
            (ctl >> regs::PLANE_CTL_FORMAT_SHIFT) & 0xF,
            (ctl >> 10) & 0b111,
            ctl & (1 << 17) != 0
        ),
    )?;
    let st = r.read(b + regs::PLANE_STRIDE_REG);
    line(
        out,
        &format!("PLANE_STRIDE_{plane}_{name}"),
        b + regs::PLANE_STRIDE_REG,
        st,
        &format!(
            "lines64={} bytes={}",
            st & 0x3FF,
            regs::plane_stride_bytes(st)
        ),
    )?;
    let pos = r.read(b + regs::PLANE_POS_REG);
    line(
        out,
        &format!("PLANE_POS_{plane}_{name}"),
        b + regs::PLANE_POS_REG,
        pos,
        &format!("x={} y={}", pos & 0x1FFF, (pos >> 16) & 0xFFF),
    )?;
    let sz = r.read(b + regs::PLANE_SIZE_REG);
    line(
        out,
        &format!("PLANE_SIZE_{plane}_{name}"),
        b + regs::PLANE_SIZE_REG,
        sz,
        &format!("w={} h={}", regs::plane_w(sz), regs::plane_h(sz)),
    )?;
    let surf = r.read(b + regs::PLANE_SURF_REG);
    line(
        out,
        &format!("PLANE_SURF_{plane}_{name}"),
        b + regs::PLANE_SURF_REG,
        surf,
        &format!("ggtt={:08X}", surf & 0xFFFF_F000),
    )?;
    let live = r.read(b + regs::PLANE_SURFLIVE_REG);
    line(
        out,
        &format!("PLANE_SURFLIVE_{plane}_{name}"),
        b + regs::PLANE_SURFLIVE_REG,
        live,
        &format!("ggtt={:08X}", live & 0xFFFF_F000),
    )?;
    let wm = r.read(b + regs::PLANE_WM0);
    line(
        out,
        &format!("PLANE_WM_{plane}_{name}_0"),
        b + regs::PLANE_WM0,
        wm,
        &format!(
            "en={} lines={} blocks={}",
            regs::wm_enabled(wm),
            regs::wm_lines(wm),
            regs::wm_blocks(wm)
        ),
    )?;
    let buf = r.read(b + regs::PLANE_BUF_CFG);
    line(
        out,
        &format!("PLANE_BUF_CFG_{plane}_{name}"),
        b + regs::PLANE_BUF_CFG,
        buf,
        &format!(
            "min={} max_blocks={}",
            regs::buf_min_bytes(buf),
            regs::buf_max_blocks(buf)
        ),
    )
}

/// One line: `name offset value decoded`.
fn line<W: core::fmt::Write>(
    out: &mut W,
    name: &str,
    off: regs::Reg,
    v: u32,
    decoded: &str,
) -> core::fmt::Result {
    writeln!(out, "{name} {off:05X} {v:08X} {decoded}")
}

/// Replay a dump: parse the `probe` lines back into
/// `(offset, value)` pairs, ignoring the decodes.  A line is used
/// only if its 2nd and 3rd whitespace-separated fields are hex
/// numbers, so pasted captures and stray prose are skipped, not
/// mis-parsed.
pub fn parse_dump(text: &str) -> Vec<(u32, u32)> {
    let mut out = Vec::new();
    for l in text.lines() {
        let mut it = l.split_whitespace();
        let _name = it.next();
        let (Some(off), Some(val)) = (it.next(), it.next()) else {
            continue;
        };
        // Strict: exactly hex digits, any width up to 8, no sign.
        if off.is_empty()
            || val.is_empty()
            || off.len() > 8
            || val.len() > 8
            || !off.bytes().all(|b| b.is_ascii_hexdigit())
            || !val.bytes().all(|b| b.is_ascii_hexdigit())
        {
            continue;
        }
        let Ok(o) = u32::from_str_radix(off, 16) else {
            continue;
        };
        let Ok(v) = u32::from_str_radix(val, 16) else {
            continue;
        };
        out.push((o, v));
    }
    out
}

// ---------------------------------------------------------------------
// The `igd` command's read-only halves: the device check and the short
// summary.  Both are pure over a `Regs` window, so the host tests drive
// them with a fake window exactly as they drive `probe`.
// ---------------------------------------------------------------------

/// The Gemini Lake (UHD 600/605) device ids, from docs/intel-gpu.md.
pub const fn is_gemini_lake(dev: u16) -> bool {
    matches!(dev, 0x3184 | 0x3185)
}

/// The outcome of the device check `igd probe` and `igd plan` run before
/// they touch a register: is the function at 0:2:0 the display this driver
/// knows how to read?
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DeviceCheck {
    /// vendor 8086h, class display, a Gemini Lake device id; the value is
    /// that id.
    Ok(u16),
    /// An Intel display device, but not one of the Gemini Lake ids.
    NotGeminiLake(u16),
    /// The slot is empty, or is not an Intel display device.
    None,
}

/// Decide whether a found PCI function is the display this driver probes.
/// Pure: the shell command reads the three config fields and hands them
/// here, so the refusal logic is testable without a bus.
///
/// `vendor` is 0xFFFF when the slot is empty (config space of an absent
/// function reads all ones).
pub const fn check_device(vendor: u16, device: u16, class: u8) -> DeviceCheck {
    if vendor == 0xFFFF {
        return DeviceCheck::None;
    }
    if vendor != 0x8086 || class != 0x03 {
        return DeviceCheck::None;
    }
    if is_gemini_lake(device) {
        DeviceCheck::Ok(device)
    } else {
        DeviceCheck::NotGeminiLake(device)
    }
}

/// The kernel's own picture memory, as the summary compares it against the
/// plane the firmware scans out.  `addr` is the physical framebuffer base,
/// kept 64-bit so an address above 4 GB is not cut without a word; `stride`
/// the bytes per row.
#[derive(Clone, Copy, Debug)]
pub struct FbGeom {
    pub addr: u64,
    pub width: u16,
    pub height: u16,
    pub stride: u32,
}

impl FbGeom {
    /// The picture's byte size: its rows times its height.
    pub const fn frame_bytes(&self) -> u64 {
        self.stride as u64 * self.height as u64
    }
}

/// The GMADR window (BAR2, config offset 18h): the base the IGD's flat
/// address space aliases into system RAM, and its size, both 64-bit.  A
/// framebuffer inside this window is reached by pointing the plane at the
/// *offset* from this base (the "graphics address"), not at the physical
/// address: the IGD scans `base + offset` when the plane holds `offset`.
#[derive(Clone, Copy, Debug)]
pub struct Gmadr {
    pub base: u64,
    pub size: u64,
}

/// The graphics address the plane must hold to scan the kernel's framebuffer:
/// its physical address measured from the GMADR base.  `None` when the
/// framebuffer is outside the window, or the offset would not fit the plane's
/// 32-bit register — the flip would then need a GGTT mapping, which Phase 1
/// does not do yet.  `summary` and `plan` share it, so the comparison and the
/// dry run cannot disagree about where the picture is.
pub const fn gmadr_offset(fb: &FbGeom, gmadr: &Gmadr) -> Option<u32> {
    if fb.addr < gmadr.base {
        return None;
    }
    let off = fb.addr - gmadr.base;
    if gmadr.size == 0 || off >= gmadr.size || off >= 0x1_0000_0000 {
        return None;
    }
    Some(off as u32)
}

/// PLANE_CTL tiling field (bits 12:10), the same three bits `probe` dumps.
const fn tiling_name(ctl: u32) -> &'static str {
    match (ctl >> 10) & 0b111 {
        0 => "linear",
        1 => "x-tiled",
        2 => "y-tiled",
        3 => "yf-tiled",
        _ => "unknown",
    }
}

fn fmt_name(p: &regs::PixelFormat) -> &'static str {
    match p {
        regs::PixelFormat::Xrgb8888 => "XRGB8888",
        regs::PixelFormat::Rgbx8888 => "RGBX8888",
        regs::PixelFormat::Rgb565 => "RGB565",
        regs::PixelFormat::Nv12 => "NV12",
        regs::PixelFormat::Unknown(_) => "unknown",
    }
}

/// The at-most-twenty-line summary printed at the end of `igd probe`: the
/// device id and revision, which pipe runs and its size and clock (the refresh
/// is reported as not known — the dot clock needs the DDI PLL chain, not a
/// single register), the transcoder and connector, plane 1's format, stride,
/// graphics address and tiling, the power state, and how the kernel's own
/// framebuffer sits against the plane the firmware scans out — inside or
/// outside the GMADR (BAR2) window — plus the picture's first and last GGTT
/// entries.  Reads `r` only; a dead device (every register 0xFFFFFFFF) is
/// refused rather than reported as a picture.
pub fn summary<R: Regs>(
    r: &mut R,
    dev_id: u16,
    revision: u8,
    fb: Option<&FbGeom>,
    gmadr: Option<&Gmadr>,
    out: &mut impl core::fmt::Write,
) -> core::fmt::Result {
    writeln!(out, "=== igd probe: 0000:00:02.0 (8086:{:04x} rev {:02x}) ===", dev_id, revision)?;

    // A dead or absent device reads 0xFFFFFFFF on every register; refuse
    // rather than print a picture full of ones.
    if r.read(regs::DFSM) == 0xFFFF_FFFF {
        writeln!(out, "igd: every register reads 0xFFFFFFFF; the device is absent or powered down")?;
        return Ok(());
    }

    let Some(scan) = read_scanout(r) else {
        writeln!(out, "no pipe running; nothing to report")?;
        return Ok(());
    };

    let pname = ["A", "B", "C"][scan.pipe as usize];
    writeln!(out, "pipe {} running", pname)?;
    writeln!(
        out,
        "  mode {}x{} htotal {} vtotal {}; refresh: not known",
        scan.mode.hactive,
        scan.mode.vactive,
        scan.mode.htotal,
        scan.mode.vtotal
    )?;
    let port = handover::read_port(r, scan.pipe);
    let sync = syncs(port.hsync_high, port.vsync_high);
    match handover::cdclk_hz(r) {
        Some(hz) => writeln!(
            out,
            "  clock CD {:.1} MHz; port {:?} {:?} {} bpc {} lanes, {}",
            hz as f64 / 1.0e6,
            port.ddi,
            port.mode,
            port.bpc,
            port.lanes,
            sync
        )?,
        None => writeln!(
            out,
            "  clock not decodable; port {:?} {:?} {} bpc {} lanes, {}",
            port.ddi, port.mode, port.bpc, port.lanes, sync
        )?,
    }

    let p = &scan.plane;
    let ctl = r.read(regs::plane_base(scan.pipe, 1));
    writeln!(
        out,
        "  plane 1 {} {}x{} stride {} B ggtt {:08X} {}",
        fmt_name(&p.fmt),
        p.width,
        p.height,
        p.stride_bytes,
        p.live_ggtt,
        tiling_name(ctl)
    )?;
    let dbuf = r.read(regs::DBUF_CTL);
    let dc = r.read(regs::DC_STATE_EN);
    writeln!(
        out,
        "  power pipe {}; PG1/PG2 up; DBUF req={} state={}; DC9 allowed={}",
        pname,
        dbuf >> 31 != 0,
        (dbuf >> 30) & 1 != 0,
        dc & 8 != 0
    )?;

    writeln!(out, "kernel vs firmware framebuffer:")?;
    match (fb, gmadr) {
        (Some(f), Some(g)) => {
            writeln!(
                out,
                "  kernel phys {:X} ({}x{} stride {} B); BAR2 {:X} size {:X}",
                f.addr, f.width, f.height, f.stride, g.base, g.size
            )?;
            match gmadr_offset(f, g) {
                Some(off) => {
                    if p.live_ggtt == off {
                        writeln!(
                            out,
                            "  addr agrees: phys {:X} = BAR2+{:08X}, the plane holds it",
                            f.addr, off
                        )?;
                    } else {
                        writeln!(
                            out,
                            "  addr differs: plane holds {:08X}, phys {:X} is offset {:08X} into BAR2",
                            p.live_ggtt, f.addr, off
                        )?;
                    }
                    print_size(out, p, f)?;
                    ggtt_entries(r, off, f.frame_bytes(), out)?;
                }
                None => {
                    // Outside the window the plane's graphics address is a GGTT
                    // index; look it up and compare the physical it names.
                    let pte = r.read64(ggtt_off((p.live_ggtt >> 12) as u64));
                    let phys = pte & regs::GGTT_PTE_ADDR_MASK;
                    if phys == f.addr {
                        writeln!(
                            out,
                            "  addr agrees: plane ggtt {:08X} maps (via ggtt) to phys {:X}",
                            p.live_ggtt, phys
                        )?;
                    } else {
                        writeln!(
                            out,
                            "  addr differs: plane ggtt {:08X} maps to {:X}, kernel is {:X} (outside BAR2)",
                            p.live_ggtt, phys, f.addr
                        )?;
                    }
                    print_size(out, p, f)?;
                    ggtt_entries(r, p.live_ggtt, f.frame_bytes(), out)?;
                }
            }
        }
        (Some(f), None) => {
            writeln!(
                out,
                "  kernel phys {:X} ({}x{} stride {} B); BAR2 not assigned",
                f.addr, f.width, f.height, f.stride
            )?;
            writeln!(out, "  addr: unknown (the GMADR window is not assigned)")?;
        }
        (None, _) => {
            writeln!(
                out,
                "  plane ggtt {:08X}; kernel: no framebuffer attached (nothing to compare against)",
                p.live_ggtt
            )?;
        }
    }
    Ok(())
}

/// DDI_FUNC_CTL 17:16 sync polarity, the way the summary says it: the
/// Dell's DVI output reads both high.
const fn syncs(h: bool, v: bool) -> &'static str {
    match (h, v) {
        (true, true) => "both syncs high",
        (true, false) => "hsync high",
        (false, true) => "vsync high",
        (false, false) => "syncs low",
    }
}

/// The aperture offset of a GGTT entry: BAR0 + 8 MB + 8 * page, the 8-byte PTE
/// alias at the top of BAR0 (Broxton Vol 2b p.457, "GTTADR will begin at
/// (GTTMMADR + 8 MB)").
const fn ggtt_off(page: u64) -> regs::Reg {
    regs::GGTT_APERTURE_OFF + (page as u32) * 8
}

/// The size comparison line for the summary: agree when the plane's mode and
/// stride match the kernel's framebuffer, otherwise show both.
fn print_size(out: &mut impl core::fmt::Write, p: &handover::PlaneState, f: &FbGeom) -> core::fmt::Result {
    if p.width == f.width && p.height == f.height && p.stride_bytes == f.stride {
        writeln!(out, "  size agrees: {}x{} stride {} B", f.width, f.height, f.stride)
    } else {
        writeln!(
            out,
            "  size differs: plane {}x{} stride {} B vs kernel {}x{} stride {} B",
            p.width,
            p.height,
            p.stride_bytes,
            f.width,
            f.height,
            f.stride
        )
    }
}

/// The picture's first four and last four GGTT translation entries, read from
/// the aperture alias and printed: the page, the 8-byte PTE, the physical page
/// it names, and the present bit.  Phase 1 needs to see where the firmware
/// mapped the picture before it touches it, so they are part of the summary.
/// Read only: a dead or unwritten entry reads 0 (absent) and is reported as
/// such, never a fault.
fn ggtt_entries<R: Regs>(
    r: &mut R,
    gaddr: u32,
    size: u64,
    out: &mut impl core::fmt::Write,
) -> core::fmt::Result {
    if size == 0 {
        return Ok(());
    }
    let first = (gaddr >> 12) as u64;
    let last = ((gaddr as u64 + size - 1) >> 12) as u64;
    let mut pages: Vec<u64> = Vec::new();
    for i in 0..4 {
        let p = first + i;
        if p <= last && !pages.contains(&p) {
            pages.push(p);
        }
    }
    for i in 0..4 {
        let p = (last + i).saturating_sub(3);
        if p >= first && !pages.contains(&p) {
            pages.push(p);
        }
    }
    writeln!(out, "  picture's ggtt (BAR0+8MB+8*page), first 4 and last 4:")?;
    for p in pages {
        let pte = r.read64(ggtt_off(p));
        let phys = pte & regs::GGTT_PTE_ADDR_MASK;
        let present = pte & regs::GGTT_PTE_PRESENT != 0;
        writeln!(
            out,
            "    {:05X}: {:016X}  phys {:X}  {}",
            p,
            pte,
            phys,
            if present { "present" } else { "absent" }
        )?;
    }
    Ok(())
}

/// The firmware state for the summary, or none when no pipe is running or the
/// running pipe has no live plane.  A read-only convenience so `summary` stays
/// one function; it is also what the host tests assert against.
pub fn read_scanout<R: Regs>(r: &mut R) -> Option<handover::Scanout> {
    match handover::read(r) {
        Ok(scan) => Some(scan),
        Err(_) => None,
    }
}
