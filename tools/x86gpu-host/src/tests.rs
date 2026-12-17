//! Phase-1 checks for `src/igd`.  A fake register window with a
//! write/read log stands in for MMIO; the window implements the
//! kernel's `Regs` trait, so everything runs through the same code
//! the driver uses.  Nothing here can spin: reads are table lookups.

use crate::igd::cursor::Cursor;
use crate::igd::flip::Flip;
use crate::igd::ggtt::Ggtt;
use crate::igd::handover::{self, Error, Regs};
use crate::igd::interrupts;
use crate::igd::regs;
use crate::igd::regs::Reg;
use alloc::collections::BTreeMap;
use alloc::vec::Vec;

extern crate alloc;

/// Write-then-read fake with IIR write-1-to-clear semantics.
struct Fake {
    space: BTreeMap<Reg, u32>,
    log: Vec<(Op, Reg, u32)>,
    master_en: bool,
}

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
enum Op {
    R,
    W,
}

/// The IIR slots.  Reads return the pending set; a write clears the
/// bits it names (and nothing else), matching "writing a 1 back to
/// the bit" (Broxton Vol 2b p.159-163).
const IIRS: [Reg; 6] = [
    regs::DE_PIPE_INT + 8,    // A
    regs::DE_PIPE_INT + 0x18, // B
    regs::DE_PIPE_INT + 0x28, // C
    regs::DE_PORT_INT + 8,
    0x44488, // DE_MISC IIR, same treatment
    regs::MASTER_INT_IIR,
];

impl Fake {
    fn new() -> Fake {
        Fake {
            space: BTreeMap::new(),
            log: Vec::new(),
            master_en: false,
        }
    }
    fn preset(&mut self, off: Reg, val: u32) {
        self.space.insert(off, val);
    }
    /// Master interrupt status is a mix: bit 31 RW enable, 30:0 RO
    /// pending (Kaby Vol 2c Pt2 p.9).  Model that split.
    fn master(&mut self, enable: bool, pending: u32) {
        self.master_en = enable;
        self.space.insert(regs::MASTER_INT_CTL, pending);
    }
    fn writes(&self) -> Vec<(Reg, u32)> {
        self.log
            .iter()
            .filter(|(o, _, _)| *o == Op::W)
            .map(|(_, a, v)| (*a, *v))
            .collect()
    }
    fn ops(&self) -> Vec<(Op, Reg, u32)> {
        self.log.clone()
    }
}

impl Regs for Fake {
    fn read(&mut self, off: Reg) -> u32 {
        let mut v = self.space.get(&off).copied().unwrap_or(0);
        if off == regs::MASTER_INT_CTL {
            v = (v & 0x7FFF_FFFF) | u32::from(self.master_en) << 31;
        }
        self.log.push((Op::R, off, v));
        v
    }
    fn write(&mut self, off: Reg, val: u32) {
        if off == regs::MASTER_INT_CTL {
            self.master_en = val & regs::MASTER_ENABLE != 0;
            self.log.push((Op::W, off, val));
            return;
        }
        if IIRS.contains(&off) {
            // write-1-to-clear
            let cur = self.space.get(&off).copied().unwrap_or(0);
            self.space.insert(off, cur & !val);
        } else {
            self.space.insert(off, val);
        }
        self.log.push((Op::W, off, val));
    }
}

/// Make pipe `pipe` look like firmware left it running.
fn up_pipe(f: &mut Fake, pipe: u8) {
    let b = regs::pipe_base(pipe);
    f.preset(
        b + regs::TRANS_CONF,
        regs::TRANS_CONF_ENABLE | regs::TRANS_CONF_STATE,
    );
    f.preset(
        b + regs::PIPECONF,
        regs::PIPECONF_ENABLE | u32::from(regs::PIPECONF_MODE_8BPC),
    );
}

fn plane1(f: &mut Fake, pipe: u8, ctl: u32, stride: u32, size: u32, surf: u32) {
    let b = regs::plane_base(pipe, 1);
    f.preset(b, ctl);
    f.preset(b + regs::PLANE_STRIDE_REG, stride);
    f.preset(b + regs::PLANE_SIZE_REG, size);
    f.preset(b + regs::PLANE_SURF_REG, surf);
    f.preset(b + regs::PLANE_SURFLIVE_REG, surf);
}

const CTL_XRGB_ON: u32 = 0x8400_0000; // enable | fmt 0100b | BGRX | linear

// ---- 1. no pipe running ---------------------------------------------------

#[test]
fn trans_state_clear_everywhere_is_a_typed_error() {
    let mut f = Fake::new();
    // TRANS_CONF reads 0: nothing requested, nothing running.
    f.preset(regs::PIPE_A + regs::TRANS_CONF, regs::TRANS_CONF_ENABLE); // RW bit set, RO state clear
    assert_eq!(handover::read(&mut f), Err(Error::NoPipeRunning));
    // A fully blank window errors the same way.
    let mut g = Fake::new();
    assert_eq!(handover::read(&mut g), Err(Error::NoPipeRunning));
}

// ---- 2. plane 1 decode ----------------------------------------------------

#[test]
fn handover_decodes_plane_one_ctl_stride_size_pos() {
    let mut f = Fake::new();
    up_pipe(&mut f, 0);
    // 1920x1080, stride 7680 B = 120 lines of 64 B, at the origin.
    plane1(
        &mut f,
        0,
        CTL_XRGB_ON,
        120,
        (1079 << 16) | 1919,
        0x0500_4000,
    );
    // Port: pipe A wired to DDI C (Kaby Pt2 p.950 encodings), DP SST.
    f.preset(
        regs::TRANS_A + regs::TRANS_DDI_FUNC_CTL,
        regs::TRANSDDI_ENABLE
            | (0b010 << regs::TRANSDDI_DDI_SHIFT)
            | (0b010 << regs::TRANSDDI_MODE_SHIFT),
    );
    let sc = handover::read(&mut f).expect("pipe A up");
    assert_eq!(sc.pipe, 0);
    assert_eq!(sc.ddi, handover::Ddi::C);
    assert!(sc.plane.enabled);
    assert_eq!(sc.plane.fmt, regs::PixelFormat::Xrgb8888);
    assert_eq!(sc.plane.stride_bytes, 7680);
    assert_eq!(sc.plane.width, 1920);
    assert_eq!(sc.plane.height, 1080);
    assert_eq!((sc.plane.x, sc.plane.y), (0, 0));
    assert_eq!(sc.plane.live_ggtt, 0x0500_4000);
    assert_eq!(sc.plane.surf_ggtt, 0x0500_4000);
}

// ---- 3. flip is one PLANE_SURF write, CTL untouched ------------------------

#[test]
fn flip_writes_plane_surf_only_and_acks_flip_done() {
    let mut f = Fake::new();
    up_pipe(&mut f, 1);
    plane1(
        &mut f,
        1,
        CTL_XRGB_ON,
        120,
        (1079 << 16) | 1919,
        0x0100_0000,
    );
    let mut flip = Flip {
        pipe: 1,
        plane: 1,
        pending: false,
    };
    f.log.clear();
    flip.flip(&mut f, 0x0200_1000).unwrap();
    // Exactly one write: PLANE_SURF_1_B at 0x7119C.
    assert_eq!(f.writes(), alloc::vec![(0x7119C, 0x0200_1000)]);
    // A second flip before the ack is refused, not queued blindly.
    assert_eq!(
        flip.flip(&mut f, 0x0200_2000),
        Err(crate::igd::flip::FlipError::PreviousFlipUnacked)
    );
    assert_eq!(f.writes().len(), 1);
    // Hardware says plane 1 flip done (pipe B IIR = 44418h, bit 3).
    f.preset(0x44418, regs::DE_FLIP1);
    assert!(flip.ack_flip_done(&mut f));
    assert_eq!(f.writes().last(), Some(&(0x44418, regs::DE_FLIP1)));
    assert!(!flip.pending);
    // Now the next flip goes through.
    f.log.clear();
    flip.flip(&mut f, 0x0200_2000).unwrap();
    assert_eq!(f.writes(), alloc::vec![(0x7119C, 0x0200_2000)]);
}

// ---- 4. transcoder timings -----------------------------------------------

