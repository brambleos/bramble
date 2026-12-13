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

use super::handover::Regs;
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
        let pc = r.read(pb + regs::PIPECONF);
        line(
            out,
            &format!("PIPECONF_{name}"),
            pb + regs::PIPECONF,
            pc,
            &format!(
                "enable={} mode={:b}",
                pc & regs::PIPECONF_ENABLE != 0,
                pc & 0x1FF
            ),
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