#[test]
fn handover_decodes_gop_timing_with_minus_one_convention() {
    let mut f = Fake::new();
    up_pipe(&mut f, 0);
    plane1(&mut f, 0, CTL_XRGB_ON, 120, (1079 << 16) | 1919, 0x5000);
    // 1920x1080@60 CVT-RB-ish: htotal 2200 hactive 1920 hsync at the
    // end of active; vtotal 1125 vactive 1080.  Every field is the
    // desired value minus one (Kaby Vol 12 p.67).
    f.preset(regs::TRANS_A + regs::TRANS_HTOTAL, (2199 << 16) | 0);
    f.preset(regs::TRANS_A + regs::TRANS_HBLANK, (2199 << 16) | 1919);
    f.preset(regs::TRANS_A + regs::TRANS_HSYNC, (1919 << 16) | 1919);
    f.preset(regs::TRANS_A + regs::TRANS_VTOTAL, (1124 << 16) | 0);
    f.preset(regs::TRANS_A + regs::TRANS_VBLANK, (1124 << 16) | 1079);
    f.preset(regs::TRANS_A + regs::TRANS_VSYNC, (1124 << 16) | 1079);
    let sc = handover::read(&mut f).unwrap();
    assert_eq!(sc.mode.htotal, 2200);
    assert_eq!(sc.mode.hactive, 1920);
    assert_eq!(sc.mode.hsync_end, 1919);
    assert_eq!(sc.mode.vtotal, 1125);
    assert_eq!(sc.mode.vactive, 1080);
    // Dot clock not decoded => no refresh claim, and nothing in the
    // GOP window lets us invent one (Kaby Vol 12 p.131: the transcoder
    // clock is a DDI PLL output / 5, not the CD clock).
    assert_eq!(sc.mode.dot_clock_hz, None);
    assert_eq!(sc.mode.refresh_hz(), None);
}

#[test]
fn cdclk_decoder_matches_the_broxton_table() {
    // Broxton Vol 2b p.151: U10.1 encodings for the defined CD
    // frequencies; decode = (field + 2) * 0.5 MHz.
    for (field, hz) in [
        (0b00_1000_1111_0u32, 144_000_000u64),
        (0b01_0001_1111_0, 288_000_000),
        (0b01_0111_1111_0, 384_000_000),
        (0b10_0011_1111_0, 576_000_000),
        (0b10_0110_1111_0, 624_000_000),
        (0b01_0101_0000_1, 337_500_000),
    ] {
        let mut f = Fake::new();
        f.preset(regs::CDCLK_CTL, field);
        assert_eq!(handover::cdclk_hz(&mut f), Some(hz), "field {field:#b}");
    }
    // A blanked or all-ones field is not a clock.
    let mut f = Fake::new();
    f.preset(regs::CDCLK_CTL, 0);
    assert_eq!(handover::cdclk_hz(&mut f), None);
    let mut f = Fake::new();
    f.preset(regs::CDCLK_CTL, 0x7FF);
    assert_eq!(handover::cdclk_hz(&mut f), None);
}

// ---- 5. interrupt golden words ---------------------------------------------

#[test]
fn enable_sequence_is_mask_then_enable_then_master() {
    let mut f = Fake::new();
    let irqs = interrupts::Interrupts { pipe: 0 };
    irqs.enable(&mut f, regs::DE_VBLANK | regs::DE_FLIP1);
    let w = f.writes();
    // Pipe A block: 44404h IMR, 4440Ch IER (Broxton Vol 2b p.159-160).
    assert_eq!(w[0], (0x44404, 0xFFFF_FFFF)); // masked while we rewire
    assert_eq!(w[1], (0x44404, !(regs::DE_VBLANK | regs::DE_FLIP1))); // 0xFFFFFFF6
    assert_eq!(w[2], (0x4440C, regs::DE_VBLANK | regs::DE_FLIP1)); // 0x9
    // Master: clear stale IIR, mask, unmask our category, then the
    // global enable (Kaby Vol 12 p.141-142).
    assert_eq!(w[3], (0x44208, regs::DE_PIPE_A_PENDING));
    assert_eq!(w[4], (0x44204, !regs::DE_PIPE_A_PENDING));
    assert_eq!(w[5], (0x4420C, regs::DE_PIPE_A_PENDING));
    assert_eq!(*w.last().unwrap(), (0x44200, regs::MASTER_ENABLE));
    assert_eq!(w.len(), 7);
}

// ---- 6. ack order -----------------------------------------------------------

#[test]
fn service_disables_reads_clears_then_reenables() {
    let mut f = Fake::new();
    // Master says pipe A pending and the IIR holds vblank + plane 1
    // flip done.
    f.master(true, regs::DE_PIPE_A_PENDING);
    f.preset(0x44408, regs::DE_VBLANK | regs::DE_FLIP1);
    f.log.clear();
    let mut port = None;
    let ev = interrupts::service(&mut f, &mut port).expect("pipe events");
    assert!(ev.vblank);
    assert_eq!(ev.flip_done, 1); // plane 1
    assert_eq!(ev.pipe, 0);
    let ops = f.ops();
    // Step 1: master disabled first (Kaby Vol 12 p.142).
    assert_eq!(ops[0], (Op::W, 0x44200, 0));
    // Find which category (read MASTER), then read the IIR…
    let idx = ops
        .iter()
        .position(|(o, a, _)| *o == Op::R && *a == 0x44408)
        .unwrap();
    let clr = ops
        .iter()
        .position(|(o, a, v)| {
            *o == Op::W && *a == 0x44408 && *v == regs::DE_VBLANK | regs::DE_FLIP1
        })
        .expect("IIR cleared with ones back");
    assert!(idx < clr, "IIR read must precede its clear");
    // Last write re-enables the master.
    assert_eq!(*ops.last().unwrap(), (Op::W, 0x44200, regs::MASTER_ENABLE));
}

// ---- 7. cursor ----------------------------------------------------------------

#[test]
fn cursor_arm_writes_ctl_pos_base_exactly_and_arms_with_base() {
    let mut f = Fake::new();
    let mut cur = Cursor::new(0, false, 0, 0, 0);
    f.log.clear();
    cur.arm(&mut f, 0x00F0_0000, 100, 50);
    let w = f.writes();
    assert_eq!(w.len(), 3, "arm is CTL, POS, BASE — nothing else: {w:?}");
    assert_eq!(
        w[0],
        (0x70080, regs::CURSOR_ENABLE | regs::CURSOR_MODE_ARGB64)
    );
    assert_eq!(w[1], (0x70088, regs::cur_pos(100, 50)));
    // The arming write is last (Broxton Vol 7 p.69).
    assert_eq!(w[2], (0x70084, 0x00F0_0000));
}

#[test]
fn cursor_move_is_two_writes_and_hide_is_one() {
    let mut f = Fake::new();
    let mut cur = Cursor::new(0, true, 0, 0, 0x00F0_0000);
    f.log.clear();
    cur.move_to(&mut f, -4, 777);
    let w = f.writes();
    assert_eq!(w.len(), 2, "position + arming base write: {w:?}");
    assert_eq!(w[0], (0x70088, regs::cur_pos(-4, 777)));
    // Sign-magnitude: x = -4 reads as bit 15 set, magnitude 4.
    assert_eq!(w[0].1, (1 << 15) | 4 | (777 << 16));
    assert_eq!(w[1], (0x70084, 0x00F0_0000));
    f.log.clear();
    cur.hide(&mut f);
    assert_eq!(f.writes(), alloc::vec![(0x70080u32, 0u32)]);
    // Already hidden: no bus traffic at all.
    f.log.clear();
    cur.hide(&mut f);
    assert!(f.writes().is_empty());
}

// ---- 8. GGTT alias writes ----------------------------------------------------

#[test]
fn ggtt_map_writes_present_ptes_through_the_alias_then_reads_back() {
    let mut f = Fake::new();
    let mut g = Ggtt::new();
    f.log.clear();
    // GGTT 0x5000 -> phys 0x1_2345_6000, two pages.
    g.map(&mut f, 0x5000, 0x1_2345_6000, 2).unwrap();
    let ops = f.ops();
    // Entry 5 sits at offset 5*8 = 0x28 inside the 8 MB alias that
    // starts at BAR0 + 8 MB = 0x0080_0000 (Broxton Vol 2b p.457:
    // 2 MB MMIO + 6 MB reserved + 8 MB GGTT inside the 16 MB bar).
    assert_eq!(ops[0], (Op::W, 0x0080_0028, 0x2345_6001));
    assert_eq!(ops[1], (Op::W, 0x0080_002C, 0x0000_0001));
    assert_eq!(ops[2], (Op::R, 0x0080_0028, 0x2345_6001)); // read-back
    assert_eq!(ops[3], (Op::R, 0x0080_002C, 0x0000_0001));
    // Second page continues contiguously.
    assert_eq!(ops[4], (Op::W, 0x0080_0030, 0x2345_7001));
    assert_eq!(ops[5], (Op::W, 0x0080_0034, 0x0000_0001));
    assert_eq!(g.last_mapped(), Some((0x5000, 0x1_2345_6000)));
    // Unmap clears and verifies.
    f.log.clear();
    g.unmap(&mut f, 0x5000, 2).unwrap();
    assert_eq!(f.ops()[0], (Op::W, 0x0080_0028, 0));
    assert_eq!(f.ops()[2], (Op::R, 0x0080_0028, 0));
}

#[test]
fn ggtt_rejects_bad_align_and_the_null_range() {
    let mut f = Fake::new();
    let mut g = Ggtt::new();
    use crate::igd::ggtt::MapError;
    assert_eq!(
        g.map(&mut f, 0x4FFF, 0x1000, 1),
        Err(MapError::NotPageAligned)
    );
    assert_eq!(
        g.map(&mut f, 0x4000, 0x1001, 1),
        Err(MapError::NotPageAligned)
    );
    // Broxton Vol 4 p.2 reserves 0x170000-0x17FFFF as the null range.
    assert_eq!(
        g.map(&mut f, 0x17_0000, 0x1000, 1),
        Err(MapError::NullRange)
    );
    assert_eq!(
        g.map(&mut f, 0x16_F000, 0x1000, 4),
        Err(MapError::NullRange)
    );
    assert_eq!(
        g.map(&mut f, 0x0000_0000, 0x1000, (1 << 20) + 1),
        Err(MapError::PastEnd)
    );
    assert!(f.writes().is_empty());
}

// ---- 9. plane_ctl golden -----------------------------------------------------

#[test]
fn plane_ctl_golden_for_xrgb8888_is_84000000() {
    // enable | format 0100b<<24 | linear | alpha off | key off
    // (Kaby Vol 2c Pt2 p.560-566).
    assert_eq!(
        regs::plane_ctl(regs::PLANE_FMT_RGBX8888, 0, 0, true),
        0x8400_0000
    );
    // Red-first order sets bit 20 (Kaby Pt2 p.565).
    assert_eq!(
        regs::plane_ctl(regs::PLANE_FMT_RGBX8888, 1, 0, true),
        0x8410_0000
    );
    // 5:6:5 is 1110b in the same field.
    assert_eq!(
        regs::plane_ctl(regs::PLANE_FMT_RGB565, 0, 0, true),
        0x8E00_0000
    );
}

// ---- 10. Vol 7 p.68 safe watermarks decode -------------------------------------

#[test]
fn safe_pre_os_watermark_decodes_as_2_lines_160_blocks() {
    // The literal from Broxton Vol 7 p.68.
    let v: u32 = 0x8000_80A0;
    assert!(regs::wm_enabled(v));
    assert_eq!(regs::wm_lines(v), 2);
    assert_eq!(regs::wm_blocks(v), 160);
    // And the encoder round-trips it.
    assert_eq!(regs::wm(2, 160, true), v);
    // Handover carries the word through untouched.
    let mut f = Fake::new();
    up_pipe(&mut f, 0);
    plane1(&mut f, 0, CTL_XRGB_ON, 120, (1079 << 16) | 1919, 0x5000);
    f.preset(regs::plane_base(0, 1) + regs::PLANE_WM0, v);
    f.preset(
        regs::plane_base(0, 1) + regs::PLANE_BUF_CFG,
        regs::SAFE_BUF_CFG_A,
    );
    let sc = handover::read(&mut f).unwrap();
    assert!(regs::wm_enabled(sc.plane.wm0));
    assert_eq!(regs::wm_blocks(sc.plane.wm0), 160);
    assert_eq!(sc.plane.buf_cfg, regs::SAFE_BUF_CFG_A);
}

// ---- extra: fixed pipe table sizes ---------------------------------------------

#[test]
fn plane_z_order_and_counts_match_broxton() {
    // Four planes on A/B, three on C (Broxton Vol 7 p.13); plane 1
    // is the bottom of the stack, so it is the desktop.
    assert_eq!(regs::plane_base(0, 1), 0x70180);
    assert_eq!(regs::plane_base(0, 4), 0x70480);
    assert_eq!(regs::plane_base(1, 1), 0x71180);
    assert_eq!(regs::plane_base(2, 3), 0x72380);
}

// ---- 11. aperture geometry (the off-by-scale slip the review caught) --------

#[test]
fn aperture_plus_pt_table_fills_exactly_the_16mb_bar() {
    // 2 MB MMIO + 6 MB reserved + 8 MB GGTT = the 16 MB BAR0
    // (Broxton Vol 2b p.457, Vol 4 p.1).
    assert_eq!(
        regs::GGTT_APERTURE_OFF as usize + regs::GGTT_PTE_COUNT * 8,
        16 << 20
    );
    assert_eq!(regs::GGTT_APERTURE_OFF, 0x0080_0000);
    // First PTE lands at the aperture start, not one zero short.
    assert_eq!(Ggtt::pte_off(0), 0x0080_0000);
    // And the last at BAR end - 8.
    assert_eq!(Ggtt::pte_off(regs::GGTT_PTE_COUNT - 1), (16 << 20) - 8);
}

#[test]
fn ggtt_pte_golden_word() {
    // Kaby Vol 5 p.75: (HAW-1):12 address, bit 0 present, 11:1
    // ignored.  phys 0x1_2345_6000 -> 0x1_2345_6001.
    assert_eq!(regs::ggtt_pte(0x1_2345_6000), 0x1_2345_6001);
    assert_eq!(regs::ggtt_pte(0), 1);
    // A 512 GB+ address is above the client HAW and must not leak.
    assert_eq!(regs::ggtt_pte(0x80_0000_0000), 1);
}

// ---- 12. the Phase-0 probe ----------------------------------------------
//
// A synthetic firmware-up snapshot: pipe A running 1080p off DDI B
// (HDMI), plane 1 XRGB8888 as primary, cursor armed, everything
// else off.  probe() must print it, and `parse_dump` must turn the
// print back into exactly the register fixture it came from.

use crate::igd::probe;

/// Fill `f` with the snapshot; returns nothing.  Addresses are the
/// real pipe/transcoder split, not an abstraction — the probe reads
/// 0x60000-block timings and a 0x70000-block TRANS_CONF.
fn snapshot_1080p(f: &mut Fake) {
    f.preset(regs::DFSM, 1 << 23); // 384 MHz cap, everything on
    f.preset(regs::SFUSE_STRAP, 0b101_00000 | 0b010);
    f.preset(
        regs::CDCLK_CTL,
        (0b01 << 22) | ((384_000_000 / 500_000) - 2),
    );
    f.preset(regs::DE_PLL_CTL, (5 << 18) | (0b10 << 16) | (0b01 << 14));
    f.preset(regs::DE_PLL_ENABLE, 1);
    f.preset(regs::DBUF_CTL, (1 << 31) | (1 << 30));
    f.preset(regs::DC_STATE_EN, 0);
    f.preset(regs::MBDSM, 0xC_0000 | (1 << 2));
    f.preset(regs::MBGSM, 0);
    f.preset(regs::PORT_CL1CM_DW0_A, (0b1 << 20) | 0b111);
    f.preset(regs::PORT_CL1CM_DW0_BC, (0b11 << 20) | 0b111);
    // pipe A: up, 1080p60, HDMI via DDI select, x4
    up_pipe(f, 0);
    f.preset(regs::TRANS_A + regs::TRANS_HTOTAL, regs::timing(2199, 0));
    f.preset(regs::TRANS_A + regs::TRANS_HBLANK, regs::timing(2199, 1919));
    f.preset(regs::TRANS_A + regs::TRANS_HSYNC, regs::timing(2039, 1919));
    f.preset(regs::TRANS_A + regs::TRANS_VTOTAL, regs::timing(1124, 0));
    f.preset(regs::TRANS_A + regs::TRANS_VBLANK, regs::timing(1124, 1079));
    f.preset(regs::TRANS_A + regs::TRANS_VSYNC, regs::timing(1124, 1119));
    f.preset(
        regs::TRANS_A + regs::TRANS_DDI_FUNC_CTL,
        regs::TRANSDDI_ENABLE
            | (0b001 << regs::TRANSDDI_DDI_SHIFT)
            | (0b111 << regs::TRANSDDI_MODE_SHIFT)
            | (0b011 << regs::TRANSDDI_BPC_SHIFT)
            | (0b010 << regs::TRANSDDI_WIDTH_SHIFT),
    );
    f.preset(regs::ddi_buf_ctl(0), regs::DDI_BUF_ENABLE);
    // plane 1 up, plane 2-4 off
    f.preset(
        regs::plane_base(0, 1),
        regs::plane_ctl(regs::PLANE_FMT_RGBX8888, 0, 0, true),
    );
    f.preset(
        regs::plane_base(0, 1) + regs::PLANE_STRIDE_REG,
        regs::plane_stride(120),
    );
    f.preset(
        regs::plane_base(0, 1) + regs::PLANE_SIZE_REG,
        regs::plane_size(1920, 1080),
    );
    f.preset(regs::plane_base(0, 1) + regs::PLANE_SURF_REG, 0x0A00_0000);
    f.preset(
        regs::plane_base(0, 1) + regs::PLANE_SURFLIVE_REG,
        0x0A00_0000,
    );
    f.preset(
        regs::plane_base(0, 1) + regs::PLANE_WM0,
        regs::SAFE_PLANE_WM0,
    );
    f.preset(
        regs::plane_base(0, 1) + regs::PLANE_BUF_CFG,
        regs::SAFE_BUF_CFG_A,
    );
    // cursor armed 64x64 at (960, 540)
    f.preset(
        regs::pipe_base(0) + regs::CUR_CTL,
        regs::CURSOR_ENABLE | regs::CURSOR_MODE_ARGB64,
    );
    f.preset(regs::pipe_base(0) + regs::CUR_BASE, 0x0B00_1000);
    f.preset(regs::pipe_base(0) + regs::CUR_POS, regs::cur_pos(960, 540));
    f.preset(regs::pipe_base(0) + regs::CURSURFLIVE, 0x0B00_1000);
    // interrupts: firmware left vblank unmasked on pipe A
    f.preset(regs::de_pipe_int(0) + regs::DE_INT_IMR, !regs::DE_VBLANK);
    f.preset(regs::de_pipe_int(0) + regs::DE_INT_IER, regs::DE_VBLANK);
    f.preset(regs::MASTER_INT_IER, regs::DE_PIPE_A_PENDING);
    f.preset(regs::MASTER_INT_CTL, regs::MASTER_ENABLE);
}

/// Point plane 1 (pipe A) at a given graphics address: the value the plane
/// holds, an offset from the GMADR base or a GGTT index — not a physical
/// address.  Used by the address-model summary tests.
fn plane1_at(f: &mut Fake, ggtt: u32) {
    f.preset(regs::plane_base(0, 1) + regs::PLANE_SURF_REG, ggtt);
    f.preset(regs::plane_base(0, 1) + regs::PLANE_SURFLIVE_REG, ggtt);
}

/// Install one 8-byte GGTT PTE in the aperture alias (BAR0 + 8 MB + 8*page)
/// mapping `phys`.  Both words are set, so a target above 4 GB keeps its high
/// bits; `read64` reassembles them.
fn set_ggtt(f: &mut Fake, page: u32, phys: u64) {
    let pte = regs::ggtt_pte(phys);
    let off = regs::GGTT_APERTURE_OFF + page * 8;
    f.preset(off, pte as u32);
    f.preset(off + 4, (pte >> 32) as u32);
}

#[test]
fn probe_prints_the_snapshot_one_line_per_register_and_never_writes() {
    let mut f = Fake::new();
    snapshot_1080p(&mut f);
    let mut text = alloc::string::String::new();
    probe::probe(&mut f, &mut text).expect("fmt to an in-memory sink cannot fail");
    // Read-only: every fake operation is a read.
    assert!(
        f.ops().iter().all(|(op, _, _)| *op == Op::R),
        "probe must never write"
    );
    let lines: Vec<&str> = text.lines().collect();
    // The fixture and the decodes agree.
    assert!(
        lines
            .iter()
            .any(|l| *l == "TRANS_CONF_A 70008 C0000000 req=true running=true")
    );
    assert!(
        lines
            .iter()
            .any(|l| *l == "TRANS_HTOTAL_A 60000 08970000 hi=2199 lo=0")
    );
    assert!(
        lines.iter().any(
            |l| *l == "PLANE_CTL_1_A 70180 84000000 enable=true fmt=100 tiled=0 alpha_en=false"
        )
    );
    assert!(
        lines
            .iter()
            .any(|l| *l == "PLANE_WM_1_A_0 70240 800080A0 en=true lines=2 blocks=160")
    );
    assert!(
        lines
            .iter()
            .any(|l| *l == "PLANE_SURFLIVE_1_A 701BC 0A000000 ggtt=0A000000")
    );
    assert!(
        lines
            .iter()
            .any(|l| *l == "CUR_POS_A 70088 021C03C0 x=960 y=540")
    );
    assert!(
        lines
            .iter()
            .any(|l| *l == "CUR_CTL_A 70080 80000027 enable=true mode=100111")
    );
    assert!(
        lines
            .iter()
            .any(|l| *l == "CDCLK_CTL 46000 004002FE cdclk=384000000Hz cd2x_div=1 cd2x_pipe=0")
    );
    assert!(
        lines
            .iter()
            .any(|l| l.starts_with("DFSM 51000 00800000") && l.contains("cdclk_limit=1"))
    );
    assert!(lines.iter().any(|l| l.starts_with("DE_PIPE_IMR_A 44404")));
    assert!(lines.iter().any(|l| l.starts_with("DE_PORT_IIR 44448")));
    assert!(lines.iter().any(|l| l.starts_with("MASTER_INT_CTL 44200")));
    // B and C transcoders idle, still dumped.
    assert!(
        lines
            .iter()
            .any(|l| *l == "TRANS_CONF_C 72008 00000000 req=false running=false")
    );
}

#[test]
fn probe_dump_replays_through_parse_dump_bit_exactly() {
    let mut f = Fake::new();
    snapshot_1080p(&mut f);
    let mut text = alloc::string::String::new();
    probe::probe(&mut f, &mut text).unwrap();
    let pairs = probe::parse_dump(&text);
    // Every emitted line is one (offset, value) pair: strict parse,
    // no skips, so a format slip would show here first.
    assert_eq!(pairs.len(), text.lines().count());
    let mut replay = Fake::new();
    for (off, val) in pairs {
        replay.preset(off, val);
    }
    let mut text2 = alloc::string::String::new();
    probe::probe(&mut replay, &mut text2).unwrap();
    assert_eq!(text, text2);
    // And the replayed fixture feeds the real handover path: a flip
    // against it finds the 1080p scanout at the snapshot surface.
    let so = handover::read(&mut replay).expect("snapshot adopts");
    assert_eq!((so.pipe, so.mode.hactive, so.mode.vactive), (0, 1920, 1080));
    assert_eq!(so.plane.live_ggtt, 0x0A00_0000);
}

#[test]
fn parse_dump_skips_garbage_lines() {
    let text = "TRANS_CONF_A 70008 C0000000 req=true running=true\n\
                not a dump line\n\
                FOO 12345 ZZZZZZZZ bad\n\
                DFSM 51000 00800080 pipeA=true\n";
    assert_eq!(
        probe::parse_dump(text),
        vec![(0x70008, 0xC000_0000), (0x51000, 0x0080_0080)]
    );
}

// ---- 13. the BCS fake: encoders, ring, and a byte-exact engine ----------------

use crate::igd::{blt, ring};

/// Flat GGTT the fake engine dereferences: byte-identity mapping,
/// surfaces and the ring are slices of it.
const GMEM: usize = 0x1_0000;
struct FakeBcs {
    gmem: Vec<u8>,
    log: Vec<(u32, u32)>, // MMIO writes
    user_irq: u32,        // MI_USER_INTERRUPT count
}

impl FakeBcs {
    fn new() -> Self {
        Self {
            gmem: vec![0u8; GMEM],
            log: Vec::new(),
            user_irq: 0,
        }
    }
    fn rdw(&self, a: usize) -> u32 {
        u32::from_le_bytes([
            self.gmem[a],
            self.gmem[a + 1],
            self.gmem[a + 2],
            self.gmem[a + 3],
        ])
    }
    fn wdw(&mut self, a: usize, v: u32) {
        self.gmem[a..a + 4].copy_from_slice(&v.to_le_bytes());
    }
    fn rqw(&self, a: usize) -> u64 {
        u64::from_le_bytes(self.gmem[a..a + 8].try_into().unwrap())
    }
    fn wqw(&mut self, a: usize, v: u64) {
        self.gmem[a..a + 8].copy_from_slice(&v.to_le_bytes());
    }

    /// Execute ring bytes [head, tail) from `ring_mem`, stopping at
    /// MI_BATCH_BUFFER_END or empty.  Dispatch decodes the *same*
    /// bit positions the encoders set — golden tests pin the words,
    /// this checks the semantics agree with the PRM text.
    fn run(&mut self, ring_mem: &[u8], head: &mut u32, tail: u32) {
        let size = ring_mem.len() as u32;
        let rd = |off: u32, i: usize| -> u32 {
            let a = ((off + i as u32 * 4) % size) as usize;
            u32::from_le_bytes([
                ring_mem[a],
                ring_mem[a + 1],
                ring_mem[a + 2],
                ring_mem[a + 3],
            ])
        };
        let mut guard = 0;
        while *head != tail {
            guard += 1;
            assert!(guard < 100_000, "fake engine spun: malformed ring");
            let dw0 = rd(*head, 0);
            let client = dw0 >> 29;
            match client {
                0 => {
                    let op = (dw0 >> 23) & 0x3F;
                    match op {
                        0x00 => *head = (head_of(dw0, *head, 1, size)), // MI_NOOP
                        0x02 => {
                            self.user_irq += 1;
                            *head = head_of(dw0, *head, 1, size);
                        }
                        0x0A => {
                            // END: in ring-buffer mode the parse
                            // boundary is the tail we were given,
                            // not END; consume and keep going.
                            *head = head_of(dw0, *head, 1, size);
                        }
                        0x26 => {
                            // MI_FLUSH_DW
                            let n = (dw0 & 0x3F) as usize + 2;
                            let post = (dw0 >> 14) & 3;
                            if post == 1 {
                                let addr = ((rd(*head, 1) & !7u32) as u64)
                                    | (((rd(*head, 2) & 0xFFFF) as u64) << 32);
                                let v = (rd(*head, 3) as u64) | ((rd(*head, 4) as u64) << 32);
                                assert_eq!(addr % 8, 0);
                                self.wqw(addr as usize, v);
                            }
                            *head = head_of(dw0, *head, n as u32, size);
                        }
                        _ => panic!("fake engine: MI op {:02X} unhandled", op),
                    }
                }
                2 => {
                    let opcode = (dw0 >> 22) & 0x7F;
                    match opcode {
                        blt::XY_COLOR_BLT => {
                            let (x1, y1, x2, y2) = blt::rect(rd(*head, 2), rd(*head, 3));
                            let addr = (rd(*head, 4) as u64) | ((rd(*head, 5) as u64) << 32);
                            let pitch_dw = rd(*head, 1) & 0xFFFF;
                            let color = rd(*head, 6);
                            for y in y1..y2 {
                                for x in x1..x2 {
                                    let off = addr as usize
                                        + (y as usize * pitch_dw as usize + x as usize) * 4;
                                    self.wdw(off, color);
                                }
                            }
                            *head = head_of(dw0, *head, (dw0 & 0xFF) + 2, size);
                        }
                        blt::XY_FAST_COPY_BLT => {
                            let (dx1, dy1, dx2, dy2) = blt::rect(rd(*head, 2), rd(*head, 3));
                            let (dx1, dy1, dx2, dy2) =
                                (dx1 as u32, dy1 as u32, dx2 as u32, dy2 as u32);
                            let dst = (rd(*head, 4) as u64) | ((rd(*head, 5) as u64) << 32);
                            let src_pitch = rd(*head, 7) & 0x7FFF;
                            let src = (rd(*head, 8) as u64) | ((rd(*head, 9) as u64) << 32);
                            let dst_pitch = rd(*head, 1) & 0x7FFF;
                            let sx = (rd(*head, 6) & 0xFFFF) as u32;
                            let sy = (rd(*head, 6) >> 16) as u32;
                            for row in 0..(dy2 - dy1) {
                                for col in 0..(dx2 - dx1) {
                                    let s = src as usize
                                        + (sy + row) as usize * src_pitch as usize
                                        + (sx + col) as usize * 4;
                                    let d = dst as usize
                                        + (dy1 + row) as usize * dst_pitch as usize
                                        + (dx1 + col) as usize * 4;
                                    let v = self.rdw(s);
                                    self.wdw(d, v);
                                }
                            }
                            *head = head_of(dw0, *head, (dw0 & 0xFF) + 2, size);
                        }
                        blt::XY_SRC_COPY_BLT => {
                            let (a, b) = (rd(*head, 2), rd(*head, 3));
                            let (dx1, dy1, dx2, dy2) = (
                                (a & 0xFFFF) as u32,
                                (a >> 16) as u32,
                                (b & 0xFFFF) as u32,
                                (b >> 16) as u32,
                            );
                            let dst = (rd(*head, 4) as u64) | ((rd(*head, 5) as u64) << 32);
                            let c = rd(*head, 6);
                            let (sx, sy) = ((c & 0xFFFF) as u32, (c >> 16) as u32);
                            let src_pitch = (rd(*head, 7) & 0xFFFF) * 4;
                            let dst_pitch = (rd(*head, 1) & 0xFFFF) * 4;
                            let src = (rd(*head, 8) as u64) | ((rd(*head, 9) as u64) << 32);
                            // Walk direction per Kaby Vol 2a p.1324:
                            // same base and src X1 < dst X1 => X-backwards;
                            // same base and src Y1 < dst Y1 => rows backwards.
                            let xb = src == dst && sx < dx1;
                            let yb = src == dst && sy < dy1;
                            let rows: Box<dyn Iterator<Item = u32>> = if yb {
                                Box::new((dy1..dy2).rev())
                            } else {
                                Box::new(dy1..dy2)
                            };
                            for row in rows {
                                let cols: Box<dyn Iterator<Item = u32>> = if xb {
                                    Box::new((dx1..dx2).rev())
                                } else {
                                    Box::new(dx1..dx2)
                                };
                                for col in cols {
                                    let s = src as usize
                                        + ((sy + row - dy1) as usize * src_pitch as usize)
                                        + ((sx + col - dx1) as usize * 4);
                                    let d = dst as usize
                                        + (row as usize * dst_pitch as usize)
                                        + (col as usize * 4);
                                    let v = self.rdw(s);
                                    self.wdw(d, v);
                                }
                            }
                            *head = head_of(dw0, *head, (dw0 & 0xFF) + 2, size);
                        }
                        _ => panic!("fake engine: 2D opcode {:02X} unhandled", opcode),
                    }
                }
                _ => panic!("fake engine: client {:X}", client),
            }
        }
    }
}

const fn head_of(_dw0: u32, head: u32, n: u32, size: u32) -> u32 {
    (head + n * 4) % size
}

#[test]
fn color_fill_golden_words() {
    let c = blt::color_fill(0x2000, 1024, 0, 0, 2, 2, 0xDEAD_BEEF).unwrap();
    assert_eq!(
        c.0,
        [
            0x5430_0005, // client 2, op 50h at 28:22, mask 11b, len 05h
            0x03F0_0100, // no clip, 32bpp at 25:24, ROP F0, pitch 256 DW
            0x0000_0000,
            0x0002_0002,
            0x0000_2000,
            0,
            0xDEAD_BEEF,
        ]
    );
    assert_eq!(c.1, 7);
    assert!(blt::color_fill(0x2000, 1024, 0, 0, 0, 1, 0).is_none());
}

#[test]
fn fast_copy_golden_words_and_refusals() {
    let c = blt::fast_copy(0x4000, 1024, 4, 0, 0x2000, 1024, 4, 0, 2, 2).unwrap();
    assert_eq!(c.0[0], 0x5080_0008); // client 2, op 42h, linear, len 08h
    assert_eq!(c.0[1], 0x0300_0400); // depth 011b, dst pitch 1024 B
    assert_eq!(c.0[2], 0x0000_0004);
    assert_eq!(c.0[3], 0x0002_0006);
    assert_eq!(c.0[3] & 0xFFFF, 6); // x2 = dx+w
    assert_eq!(c.0[6], 0x0000_0004); // src Y1/X1
    assert_eq!(c.0[7], 1024); // src pitch bytes
    assert_eq!(c.0[8], 0x2000);
    // Same-surface overlap: refused (the p.1272 rule).
    assert!(blt::fast_copy(0x2000, 1024, 8, 0, 0x2000, 1024, 4, 0, 8, 2).is_none());
    // OWord start violated (x not multiple of 4 pixels).
    assert!(blt::fast_copy(0x4000, 1024, 5, 0, 0x2000, 1024, 4, 0, 2, 2).is_none());
    // Pitch below the rectangle width.
    assert!(blt::fast_copy(0x4000, 8, 4, 0, 0x2000, 1024, 4, 0, 2, 2).is_none());
    // Base not cache-line aligned.
    assert!(blt::fast_copy(0x4020, 1024, 4, 0, 0x2000, 1024, 4, 0, 2, 2).is_none());
}

#[test]
fn flush_dw_store_golden() {
    let (w, n) = blt::flush_dw_store(0x800, 0x1_0000_0001);
    assert_eq!(n, 5);
    assert_eq!(w[0], 0x1300_4203); // op 26h at 28:23, post-sync 1h, LLC, len 3
    assert_eq!(w[1], 0x0000_0804); // addr[31:3] | GGTT bit 2
    assert_eq!(w[2], 0);
    assert_eq!(w[3], 1);
    assert_eq!(w[4], 1);
}

#[test]
fn ring_init_sequence_is_disable_set_then_enable_last() {
    let mut f = Fake::new();
    let mut mem = vec![0u8; 4096];
    let r = ring::Ring::new(&mut mem, 0x8000);
    assert!(r.is_some());
    let mut ring = r.unwrap();
    ring.init_hw(&mut f);
    let ops = f.ops();
    // CTL=0 first (stale state invalidated), then START, HEAD,
    // TAIL, and CTL-with-enable last (Vol 2c p.769: tail before
    // enable; p.764: enable with head==tail is the clean state).
    let addrs: Vec<u32> = ops.iter().map(|(_, a, _)| *a).collect();
    assert_eq!(
        addrs,
        vec![
            ring::RING_CTL,
            ring::RING_START,
            ring::RING_HEAD,
            ring::RING_TAIL,
            ring::RING_CTL,
        ]
    );
    assert_eq!(ops[1].2, ring::start_field(0x8000)); // GGTT page frame
    assert_eq!(ops[4].2, ring::ctl_len(1) | ring::CTL_ENABLE);
    assert_eq!(ring::ctl_len(512), 0x1FF << 12); // max ring, U9-1
}

#[test]
fn ring_wrap_accounting_and_edge_crossing_push() {
    let mut mem = vec![0u8; 4096];
    let mut r = ring::Ring::new(&mut mem, 0x8000).unwrap();
    assert_eq!(r.size_dwords(), 1024);
    assert_eq!(r.space_dwords(), 1023); // one held back: full != empty
    // Pack to 1016 dwords: 127 pushes of (7 + pad) = 8 each.
    let cmd = blt::color_fill(0x2000, 1024, 0, 0, 1, 1, 7).unwrap();
    for _ in 0..127 {
        r.push_cmd(&cmd.0).unwrap();
    }
    assert_eq!(r.space_dwords(), 7);
    assert_eq!(r.tail(), 4064);
    // 8 dwords do not fit in the hole before the shadow head.
    assert_eq!(
        r.push_cmd(&cmd.0).err(),
        Some(ring::RingError::OutOfSpace {
            need_dwords: 8,
            free_dwords: 7
        })
    );
    // The engine drains to the tail; one sync and the ring is open
    // again — and the next command, a 10-dword fast copy (even, so
    // no pad), then *truly* straddles the wrap (4064 + 40 > 4096).
    let mut f = Fake::new();
    f.preset(ring::RING_HEAD, r.tail());
    r.sync_head(&mut f);
    let (cw, n) = blt::fast_copy(0x2000, 1024, 4, 0, 0x4000, 1024, 4, 0, 4, 2).unwrap();
    assert_eq!(n, 10);
    r.push_cmd(&cw).unwrap();
    for (i, dw) in cw.iter().enumerate() {
        let at = ((4064 + i as u32 * 4) % 4096) as usize;
        assert_eq!(
            u32::from_le_bytes(r.bytes()[at..at + 4].try_into().unwrap()),
            *dw,
            "dword {i}"
        );
    }
    assert_eq!(r.tail(), 8); // (4064 + 40) mod 4096
}

#[test]
fn fake_bcs_executes_fill_and_fast_copy_byte_exact() {
    let mut gpu = FakeBcs::new();
    let mut mem = vec![0u8; 4096];
    let mut r = ring::Ring::new(&mut mem, 0x8000).unwrap();
    // Source surface at 0x4000, pitch 1024 B, pixels (y<<8)|x.
    for y in 0..4u32 {
        for x in 0..4u32 {
            gpu.wdw(0x4000 + (y * 1024 + x * 4) as usize, (y << 8) | x);
        }
    }
    let c1 = blt::color_fill(0x2000, 1024, 0, 0, 4, 2, 0xAABBCCDD).unwrap();
    r.push_cmd(&c1.0).unwrap();
    let c2 = blt::fast_copy(0x2000, 1024, 8, 0, 0x4000, 1024, 0, 0, 4, 2).unwrap();
    r.push_cmd(&c2.0).unwrap();
    // Close with a fenced batch: reuse the fill as the last command
    // would re-run it, so instead push a plain flush + user + end.
    let (f, flen) = blt::flush_dw_store(0x800, 1);
    let flen = flen as usize;
    r.push_dwords_unchecked(&f[..flen]);
    r.push_dwords_unchecked(&[blt::MI_USER_INTERRUPT, blt::MI_BATCH_BUFFER_END]);
    let tail = r.tail();
    // The engine reads the ring *through the GGTT*: copy our bytes
    // into place first, proving Ring offsets and GGTT agree.
    gpu.gmem[0x8000..0x8000 + 4096].copy_from_slice(r.bytes());
    let mut head = 0u32;
    let ring_bytes = gpu.gmem[0x8000..0x8000 + 4096].to_vec();
    gpu.run(&ring_bytes, &mut head, tail);
    assert_eq!(head, tail, "engine stopped exactly at tail");
    // Fill block.
    for y in 0..2u32 {
        for x in 0..4u32 {
            assert_eq!(gpu.rdw(0x2000 + (y * 1024 + x * 4) as usize), 0xAABBCCDD);
        }
    }
    // Copied block.
    for y in 0..2u32 {
        for x in 0..4u32 {
            assert_eq!(
                gpu.rdw(0x2000 + (y * 1024 + (8 + x) * 4) as usize),
                (y << 8) | x
            );
        }
    }
    // Untouched gap between the two rectangles.
    assert_eq!(gpu.rdw(0x2000 + (0 * 1024 + 5 * 4) as usize), 0);
    // Fence + interrupt fired once each.
    assert_eq!(gpu.rqw(0x800), 1);
    assert_eq!(gpu.user_irq, 1);
}

#[test]
fn fake_bcs_src_copy_overlap_moves_like_memmove() {
    // Scroll by one line: surface 0x2000, 8 px lines, copy the
    // 6-line block at (0,0) down to (0,2) — source and destination
    // overlap and src Y1 < dst Y1, the backwards-rows case of
    // Kaby Vol 2a p.1324.
    let mut gpu = FakeBcs::new();
    for row in 0..6u32 {
        for col in 0..8u32 {
            gpu.wdw(0x2000 + (row * 64 + col * 4) as usize, row * 10 + col);
        }
    }
    let cmd = blt::src_copy(0x2000, 64, 0, 2, 0x2000, 64, 0, 0, 8, 6).unwrap();
    let mut mem = vec![0u8; 4096];
    let mut r = ring::Ring::new(&mut mem, 0).unwrap();
    r.push_cmd(&cmd.0).unwrap();
    let ring_bytes = r.bytes().to_vec();
    let mut head = 0u32;
    gpu.run(&ring_bytes, &mut head, r.tail());
    // Destination rows 2..8 hold source rows 0..6 — and crucially,
    // row 2 was written *before* row 0 got clobbered (backwards
    // walk), so the move behaves like memmove, not memcpy.
    for row in 0..6u32 {
        for col in 0..8u32 {
            assert_eq!(
                gpu.rdw(0x2000 + ((row + 2) * 64 + col * 4) as usize),
                row * 10 + col,
                "dst row {} col {}",
                row + 2,
                col
            );
        }
    }
}

#[test]
fn fences_advance_monotonically_across_batches() {
    // Three fenced batches on one ring; a byte-exact engine must
    // leave 1, 2, 3 in order (the store happens *after* the flush,
    // so an out-of-order fence would fake a lost blit).
    let mut gpu = FakeBcs::new();
    let mut mem = vec![0u8; 4096];
    let mut r = ring::Ring::new(&mut mem, 0x8000).unwrap();
    let cmd = blt::color_fill(0x2000, 1024, 0, 0, 1, 1, 0x00FF_00FF).unwrap();
    for v in 1..=3u64 {
        r.submit_fence(&cmd.0, 0x808, v).unwrap();
    }
    let tail = r.tail();
    gpu.gmem[0x8000..0x8000 + 4096].copy_from_slice(&r.bytes().to_vec());
    let mut head = 0u32;
    let ring_bytes = gpu.gmem[0x8000..0x8000 + 4096].to_vec();
    gpu.run(&ring_bytes, &mut head, tail);
    assert_eq!(gpu.rqw(0x808), 3);
    assert_eq!(gpu.user_irq, 3);
}

#[test]
fn noop_padding_and_misaligned_ring_are_handled() {
    let mut gpu = FakeBcs::new();
    let mut mem = vec![0u8; 4096];
    // Ring::new rejects non-power-of-two and sub-page rings.
    assert!(ring::Ring::new(&mut vec![0u8; 4095], 0).is_none());
    assert!(ring::Ring::new(&mut vec![0u8; 6144], 0).is_none());
    let mut r = ring::Ring::new(&mut mem, 0).unwrap();
    // Pad with four NOOPs (an even run, so the next command still
    // starts on a QWord); engine skips them.
    r.push_dwords_unchecked(&[blt::MI_NOOP; 4]);
    let cmd = blt::color_fill(0x2000, 1024, 0, 0, 1, 1, 0x1122_3344).unwrap();
    r.push_cmd(&cmd.0).unwrap();
    let ring_bytes = r.bytes().to_vec();
    let mut head = 0u32;
    gpu.run(&ring_bytes, &mut head, r.tail());
    assert_eq!(gpu.rdw(0x2000), 0x11223344);
    assert_eq!(head, r.tail());
}

#[test]
fn commit_is_one_posted_write_and_knobs_match_prm_bitfields() {
    let mut f = Fake::new();
    let mut mem = vec![0u8; 8192]; // two pages
    let mut r = ring::Ring::new(&mut mem, 0x8000).unwrap();
    let cmd = blt::color_fill(0x2000, 1024, 0, 0, 1, 1, 9).unwrap();
    r.push_cmd(&cmd.0).unwrap();
    r.commit(&mut f);
    // Exactly one MMIO write per kick (ring.rs docs: the CPU cost
    // of a submission is this one dword).
    assert_eq!(f.ops().len(), 1);
    assert_eq!(f.ops()[0], (Op::W, ring::RING_TAIL, 32)); // 7 DW + NOOP pad = 8
    // Bitfields pinned to the tables: start = GGTT[31:12], tail =
    // offset[20:3], ctl length U9-1 in pages.
    assert_eq!(ring::start_field(0xDEAD_F000), 0xDEAD_F);
    assert_eq!(ring::offset_field(0x24), 0x20);
    assert_eq!(ring::offset_field(4096), 4096);
    assert_eq!(ring::ctl_len(2), 1 << 12);
}

// ---- the igd probe and plan -----------------------------------------------

use crate::igd::plan as plan_mod;
use crate::igd::probe as probe_mod;
use crate::igd::{PlanParams, Rec};

/// A device that reads 0xFFFFFFFF from every register: the classic dead or
/// powered-down MMIO window.  `probe` and `summary` must read it without a
/// fault and say so, never spin, never write.
struct Dead;

impl Regs for Dead {
    fn read(&mut self, _off: Reg) -> u32 {
        0xFFFF_FFFF
    }
    fn write(&mut self, _off: Reg, _val: u32) {}
}

#[test]
fn check_device_takes_only_a_gmk_display_and_rejects_the_rest() {
    // A GLK 605 display: the only thing we adopt.
    assert_eq!(
        probe_mod::check_device(0x8086, 0x3185, 0x03),
        probe_mod::DeviceCheck::Ok(0x3185)
    );
    assert_eq!(
        probe_mod::check_device(0x8086, 0x3184, 0x03),
        probe_mod::DeviceCheck::Ok(0x3184)
    );
    // Same vendor and class, a different family: must not be taken.
    assert_eq!(
        probe_mod::check_device(0x8086, 0x5912, 0x03), // Kaby Lake
        probe_mod::DeviceCheck::NotGeminiLake(0x5912)
    );
    // A different vendor, even with the right class and a GLK device id.
    assert_eq!(probe_mod::check_device(0x1234, 0x3185, 0x03), probe_mod::DeviceCheck::None);
    // A GLK device id that is not a display class.
    assert_eq!(probe_mod::check_device(0x8086, 0x3185, 0x06), probe_mod::DeviceCheck::None);
    // The helper agrees.
    assert!(probe_mod::is_gemini_lake(0x3184));
    assert!(probe_mod::is_gemini_lake(0x3185));
    assert!(!probe_mod::is_gemini_lake(0x5912));
}

/// The kernel framebuffer geometry the summary tests compare against, at the
/// same size the snapshot's plane 1 declares.
fn fb1080(addr: u64) -> crate::igd::FbGeom {
    crate::igd::FbGeom { addr, width: 1920, height: 1080, stride: 7680 }
}

#[test]
fn summary_inside_bar2_agrees_when_the_plane_holds_the_offset() {
    let mut f = Fake::new();
    snapshot_1080p(&mut f);
    // BAR2 at 0x80000000, 256 MB; the framebuffer is 1 MB in, so the graphics
    // address the plane should hold is the offset 0x00100000, and the plane
    // holds exactly that.  The picture's GGTT entries are present.
    let gmadr = crate::igd::Gmadr { base: 0x8000_0000, size: 0x1000_0000 };
    plane1_at(&mut f, 0x0010_0000);
    for page in 0x100..0x104 {
        set_ggtt(&mut f, page, 0x8010_0000 + (page - 0x100) as u64 * 4096);
    }
    let mut text = alloc::string::String::new();
    probe_mod::summary(&mut f, 0x3185, 0x04, Some(&fb1080(0x8010_0000)), Some(&gmadr), &mut text)
        .expect("fmt cannot fail");
    // Read-only: every fake operation is a read.
    assert!(f.ops().iter().all(|(op, _, _)| *op == Op::R), "summary must never write");
    let t = text.as_str();
    assert!(t.contains("8086:3185 rev 04"), "device line: {t}");
    assert!(t.contains("pipe A running"), "pipe line: {t}");
    assert!(t.contains("refresh: not known"), "refresh is not invented: {t}");
    assert!(
        t.contains("phys 80100000 = BAR2+00100000, the plane holds it"),
        "the offset agrees: {t}"
    );
    assert!(t.contains("size agrees: 1920x1080 stride 7680 B"), "size agrees: {t}");
    assert!(t.contains("present"), "the picture's ggtt entries are present: {t}");
}

#[test]
fn summary_inside_bar2_differs_when_the_plane_holds_another_offset() {
    let mut f = Fake::new();
    snapshot_1080p(&mut f);
    let gmadr = crate::igd::Gmadr { base: 0x8000_0000, size: 0x1000_0000 };
    // The framebuffer's offset is 0x00100000, but the plane holds 0x00101000.
    plane1_at(&mut f, 0x0010_1000);
    let mut text = alloc::string::String::new();
    probe_mod::summary(&mut f, 0x3185, 0x04, Some(&fb1080(0x8010_0000)), Some(&gmadr), &mut text)
        .expect("fmt cannot fail");
    let t = text.as_str();
    assert!(
        t.contains("addr differs: plane holds 00101000, phys 80100000 is offset 00100000 into BAR2"),
        "the mismatch is named with both values: {t}"
    );
}

#[test]
fn summary_outside_bar2_agrees_via_the_ggtt_translation() {
    let mut f = Fake::new();
    snapshot_1080p(&mut f);
    // The framebuffer is outside the window; the plane holds a GGTT index and
    // that entry maps to the framebuffer's physical address, so they agree.
    let gmadr = crate::igd::Gmadr { base: 0x8000_0000, size: 0x1000_0000 };
    let fb_phys = 0x9610_0000u64; // above the window end
    plane1_at(&mut f, 0x0010_0000); // a low GGTT index
    set_ggtt(&mut f, 0x100, fb_phys);
    let mut text = alloc::string::String::new();
    probe_mod::summary(&mut f, 0x3185, 0x04, Some(&fb1080(fb_phys)), Some(&gmadr), &mut text)
        .expect("fmt cannot fail");
    let t = text.as_str();
    assert!(
        t.contains("addr agrees: plane ggtt 00100000 maps (via ggtt) to phys 96100000"),
        "the translation is followed: {t}"
    );
}

#[test]
fn summary_outside_bar2_differs_when_the_translation_leads_elsewhere() {
    let mut f = Fake::new();
    snapshot_1080p(&mut f);
    let gmadr = crate::igd::Gmadr { base: 0x8000_0000, size: 0x1000_0000 };
    let fb_phys = 0x9610_0000u64;
    plane1_at(&mut f, 0x0010_0000);
    set_ggtt(&mut f, 0x100, 0x0020_0000); // the entry leads somewhere else
    let mut text = alloc::string::String::new();
    probe_mod::summary(&mut f, 0x3185, 0x04, Some(&fb1080(fb_phys)), Some(&gmadr), &mut text)
        .expect("fmt cannot fail");
    let t = text.as_str();
    assert!(
        t.contains("addr differs: plane ggtt 00100000 maps to 200000, kernel is 96100000 (outside BAR2)"),
        "the mismatch names both the translation target and the kernel address: {t}"
    );
}

#[test]
fn summary_bar2_above_4gb_keeps_the_full_address() {
    let mut f = Fake::new();
    snapshot_1080p(&mut f);
    // BAR2 above 4 GB: the framebuffer's physical address is 64-bit and must
    // not be cut to 32 bits anywhere on the way to the plane's 32-bit offset.
    let gmadr = crate::igd::Gmadr { base: 0x4000_0000_0000, size: 0x1000_0000 };
    plane1_at(&mut f, 0x0010_0000);
    set_ggtt(&mut f, 0x100, 0x4000_0010_0000);
    let mut text = alloc::string::String::new();
    probe_mod::summary(&mut f, 0x3185, 0x04, Some(&fb1080(0x4000_0010_0000)), Some(&gmadr), &mut text)
        .expect("fmt cannot fail");
    let t = text.as_str();
    assert!(t.contains("BAR2 400000000000"), "the 64-bit BAR2 base: {t}");
    assert!(t.contains("phys 400000100000 = BAR2+00100000"), "the 64-bit physical address: {t}");
}

#[test]
fn summary_with_no_pipe_says_nothing_to_report() {
    let mut f = Fake::new();
    let mut text = alloc::string::String::new();
    probe_mod::summary(&mut f, 0x3185, 0x04, None, None, &mut text).expect("fmt cannot fail");
    assert!(text.contains("no pipe running; nothing to report"), "{}", text);
}

#[test]
fn summary_no_picture_reports_nothing_to_compare() {
    let mut f = Fake::new();
    snapshot_1080p(&mut f);
    let mut text = alloc::string::String::new();
    probe_mod::summary(&mut f, 0x3185, 0x04, None, None, &mut text).expect("fmt cannot fail");
    assert!(
        text.contains("no framebuffer attached (nothing to compare against)"),
        "{}",
        text
    );
}

#[test]
fn summary_on_a_dead_device_reads_safely_and_refuses() {
    let mut d = Dead;
    let mut text = alloc::string::String::new();
    // Every register reads 0xFFFFFFFF; the DFSM dead check must trip first,
    // so the summary refuses instead of decoding garbage.  No fault.
    probe_mod::summary(&mut d, 0x3185, 0x04, None, None, &mut text).expect("no fault");
    assert!(text.contains("reads 0xFFFFFFFF"), "refusal line: {text}");
}

#[test]
fn summary_fits_one_screen() {
    // The most loaded case: a running pipe and a framebuffer inside the
    // window with a full picture to list.  It must stay within the 25-line
    // screen: at most 20 lines, each at most 100 characters.
    let mut f = Fake::new();
    snapshot_1080p(&mut f);
    let gmadr = crate::igd::Gmadr { base: 0x8000_0000, size: 0x1000_0000 };
    plane1_at(&mut f, 0x0010_0000);
    for page in (0x100..0x104).chain(0x8DD..0x8E1) {
        set_ggtt(&mut f, page, 0x8010_0000 + (page - 0x100) as u64 * 4096);
    }
    let mut text = alloc::string::String::new();
    probe_mod::summary(&mut f, 0x3185, 0x04, Some(&fb1080(0x8010_0000)), Some(&gmadr), &mut text)
        .expect("fmt cannot fail");
    let lines: Vec<&str> = text.lines().collect();
    assert!(lines.len() <= 20, "{} lines, want at most 20\n{text}", lines.len());
    for (i, line) in lines.iter().enumerate() {
        assert!(line.len() <= 100, "line {} is {} chars, want at most 100: {line}", i, line.len());
    }
}

#[test]
fn gmadr_offset_is_the_offset_and_refuses_outside_and_too_large() {
    use crate::igd::gmadr_offset;
    // BAR2 at 0x80000000, 256 MB: the offset is the physical minus the base.
    let g32 = crate::igd::Gmadr { base: 0x8000_0000, size: 0x1000_0000 };
    assert_eq!(gmadr_offset(&fb1080(0x8000_0000), &g32), Some(0x0000_0000));
    assert_eq!(gmadr_offset(&fb1080(0x8010_0000), &g32), Some(0x0010_0000), "1 MB into the window");
    assert_eq!(gmadr_offset(&fb1080(0x80FF_F000), &g32), Some(0x00FF_F000));
    // Just below the base and just past the end are outside.
    assert_eq!(gmadr_offset(&fb1080(0x7FFF_F000), &g32), None, "below the base");
    assert_eq!(gmadr_offset(&fb1080(0x9000_0000), &g32), None, "past the end");

    // BAR2 above 4 GB: the offset still fits 32 bits, and the full physical
    // address is kept 64-bit end to end.
    let g64 = crate::igd::Gmadr { base: 0x4000_0000_0000, size: 0x1000_0000 };
    assert_eq!(gmadr_offset(&fb1080(0x4000_0000_0000), &g64), Some(0x0000_0000));
    assert_eq!(gmadr_offset(&fb1080(0x4000_0010_0000), &g64), Some(0x0010_0000), "1 MB in, above 4 GB");
    assert_eq!(gmadr_offset(&fb1080(0x3FFF_F000), &g64), None, "below a 4-GB+ base");

    // A window large enough that the offset would not fit the plane's 32-bit
    // register is refused, even though the framebuffer is inside it.
    let gbig = crate::igd::Gmadr { base: 0x4000_0000_0000, size: 0x2_0000_0000 };
    assert_eq!(
        gmadr_offset(&fb1080(0x4000_0000_0000 + 0x1_0000_0000), &gbig),
        None,
        "an offset of 4 GB does not fit 32 bits"
    );
}

#[test]
fn probe_on_a_dead_device_does_not_fault_and_never_writes() {
    let mut d = Dead;
    let mut text = alloc::string::String::new();
    probe_mod::probe(&mut d, &mut text).expect("no fault on an all-ones window");
    // A dead device still yields the full dump: it decodes 0xFFFFFFFF fields
    // rather than aborting.
    assert!(!text.is_empty(), "the dump must still be produced");
    assert!(text.contains("TRANS_CONF_A 70008 FFFFFFFF"), "{}", text);
}

#[test]
fn plan_replays_the_writes_but_none_reach_the_device() {
    let mut f = Fake::new();
    snapshot_1080p(&mut f);
    // Plane 1 would flip to the kernel framebuffer at 0x0C00_0000, page
    // aligned; no cursor armed; the scanout's own interrupt events.
    let params = PlanParams {
        new_surf: 0x0C00_0000,
        cursor_base: 0,
        cursor_pos: (0, 0),
        events: None,
    };
    let mut text = alloc::string::String::new();
    // Scope `rec` so its mutable borrow of `f` ends before we read `f` back;
    // the recorded writes are pulled out first.
    let writes = {
        let mut rec = Rec::new(&mut f);
        plan_mod::plan(&mut rec, &params, &mut text).expect("fmt cannot fail");
        rec.writes.clone()
    };

    // Nothing reached the wrapped window: the fake's own write log is empty,
    // because the recording window intercepted every write.
    assert!(
        f.ops().iter().all(|(op, _, _)| *op == Op::R),
        "the dry run must not write through to the device"
    );
    assert!(f.writes().is_empty(), "no writes reach the device");

    // The recording window captured the writes the real run would make.
    assert!(!writes.is_empty(), "the plan must record the writes");
    let addrs: Vec<Reg> = writes.iter().map(|(a, _, _)| *a).collect();
    // Plane 1's SURF is flipped to the new address...
    assert!(
        addrs.contains(&(crate::igd::regs::plane_base(0, 1) + crate::igd::regs::PLANE_SURF_REG)),
        "PLANE_SURF is written"
    );
    // ...and the master interrupt enable is set (bit 31).
    assert!(
        addrs.contains(&crate::igd::regs::MASTER_INT_CTL),
        "master interrupt is enabled"
    );
    // The master enable value has bit 31 set (enable) and keeps the pending
    // status the fake models below it.
    let master = writes.iter().find(|(a, _, _)| *a == crate::igd::regs::MASTER_INT_CTL);
    assert!(master.map(|(_, _, v)| *v & crate::igd::regs::MASTER_ENABLE) != Some(0), "enable bit set");

    // The printed lines carry names, not bare offsets.
    assert!(text.contains("PLANE_SURF_1_A"), "named plane surf: {text}");
    assert!(text.contains("MASTER_INT_CTL"), "named master ctl: {text}");
}

#[test]
fn plan_with_no_running_pipe_says_nothing_to_adopt() {
    let mut f = Fake::new();
    let mut rec = Rec::new(&mut f);
    let params = PlanParams {
        new_surf: 0x0C00_0000,
        cursor_base: 0,
        cursor_pos: (0, 0),
        events: None,
    };
    let mut text = alloc::string::String::new();
    plan_mod::plan(&mut rec, &params, &mut text).expect("fmt cannot fail");
    assert!(text.contains("no pipe running; nothing to adopt"), "{}", text);
    assert!(rec.writes.is_empty(), "no writes when there is nothing to adopt");
}
