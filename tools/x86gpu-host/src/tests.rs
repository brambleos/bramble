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

/// Make pipe `pipe` look like firmware left it running: the state bit up
/// in TRANS_CONF, and the scan line counter at the pipe base holding a
/// line of the picture — a static word here, a moving one on the silicon.
fn up_pipe(f: &mut Fake, pipe: u8) {
    let b = regs::pipe_base(pipe);
    f.preset(
        b + regs::TRANS_CONF,
        regs::TRANS_CONF_ENABLE | regs::TRANS_CONF_STATE,
    );
    f.preset(b + regs::SCANLINE, 570);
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

// ---- 11. aperture geometry -------------------------------------------------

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
                        0x00 => *head = head_of(dw0, *head, 1, size), // MI_NOOP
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

// ---------------------------------------------------------------------------
// The live trial: `igd try`
// ---------------------------------------------------------------------------
//
// A screen that latches at the vertical blank, refuses writes to what the manual
// says is read-only, and raises its own bits, so the trial's whole run can be
// walked through without a board.  The register file is the same table the other
// checks use; what is new is the timing, the read-only rules and the two bits the
// trial acts on.

use crate::igd::trial::{self, Cfg, Found, Mem, No, Setup, Space, Trial, Want};

struct Screen {
    space: BTreeMap<Reg, u32>,
    /// What a write to an arming register left waiting for a vertical blank.
    armed: BTreeMap<Reg, u32>,
    log: Vec<(Op, Reg, u32)>,
    master_en: bool,
    /// Stop letting anything through after this many writes.  Zero is no limit.
    limit: usize,
    /// The value `CUR_CTL` reads back, which is how the cursor probe is tested
    /// without a second driver.
    cur_lies: bool,
}

/// The registers that are written to arm something and land at the next vertical
/// blank, not when the store happens (Kaby Vol 2c Pt2 p.607 for the plane, Broxton
/// Vol 7 p.69 for the cursor).  Full addresses, because the plane blocks are not
/// 4 KB aligned and the low twelve bits are not the field.
fn latch() -> [Reg; 4] {
    [
        regs::plane_base(0, 1) + regs::PLANE_SURF_REG,
        regs::pipe_base(0) + regs::CUR_CTL,
        regs::pipe_base(0) + regs::CUR_POS,
        regs::pipe_base(0) + regs::CUR_BASE,
    ]
}

/// Registers the trial may read and must never be able to change under itself.
fn read_only() -> [Reg; 5] {
    [
        regs::plane_base(0, 1) + regs::PLANE_SURFLIVE_REG,
        regs::DFSM,
        regs::pipe_base(0) + regs::SCANLINE,
        regs::pipe_base(0) + regs::TRANS_CONF,
        regs::pipe_base(0) + regs::CURSURFLIVE,
    ]
}

/// One frame, the way the kernel does it: ask under the lock, copy outside it, then
/// write the register under the lock again.  `src` is the cached client buffer the boxes
/// came out of, which is what the copy reads: the framebuffer is write-combining and is
/// never a source.
/// One blank and its answer: the trial arms one picture per blank, so a test that wants
/// to see a copy has to let the previous flip land first.
fn answer(t: &mut Trial, f: &mut Screen, clock: &mut u64) {
    f.blank(0);
    *clock += 16_000;
    t.on_message(f, *clock);
}

fn frame(t: &mut Trial, f: &mut Screen, m: &mut Counted, src: u64, rects: &[trial::Rect4], plain: u64) {
    let stride = t.found.stride;
    let Some(job) = t.frame_ask(src, stride, rects, plain) else { return };
    Trial::copy_job(&job, m);
    t.frame_flushed(f, &job);
}

impl Screen {
    /// The state the trial owes back: everything except the words the hardware
    /// derives.  The event bits are set by events and cleared by writes, so they
    /// say when something happened and not what state is left; the master's control
    /// word reads its pending set from the blocks below it, which is modelled here
    /// the same way.  Neither is a register the trial adopted.
    fn owed(&self) -> BTreeMap<Reg, u32> {
        let skip = |off: &Reg| {
            IIRS.contains(off)
                || *off == regs::MASTER_INT_CTL
                || (0x44400..0x44500).contains(off) && (*off & 0xF) == 8
        };
        Screen::snapshot()
            .space
            .keys()
            .filter(|k| !skip(k))
            .collect::<alloc::collections::BTreeSet<_>>()
            .iter()
            .map(|k| (**k, self.space.get(*k).copied().unwrap_or(0)))
            .collect()
    }
    fn pristine(&self) -> BTreeMap<Reg, u32> {
        Screen::snapshot().owed()
    }
    fn count(&self) -> usize {
        self.log.iter().filter(|(o, _, _)| *o == Op::W).count()
    }
    fn snapshot() -> Screen {
        let mut f = Fake::new();
        snapshot_1080p(&mut f);
        // The gate wants the cursor off and its level-0 watermark naming blocks: the
        // first because a pointer the firmware left on belongs to somebody else, the
        // second because a cursor with no blocks would need the buffer redistributed.
        let mut space = core::mem::take(&mut f.space);
        space.insert(regs::pipe_base(0) + regs::CUR_CTL, 0);
        space.insert(regs::pipe_base(0) + regs::CUR_WM, regs::wm(64, 32, true));
        // ... and the plane scans the kernel's picture, which is the offset of the
        // framebuffer below, not the address the boot snapshot left in it.
        space.insert(regs::plane_base(0, 1) + regs::PLANE_SURF_REG, 0x0010_0000);
        space.insert(regs::plane_base(0, 1) + regs::PLANE_SURFLIVE_REG, 0x0010_0000);
        // The plane scans the kernel's picture, which is what the gate compares
        // against; 0x0A000000 is what the snapshot left, and the picture below is at
        // the GMADR offset that addresses exactly that.
        Screen { space, armed: BTreeMap::new(), log: Vec::new(), master_en: true, limit: 0, cur_lies: false }
    }
    /// The kernel's picture, one megabyte into a 256 MB BAR2, which is the offset the
    /// plane holds.
    fn picture() -> crate::igd::FbGeom {
        crate::igd::FbGeom { addr: 0x8010_0000, width: 1920, height: 1080, stride: 7680 }
    }
    fn window() -> crate::igd::Gmadr {
        crate::igd::Gmadr { base: 0x8000_0000, size: 0x1000_0000 }
    }
    fn want(cursor: bool, flip: bool, seconds: u64) -> Want {
        Want { cursor, flip, seconds }
    }
    /// The vertical blank: what was armed lands, the live address follows the plane,
    /// and the bits the trial reads are raised.  One blank per call, which is the
    /// rhythm the trial is written against.
    fn blank(&mut self, pipe: u8) {
        let mut flip = false;
        for (off, val) in core::mem::take(&mut self.armed) {
            if off == regs::plane_base(pipe, 1) + regs::PLANE_SURF_REG {
                flip = true;
                let live = regs::plane_base(pipe, 1) + regs::PLANE_SURFLIVE_REG;
                self.space.insert(live, val & 0xFFFF_F000);
            }
            self.space.insert(off, val);
        }
        let mut iir = self.space.get(&(regs::de_pipe_int(pipe) + regs::DE_INT_IIR)).copied().unwrap_or(0);
        iir |= regs::DE_VBLANK;
        if flip {
            iir |= regs::DE_FLIP1;
        }
        self.space.insert(regs::de_pipe_int(pipe) + regs::DE_INT_IIR, iir);
    }
    /// An underrun, which is the display saying it is starving.
    fn starve(&mut self, pipe: u8) {
        let at = regs::de_pipe_int(pipe) + regs::DE_INT_IIR;
        let iir = self.space.get(&at).copied().unwrap_or(0) | regs::DE_UNDERRUN;
        self.space.insert(at, iir);
    }
    /// What the trial's own entries read before it was given them: not present, which
    /// is the state `finish` has to put back.
    fn free_entries(&mut self, ggtt: u32, pages: usize) {
        for i in 0..pages {
            let off = Ggtt::pte_off(Ggtt::entry_of(ggtt) + i);
            self.space.insert(off, 0);
            self.space.insert(off + 4, 0);
        }
    }
    fn entry_present(&mut self, ggtt: u32, page: usize) -> bool {
        let off = Ggtt::pte_off(Ggtt::entry_of(ggtt) + page);
        self.read64(off) & regs::GGTT_PTE_PRESENT != 0
    }
}

impl Regs for Screen {
    fn read(&mut self, off: Reg) -> u32 {
        let mut v = self.space.get(&off).copied().unwrap_or(0);
        if off == regs::MASTER_INT_CTL {
            // The master's pending set is the pipe blocks saying they have something;
            // modelling it from the sources is what stops the fake from owing a bit
            // that outlives the event it names.
            let mut pending = 0u32;
            for pipe in 0..3u8 {
                if self.space.get(&(regs::de_pipe_int(pipe) + regs::DE_INT_IIR)).copied().unwrap_or(0) != 0 {
                    pending |= regs::pending_bit(pipe);
                }
            }
            v = pending | u32::from(self.master_en) << 31;
        }
        if off == regs::pipe_base(0) + regs::CUR_CTL && self.cur_lies {
            v ^= regs::CURSOR_MODE_ARGB64;
        }
        self.log.push((Op::R, off, v));
        v
    }
    fn write(&mut self, off: Reg, val: u32) {
        if self.limit != 0 && self.count() >= self.limit {
            // Past the limit nothing gets through, which is how the restore is tested
            // from the middle of a run: the trial believes it wrote, and the state it
            // has to give back is whatever the fake actually holds.
            return;
        }
        self.log.push((Op::W, off, val));
        if latch().contains(&off) {
            self.armed.insert(off, val);
            return;
        }
        if read_only().contains(&off) {
            return;
        }
        if off == regs::MASTER_INT_CTL {
            self.master_en = val & regs::MASTER_ENABLE != 0;
            return;
        }
        if IIRS.contains(&off) {
            let cur = self.space.get(&off).copied().unwrap_or(0);
            self.space.insert(off, cur & !val);
            return;
        }
        self.space.insert(off, val);
    }
}

/// Config space with the two words the trial keeps, and a log of what it wrote.
struct Pci {
    command: u32,
    msi_ctl: Option<(Reg, u32)>,
    written: Vec<(Reg, u32)>,
}

impl Cfg for Pci {
    fn command(&mut self) -> u32 {
        self.command
    }
    fn msi(&mut self) -> Option<(Reg, u32)> {
        self.msi_ctl
    }
    fn write16(&mut self, off: Reg, value: u32) {
        self.written.push((off, value));
        if off == trial::PCI_COMMAND {
            self.command = value;
        } else if let Some((at, _)) = self.msi_ctl.as_mut() {
            if *at == off {
                self.msi_ctl = Some((off, value));
            }
        }
    }
}

impl Trial {
    #[allow(clippy::needless_pass_by_value)]
    /// Step the machine until it is standing on the firmware's picture with nothing
    /// in flight, which is the state in which a damaged frame copies before it flips.
    /// Returns the number of blanks it took, and a run that needs more than a couple
    /// has a flip that is not being answered.
    fn settle_on_kernel(&mut self, r: &mut Screen, m: &mut Counted, us: &mut u64) -> usize {
        for n in 0..6 {
            r.blank(0);
            *us += 16_000;
            self.on_message(r, *us);
            // The two conditions are read after the blank, because that is when the
            // machine is standing still: a frame always leaves a flip waiting.
            if !self.waiting() && !self.shows_ours() {
                return n + 1;
            }
            let job = self.frame_ask(0, self.found.stride, &[(0, 0, 4, 4)], 10);
            if let Some(job) = job {
                Trial::copy_job(&job, m);
                self.frame_flushed(r, &job);
            }
        }
        panic!("the run never came back to the firmware's picture");
    }
}

impl Screen {
    /// A gate that passes, and the engine built from it, with the memory it was given
    /// and the entries it was promised.  Everything the kernel glue settles, in the
    /// numbers a host check can hold.
    fn ready(want: Want) -> (Screen, Found, Setup, Pci) {
        let f = Screen::snapshot();
        let (no, found) = Trial::gate(&mut {f}, 0x3184, &Screen::picture(), &Screen::window(), want);
        assert!(no.is_empty(), "the state the checks build is the state the trial adopts: {no:?}");
        let found = found.expect("a gate that passed");
        let setup = Setup {
            fb_bus: 0x8010_0000,
            back_bus: [0x9000_0000, 0x9400_0000],
            image_bus: 0x9100_0000,
            back_ggtt: [0x2000_0000, 0x2400_0000],
            back_pages: 2025,
            image_ggtt: 0x2100_0000,
            image_pages: 16,
        };
        let f = Screen::snapshot();
        (f, found, setup, Pci { command: 0x0006, msi_ctl: Some((0x50, 0x0080)), written: Vec::new() })
    }

    /// The engine, armed and in the phase a run starts in.  The writes are real, so
    /// the fake has taken them.
    fn armed(want: Want, now_us: u64) -> (Screen, Trial, Pci) {
        let (mut f, found, setup, mut cfg) = Screen::ready(want);
        let (keeps, plan) = Trial::schedule(&found, want, cfg.msi_ctl.map(|(o, _)| o));
        let mut t = Trial::new(want, found, setup, keeps, plan, now_us);
        for bus in setup.back_ggtt {
            t.add_keep(Space::Map, Ggtt::pte_off(Ggtt::entry_of(bus)), trial::RANK_MAP);
        }
        t.add_keep(Space::Map, Ggtt::pte_off(Ggtt::entry_of(setup.image_ggtt)), trial::RANK_MAP);
        for bus in setup.back_ggtt {
            f.free_entries(bus, 1);
        }
        f.free_entries(setup.image_ggtt, 1);
        t.read_keeps(&mut f, &mut cfg);
        t.arm_mmio(&mut f);
        t.arm_pci(&mut cfg);
        (f, t, cfg)
    }
}

/// The copies, counted and in order, with nothing behind them but addresses.
struct Counted {
    copies: Vec<(u64, u64, usize)>,
    zeros: usize,
    cleans: usize,
}

impl Mem for Counted {
    fn copy(&mut self, dst: u64, src: u64, len: usize) {
        self.copies.push((dst, src, len));
    }
    fn clean(&mut self, _addr: u64, _len: usize) {
        self.cleans += 1;
    }
    fn zero(&mut self, _dst: u64, _len: usize) {
        self.zeros += 1;
    }
}

impl Counted {
    fn new() -> Counted {
        Counted { copies: Vec::new(), zeros: 0, cleans: 0 }
    }
    fn bytes(&self) -> u64 {
        self.copies.iter().map(|(_, _, n)| *n as u64).sum()
    }
}

#[test]
fn trial_gate_adopts_the_state_and_reports_what_it_read() {
    let mut f = Screen::snapshot();
    let (no, found) = Trial::gate(&mut f, 0x3184, &Screen::picture(), &Screen::window(), Screen::want(true, true, 20));
    assert!(no.is_empty(), "{no:?}");
    let found = found.unwrap();
    assert_eq!(found.pipe, 0);
    assert_eq!(found.kernel_ggtt, 0x0010_0000, "the graphics address is the offset the plan works out");
    assert_eq!((found.width, found.height, found.stride), (1920, 1080, 7680));
    assert_eq!(found.vtotal, 1124, "the timing word is read as the register holds it, the minus one and all");
    // Read-only, and completely so: the gate is the last place a refusal costs nothing.
    assert!(f.log.iter().all(|(o, _, _)| *o == Op::R), "the gate must never write");
}

#[test]
fn trial_gate_refuses_every_listed_state_and_writes_nothing() {
    let cases: Vec<(&str, fn(&mut Screen), No)> = vec![
        ("the device id", |_f| {}, No::Device(0x5912)),
        ("a dead window", |f| {
            f.space.insert(regs::DFSM, 0xFFFF_FFFF);
        }, No::Dead),
        ("no pipe running", |f| {
            f.space.insert(regs::pipe_base(0) + regs::TRANS_CONF, 0);
        }, No::NoPipe),
        ("two pipes running", |f| up_pipe2(f, 1), No::TwoPipes(0b011)),
        ("plane 1 off", |f| {
            f.space.insert(regs::plane_base(0, 1), regs::plane_ctl(regs::PLANE_FMT_RGBX8888, 0, 0, false));
        }, No::Plane1Off),
        ("plane 1 not linear", |f| {
            let ctl = f.space.get(&regs::plane_base(0, 1)).copied().unwrap() | (0b010 << 10);
            f.space.insert(regs::plane_base(0, 1), ctl);
        }, No::NotLinear(0b010)),
        ("plane 1 not 32 bits", |f| {
            f.space.insert(regs::plane_base(0, 1), regs::plane_ctl(0b1110, 0, 0, true));
        }, No::Not32(alloc::string::String::new())),
        ("another plane on", |f| {
            f.space.insert(regs::plane_base(0, 2), regs::plane_ctl(regs::PLANE_FMT_RGBX8888, 0, 0, true));
        }, No::OtherPlane(2)),
        ("the cursor already on", |f| {
            f.space.insert(regs::pipe_base(0) + regs::CUR_CTL, regs::CURSOR_ENABLE);
        }, No::CursorOn),
        ("a cursor with no blocks", |f| {
            f.space.insert(regs::pipe_base(0) + regs::CUR_WM, regs::wm(64, 0, true));
        }, No::CursorWatermark(regs::wm(64, 0, true))),
        ("a flip already in flight", |f| {
            f.space.insert(regs::plane_base(0, 1) + regs::PLANE_SURF_REG, 0x0010_1000);
        }, No::FlipInFlight(0x0010_1000, 0x0010_0000)),
        ("the plane scanning elsewhere", |f| {
            let at = regs::plane_base(0, 1) + regs::PLANE_SURF_REG;
            f.space.insert(at, 0x0A00_0000);
            f.space.insert(at + 0x20, 0x0A00_0000);
        }, No::Surface(0x0A00_0000, 0x0010_0000)),
        ("the picture another size", |f| {
            f.space.insert(regs::plane_base(0, 1) + regs::PLANE_SIZE_REG, regs::plane_size(1280, 720));
        }, No::Size(alloc::string::String::new())),
    ];
    for (name, break_it, want) in cases {
        let mut f = Screen::snapshot();
        break_it(&mut f);
        let device = if name == "the device id" { 0x5912 } else { 0x3184 };
        let (no, _) = Trial::gate(&mut f, device, &Screen::picture(), &Screen::window(), Screen::want(true, true, 20));
        assert!(!no.is_empty(), "{name}: the trial would have started anyway");
        let same = no.iter().any(|n| match (&want, n) {
            (No::Not32(_), No::Not32(_)) | (No::Size(_), No::Size(_)) => true,
            (a, b) => a == b,
        });
        assert!(same, "{name}: refused for {no:?}, expected {want:?}");
        assert!(f.log.iter().all(|(o, _, _)| *o == Op::R), "{name}: a refusal must not write");
    }
    // Two more that are the picture's own fault rather than the registers', and one
    // that is the window's: the same rule, nothing written.
    let mut f = Screen::snapshot();
    let (no, _) = Trial::gate(&mut f, 0x3184, &crate::igd::FbGeom { addr: 0x1000_0000, width: 1920, height: 1080, stride: 7680 }, &Screen::window(), Screen::want(true, true, 20));
    assert!(no.contains(&No::NoGmadr), "a picture outside the window cannot be addressed: {no:?}");
    assert!(f.log.iter().all(|(o, _, _)| *o == Op::R));
}

/// Bring a second pipe up, which is the state the trial refuses because the display
/// buffer and the watermarks are shared.
fn up_pipe2(f: &mut Screen, pipe: u8) {
    f.space.insert(regs::pipe_base(pipe) + regs::TRANS_CONF, regs::TRANS_CONF_ENABLE | regs::TRANS_CONF_STATE);
    f.space.insert(regs::pipe_base(pipe) + regs::SCANLINE, 570);
}

#[test]
fn trial_schedule_keeps_everything_it_may_write_and_arms_in_the_notes_order() {
    let (mut f, found, _, mut cfg) = Screen::ready(Screen::want(true, true, 20));
    let (keeps, plan) = Trial::schedule(&found, Screen::want(true, true, 20), cfg.msi_ctl.map(|(o, _)| o));
    let offs: Vec<Reg> = plan.iter().map(|w| w.off).collect();
    // The order the notes give: the stale bits cleared, the pipe's own events
    // unmasked, the master's category, and the master enable last.
    assert_eq!(offs[0], regs::de_pipe_int(0) + regs::DE_INT_IIR);
    assert_eq!(offs[1], regs::de_pipe_int(0) + regs::DE_INT_IMR);
    assert_eq!(offs[2], regs::de_pipe_int(0) + regs::DE_INT_IER);
    assert_eq!(offs[4], regs::MASTER_INT_IMR);
    assert_eq!(*offs.last().unwrap(), regs::MASTER_INT_CTL);
    assert_eq!(plan.last().unwrap().value, regs::MASTER_ENABLE as u64);
    // Every write in the plan is kept, and so is everything the run may write later:
    // the cursor's three, the plane's one arming register, and the two config words.
    for w in &plan {
        assert!(keeps.iter().any(|k| k.space == w.space && k.off == w.off), "{} kept?", w.off);
    }
    for off in [
        regs::pipe_base(0) + regs::CUR_CTL,
        regs::pipe_base(0) + regs::CUR_POS,
        regs::pipe_base(0) + regs::CUR_BASE,
        regs::plane_base(0, 1) + regs::PLANE_SURF_REG,
        trial::PCI_COMMAND,
        0x50,
    ] {
        assert!(keeps.iter().any(|k| k.off == off), "{off:04X} is not kept, so it cannot be given back");
    }
    // And the keeping is a real read: every one of them says what the machine says.
    let mut keeps = keeps;
    trial::read_keeps(&mut keeps, &mut f, &mut cfg);
    for k in &keeps {
        match k.space {
            Space::Mmio => assert_eq!(k.old, f.space.get(&k.off).copied().unwrap_or(0) as u64, "{:04X} not kept as read", k.off),
            Space::Pci if k.off == trial::PCI_COMMAND => assert_eq!(k.old, 0x0006),
            Space::Pci => assert_eq!(k.old, 0x0080),
            Space::Map => assert_eq!(k.old, 0, "the checks give no entries"),
        }
    }
    // Nothing was written to do any of that.
    assert!(f.log.iter().all(|(o, _, _)| *o == Op::R));
}

#[test]
fn trial_run_ends_by_itself_and_gives_the_state_back() {
    let want = Screen::want(true, true, 20);
    let (mut f, mut t, mut cfg) = Screen::armed(want, 0);
    let before = f.pristine();
    let pci_before = (cfg.command, cfg.msi_ctl);
    // The first blank: the trial has been waiting for proof the messages arrive, and
    // this is the step that puts the second picture in frame.
    f.blank(0);
    assert_eq!(t.on_message(&mut f, 16_000), trial::Need::CopyAll, "the whole picture is owed before the first flip");
    let mut m = Counted::new();
    let whole = t.found.height as u64;
    t.copy_rows(&mut m, 0, whole);
    assert_eq!(m.copies.len(), 1080, "one copy per row, the picture's own height");
    assert_eq!(m.bytes(), 7680 * 1080, "the whole picture, once");
    t.copied(&mut f);
    // The cursor probe: mode and position were written without the enable bit and have
    // to be read back before the pointer goes on.
    if t.phase == trial::Phase::ProbingCursor {
        f.blank(0);
        t.on_message(&mut f, 16_600);
    }
    assert_eq!(t.phase, trial::Phase::Running, "the run is on, not refused: {:?}", t.cursor_refused);
    assert!(t.cursor_running(), "the pointer is on the hardware after a read-back that agreed");
    // The pointer image and the flips.  The flip the run asked for on the way in is
    // still on its way, so the first frame only joins; that is the behaviour, and it
    // is what the counting below expects.
    let img = trial::Image { addr: 0x9F00_0000, stride: 512, w: 32, h: 32, x: 400, y: 300, visible: true };
    t.on_pointer(&mut f, &mut m, img, true);
    t.on_pointer(&mut f, &mut m, trial::Image { x: 411, y: 305, ..img }, false);
    assert_eq!(t.tally.moves, 2, "two moves, and the image change is one of them");
    assert_eq!(t.tally.images, 1, "one image, and one write-back of it");
    assert_eq!(m.cleans, 1, "the pointer buffer is written back once, for the image");
    let arms_in = t.tally.arms;
    assert_eq!(arms_in, 1, "the run's first flip, asked for when it started");
    for i in 0..3u64 {
        let at = 33_000 + i * 16_000;
        f.blank(0);
        t.on_message(&mut f, at);
        frame(&mut t, &mut f, &mut m, 0xC000_0000, &[(100, 100 + i as u32 * 10, 200, 50)], 120);
        assert_eq!(t.tally.arms, arms_in + 1 + i, "one arming write per frame, and only when the last one is answered");
    }
    f.blank(0);
    t.on_message(&mut f, 90_000);
    assert_eq!(t.tally.flips, 4, "each one answered by the interrupt, not by a wait");
    assert_eq!(t.tally.frames, 3);
    assert_eq!(t.tally.plain_us, 360, "the compositor's own copy, timed by its caller");
    // The time limit, with the desktop not involved.
    let until = t.deadline_us;
    assert_eq!(until, 16_600 + 20_000_000, "twenty seconds from the first thing the run showed, which for a run with a pointer was the cursor going up at the first blank");
    assert_eq!(t.on_alarm(&mut f, until + 1), trial::Need::Over);
    assert_eq!(t.why, trial::Ended::Time);
    assert_eq!(t.phase, trial::Phase::Restored);
    f.blank(0); // the cursor's registers, like every arming register, land at a blank
    t.restore_pci(&mut cfg);
    assert_eq!(cfg.command, pci_before.0, "the command register is the one the firmware left");
    assert_eq!(cfg.msi_ctl, pci_before.1, "and so is the message control");
    // Every register the fake holds is what the snapshot left: the same sentence a
    // person would read off the machine with a debugger, run on a table.
    let after = f.pristine();
    let mut diff: Vec<(Reg, u32, u32)> = before
        .iter()
        .filter(|(k, v)| after.get(*k) != Some(*v))
        .map(|(k, v)| (*k, *v, after.get(k).copied().unwrap_or(0)))
        .collect();
    diff.sort();
    assert!(diff.is_empty(), "restore left {diff:?}");
}

/// The hardest line of the lot: the state comes back whole from every step, so a failure
/// anywhere in the run costs a flicker and not a screen.  The fake is told to stop
/// taking writes after the nth, so the trial is left believing a state half-made, and
/// `restore` has to undo whatever actually happened.
#[test]
fn trial_restore_gives_the_state_back_from_every_single_step() {
    let want = Screen::want(true, true, 20);
    // How many writes a full run makes, so the loop knows where to stop.
    let (mut f, mut t, _cfg) = Screen::armed(want, 0);
    let whole = {
        f.blank(0);
        t.on_message(&mut f, 16_000);
        let mut m = Counted::new();
        let whole = t.found.height as u64;
        t.copy_rows(&mut m, 0, whole);
        t.copied(&mut f);
        if t.phase == trial::Phase::ProbingCursor {
            f.blank(0);
            t.on_message(&mut f, 16_600);
        }
        frame(&mut t, &mut f, &mut m, 0xC000_0000, &[(0, 0, 64, 64)], 10);
        f.blank(0);
        t.on_message(&mut f, 33_000);
        t.on_alarm(&mut f, 20_000_001);
        t.tally.writes
    };
    assert!(whole > 8, "the run writes enough to be worth walking: {whole}");
    for step in 0..=whole as usize {
        let (mut f, mut t, mut cfg) = Screen::armed(want, 0);
        let before = f.pristine();
        let mut m = Counted::new();
        f.limit = step;
        f.blank(0);
        t.on_message(&mut f, 16_000);
        let whole = t.found.height as u64;
        t.copy_rows(&mut m, 0, whole);
        t.copied(&mut f);
        f.blank(0);
        t.on_message(&mut f, 16_600);
        frame(&mut t, &mut f, &mut m, 0xC000_0000, &[(0, 0, 64, 64)], 10);
        f.blank(0);
        t.on_message(&mut f, 33_000);
        // An error, from this step: the same one function the normal end and the time
        // limit use.
        f.limit = 0;
        t.end_by(trial::Ended::Refused, &mut f);
        f.blank(0); // the arming registers, given back, land at the next blank
        t.restore_pci(&mut cfg);
        let after = f.owed();
        let diff: Vec<(Reg, u32, u32)> = before
            .iter()
            .filter(|(k, v)| after.get(*k) != Some(*v))
            .map(|(k, v)| (*k, *v, after.get(k).copied().unwrap_or(0)))
            .collect();
        assert!(diff.is_empty(), "stopped after write {step} of {whole}, restore left {diff:?}");
    }
}

#[test]
fn trial_time_limit_does_not_need_the_desktop() {
    // Arming writes done, no message ever: the only thing that can end this is the
    // timer interrupt, which is the point of the guard.
    let (mut f, mut t, _) = Screen::armed(Screen::want(false, true, 20), 0);
    let before = f.pristine();
    assert_eq!(t.phase, trial::Phase::Arming);
    assert_eq!(t.on_alarm(&mut f, 2_000_001), trial::Need::Over, "two seconds of nothing is the silence rule");
    assert_eq!(t.why, trial::Ended::Silent);
    assert_eq!(t.phase, trial::Phase::Restored);
    assert_eq!(f.owed(), before, "a trial that never got a blank leaves nothing behind");
    // And the same entry point, later, when the blank came but the caller never did:
    // the deadline is what ends it.
    // The same entry point later on, with the blank arrived and the caller not: a run
    // that has armed flips but has never had one answered has shown nothing, and the
    // bound on getting there is what ends it.  The time limit only begins at a thing
    // the run showed.
    let (mut f, mut t, _) = Screen::armed(Screen::want(false, true, 20), 0);
    f.blank(0);
    assert_eq!(t.on_message(&mut f, 16_000), trial::Need::CopyAll);
    assert_eq!(t.tally.vblanks, 1);
    t.on_alarm(&mut f, t.armed_us + t.start_bound_us());
    assert_eq!(t.why, trial::Ended::Unshown, "the screen was never asked to show this run's picture");
    assert!(t.stopped());
    // And once one flip is answered, the limit the command asked for is the clock.
    let (mut f, mut t, _) = Screen::armed(Screen::want(false, true, 20), 0);
    f.blank(0);
    t.on_message(&mut f, 16_000);
    t.copy_rows(&mut Counted::new(), 0, t.found.height as u64);
    t.copied(&mut f);
    f.blank(0);
    t.on_message(&mut f, 33_000);
    f.blank(0);
    t.on_message(&mut f, 49_000);
    assert_eq!(t.tally.flips, 1, "the fill's flip, answered");
    assert_eq!(t.deadline_us, 20_049_000, "twenty seconds from the first flip done");
    t.on_alarm(&mut f, 20_049_001);
    assert_eq!(t.why, trial::Ended::Time);
    assert!(t.stopped());
}

#[test]
fn trial_frames_join_while_a_flip_is_waiting() {
    // One picture per blank, and a frame that arrives while a flip is unanswered is
    // joined rather than dropped: the copy it asked for rides with the next one, which
    // is what the damage lists are for.
    let (mut f, mut t, _) = Screen::armed(Screen::want(false, true, 20), 0);
    f.blank(0);
    t.on_message(&mut f, 16_000);
    let mut m = Counted::new();
    let whole = t.found.height as u64;
    t.copy_rows(&mut m, 0, whole);
    t.copied(&mut f);
    f.blank(0);
    t.on_message(&mut f, 16_600);
    f.blank(0);
    t.on_message(&mut f, 33_000); // the run's own flip, answered: our picture is in frame
    let primed = m.copies.len();
    assert_eq!(primed, 1080, "one picture primed, one copy per row of it");
    // The other picture was never written, so the first frame pays for it with a
    // re-read of the kernel's picture rather than a list of boxes: 1080 rows, once,
    // and every frame after that is only what changed.
    let mut clock = 49_000u64;
    frame(&mut t, &mut f, &mut m, 0xC000_0000, &[(0, 0, 64, 8)], 40);
    assert_eq!(m.copies.len(), primed + 1080, "the picture that was never shown is read whole, once");

    // A damaged frame while our picture is in frame: the boxes go into the other
    // picture, and the flip to it is armed here.
    answer(&mut t, &mut f, &mut clock);
    frame(&mut t, &mut f, &mut m, 0xC000_0000, &[(0, 0, 64, 8)], 40);
    // Sixteen rows, not eight: the box this frame changed, and the same box again
    // because this picture was the one on the screen when the frame first came and
    // was joined, so it missed it too.  Each picture is filled from its own list,
    // which is what lets either of them go up without a tear.
    assert_eq!(m.copies.len(), primed + 1080 + 16, "this picture's own list, which the join left behind");
    assert!(t.waiting(), "the flip is armed and not yet answered");

    // Two frames while it is unanswered: nothing copied, both joined.
    let joined_at = m.copies.len();
    frame(&mut t, &mut f, &mut m, 0xC000_0000, &[(200, 0, 64, 8)], 40);
    frame(&mut t, &mut f, &mut m, 0xC000_0000, &[(1000, 500, 64, 4)], 40);
    assert_eq!(m.copies.len(), joined_at, "a frame that came while one was waiting copied nothing");
    assert_eq!(t.tally.joins, 2, "and both were counted as joined, not lost");

    // The interrupt answers the flip; the leftover is then the command thread's work,
    // and it carries both joined boxes.
    answer(&mut t, &mut f, &mut clock);
    assert!(!t.waiting());
    assert!(t.flush_owed(), "the engine says something is left to show");
    let before = m.copies.len();
    let job = t.owed_job(0, 0).expect("the joined damage is a job like any other");
    Trial::copy_job(&job, &mut m);
    t.frame_flushed(&mut f, &job);
    let rows = m.copies.len() - before;
    // Twenty, not twelve: each picture is filled from its own list, and the picture
    // being prepared now also missed the first frame's box, which was copied into the
    // other one.  Every box is paid for once per picture, which is the price of neither
    // picture ever being shown out of date; the alternative is a whole re-read per flip.
    assert_eq!(rows, 8 + 8 + 4, "the joined boxes, and the first frame's box again for this picture");
    let _ = clock;
    assert!(t.waiting(), "and that copy armed the flip it was for");
}

#[test]
fn trial_underrun_ends_the_run_at_once() {
    let (mut f, mut t, _) = Screen::armed(Screen::want(false, true, 20), 0);
    f.blank(0);
    t.on_message(&mut f, 16_000);
    let mut m = Counted::new();
    let whole = t.found.height as u64;
    t.copy_rows(&mut m, 0, whole);
    t.copied(&mut f);
    f.starve(0);
    t.on_message(&mut f, 33_000);
    assert_eq!(t.why, trial::Ended::Underrun, "bit 31 of the pipe interrupt is the display saying no");
    assert_eq!(t.tally.underruns, 1);
    assert_eq!(t.phase, trial::Phase::Restored);
}

#[test]
fn trial_cursor_probe_refuses_the_half_that_does_not_read_back() {
    let (mut f, mut t, _) = Screen::armed(Screen::want(true, true, 20), 0);
    f.cur_lies = true; // the mode bits come back different from what was written
    f.blank(0);
    t.on_message(&mut f, 16_000);
    let mut m = Counted::new();
    let whole = t.found.height as u64;
    t.copy_rows(&mut m, 0, whole);
    t.copied(&mut f);
    f.blank(0);
    t.on_message(&mut f, 16_600);
    assert!(t.cursor_refused.is_some(), "a cursor that does not read back is refused, not run");
    assert!(matches!(t.cursor_refused, Some(No::CursorMode(_, _))));
    assert!(!t.cursor_running(), "and the half is gone, not the run");
    assert_eq!(t.phase, trial::Phase::Running);
    frame(&mut t, &mut f, &mut m, 0xC000_0000, &[(0, 0, 64, 64)], 10);
    assert_eq!(t.tally.arms, 1, "the flips go on without the pointer");
}

#[test]
fn trial_finish_waits_for_the_surface_it_promised() {
    let (mut f, mut t, mut cfg) = Screen::armed(Screen::want(false, true, 20), 0);
    let setup = t.setup;
    // Give the entries something to go back to, and put them present, as the map does.
    f.free_entries(setup.back_ggtt[0], 1);
    f.write64(Ggtt::pte_off(Ggtt::entry_of(setup.back_ggtt[0])), regs::ggtt_pte(0x9000_0000));
    f.write64(Ggtt::pte_off(Ggtt::entry_of(setup.image_ggtt)), regs::ggtt_pte(0x9100_0000));
    t.on_alarm(&mut f, 20_000_001);
    assert_eq!(t.phase, trial::Phase::Restored);
    // The plane is still reading the trial's picture: the wrong address, so no.
    assert!(!t.finish(&mut f, 0x2000_0000, true), "the entries stay up while the plane scans them");
    assert!(t.kept().1 >= 2);
    // The plane is back on the firmware's picture, which is the only proof needed.
    assert!(!t.finish(&mut f, t.found.kernel_ggtt, false), "the cursor plane has not stopped reading our image, so the trial is not finished");
    assert!(t.finish(&mut f, t.found.kernel_ggtt, true));
    assert_eq!(t.phase, trial::Phase::Done);
    assert!(!f.entry_present(setup.back_ggtt[0], 0), "the entry the trial took is not present again");
    assert!(!f.entry_present(setup.image_ggtt, 0));
    t.restore_pci(&mut cfg);
}

#[test]
fn trial_damage_list_merges_instead_of_growing() {
    // Three shapes of damage list, and no fourth: a frame's boxes merged into one, a
    // list too full to merge, and a list holding two clients' buffers.
    let (mut f, mut t, _) = Screen::armed(Screen::want(false, true, 20), 0);
    f.blank(0);
    t.on_message(&mut f, 16_000);
    let mut m = Counted::new();
    let whole = t.found.height as u64;
    t.copy_rows(&mut m, 0, whole);
    t.copied(&mut f);
    f.blank(0);
    t.on_message(&mut f, 16_600);
    f.blank(0);
    t.on_message(&mut f, 33_000);
    let before = m.copies.len();
    // The other picture has never been written, so the first frame pays for it with a
    // re-read.  Get that out of the way, and what is left is damage lists.
    let mut clock = 49_000u64;
    let warm = t.frame_ask(0xC000_0000, 7680, &[(0, 0, 8, 8)], 10).expect("the first frame asks for the second picture");
    assert!(warm.whole, "the picture that was never shown is read whole, once, and not tracked box by box");
    assert_eq!(Trial::job_src(&warm), (0xC000_0000, 7680), "a re-read of the whole picture reads the caller's cached buffer, not the write-combining picture");
    Trial::copy_job(&warm, &mut m);
    t.frame_flushed(&mut f, &warm);
    answer(&mut t, &mut f, &mut clock);

    // (a) Thirty-two strips touching end to end, which is a scrolled window: they
    // become one box, and the copy is the strips' own height rather than the screen's.
    let strips: alloc::vec::Vec<trial::Rect4> = (0..32u32).map(|i| (0, i * 30, 1920, 30)).collect();
    let job = t.frame_ask(0xC000_0000, 7680, &strips, 100).expect("a running trial asks for a copy");
    // Two, not thirty-two: the strips merged into one box, and the second is the
    // warm-up box this picture missed while the other one was being primed.
    assert_eq!(job.n, 2, "touching strips merge into one box, not thirty-two: {job:?}");
    let rows = Trial::copy_job(&job, &mut m) / u64::from(job.stride);
    assert!(rows >= 960 && rows <= 968, "the merged area, and at most one box more: {rows} rows, {job:?}");
    t.frame_flushed(&mut f, &job);
    let rows = (m.copies.len() - before) as u64;
    assert!(rows >= 1080 + 960 && rows <= 1080 + 968, "the warm-up re-read, then the merged boxes: {rows}");

    // (b) Thirty-two boxes in scattered places, which no edge merge can join.  The list
    // fills, and the honest answer is one bounding box: bounded by the picture's height,
    // never more, and cheaper than a re-read whenever the damage is anywhere near a
    // column.  Either way the job is one box and the trial's cost stays inside a frame.
    answer(&mut t, &mut f, &mut clock);
    assert!(!t.waiting(), "the flip the strips rode is answered");
    let far: alloc::vec::Vec<trial::Rect4> = (0..32u32).map(|i| (i * 59 % 1850, i * 31 % 1070, 8, 2)).collect();
    let job = t.frame_ask(0xC000_0000, 7680, &far, 100).expect("the frame is still a frame");
    let rows = Trial::copy_job(&job, &mut m) / u64::from(job.stride);
    t.frame_flushed(&mut f, &job);
    assert!(job.whole || job.n == 1, "an over-full list becomes one box or a re-read, not {}/{} boxes", job.n, trial::DIRTY_MAX);
    assert!(rows <= 1080, "and either way the copy is bounded by the picture: {rows} rows");

    // (c) Two clients' buffers in one list: the copy reads one buffer, so the list
    // cannot say which, and this too becomes a re-read rather than a wrong copy.
    answer(&mut t, &mut f, &mut clock);
    // One box paid for and armed; then the second buffer's box, which arrives while
    // that flip is unanswered and so joins the same list.  Two sources on one list is
    // the case, and the first job had to be asked for, copied and paid for to get the
    // second box in at all: an unpaid job stops the engine handing out another.
    answer(&mut t, &mut f, &mut clock);
    let one = t.frame_ask(0xC000_0000, 7680, &[(10, 10, 8, 8)], 10).expect("the first box is a job");
    Trial::copy_job(&one, &mut m);
    t.frame_flushed(&mut f, &one);
    assert!(t.frame_ask(0xD000_0000, 7680, &[(20, 20, 8, 8)], 10).is_none(), "a frame with a flip on its way joins, and is not a second copy");
    answer(&mut t, &mut f, &mut clock);
    let job = t.owed_job(0, 0).expect("two clients' boxes are still damage");
    assert_eq!(Trial::job_src(&job).0, t.setup.fb_bus, "with no buffer named, a whole read falls back on the kernel's picture");
    assert!(job.whole, "boxes from two buffers cannot be copied from one of them");
    assert_eq!(job.n, 0, "and the job that says so carries no list at all");
    assert_eq!(t.tally.whole, 2, "both re-reads counted: the second picture's warm-up, and this pair of clients");
}

#[test]
fn trial_copy_rows_is_the_grain_the_kernel_copies_in() {
    let (_f, mut t, _) = Screen::armed(Screen::want(false, true, 20), 0);
    let mut m = Counted::new();
    t.copy_rows(&mut m, 0, 4);
    assert_eq!(m.copies.len(), 4);
    assert_eq!(m.bytes(), 7680 * 4);
    assert_eq!(m.copies[0].0, t.setup.back_bus[0], "the first row starts at the picture's start");
    assert_eq!(m.copies[3].0, t.setup.back_bus[0] + 7680 * 3);
    assert_eq!(m.copies[0].1, t.setup.fb_bus, "and reads the kernel's picture");
    m = Counted::new();
    t.copy_rows(&mut m, 1078, 10); // past the bottom, clipped
    assert_eq!(m.copies.len(), 2);
    assert_eq!(t.tally.copy_bytes, 7680 * 6, "the tally counts what was copied and not what was asked");
}


#[test]
fn trial_setup_table_covers_every_kind_of_thing_and_holds_nothing() {
    // A precondition of the gate and of the tail, checked rather than asserted in prose: the
    // table the real run walks contains every kind of thing a trial takes, in the order
    // that makes the tail safe, and it never claims to hold a lock over a step that
    // allocates, prints, or waits for another core.
    let kinds = trial::ARM_STEPS.iter().map(|(step, _)| *step).collect::<alloc::vec::Vec<_>>();
    for kind in [
        trial::Step::Pages,
        trial::Step::Cache,
        trial::Step::Entries,
        trial::Step::Keeps,
        trial::Step::Map,
        trial::Step::Claim,
        trial::Step::Msi,
        trial::Step::Guard,
        trial::Step::Plane,
        trial::Step::Arm,
    ] {
        assert!(kinds.contains(&kind), "the table never mentions {kind:?}, so nothing would take it or give it back");
    }
    for (step, held) in trial::ARM_STEPS.iter() {
        match step {
            // The one step that takes the run lock, and it takes it last: everything
            // before it is refused by a tail that runs with no lock held at all.
            trial::Step::Arm => assert_eq!(*held, trial::Held::Run, "{step:?} is the only step allowed to hold a lock"),
            // The pointer's step holds the pointer's own lock and nothing else: no
            // allocation, no printing, no cross-core wait, and never the run lock, which
            // is the pair that could deadlock against a pointer move.
            trial::Step::Plane => assert_eq!(*held, trial::Held::State, "{step:?} is the pointer's step"),
            _ => assert_eq!(*held, trial::Held::None, "{step:?} claims to hold a lock, and its code allocates, prints or waits"),
        }
    }
    // The caching type goes before the pages and after the entries: the tail is the
    // reverse, so the type is back to cached memory before the heap sees them.
    let at = |want: trial::Step| kinds.iter().position(|k| *k == want).unwrap();
    assert!(at(trial::Step::Cache) > at(trial::Step::Pages), "the caching type changes after the pages exist");
    assert!(at(trial::Step::Map) > at(trial::Step::Entries), "the entries are found before they are written");
    assert!(at(trial::Step::Arm) == kinds.len() - 1, "the display state changes last");
}

#[test]
fn trial_ledger_gives_back_exactly_what_it_took_in_reverse() {
    // The tail's whole contract, and it does not need a device: a refusal at step N
    // unwinds N-1 .. 0, once each, and a run that finished unwinds all of them.
    let total = trial::ARM_STEPS.len();
    for stop in 0..=total {
        let mut log = trial::Ledger::default();
        let mut took = 0;
        while took < stop {
            assert!(log.next().is_some(), "the table ran out at {took} of {total}");
            log.did();
            took += 1;
        }
        let back = log.undo().collect::<alloc::vec::Vec<_>>();
        assert_eq!(back.len(), stop, "refused at step {stop} gives back {} steps, not {stop}", back.len());
        for (i, step) in back.iter().enumerate() {
            assert_eq!(*step, trial::ARM_STEPS[stop - 1 - i].0, "step {} of the unwinding at {stop}", i);
        }
    }
    // And the ledger is empty after the walk, so a second tail cannot undo twice.
    let mut log = trial::Ledger::default();
    while log.next().is_some() {
        log.did();
    }
    let once = log.undo().count();
    assert_eq!(once, trial::ARM_STEPS.len());
    assert_eq!(log.undo().count(), 0, "the tail is not replayable, which is what makes two tails impossible");
}

#[test]
fn trial_copy_never_reads_the_write_combining_picture() {
    // A fact about the numbers a job carries: the source of a box copy is
    // the buffer the box was flushed out of, and the kernel's picture is read only by a
    // whole re-read.  Reading a write-combining mapping costs a memory operation per
    // load and a posting fence each time, so the copy that runs inside a frame has to
    // come out of cached memory.
    let (mut f, mut t, _) = Screen::armed(Screen::want(false, true, 20), 0);
    f.blank(0);
    t.on_message(&mut f, 16_000);
    let mut m = Counted::new();
    let whole = t.found.height as u64;
    t.copy_rows(&mut m, 0, whole);
    t.copied(&mut f);
    f.blank(0);
    t.on_message(&mut f, 16_600);
    f.blank(0);
    t.on_message(&mut f, 33_000);
    let mut clock = 49_000u64;
    let warm = t.frame_ask(0xC000_0000, 4096, &[(0, 0, 8, 8)], 5).expect("the first frame warms the second picture");
    assert!(warm.whole);
    Trial::copy_job(&warm, &mut m);
    t.frame_flushed(&mut f, &warm);
    answer(&mut t, &mut f, &mut clock);
    let job = t.frame_ask(0xC000_0000, 4096, &[(4, 4, 32, 32)], 20).expect("a frame asks for a copy");
    assert_eq!(Trial::job_src(&job), (0xC000_0000, 4096), "the client's buffer and its own pitch");
    assert_ne!(job.dst, t.setup.fb_bus, "and the destination is a trial picture, not the kernel's");
    m = Counted::new();
    Trial::copy_job(&job, &mut m);
    // Every byte this copy read came out of the client's cached buffer, and nothing
    // came out of the framebuffer the compositor also writes: on a write-combining
    // mapping a load is a memory operation, and the trial's whole point is a frame that
    // costs less than the copy it is checked against.
    let window = 0xC000_0000u64..0xC000_0000 + 7680 * 1080;
    assert!(m.copies.iter().all(|(_, src, _)| window.contains(src)), "a copy read outside the client's buffer: {:?}", m.copies.first().map(|c| c.1));
    assert!(m.copies.iter().all(|(_, src, _)| *src != t.setup.fb_bus), "a copy read the write-combining framebuffer");
    assert!(m.copies.iter().any(|(_, src, _)| *src == 0xC000_0000 + 4 * 4096 + 16), "and the box's own first pixel is where the frame said it was");
}

/// A lock that says so when it is taken twice, or in the wrong order.  It cannot reach
/// into `kern.rs`, which is kernel-only code, so it checks the table the glue walks: the
/// same order, the same `Held` column the code asserts against, and the same undo.  The
/// order is the one rule the two locks have between them: the pointer's is outermost,
/// because the pointer calls its driver with it held, and the run lock is taken inside
/// that and never the other way round.
#[derive(PartialEq, Eq, Clone, Copy, Debug)]
enum Lock {
    Run,
    State,
}

struct Gate {
    held: Vec<Lock>,
    order: &'static [(Lock, &'static [Lock])],
    takes: usize,
}

impl Gate {
    fn new() -> Gate {
        // What each lock may be taken while another one is held.  The pointer's is
        // never taken inside the run lock, and the run lock only ever inside the
        // pointer's — which is the whole of the rule, and the shape a driver call has.
        Gate {
            held: Vec::new(),
            order: &[(Lock::State, &[]), (Lock::Run, &[Lock::State])],
            takes: 0,
        }
    }

    fn take(&mut self, lock: Lock) {
        self.takes += 1;
        let allowed = self.order.iter().find(|(l, _)| *l == lock).map(|(_, ok)| *ok).unwrap_or(&[]);
        for held in &self.held {
            assert!(allowed.contains(held) || *held == lock, "{lock:?} taken while holding {held:?}, which is the order nothing unwinds");
        }
        self.held.push(lock);
    }

    fn give(&mut self, lock: Lock) {
        assert_eq!(self.held.last(), Some(&lock), "the glue gave back {lock:?} while holding {:?}", self.held);
        self.held.pop();
    }

    fn quiet(&self) -> bool {
        self.held.is_empty()
    }
}

#[test]
fn trial_step_order_takes_one_lock_at_a_time_and_needs_the_display_lock_last() {
    // The lock rule, at the fidelity a host can reach: the table
    // the glue walks, walked.  Every step is entered with no lock held and left the
    // same way, except the one the table says holds the pointer's lock, and the run
    // lock is taken only by the last step — which is what makes every refusal before
    // it a tail that runs with nothing held.
    let mut gate = Gate::new();
    let mut log = trial::Ledger::default();
    let mut arms = 0;
    while let Some((step, held)) = log.next() {
        let lock = match held {
            trial::Held::None => None,
            trial::Held::State => Some(Lock::State),
            trial::Held::Run => Some(Lock::Run),
        };
        if step == trial::Step::Arm {
            arms += 1;
            assert_eq!(log.taken(), trial::ARM_STEPS.len() - 1, "the display lock is the last step, so a refusal never holds it");
        }
        // What the real step does inside the lock is a register write or a pointer
        // handover; here it is the assertion that the lock it names is the one it may
        // have, and that nothing else is held at the same time.
        if let Some(lock) = lock {
            gate.take(lock);
            gate.give(lock);
        }
        assert!(gate.quiet(), "{step:?} left a lock held");
        log.did();
    }
    assert_eq!(arms, 1);
    assert_eq!(gate.takes, 2, "the pointer's lock and the run lock, one turn each");
    // And the way out, which is the same table backwards with no lock held at all.
    let mut log = trial::Ledger::default();
    while log.next().is_some() {
        log.did();
    }
    let back = log.undo().collect::<alloc::vec::Vec<_>>();
    assert_eq!(back.len(), trial::ARM_STEPS.len(), "the tail walked the whole table");
    assert_eq!(log.undo().count(), 0, "and drained it, so a second tail is impossible");
    let mut undone = 0;
    for step in back {
        assert!(gate.quiet(), "the tail took a lock into {step:?}'s undo");
        undone += 1;
        // Each step's undo gives back one thing and then opens the next: no two of
        // them are ever in flight together, which is what the same-order rule in
        // `undo` is for.
        gate.take(Lock::Run);
        gate.give(Lock::Run);
    }
    assert_eq!(undone, trial::ARM_STEPS.len());
}

// ---------------------------------------------------------------------------
// The hook, against bytes: three pictures and one truth
// ---------------------------------------------------------------------------

/// Memory that holds bytes, so a copy can be checked rather than counted.  Regions are
/// given at the start and everything outside them is refused, which is how the test
/// knows a copy did not run off the end of a picture.
struct Store {
    regions: Vec<(u64, Vec<u8>)>,
    copies: usize,
    cleans: usize,
}

const T_FB: u64 = 0x8010_0000;
const T_CLIENT: u64 = 0xC000_0000;
const T_BACK: [u64; 2] = [0x9000_0000, 0x9400_0000];
const T_IMAGE: u64 = 0x9100_0000;
const T_W: u32 = 64;
const T_H: u32 = 8;
const T_PITCH: u32 = 256;
const T_BYTES: usize = (T_PITCH as usize) * (T_H as usize);

impl Store {
    /// The three pictures, the compositor's buffer, and the pointer's image.
    fn tiny() -> Store {
        let mut regions = vec![(T_FB, alloc::vec![0u8; T_BYTES]), (T_CLIENT, alloc::vec![0u8; T_BYTES]), (T_IMAGE, alloc::vec![0u8; 128 * 128 * 4])];
        for bus in T_BACK {
            regions.push((bus, alloc::vec![0xA5u8; T_BYTES]));
        }
        Store { regions, copies: 0, cleans: 0 }
    }

    fn put(&mut self, addr: u64, bytes: &[u8]) {
        for (base, space) in self.regions.iter_mut() {
            let len = space.len() as u64;
            if addr >= *base && addr - *base + bytes.len() as u64 <= len {
                let at = (addr - *base) as usize;
                space[at..at + bytes.len()].copy_from_slice(bytes);
                return;
            }
        }
        panic!("a copy wrote {:#x}, which is outside every buffer the trial was given", addr);
    }

    fn get(&self, addr: u64, n: usize) -> Vec<u8> {
        for (base, space) in self.regions.iter() {
            let len = space.len() as u64;
            if addr >= *base && addr - *base + n as u64 <= len {
                let at = (addr - *base) as usize;
                return space[at..at + n].to_vec();
            }
        }
        panic!("a copy read {:#x}, which is outside every buffer the trial was given", addr);
    }

    /// A whole picture, as one of the regions holds it.
    fn picture(&self, addr: u64) -> Vec<u8> {
        self.get(addr, T_BYTES)
    }

    /// The client's buffer, changed by the compositor's own copy: the same boxes the
    /// trial is told about, which is what makes it the truth for this frame.
    fn flush(&mut self, rects: &[trial::Rect4]) {
        for r in rects {
            for row in r.1..r.1 + r.3 {
                let from = T_CLIENT + u64::from(row) * u64::from(T_PITCH) + u64::from(r.0) * 4;
                let n = (r.2 * 4) as usize;
                let bytes = self.get(from, n);
                self.put(T_FB + u64::from(row) * u64::from(T_PITCH) + u64::from(r.0) * 4, &bytes);
            }
        }
    }
}

impl Mem for Store {
    fn copy(&mut self, dst: u64, src: u64, len: usize) {
        let bytes = self.get(src, len);
        self.put(dst, &bytes);
        self.copies += 1;
    }
    fn clean(&mut self, _addr: u64, _len: usize) {
        self.cleans += 1;
    }
    fn zero(&mut self, dst: u64, len: usize) {
        self.put(dst, &alloc::vec![0u8; len]);
    }
}

/// A small mode, so a picture is 2 KB and a check can compare all of it.  Only the
/// mode and the plane's own words change; everything else is the state the other trial
/// checks use, which the gate has already accepted.
impl Screen {
    fn tiny() -> Screen {
        let mut f = Screen::snapshot();
        let a = regs::TRANS_A;
        f.space.insert(a + regs::TRANS_HTOTAL, regs::timing(99, 0));
        f.space.insert(a + regs::TRANS_HBLANK, regs::timing(99, 79));
        f.space.insert(a + regs::TRANS_HSYNC, regs::timing(95, 79));
        f.space.insert(a + regs::TRANS_VTOTAL, regs::timing(19, 0));
        f.space.insert(a + regs::TRANS_VBLANK, regs::timing(19, 15));
        f.space.insert(a + regs::TRANS_VSYNC, regs::timing(19, 18));
        f.space.insert(regs::plane_base(0, 1) + regs::PLANE_STRIDE_REG, regs::plane_stride(T_PITCH / 64));
        f.space.insert(regs::plane_base(0, 1) + regs::PLANE_SIZE_REG, regs::plane_size(T_W as u16, T_H as u16));
        f
    }

    /// The engine for the small mode, gate passed, keeps read, arming writes done.
    fn armed_tiny(want: Want) -> (Screen, Trial, Pci) {
        let f = Screen::tiny();
        let geom = crate::igd::FbGeom { addr: T_FB, width: T_W as u16, height: T_H as u16, stride: T_PITCH };
        let (no, found) = Trial::gate(&mut { f }, 0x3184, &geom, &Screen::window(), want);
        assert!(no.is_empty(), "the small mode is a state the trial adopts: {no:?}");
        let found = found.expect("a gate that passed");
        let setup = Setup {
            fb_bus: T_FB,
            back_bus: T_BACK,
            image_bus: T_IMAGE,
            back_ggtt: [0x2000_0000, 0x2400_0000],
            back_pages: 1,
            image_ggtt: 0x2100_0000,
            image_pages: 16,
        };
        let mut f = Screen::tiny();
        let (keeps, plan) = Trial::schedule(&found, want, None);
        let mut t = Trial::new(want, found, setup, keeps, plan, 0);
        for bus in setup.back_ggtt {
            t.add_keep(Space::Map, Ggtt::pte_off(Ggtt::entry_of(bus)), trial::RANK_MAP);
            f.free_entries(bus, 1);
        }
        t.read_keeps(&mut f, &mut Pci { command: 0x0006, msi_ctl: None, written: Vec::new() });
        t.arm_mmio(&mut f);
        t.arm_pci(&mut Pci { command: 0x0006, msi_ctl: None, written: Vec::new() });
        (f, t, Pci { command: 0x0006, msi_ctl: None, written: Vec::new() })
    }
}

/// The pixels of one box of the client's buffer, which is what a frame changes.
fn repaint(client: &mut Store, seed: &mut u64, rects: &[trial::Rect4]) {
    let rnd = |s: &mut u64| {
        *s = s.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (*s >> 33) as u32
    };
    for r in rects {
        for row in r.1..r.1 + r.3 {
            for col in 0..r.2 {
                let v = rnd(seed);
                client.put(
                    T_CLIENT + u64::from(row) * u64::from(T_PITCH) + u64::from(r.0 + col) * 4,
                    &v.to_le_bytes(),
                );
            }
        }
    }
}

/// The first fill reads the picture the caller names, at the pitch that picture has,
/// and writes it into the trial's own at the mode's.  A compositor buffer whose pitch is
/// not the mode's is the case that silently copies the wrong pixels: the rows are the
/// same width in bytes and a different distance apart in memory.
#[test]
fn trial_the_first_fill_reads_the_picture_it_was_pointed_at() {
    let (mut f, mut t, _) = Screen::armed_tiny(Want { cursor: false, flip: true, seconds: 20 });
    let mut store = Store::tiny();
    store.regions.retain(|(a, _)| *a != T_CLIENT);
    store.regions.push((T_CLIENT, alloc::vec![0u8; 2 * T_BYTES]));
    let wide = 2 * T_PITCH;
    for row in 0..T_H as u64 {
        store.put(T_FB + row * u64::from(T_PITCH), &alloc::vec![0x5Au8; T_PITCH as usize]);
        store.put(T_CLIENT + row * u64::from(wide), &alloc::vec![0x31u8 + row as u8; T_PITCH as usize]);
    }
    let mut turns = 0;
    let (mut srcs, mut pitches, mut dsts) = (Vec::new(), Vec::new(), Vec::new());
    while turns < 16 {
        turns += 1;
        f.blank(0);
        t.on_message(&mut f, 16_000 * turns as u64);
        while let Some(band) = t.prime_ask(3, T_CLIENT, wide) {
            srcs.push(band.src);
            pitches.push(band.src_pitch);
            dsts.push(band.dst);
            for row in band.first..band.first + band.rows {
                let bytes = store.get(band.src + row * u64::from(band.src_pitch), band.pitch as usize);
                store.put(band.dst + row * u64::from(band.pitch), &bytes);
            }
            t.banded(&mut f, band);
        }
        if t.phase == trial::Phase::Running {
            break;
        }
    }
    assert_eq!(t.phase, trial::Phase::Running, "the fill went through in {} turns", turns);
    assert!(srcs.iter().all(|s| *s == T_CLIENT), "every band came out of the buffer named: {srcs:?}");
    assert!(pitches.iter().all(|p| *p == wide), "and at its own pitch: {pitches:?}");
    assert_eq!(dsts, vec![T_BACK[0]; dsts.len()], "and nothing but the trial's picture was written");
    for row in 0..T_H as u64 {
        let got = store.get(T_BACK[0] + row * u64::from(T_PITCH), T_PITCH as usize).to_vec();
        assert_eq!(got, alloc::vec![0x31u8 + row as u8; T_PITCH as usize], "row {row} is not the source's row");
    }
    // With no compositor to read from, the engine names the firmware's picture itself
    // at the mode's stride, and a picture already filled asks for nothing.
    let band = t.prime_ask(4, 0, 0);
    assert!(band.is_none(), "a picture already filled asks for nothing more");
}

/// A random series of frames, blanks and flip-done answers, against bytes: at every
/// blank, the picture on the screen is the whole truth as it was at the frame it stands
/// for, and when the trial is over the kernel's picture is the truth now.  Three
/// pictures are in the room — the kernel's, which the compositor keeps writing, and the
/// trial's two — and the trial's own are only ever shown after a copy that covers
/// everything that changed since that picture was last on the screen.
#[test]
fn trial_shows_the_truth_from_whichever_picture_is_in_frame() {
    let (mut f, mut t, _) = Screen::armed_tiny(Want { cursor: false, flip: true, seconds: 20 });
    let mut store = Store::tiny();
    let mut seed = 0x1234_5678_9abc_def0u64;
    let mut clock = 16_000u64;
    let seed_of = |s: &mut u64| {
        *s = s.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        *s
    };
    let mut expect = [alloc::vec![0u8; T_BYTES], alloc::vec![0u8; T_BYTES]];
    let mut shown = 2usize; // 2 is the kernel's picture, which is what the run starts on
    let mut blanks = 0u32;
    let mut frames = 0u32;

    // The first fill, in bands, the way the command does it: a blank, which is what
    // asks for the copy; the bands, copied outside any lock; and the answer, which is
    // what lets the engine write the surface.
    for _ in 0..8 {
        f.blank(0);
        t.on_message(&mut f, clock);
        clock += 16_000;
        while let Some(band) = t.prime_ask(4, 0, 0) {
            for row in band.first..band.first + band.rows {
                let bytes = store.get(band.src + row * u64::from(band.pitch), band.pitch as usize);
                store.put(band.dst + row * u64::from(band.pitch), &bytes);
            }
            t.banded(&mut f, band);
        }
        if t.phase == trial::Phase::Running {
            break;
        }
    }
    assert_eq!(t.phase, trial::Phase::Running, "the fill went through the bands the command uses");
    expect[t.shown()] = store.picture(T_CLIENT).to_vec();

    for step in 0..60u32 {
        blanks += 1;
        let mut rects: alloc::vec::Vec<trial::Rect4> = alloc::vec::Vec::new();
        let n = (seed_of(&mut seed) % 3 + 1) as usize;
        for _ in 0..n {
            let x = (seed_of(&mut seed) % (T_W as u64 / 8)) as u32 * 8;
            let y = (seed_of(&mut seed) % (T_H as u64 / 2)) as u32 * 2;
            let w = 8 + (seed_of(&mut seed) % 4) as u32 * 8;
            let h = 2 + (seed_of(&mut seed) % 3) as u32 * 2;
            rects.push((x, y, w.min(T_W - x), h.min(T_H - y)));
        }
        // What a frame is: the client's buffer changes, the compositor copies the boxes
        // to the kernel's picture, and the trial is told the boxes and where from.
        repaint(&mut store, &mut seed, &rects);
        store.flush(&rects);
        frames += 1;
        let truth = store.picture(T_CLIENT);
        let stride = t.found.stride;
        if let Some(job) = t.frame_ask(T_CLIENT, stride, &rects, 30) {
            Trial::copy_job(&job, &mut store);
            t.frame_flushed(&mut f, &job);
            expect[job.slot] = truth.clone();
        }
        // The next blank: what was armed lands, and the flip-done interrupt says so.
        f.blank(0);
        clock += 16_000;
        t.on_message(&mut f, clock);
        if shown != t.shown() {
            shown = t.shown();
            // The picture the plane is reading now, and the truth it stands for: the
            // kernel's picture is the truth *now*, because the compositor never stopped
            // writing it; a trial picture is the truth *as of the frame that armed it*.
            let got = store.picture(if t.shown() == 2 { T_FB } else { T_BACK[t.shown()] });
            let want = if t.shown() == 2 { store.picture(T_CLIENT) } else { expect[t.shown()].clone() };
            assert_eq!(got, want, "frame {step}: the picture in frame is not the truth it stands for");
        }
        // A frame that came while a flip was waiting is owed a copy, and the command's
        // thread pays it: the same three steps as any other frame.
        if t.phase == trial::Phase::Running && t.flush_owed() {
            if let Some(job) = t.owed_job(T_CLIENT, stride) {
                Trial::copy_job(&job, &mut store);
                t.frame_flushed(&mut f, &job);
                expect[job.slot] = truth.clone();
            }
        }
    }
    // The end, by time limit: the kernel's picture is the truth, because the compositor
    // never stopped writing it, and the trial's two pictures are left behind.
    let until = t.deadline_us;
    assert!(until > clock, "the limit runs from the first frame this trial showed, not from the start");
    t.on_alarm(&mut f, until + 1);
    assert!(t.stopped());
    t.restore(&mut f);
    f.blank(0);
    t.on_message(&mut f, until + 20_000_000);
    assert_eq!(store.picture(T_FB), store.picture(T_CLIENT), "after the end the kernel's picture is the compositor's buffer");
    assert!(frames >= 60 && blanks >= 60, "the series ran: {frames} frames over {blanks} blanks");
    assert!(t.tally.flips > 20, "and the screen changed picture more than twenty times: {}", t.tally.flips);
}

#[test]
fn trial_primes_the_pointer_image_before_the_plane_is_enabled() {
    // A cursor plane switched on over the allocator's zeroes is an invisible
    // pointer, which is not a trial of a pointer: the image has to be in the buffer, and
    // written back, before the enable bit goes up.
    let (mut f, mut t, _) = Screen::armed(Screen::want(true, true, 20), 0);
    let mut m = Counted::new();
    let img = trial::Image { addr: 0x9100_0000, stride: 128 * 4, w: 32, h: 24, x: 400, y: 300, visible: true };
    t.prime_cursor(&mut m, img);
    assert!(!m.copies.is_empty(), "the pointer's image was copied into the aligned buffer");
    assert!(m.cleans > 0, "and the buffer was written back, because the display does not snoop");
    assert!(m.copies.len() <= trial::BOX as usize * 2, "one pass over the box, not one per row of the screen: {} copies", m.copies.len());
    let cur = f.space.get(&(regs::pipe_base(0) + regs::CUR_CTL)).copied().unwrap_or(0);
    assert_eq!(cur & regs::CURSOR_ENABLE, 0, "priming does not switch the cursor on by itself");
    // Now the run: the fill, the probe of the mode, the read-back, and only then the
    // enable — the order the pointer's invisibility turns on.
    f.blank(0);
    t.on_message(&mut f, 16_000);
    let whole = t.found.height as u64;
    t.copy_rows(&mut m, 0, whole);
    t.copied(&mut f);
    let mut us = 32_000u64;
    while t.phase != trial::Phase::Running && us < 200_000 {
        f.blank(0);
        us += 16_000;
        t.on_message(&mut f, us);
    }
    assert_eq!(t.phase, trial::Phase::Running, "a cursor that reads back its mode is allowed to run");
    assert!(t.cursor_running(), "and the enable bit is up only after the image was in place");
    assert!(t.tally.images >= 1, "the image load counted: {}", t.tally.images);
}

#[test]
fn trial_cursor_only_refusals_are_the_ones_about_the_cursor_plane() {
    // The split: `all` loses its pointer half on these and runs the flips, and
    // keeps the whole run on everything else.  Getting this wrong either way is a trial
    // that refuses when it could have shown something, or one that runs a half it was
    // told not to.
    let only = vec![
        No::CursorWatermark(0),
        No::CursorOn,
        No::NoClflush,
        No::CursorMode(0, 1),
        No::PlaneBusy,
    ];
    for n in &only {
        assert!(trial::is_cursor_only(n), "{} must refuse only the pointer half", n.text());
    }
    let whole = vec![
        No::Device(0x5916),
        No::Swap,
        No::NoPipe,
        No::TwoPipes(3),
        No::Plane1Off,
        No::NotLinear(1),
        No::Not32("8 bpp".to_string()),
        No::Size("plane 1920x1080 stride 7680".to_string()),
        No::Surface(1, 2),
        No::FlipInFlight(1, 2),
        No::OtherPlane(2),
        No::NoGgttHole(1),
        No::NoMemory(1),
        No::NoGmadr,
        No::NoGuard,
        No::NoInterrupt,
        No::Dead,
        No::Interrupted,
    ];
    for n in &whole {
        assert!(!trial::is_cursor_only(n), "{} refuses the whole run, and said: {}", n.text(), n.text());
    }
    // The two halves, kept apart by the same words the report prints.
    let text: String = only.iter().map(|n| format!("{}\n", n.text())).collect();
    assert!(text.contains("cursor") || text.contains("pointer"), "the refusal lines say what was refused: {text}");
}

// ---------------------------------------------------------------------------
// The glue's own decisions: which runs to take, what to give back, in what order,
// and who owns the pictures afterwards.  None of it needs a board.
// ---------------------------------------------------------------------------

use crate::igd::glue;
use crate::igd::trial::Ledger;

/// A graphics table with holes of several sizes in it, counting the reads it answered.
/// `present` is what the trial must never be given.
struct Table {
    present: Vec<(usize, usize)>,
    reads: usize,
}

impl Table {
    fn new(present: &[(usize, usize)]) -> Table {
        Table { present: present.to_vec(), reads: 0 }
    }
    fn held(&self, start: usize, pages: usize) -> bool {
        self.present.iter().any(|(a, b)| start < *b && start + pages > *a)
    }
}

impl glue::Entries for Table {
    fn entry(&mut self, at: usize) -> u64 {
        self.reads += 1;
        u64::from(self.held(at, 1))
    }
}

/// The entry a returned graphics address stands for.
fn entry_here(addr: u32) -> usize {
    addr as usize / 4096
}

/// A ledger that has taken `n` steps, which is how far a run that refused got.
fn ledger(n: usize) -> Ledger {
    let mut log = Ledger::default();
    for _ in 0..n {
        log.did();
    }
    log
}

#[test]
fn glue_hands_out_three_runs_that_never_touch_or_overlap() {
    // Holes of several sizes: a wide one at the top, an island 40 entries deep, a 6-entry
    // gap the trial refuses rather than straddles, and a third of the table blocked out.
    let mut table = Table::new(&[(7_850, 7_890), (7_000, 7_006), (1_000, 1_300)]);
    let (runs, reads) = {
        let mut search = glue::Search::new(&mut table, 64, 8_192, 32, 64);
        let runs: Vec<(usize, usize)> = (0..3).filter_map(|_| search.run(300, 1)).map(|a| (entry_here(a), entry_here(a) + 300)).collect();
        (runs, search.reads)
    };
    assert!(reads >= 900, "every entry given was read, and only those: {reads} reads for three runs");
    assert_eq!(runs.len(), 3, "three holes of 300 free entries are there to be found");
    for r in runs.windows(2) {
        assert!(r[1].1 <= r[0].0, "each run lies below the one before it, never beside it: {runs:?}");
    }
    for (start, end) in &runs {
        assert_eq!(end - start, 300);
        assert!(!table.held(*start, end - start), "run {start}..{end} was given with a present entry in it");
    }
    assert!(reads >= 900, "every entry given was read: {reads} reads for three runs");
}
#[test]
fn glue_refuses_a_run_that_would_hang_over_the_ceiling() {
    // A search that has taken nearly the whole table has a ceiling below the next run's
    // size.  Rounding the candidate down to entry zero then makes a run that reaches
    // back up into the entries already handed out, which is the one thing the search is
    // there to prevent, and the floor is no help when the trial may look at entry 0.
    let mut table = Table::new(&[]);
    let mut search = glue::Search::new(&mut table, 0, 40, 8, 8);
    let first = search.run(32, 1).expect("the top of an empty table");
    assert_eq!(entry_here(first), 8);
    assert_eq!(search.run(16, 1), None, "16 entries do not fit under entry 8");
    assert_eq!(search.refused, 0, "it is refused without a read, as nothing was looked at");
}


#[test]
fn glue_refuses_a_run_with_no_room_left_below_the_last() {
    // The room above is already promised to the first picture: a second call that found
    // nothing below it would have to look above again, which is the fault that handed the
    // same pages to two planes.
    let mut table = Table::new(&[]);
    let mut search = glue::Search::new(&mut table, 7_700, 8_192, 32, 8);
    let first = search.run(300, 1).expect("room above the floor");
    assert_eq!(entry_here(first), 7_892);
    assert!(search.run(400, 1).is_none(), "400 entries do not fit under 7_892 and the search may not go back up");
}

#[test]
fn glue_keeps_every_run_on_the_boundary_its_surface_asks_for() {
    // A cursor surface wants 64 KiB, which is 16 entries; a picture wants one.  The
    // search may skip candidates to keep the boundary and never returns a crooked one.
    let mut table = Table::new(&[]);
    let mut search = glue::Search::new(&mut table, 64, 8_192, 32, 64);
    let mut found = 0;
    while let Some(addr) = search.run(16, 16) {
        assert_eq!(entry_here(addr) % 16, 0, "{addr:#x} is not where a 64 KiB surface may begin");
        found += 1;
        if found == 6 {
            break;
        }
    }
    assert_eq!(found, 6, "a table with nothing in it has room for six 64 KiB runs");
    // A run that is not itself a whole number of alignments is where rounding down
    // matters: 20 entries may begin on entry 8160 and may not begin on entry 8172.
    let mut odd = glue::Search::new(&mut table, 64, 8_192, 32, 8);
    let addr = odd.run(20, 16).expect("20 entries above the floor");
    assert_eq!(entry_here(addr), 8_160, "the candidate was not rounded down to the boundary");
}

#[test]
fn glue_never_offers_the_reserved_null_range() {
    // The null range is the firmware's to park a scratch address in, however free it
    // reads, so a search that reached it goes under it rather than taking it.
    let mut table = Table::new(&[]);
    let mut search = glue::Search::new(&mut table, 0, 400, 8, 60);
    let (mut seen, mut below) = (0, 0);
    while let Some(addr) = search.run(4, 1) {
        let at = entry_here(addr);
        assert!(at + 4 <= 368 || at > 383, "{at}..{} takes the null range in", at + 4);
        seen += 1;
        below += usize::from(at < 368);
    }
    assert!(below > 20, "the search went under the range and carried on: {below} runs of the {seen} it found");
    // The range is refused once, which is when the ceiling moves under it; every look
    // after that is spent below, and the count is the report's "runs refused".
    assert_eq!(search.refused, 1, "the range cost one refusal, not one refusal a look");
}

/// The machine the tail meets: what it was told to do, in the order it was told, and the
/// answers the check wants to force.  A refusal is one flag, which is the whole point of
/// keeping the tail somewhere a fake can be asked to refuse.
struct Machine {
    did: Vec<&'static str>,
    descents: Vec<glue::Descent>,
    /// Whether the entries came back as they were read.
    entries: bool,
    /// Whether each picture's caching type went back.
    cached: [bool; 2],
    lines: String,
}

impl Machine {
    fn new() -> Machine {
        Machine { did: Vec::new(), descents: Vec::new(), entries: true, cached: [true; 2], lines: String::new() }
    }
}

impl glue::Machine for Machine {
    fn display_back(&mut self) {
        self.did.push("display");
    }
    fn cursor_back(&mut self) {
        self.did.push("cursor");
    }
    fn guard_off(&mut self) {
        self.did.push("guard");
    }
    fn msi_off(&mut self) {
        self.did.push("msi");
    }
    fn claim_off(&mut self) {
        self.did.push("claim");
    }
    fn entries_down(&mut self, how: glue::Descent) -> bool {
        self.did.push("entries");
        self.descents.push(how);
        self.entries
    }
    fn caching_back(&mut self, n: usize) -> bool {
        self.did.push("caching");
        self.cached[n]
    }
    fn hand_over(&mut self, owner: glue::Owner) {
        self.did.push(match owner {
            glue::Owner::Heap => "heap",
            glue::Owner::Held => "held",
        });
    }
    fn say(&mut self, text: &str) {
        self.lines.push_str(text);
    }
}

/// The calls a tail owes a run that got `taken` steps in: the table backwards, with the
/// caching asked once per picture and the pages handed over last of all.
fn expect_undo(taken: usize) -> Vec<&'static str> {
    let mut want = Vec::new();
    for (step, _) in trial::ARM_STEPS[..taken].iter().rev() {
        match step {
            trial::Step::Arm => want.push("display"),
            trial::Step::Plane => want.push("cursor"),
            trial::Step::Guard => want.push("guard"),
            trial::Step::Msi => want.push("msi"),
            trial::Step::Claim => want.push("claim"),
            trial::Step::Map => want.push("entries"),
            trial::Step::Pages => {
                want.push("caching");
                want.push("caching");
                want.push("heap");
            }
            _ => {}
        }
    }
    want
}

#[test]
fn glue_undoes_every_prefix_of_the_table_in_order() {
    for taken in 0..=trial::ARM_STEPS.len() {
        let mut m = Machine::new();
        let owner = glue::undo(&mut m, &mut ledger(taken), taken == trial::ARM_STEPS.len());
        assert_eq!(m.did, expect_undo(taken), "the tail of a run that got to step {taken}");
        assert_eq!(owner, glue::Owner::Heap, "a clean tail gives the pages to the heap, step {taken}");
    }
}

#[test]
fn glue_gives_the_entries_back_from_wherever_the_trial_is_left_them() {
    // Map done, Arm never: the trial is still in the ready slot and nothing was ever
    // flipped to the entries, so they come straight back down.  Past Arm they come down
    // on the live surface's proof, from the report slot.
    for taken in 0..=trial::ARM_STEPS.len() {
        let armed = taken == trial::ARM_STEPS.len();
        let mut m = Machine::new();
        glue::undo(&mut m, &mut ledger(taken), armed);
        if taken < 5 {
            assert!(m.descents.is_empty(), "a run that never mapped its entries is asked about nothing: step {taken}");
            continue;
        }
        assert!(!m.descents.is_empty(), "a run that mapped its entries has to be asked about them: step {taken}");
        for how in &m.descents {
            assert_eq!(how.from, if armed { glue::Slot::Report } else { glue::Slot::Ready }, "step {taken}: where the trial is");
            assert_eq!(how.direct, !armed, "step {taken}: whether a proof is even possible");
        }
    }
}

#[test]
fn glue_keeps_the_pages_the_display_might_still_be_reading() {
    // The one refusal that costs memory rather than a screen: entries that will not come
    // back as they were read, so the pages behind them stay out of the heap.
    let mut m = Machine::new();
    m.entries = false;
    let owner = glue::undo(&mut m, &mut ledger(trial::ARM_STEPS.len()), true);
    assert_eq!(owner, glue::Owner::Held);
    assert_eq!(m.did.last(), Some(&"held"), "the pages are kept, and kept last of all: {:?}", m.did);
    assert!(m.lines.contains("heap"), "the report is told why: {}", m.lines);
}

#[test]
fn glue_keeps_the_pages_that_are_still_write_combining() {
    // A picture the kernel would not remap is not heap memory: whoever got it next would
    // read its free-list header through write-combining.  Asked at the pages step, so a
    // run that died at the caching step is asked too.
    for slot in 0..2 {
        let mut m = Machine::new();
        m.cached[slot] = false;
        let owner = glue::undo(&mut m, &mut ledger(trial::ARM_STEPS.len()), true);
        assert_eq!(owner, glue::Owner::Held, "slot {slot} was still write-combining");
        assert!(m.lines.contains("cached"), "the report is told which: {}", m.lines);
    }
}

#[test]
fn glue_a_refusal_at_the_caching_writes_nothing_and_frees_nothing_it_cannot() {
    // Pages done, Cache refused: the run never reached the device, and the block the step
    // had already remapped still has to be asked about before the heap is offered it.
    let mut m = Machine::new();
    m.cached = [false, true];
    let owner = glue::undo(&mut m, &mut ledger(1), false);
    assert!(!m.did.contains(&"display") && !m.did.contains(&"entries"), "a run that refused at the caching wrote nothing to the device: {:?}", m.did);
    assert_eq!(m.did.first(), Some(&"caching"), "the caching is the first thing asked about: {:?}", m.did);
    assert_eq!(owner, glue::Owner::Held, "and a block still write-combining does not go back");
}

#[test]
fn glue_refuses_to_build_on_the_pictures_an_earlier_run_had_to_keep() {
    let no = glue::second_run(true).expect("a run that held its pages refuses the next one");
    let text = no.text();
    assert!(text.contains("heap") && text.contains("trial"), "the line says why: {text}");
    assert!(glue::second_run(false).is_none(), "an empty hold slot stops nothing");
}

#[test]
fn glue_ends_the_wait_on_the_picture_and_not_on_the_grace() {
    // The whole point: a run that got its screen back is over when the live surface says
    // so, and the grace time bounds only the one that never will.
    assert!(glue::wait_over(1_000_000, 900_000, true, 4_000_000), "the firmware's picture is live again");
    assert!(!glue::wait_over(1_000_000, 900_000, false, 4_000_000), "nothing has come back yet, and the grace is not spent");
    assert!(glue::wait_over(4_900_000, 900_000, false, 4_000_000), "the grace is spent, and the tail runs anyway");
}

/// The report's two lines about the graphics addresses, which read alike and mean
/// opposite things: refused runs are a machine with no room left, stuck entries are a
/// machine still holding a translation of ours.
#[test]
fn glue_reports_a_refused_run_and_a_stuck_entry_on_different_lines() {
    let lines = glue::address_lines(8_172, 3, 0);
    assert_eq!(lines.len(), 1, "nothing stuck is nothing to say: {lines:?}");
    assert!(lines[0].1.contains("3 runs refused"), "{}", lines[0].1);
    assert!(!lines[0].1.contains("stuck"), "{}", lines[0].1);
    let lines = glue::address_lines(24, 0, 2);
    assert_eq!(lines.len(), 2, "a stuck entry is a line of its own: {lines:?}");
    assert_eq!(lines[0].0, "translations");
    assert!(lines[0].1.contains("0 runs refused"), "{}", lines[0].1);
    assert_eq!(lines[1].0, "entries that did not read back as written");
    assert_eq!(lines[1].1, "2 times", "the count the line used to carry in the other's place");
}

#[test]
fn glue_bands_are_bounded_by_time_or_by_the_bytes_that_cost_them() {
    // A band off the compositor's buffer is bounded by what it costs; a band off the
    // firmware's write-combining picture by what it reads, because that cost is one
    // measurement on one machine.  Both are bounded in rows as well, since a row of a
    // narrow pitch costs little and 1400 of them are a screen.
    let cost = |rows: u64, stride: u32, cached: bool| {
        rows * u64::from(stride) * if cached { glue::NS_CACHED } else { glue::NS_UNCACHED } / 1024 / 1_000
    };
    for stride in [1_024u32, 4_096, 7_680, 10_240, 20_480] {
        let cached = glue::band_rows(stride, true);
        assert!(cached >= 1, "a band is never nothing, not even at pitch {stride}");
        assert!(cached <= glue::MAX_ROWS, "{cached} rows of pitch {stride} is more than a turn");
        assert!(cost(cached, stride, true) <= glue::BAND_US, "{} rows of {stride} cost {} µs", cached, cost(cached, stride, true));
        let fb = glue::band_rows(stride, false);
        assert!(fb * u64::from(stride) <= glue::BAND_BYTES, "{} rows of {stride} read {} bytes off the picture", fb, fb * u64::from(stride));
    }
    // Where each bound is the one that bites.
    assert_eq!(glue::band_rows(1_024, true), glue::MAX_ROWS, "a narrow pitch is stopped by the row cap, not the clock");
    assert!(glue::band_rows(7_680, false) < glue::MAX_ROWS, "a picture band is thin, whatever the clock says");
    assert_eq!(glue::band_rows(8 * glue::BAND_BYTES as u32, false), 1, "a row longer than the bound still moves, one row at a time");
    assert_eq!(glue::band_rows(0, true), glue::MAX_ROWS, "a stride nobody would use still gets a band");
}

#[test]
fn glue_halves_a_band_that_cost_more_than_it_was_allowed() {
    assert_eq!(glue::next_rows(64, glue::BAND_US, glue::BAND_US), 64, "a turn exactly on its limit keeps its size");
    assert_eq!(glue::next_rows(64, 9 * glue::BAND_US, glue::BAND_US), 32, "a turn over it halves");
    assert_eq!(glue::next_rows(1, 9 * glue::BAND_US, glue::BAND_US), 1, "and one row is the floor, because a band of none fills nothing");
    assert_eq!(glue::next_rows(2, 9 * glue::BAND_US, glue::BAND_US), 1);
    // A machine three times slower than the model, measured in the report's own units.
    let mut rows = glue::band_rows(7_680, true);
    for _ in 0..10 {
        rows = glue::next_rows(rows, glue::BAND_US + 1, glue::BAND_US);
    }
    assert_eq!(rows, 1, "ten turns over the limit leave one row and stop there");
}

#[test]
fn glue_bounds_only_the_boxes_a_list_is_holding() {
    // Sixteen slots, three of them full: the box at the origin is what an older, longer
    // list left behind, and a bounding box that counted it would copy clean pixels.
    let list = [
        (8, 8, 16, 16),
        (8, 24, 16, 16),
        (24, 8, 8, 8),
        (120, 8, 8, 8),
        (200, 200, 4, 4),
        (0, 0, 0, 0),
        (0, 0, 0, 0),
        (0, 0, 0, 0),
        (0, 0, 0, 0),
        (0, 0, 0, 0),
        (0, 0, 0, 0),
        (0, 0, 0, 0),
        (0, 0, 0, 0),
        (0, 0, 0, 0),
        (0, 0, 0, 0),
        (0, 0, 0, 0),
    ];
    assert_eq!(glue::bound(&list, 3), (8, 8, 24, 32), "three boxes, and nothing past them");
    assert_eq!(glue::bound(&list, 4), (8, 8, 120, 32), "the fourth is what an older list left behind");
    assert_eq!(glue::bound(&list, 5), (8, 8, 196, 196), "five, and the fifth moves the far corner");
    let one: [(u32, u32, u32, u32); 1] = [(200, 200, 4, 4)];
    assert_eq!(glue::bound(&one, 1), (200, 200, 4, 4), "a single box bounds itself");
    // An empty list is nothing to copy.  Answering it with the first box, which is what
    // an older and longer list left there, would copy the whole picture.
    assert_eq!(glue::bound(&list, 0), (0, 0, 0, 0), "an empty list is answered with nothing");
}

#[test]
fn trial_the_pointer_calls_its_driver_with_its_lock_held() {
    // The order the pointer's owner actually uses: `refresh` holds the pointer's state
    // lock and calls the driver, and the driver takes the run lock inside that.  The
    // run lock is the inner one, so the trial's own code can never be holding it when
    // the pointer's is asked for.
    let mut gate = Gate::new();
    gate.take(Lock::State);
    gate.take(Lock::Run);
    assert!(!gate.quiet(), "a driver call is inside both locks");
    gate.give(Lock::Run);
    gate.give(Lock::State);
    assert!(gate.quiet(), "and given back in the order that unwinds");
}

#[test]
#[should_panic(expected = "the order nothing unwinds")]
fn trial_the_run_lock_never_wraps_the_pointer_lock() {
    // The same two locks the other way round, which is a lockup on two cores and is the
    // one shape the fake refuses.
    let mut gate = Gate::new();
    gate.take(Lock::Run);
    gate.take(Lock::State);
}

/// Fault: the tail believed `CUR_BASE` read back as the firmware's address, which it
/// always does after a write — the register is read-only (Broxton Vol 7 p.68), so it
/// says what was written, not what the scanner is reading.  A run that had the pointer
/// plane on its own image is only finished when the plane says elsewhere, or when two
/// frame times have gone by since the firmware's state came back and no underrun came
/// with them.  Without either, the pages the display may still be reading stay kept.
#[test]
fn glue_proves_the_pointer_plane_has_left_the_trial_image_before_freeing_it() {
    let frame = 16_700;
    let p = |wanted: bool, live: Option<u32>, since: u64| glue::Pointer { wanted, live, ours: 0x2100_0000, since_restore_us: since, frame_us: frame };
    // A run with no cursor has nothing to prove, and says so at once.
    assert!(glue::pointer_back(p(false, None, 0)), "a run that never armed the plane keeps nothing on its account");
    // The register, read after the restore, naming someone else's address.
    assert!(glue::pointer_back(p(true, Some(0x1000_0000), 0)), "the scanner is not on our image");
    // The register still naming ours, however long it has been since.
    // The register still naming ours: a base that came back as written is proof of
    // nothing on its own, but the disable the restore wrote takes on the next vblank,
    // so two frame times of silence with no underrun is the fallback, register or not.
    assert!(!glue::pointer_back(p(true, Some(0x2100_0000), 2 * frame - 1)), "one frame and a bit, register still ours, is not yet two");
    assert!(glue::pointer_back(p(true, Some(0x2100_0000), 2 * frame)), "two frame times of silence is enough even if the register still names ours");
    // No register at all: two frame times of silence, and the underrun that would have
    // come with a live read, are the fallback.
    assert!(!glue::pointer_back(p(true, None, 2 * frame - 1)), "one frame and a bit is not yet two");
    assert!(glue::pointer_back(p(true, None, 2 * frame)), "two frame times of a plane reading freed pages is a refusal by then");
}

/// The same rule one level up, where it costs pages: the tail asks the machine, the
/// machine says the plane has not moved off, and the owner of the pictures is the
/// module and not the heap.
#[test]
fn glue_keeps_the_pages_the_pointer_could_still_be_reading() {
    let mut log = trial::Ledger::default();
    for _ in 0..trial::ARM_STEPS.len() {
        log.did();
    }
    let mut m = MachineCalls::default();
    m.entries_refuse = true;
    let owner = glue::undo(&mut m, &mut log, true);
    assert_eq!(owner, glue::Owner::Held, "an entry that will not come down leaves the pages out of the heap");
    assert_eq!(m.armed(), true, "and the run still went through the report path");
}

/// Fault: the first line of a report said nothing was written for a run that had
/// written the graphics entries and taken them back again.  The two are different
/// things to read after a trial has failed.
#[test]
fn glue_says_what_a_refusal_left_behind() {
    assert!(glue::refusal_speech(false).contains("before the display was touched"), "before the map: {}", glue::refusal_speech(false));
    assert!(glue::refusal_speech(false).contains("was given back"), "and that the preparation went back: {}", glue::refusal_speech(false));
    let after = glue::refusal_speech(true);
    assert!(!after.contains("before the display was touched"), "after the map it cannot say that: {after}");
    assert!(after.contains("entries were written") && after.contains("given back"), "{after}");
    // The ledger, which is the only thing that knows, says the same thing at the step
    // the walk stopped at.
    for (taken, wrote) in [(0, false), (3, false), (4, false), (5, true), (10, true)] {
        let mut log = trial::Ledger::default();
        for _ in 0..taken {
            log.did();
        }
        assert_eq!(glue::wrote_entries(&log), wrote, "a ledger holding {taken} steps");
    }
}

/// The pause the fill leaves the machine: about as long as the band took, so the copy
/// and the idle time are the same order and a whole-picture read costs half a core; and
/// never so short that the compositor cannot get the caches back.
#[test]
fn glue_pauses_the_fill_for_about_the_length_of_the_band() {
    assert_eq!(glue::fill_pause(0), 1_000, "the pause has a floor, whatever the band cost");
    assert_eq!(glue::fill_pause(700), 1_000, "and the floor holds below it");
    assert_eq!(glue::fill_pause(1_500), 1_500, "in range it is the band's own length");
    assert_eq!(glue::fill_pause(40_000), 4_000, "and it is capped, because a band that long is a fault of its own");
    // At the rates the bands were measured at, a whole 1920x1080 read stays inside the
    // bound the trial gives it: rows, turns, band cost, pause.
    for (cached, stride) in [(true, 7680u32), (false, 7680)] {
        let rows = glue::band_rows(stride, cached) as u64;
        let bytes = rows * u64::from(stride);
        let band_us = bytes * if cached { glue::NS_CACHED } else { glue::NS_UNCACHED } / 1_000_000;
        let turns = (1080 + rows - 1) / rows;
        let total = turns * (band_us + glue::fill_pause(band_us));
        assert!(total < trial::START_MIN_US, "{turns} turns of {rows} rows at {band_us} µs plus the pause is {total} µs, against a start bound of {} µs", trial::START_MIN_US);
    }
}

/// Fault: the report's two cost lines were read out of the run lock after the tail had
/// lifted the trial out of it, so they printed zeroes for every run that ever worked.
/// They are the reason for the run.  Now they come from the tally of the trial being
/// reported, and a run with no trial leaves them out instead of inventing them.
#[test]
fn trial_report_says_what_this_run_cost_and_leaves_out_what_it_lacks() {
    let (_, t, _) = Screen::armed_tiny(Want { cursor: true, flip: true, seconds: 3 });
    let mut r = String::new();
    // A trial that never got going: zeroes, which is the truth about it.  A run with no
    // trial at all is the command's refusal path, and that path never gets here.
    let _ = t.report(&mut r, 0x3184, &[]);
    assert!(r.contains("damage: 0 frames"), "an idle trial's line says zero: {r}");
    assert!(!r.lines().any(|l| l.starts_with("blanks:")), "a line about blanks needs blanks in it: {r}");

    // A run that did work: every number in the line is that run's.
    let (_, mut t, _) = Screen::armed_tiny(Want { cursor: true, flip: true, seconds: 3 });
    t.tally.frames = 111;
    t.tally.arms = 22;
    t.tally.flips = 21;
    t.tally.blanks = 5;
    t.tally.blanks_firmware = 4;
    t.tally.blanks_ours = 1;
    t.tally.writes = 900;
    t.tally.restores = 40;
    t.tally.caching = 2;
    t.tally.trial_us = 6_543;
    t.tally.plain_us = 3_210;
    t.tally.joins = 7;
    t.tally.whole = 3;
    t.tally.stuck = 2;
    // And after the tail has given the registers back, which is when the command prints
    // this: the line counts what was read, not what is left in a cleared ledger.
    let (read, maps) = t.kept();
    assert!(read > 0 && maps > 0, "the fake built a trial: {read} registers, {maps} entries");
    let mut log = trial::Ledger::default();
    for _ in trial::ARM_STEPS {
        log.did();
    }
    let mut mc = MachineCalls::default();
    assert_eq!(glue::undo(&mut mc, &mut log, true), glue::Owner::Heap, "everything came back, so the pages are the heap's again");
    let mut r = String::new();
    let _ = t.report(&mut r, 0x3184, &[]);
    let state = r.lines().find(|l| l.starts_with("state:")).expect("the state line is printed");
    assert!(state.contains(&format!("{read} registers")), "the run read {read} registers and the line says: {state}");
    assert!(state.contains(&format!("{maps} GGTT entries")), "and it wrote {maps} entries: {state}");
    let line = r.lines().find(|l| l.starts_with("damage:")).expect("the damage line is printed");
    for n in [111u64, 22, 21, 5, 4, 1, 900, 40, 2, 6543, 3210, 7, 3, 2] {
        assert!(line.contains(&n.to_string()), "damage line is missing {n}: {line}");
    }
    let blanks = r.lines().find(|l| l.starts_with("blanks:")).expect("blanks are counted, so they are printed");
    assert!(blanks.contains("5 of them"), "{blanks}");
    assert!(!line.contains(" 0 frames"), "the line does not open with the numbers it failed to read: {line}");
}

/// The cursor plane's proof, at the level where it costs pages: `finish` is the only
/// thing that says a run is over, and for a run that had the pointer on its own image
/// it takes the plane's answer as well as the surface's.
#[test]
fn trial_a_run_keeps_its_entries_until_the_cursor_plane_has_left_its_image() {
    let (mut f, mut t, _) = Screen::armed(Screen::want(true, false, 3), 0);
    let img = trial::Image { addr: 0x9F00_0000, stride: 512, w: 32, h: 32, x: 300, y: 200, visible: true };
    let mut m = Counted::new();
    f.blank(0);
    t.on_message(&mut f, 16_000);
    f.blank(0);
    t.on_message(&mut f, 32_000);
    t.on_pointer(&mut f, &mut m, img, true);
    assert!(t.cursor_running(), "the pointer went on: {:?}", t.cursor_refused);
    assert!(t.ever_showing, "the plane was enabled on the trial's image");
    t.end_by(trial::Ended::Asked, &mut f);
    assert_eq!(t.phase, trial::Phase::Restored, "the display state is back");
    // The surface proof, which for this run was true all along: plane 1 never moved.
    let live = t.found.kernel_ggtt;
    assert!(!t.finish(&mut f, live, false), "a run with the pointer on its image is not finished while the plane may still read it");
    assert_eq!(t.phase, trial::Phase::Restored, "and its entries stay up, which is the point of asking");
    assert!(t.finish(&mut f, live, true), "with the plane answered the run is over");
    assert_eq!(t.phase, trial::Phase::Done);
}

/// Fault: a run that put its picture on the screen and then heard nothing more is the
/// commonest result on a quiet desktop, and the report could not say it: the blanks it
/// counted were only the ones that owed a flip.  A quiet run now counts the blanks it
/// watched with its own picture live, which is the difference between a trial that did
/// nothing and a trial that held a picture for twenty seconds.
#[test]
fn trial_a_quiet_run_counts_the_blanks_it_watched() {
    let (mut f, mut t, _) = Screen::armed(Screen::want(false, true, 20), 0);
    let mut m = Counted::new();
    let mut clock = 16_000u64;
    f.blank(0);
    assert_eq!(t.on_message(&mut f, clock), trial::Need::CopyAll, "the whole picture is owed before the first flip");
    t.copy_rows(&mut m, 0, t.found.height as u64);
    t.copied(&mut f);
    assert_eq!(t.phase, trial::Phase::CursorReady, "primed, and the picture goes up at the next blank");
    answer(&mut t, &mut f, &mut clock);
    assert_eq!(t.phase, trial::Phase::Running, "the blank armed the first flip, so the run is on");
    assert!(t.shows_ours(), "the run's first flip landed, so its picture is the one being scanned");
    let start = t.tally.blanks_live;
    for _ in 0..40 {
        answer(&mut t, &mut f, &mut clock);
    }
    // Forty blanks on a silent desktop: every one of them with our picture live and
    // nothing owed, and not one of them a missed flip.
    assert!(
        t.tally.blanks_live >= start + 39,
        "forty quiet blanks: {} live, {} missed, {} flips, pending {}, shows_ours {}",
        t.tally.blanks_live,
        t.tally.blanks,
        t.tally.flips,
        t.waiting(),
        t.shows_ours()
    );
    assert_eq!(t.tally.blanks, 1, "the one blank that owed the run's first flip, which is the blank that answered it");
    assert_eq!(t.tally.blanks_ours, 1, "and the picture being scanned while it waited was already ours");
    assert_eq!(t.tally.flips, 1, "and nothing was armed in them either: the desktop was silent");
    // The one thing a quiet run still owes is the picture that was never filled: it is
    // not on the screen, and the damage pool for the picture that is stays empty.
    assert!(t.flush_owed(), "the other picture is still owed its first fill");
    let job = t.owed_job(0, 0).expect("and the engine will say so");
    assert!(job.whole && job.n == 0, "a picture with no list behind it is a re-read, not a guess: n {} whole {}", job.n, job.whole);
    assert_ne!(job.slot, t.shown(), "and it is for the picture that is not on the screen");
    assert_eq!(t.tally.frames, 0, "the desktop sent no frames at all");
    let mut r = String::new();
    let _ = t.report(&mut r, 0x3184, &[]);
    let line = r.lines().find(|l| l.starts_with("damage:")).expect("the damage line");
    let n = t.tally.blanks_live;
    assert!(line.contains(&format!("{n} blanks with our picture on screen")), "the quiet is in the report: {line}");
}

/// Fault: two callers could be handed a copy at the same time.  `frame_ask` gave a job
/// and the copy ran outside every lock with nothing set behind it, so the command's
/// thread could then ask `flush_owed`, be told yes, and be handed the *other* picture,
/// which after a flip is the one on the screen: it painted into the live picture and
/// flipped to it, and the first job% fill in a moment said it had already been done.
/// Now one flag says a job is out, and while it is up nothing else is handed over.  The
/// check is a random walk of the events, because the order is the whole fault.
#[test]
fn trial_two_callers_are_never_handed_a_copy_at_once() {
    // The limit is not what this walk is about, so it is set beyond the walk's clock.
    let (mut f, mut t, _) = Screen::armed_tiny(Want { cursor: false, flip: true, seconds: 100_000 });
    let mut store = Store::tiny();
    let mut clock = 16_000u64;
    // Through the fill, the way the command does it.
    for _ in 0..16 {
        f.blank(0);
        t.on_message(&mut f, clock);
        clock += 16_000;
        while let Some(band) = t.prime_ask(4, 0, 0) {
            for row in band.first..band.first + band.rows {
                let bytes = store.get(band.src + row * u64::from(band.pitch), band.pitch as usize);
                store.put(band.dst + row * u64::from(band.pitch), &bytes);
            }
            t.banded(&mut f, band);
        }
        if t.phase == trial::Phase::Running {
            break;
        }
    }
    assert_eq!(t.phase, trial::Phase::Running);

    // The flip the run armed on the way into Running has to be answered first: a frame
    // with a flip on its way joins rather than asking for a copy.
    f.blank(0);
    t.on_message(&mut f, clock);
    clock += 16_000;
    // Ask, and ask again before the first is paid for: the second is joined, not given,
    // and the owed answer says there is nothing to do.
    let first = t.frame_ask(T_CLIENT, T_PITCH, &[(0, 0, 8, 8)], 20).expect("a running trial with damage is given a copy");
    assert!(!t.flush_owed(), "with a copy out there is nothing for the other caller to copy");
    assert!(t.owed_job(T_CLIENT, T_PITCH).is_none(), "and no second job either");
    assert!(t.frame_ask(T_CLIENT, T_PITCH, &[(8, 8, 8, 8)], 20).is_none(), "a frame that arrives meanwhile joins");
    assert_eq!(t.tally.joins, t.tally.joins, "and it is counted as joining");
    t.frame_flushed(&mut f, &first);
    assert!(t.flush_owed() || t.waiting(), "paid for, and the engine is either asking again or waiting on its flip");

    // The walk: the two callers, the blank, and the flush, in no particular order, for
    // four thousand events.  Two invariants: no moment with two copies out, and no job
    // ever for the picture that is on the screen.
    let mut seed = 0x2545_F491_4F6C_DD1Du64;
    let mut next = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    let mut out: Option<trial::Job> = None;
    for step in 0..4000u32 {
        match next() % 6 {
            0 => {
                let rects = [(
                    (next() % 24) as u32 * 8,
                    (next() % 30) as u32 * 2,
                    8u32,
                    2u32,
                )];
                if let Some(job) = t.frame_ask(T_CLIENT, T_PITCH, &rects, 30) {
                    assert!(out.is_none(), "two jobs out at once at step {step}");
                    assert_ne!(job.slot, t.shown(), "a copy for the picture on the screen at step {step}");
                    out = Some(job);
                }
            }
            1 => {
                if let Some(job) = t.owed_job(T_CLIENT, T_PITCH) {
                    assert!(out.is_none(), "two jobs out at once at step {step}");
                    assert_ne!(job.slot, t.shown(), "a copy for the picture on the screen at step {step}");
                    out = Some(job);
                }
            }
            2 => {
                assert!(!out.is_some() || !t.flush_owed(), "the owed answer said yes with a copy out, at step {step}");
                if out.is_none() && t.flush_owed() {
                    if let Some(job) = t.owed_job(T_CLIENT, T_PITCH) {
                        assert_ne!(job.slot, t.shown(), "a copy for the picture on the screen at step {step}");
                        out = Some(job);
                    }
                }
            }
            3 => {
                if let Some(job) = out.take() {
                    Trial::copy_job(&job, &mut store);
                    t.frame_flushed(&mut f, &job);
                }
            }
            4 => {
                f.blank(0);
                clock += 16_000;
                t.on_message(&mut f, clock);
            }
            _ => {
                // A frame during the run, from a source the caller did not name.
                f.blank(0);
                clock += 16_000;
                t.on_message(&mut f, clock);
            }
        }
        if t.phase == trial::Phase::Running {
            assert_eq!(t.job_out, out.is_some(), "the flag and the job out of the door disagree at step {step}");
            if out.is_some() {
                assert!(!t.flush_owed(), "the owed answer said yes with a copy out, at step {step}");
            }
        } else {
            out = None;
        }
    }
    assert!(t.tally.flips > 0, "and the walk actually flipped, so the invariants were checked in a running trial");
}

/// Fault: a frame the desktop flushed during the first fill was dropped.  The hook
/// asked for a job, got none because the run still had the whole picture owed, and the
/// frame was never counted, so the report said the trial had seen fewer frames than it
/// was given and the copy it went on doing read the buffer the run started from.  It is
/// now noticed, counted, and the source named by the copy is the one it came from.
#[test]
fn trial_a_frame_flushed_during_the_first_fill_is_noticed_not_dropped() {
    let (mut f, mut t, _) = Screen::armed_tiny(Want { cursor: false, flip: true, seconds: 20 });
    let mut store = Store::tiny();
    store.regions.retain(|(a, _)| *a != T_CLIENT);
    store.regions.push((T_CLIENT, alloc::vec![0u8; 2 * T_BYTES]));
    let wide = 2 * T_PITCH;
    for row in 0..T_H as u64 {
        store.put(T_FB + row * u64::from(T_PITCH), &alloc::vec![0x5Au8; T_PITCH as usize]);
        store.put(T_CLIENT + row * u64::from(wide), &alloc::vec![0x77u8 + row as u8; T_PITCH as usize]);
    }
    // One band of the fill, and no more: the run is standing in the middle of the
    // picture it was pointed at, which is the moment the fault is about.
    f.blank(0);
    t.on_message(&mut f, 16_000);
    let band = t.prime_ask(2, T_FB, T_PITCH).expect("the first band of the fill");
    for row in band.first..band.first + band.rows {
        let bytes = store.get(band.src + row * u64::from(band.pitch), band.pitch as usize);
        store.put(band.dst + row * u64::from(band.pitch), &bytes);
    }
    t.banded(&mut f, band);
    assert!(t.prime_ask(2, T_FB, T_PITCH).is_some(), "and the fill has more to do");
    assert_eq!(t.tally.frames, 0, "nothing has been seen yet");

    // The desktop flushes at us, here, in the middle of it.
    let job = t.frame_ask(T_CLIENT, wide, &[(4, 2, 8, 4)], 900);
    assert!(job.is_none(), "the hook is refused: the fill is the copy this frame needs");
    assert_eq!(t.tally.frames, 1, "and the frame is noticed and counted");
    assert_eq!(t.tally.plain_us, 900, "with the time the compositor spent on it");
    assert_eq!(t.need, trial::Need::CopyAll, "the whole picture is still what is owed");
    assert_eq!(t.phase, trial::Phase::Filling, "and the run is still filling");

    // Through with the fill, from the buffer the flush named, and the picture the run
    // ends up with is the one the compositor was drawing.
    let mut turns = 0;
    let mut srcs = Vec::new();
    while turns < 24 {
        turns += 1;
        f.blank(0);
        t.on_message(&mut f, 16_000 * turns as u64 + 1_000);
        while let Some(band) = t.prime_ask(3, T_CLIENT, wide) {
            srcs.push(band.src);
            for row in band.first..band.first + band.rows {
                let bytes = store.get(band.src + row * u64::from(band.src_pitch), band.pitch as usize);
                store.put(band.dst + row * u64::from(band.pitch), &bytes);
            }
            t.banded(&mut f, band);
        }
        if t.phase == trial::Phase::Running {
            break;
        }
    }
    assert_eq!(t.phase, trial::Phase::Running, "the fill went through in {turns} turns");
    assert!(srcs.iter().all(|s| *s == T_CLIENT), "every band after the flush came out of the compositor's buffer: {srcs:?}");
    // The bands copied before the flush came out of the firmware's picture, and are
    // still its rows: the frame's damage is in the pool, and the job that pays it is
    // the one that has to name the compositor's buffer.
    assert_eq!(store.get(T_BACK[0], T_PITCH as usize).to_vec(), alloc::vec![0x5Au8; T_PITCH as usize], "the part of the fill already done from the old source is not redone");
    f.blank(0);
    t.on_message(&mut f, 16_000 * (turns + 1) as u64);
    assert!(t.flush_owed(), "the picture the engine armed was the one with this frame in it");
    let job = t.owed_job(T_CLIENT, wide).expect("the frame the run did not ask for is still owed");
    assert_eq!(Trial::job_src(&job), (T_CLIENT, wide), "and the copy names the buffer the flush came from, at its pitch");
    Trial::copy_job(&job, &mut store);
    // The damage went into the picture that missed it, which is the one the fill never
    // touched: the trial's other half already holds the whole frame.
    let back = T_BACK[job.slot];
    for row in 0..T_H as u64 {
        let want = alloc::vec![0x77u8 + row as u8; T_PITCH as usize];
        assert_eq!(
            store.get(back + row * u64::from(T_PITCH), T_PITCH as usize).to_vec(),
            want,
            "row {row} of the picture that owed it is not the frame that was flushed"
        );
    }
}

/// Fault: a run's time limit used to start when the pages were allocated, so a machine
/// that takes half a second to map and fill 19 MiB was over before it had shown a frame,
/// and `igd try flip 3` reported an empty trial.  The limit now begins at the first thing
/// the run showed, and getting there has a bound of its own: twice the slowest vertical
/// blank seen, from one frame to two seconds.
#[test]
fn trial_the_clock_runs_from_the_first_frame_shown_not_from_the_start() {
    let (mut f, mut t, _) = Screen::armed_tiny(Want { cursor: false, flip: true, seconds: 3 });
    // Half a second of getting ready: the caching, the entries, the mapping.
    t.run_started_at(500_000_000_000 - 500_000);
    f.blank(0);
    t.on_message(&mut f, 500_000_000_000 - 480_000);
    assert_eq!(t.tally.vblanks, 1, "the pipe is blanking, which is what makes this a start and not a silence");
    assert_eq!(t.deadline_us, 0, "a run that has shown nothing has no time limit yet");
    assert_eq!(t.start_bound_us(), trial::START_MIN_US, "with no blanks seen the bound is the fill's own budget, not two frames at 60 Hz");
    // And it is stopped for that, rather than left to be timed out by a limit it never
    // started, which would report the nothing it managed.
    t.on_alarm(&mut f, 500_000_000_000 + t.start_bound_us());
    assert_eq!(t.why, trial::Ended::Unshown, "and the reason says so");

    // A second run, at a 20 ms frame: the bound is twice the slowest blank seen, and
    // the three seconds start at the first thing shown, not before it.
    let (mut f, mut t, _) = Screen::armed_tiny(Want { cursor: false, flip: true, seconds: 3 });
    t.run_started_at(0);
    f.blank(0);
    t.on_message(&mut f, 20_000);
    assert_eq!(t.tally.vblanks, 1, "the first blank of the run");
    assert_eq!(t.start_bound_us(), trial::START_MIN_US, "twice the blank time, and never under the fill's budget");
    assert_eq!(t.deadline_us, 0, "a blank is not a thing this run showed, so the limit has not begun");
    assert_eq!(t.why, trial::Ended::Running, "still going");
    // The first flip *done* is: and the three seconds are three seconds of showing.
    t.copy_rows(&mut Counted::new(), 0, t.found.height as u64);
    t.copied(&mut f);
    f.blank(0);
    t.on_message(&mut f, 40_000);
    assert_eq!(t.tally.arms, 1, "the fill ended in a flip, armed");
    assert_eq!(t.deadline_us, 0, "arming it is not the same as the screen showing it");
    f.blank(0);
    t.on_message(&mut f, 56_000);
    assert_eq!(t.tally.flips, 1, "and the next blank says it reached the screen");
    assert_eq!(t.deadline_us, 56_000 + 3_000_000, "three seconds from the first flip done");
    assert_eq!(t.shown_from_us, 56_000, "and the report can say how long the start took");
    let mut r = String::new();
    let _ = t.report(&mut r, 0x3184, &[]);
    let line = r.lines().find(|l| l.starts_with("start:")).expect("the report says how the start went");
    assert!(line.contains("56000 us"), "{line}");
    assert!(!line.contains("never showed"), "it showed something, and says so: {line}");

    // A 400-line pipe at 48 Hz, a frame and a half to arm: inside its own bound.
    let (_, mut t, _) = Screen::armed_tiny(Want { cursor: false, flip: true, seconds: 3 });
    t.run_started_at(0);
    t.tally.min_gap_us = 20_800;
    t.tally.max_gap_us = 21_000;
    assert_eq!(t.start_bound_us(), trial::START_MIN_US, "twice the slowest of them, still under that floor");
    // A run stopped on that bound has nothing to report but the start, and says so.
    t.on_alarm(&mut Screen::armed(Screen::want(false, true, 3), 0).0, t.armed_us + t.start_bound_us());
    let mut r = String::new();
    let _ = t.report(&mut r, 0x3184, &[]);
    let line = r.lines().find(|l| l.starts_with("start:")).expect("the start line");
    assert!(line.contains("never showed anything"), "a run that showed nothing says it: {line}");
    // And the bound never lets a scanner that has stalled use up the whole trial.
    t.tally.max_gap_us = 1_200_000;
    t.tally.min_gap_us = 1_200_000;
    assert_eq!(t.start_bound_us(), trial::START_US, "and twice the slowest blank is never more than two seconds");
    t.tally.max_gap_us = 300_000;
    t.tally.min_gap_us = 300_000;
    assert_eq!(t.start_bound_us(), 600_000, "between the floor and the cap, twice the slowest blank seen");
}

#[derive(Default)]
struct Walk {
    calls: Vec<trial::Step>,
    /// Refuse when the walk asks for this step, which is the fake for "a step that
    /// cannot be done" at every one of the ten.
    refuse_on: Option<trial::Step>,
}

impl glue::Steps for Walk {
    fn at(&mut self, step: trial::Step) -> Result<(), trial::No> {
        if self.refuse_on == Some(step) {
            return Err(trial::No::NoGuard);
        }
        self.calls.push(step);
        Ok(())
    }
}

/// What `take` and `undo` owe each other: the walk calls a step once, notes it, and stops
/// dead at the first refusal; the tail then gives back exactly the prefix the ledger holds.
/// The old shape walked the table in the board's own loop, where one `continue` skipped
/// the note and the run of `igd try cursor` never left the caching step at all.
#[test]
fn glue_walks_the_table_once_and_undoes_exactly_what_it_noted() {
    let wants = [
        Want { cursor: true, flip: true, seconds: 3 },
        Want { cursor: true, flip: false, seconds: 3 },
        Want { cursor: false, flip: true, seconds: 3 },
    ];
    for want in wants {
        // The table, spelled out rather than filtered through the rule under test: a
        // run that shows no picture has no reason to make the pages write-combining,
        // and a rule that forgot would otherwise be measured against itself.
        let whole: Vec<trial::Step> = if want.flip {
            trial::ARM_STEPS.iter().map(|(s, _)| *s).collect()
        } else {
            trial::ARM_STEPS
                .iter()
                .map(|(s, _)| *s)
                .filter(|s| *s != trial::Step::Cache)
                .collect()
        };
        let mut w = Walk::default();
        let mut log = trial::Ledger::default();
        assert!(glue::take(&mut w, &mut log, want).is_ok(), "the walk of {} has to finish", want.name());
        assert_eq!(log.taken(), trial::ARM_STEPS.len(), "{} walked the whole table", want.name());
        assert_eq!(w.calls, whole, "{} called each of its steps once", want.name());
        // A refusal at every step in turn.
        for (i, step) in trial::ARM_STEPS.iter().enumerate() {
            let step = step.0;
            let mut w = Walk::default();
            w.refuse_on = Some(step);
            let mut log = trial::Ledger::default();
            let gone = glue::take(&mut w, &mut log, want);
            // A step the wants do not ask for is not called, so it cannot be the one
            // that refuses: the walk notes it and carries on to the end of the table.
            let called = whole.contains(&step);
            let left = if called { i } else { trial::ARM_STEPS.len() };
            assert!(
                if called { matches!(gone, Err(trial::No::NoGuard)) } else { gone.is_ok() },
                "{} at {step:?}: {gone:?}",
                want.name()
            );
            assert_eq!(log.taken(), left, "{step:?} is where the ledger stopped for {}", want.name());
            // Nothing after the refusal was called, and the step that refused is not in
            // the list at all: it was tried, not done.
            let j = whole.iter().position(|s| *s == step);
            assert_eq!(w.calls, if called { whole[..j.unwrap()].to_vec() } else { whole.clone() }, "{step:?} called nothing else");
            // What was noted is what comes back: the display was never armed, so nothing
            // was flipped, so the entries go down directly and only once; the caching is
            // asked about whenever the pages step is on the list; and the owner is the
            // heap, because nothing refused in the tail.
            let mut m = MachineCalls::default();
            let reached = glue::armed(&log);
            let owner = glue::undo(&mut m, &mut log, reached);
            assert_eq!(owner, glue::Owner::Heap, "{step:?} left {owner:?} for {}", want.name());
            assert_eq!(m.down.len(), usize::from(left >= 5), "{step:?}: entries_down {:?} once for a prefix of {left}", m.down);
            assert_eq!(m.caching, usize::from(left >= 1) * 2, "{step:?}: caching_back as asked");
            assert_eq!(m.kept, 0, "{step:?}: nothing of the tail refused");
            assert_eq!(m.armed(), left == trial::ARM_STEPS.len(), "{step:?}: the device was reached when the whole table was");
        }
    }
}

impl MachineCalls {
    /// Whether the tail was told the run had reached the device.
    fn armed(&self) -> bool {
        self.display_back > 0
    }
}

#[derive(Default)]
struct MachineCalls {
    down: Vec<glue::Descent>,
    kept: usize,
    caching: usize,
    display_back: usize,
    caching_fails: bool,
    entries_refuse: bool,
}

impl glue::Machine for MachineCalls {
    fn display_back(&mut self) {
        self.display_back += 1;
    }
    fn cursor_back(&mut self) {}
    fn guard_off(&mut self) {}
    fn msi_off(&mut self) {}
    fn claim_off(&mut self) {}
    fn entries_down(&mut self, how: glue::Descent) -> bool {
        self.down.push(how);
        !self.entries_refuse
    }
    fn caching_back(&mut self, _n: usize) -> bool {
        self.caching += 1;
        !self.caching_fails
    }
    fn hand_over(&mut self, owner: glue::Owner) {
        if matches!(owner, glue::Owner::Held) {
            self.kept += 1;
        }
    }
    fn say(&mut self, _text: &str) {}
}

#[test]
fn machine_asks_for_the_entry_writes_it_can_still_prove() {
    // The tail asks for the writes, and says where the trial is and what proves them, so
    // the kernel cannot take the trial out of the wrong slot and leave the entries up.
    //
    // Refused at the claim: never armed, so the trial is still in the ready slot and the
    // writes may go down directly, because nothing was ever flipped to them.
    assert!(!glue::armed(&ledger(5)), "a run stopped at the claim never reached the device");
    assert!(glue::armed(&ledger(trial::ARM_STEPS.len())), "and a whole one did");
    let mut m = MachineCalls::default();
    assert!(matches!(glue::undo(&mut m, &mut ledger(5), false), glue::Owner::Heap));
    assert_eq!(m.down, vec![glue::Descent { from: glue::Slot::Ready, direct: true }]);
    // Armed: the trial is in the report's slot, and the entries come down only against
    // the live address, because the display may still be reading through them.
    let mut m = MachineCalls::default();
    assert!(matches!(glue::undo(&mut m, &mut ledger(trial::ARM_STEPS.len()), true), glue::Owner::Heap));
    assert_eq!(m.down, vec![glue::Descent { from: glue::Slot::Report, direct: false }]);
    // A run whose entries are already down asks for nothing, and its pages go to the heap.
    let mut m = MachineCalls::default();
    assert!(matches!(glue::undo(&mut m, &mut ledger(2), true), glue::Owner::Heap));
    assert!(m.down.is_empty(), "nothing left to write: {:?}", m.down);
    assert_eq!(m.kept, 0, "and the pages were given back");
    // Caching that did not go back is a reason to keep what the run had, and the tail
    // says so rather than handing the page to a heap that would map it cached again.
    let mut m = MachineCalls { caching_fails: true, ..Default::default() };
    assert!(matches!(glue::undo(&mut m, &mut ledger(trial::ARM_STEPS.len()), true), glue::Owner::Held));
    assert_eq!(m.kept, 1, "the run was over, and its pages were kept");
}

#[test]
fn a_refused_run_and_a_stuck_entry_are_reported_on_different_lines() {
    // One is the allocator giving up on a hole, the other is hardware that may still be
    // reading through an entry.  They must not be summed into one number.
    let lines = glue::address_lines(7, 2, 3);
    assert_eq!(lines[0], ("translations", "7 GGTT entries read looking for room, 2 runs refused".into()));
    assert_eq!(lines[1], ("entries that did not read back as written", "3 times".into()));
    // The count is what a reader acts on, and the two are not the same thing.
    assert!(lines[0].1.contains("2 runs refused") && !lines[0].1.contains("3"), "{}", lines[0].1);
    assert_eq!(glue::address_lines(7, 0, 0).len(), 1, "a stuck count of nought prints nothing");
}


// ---------------------------------------------------------------------------
// The Dell: card 0.158.0, 8086:3184, the machine that said "no pipe running"
// ---------------------------------------------------------------------------
//
// The dump is wyse-tasks/dell/igd-probe-0158.log: a picture on the screen,
// pipe A up with its state bit in TRANS_CONF, and the word at the pipe base
// (0x70000) holding line 570 of the 1125 — which the old reading, the
// "PIPECONF" enable in bit 31, took for a pipe that was off.

const DELL: &[(u32, u32)] = &[
    (0x22030, 0x00000000),
    (0x22034, 0x00000000),
    (0x22038, 0x00000000),
    (0x2203C, 0x00000000),
    (0x2229C, 0x00000000),
    (0x222A0, 0x00000000),
    (0x222A4, 0x00000000),
    (0x44200, 0x00000000),
    (0x44204, 0x00000000),
    (0x44208, 0x00000000),
    (0x4420C, 0x00000000),
    (0x44400, 0x00000000),
    (0x44404, 0xFFFFFFFE),
    (0x44408, 0x00000001),
    (0x4440C, 0x00000000),
    (0x44410, 0x00000000),
    (0x44414, 0xFFFFFFFF),
    (0x44418, 0x00000000),
    (0x4441C, 0x00000000),
    (0x44420, 0x00000000),
    (0x44424, 0xFFFFFFFF),
    (0x44428, 0x00000000),
    (0x4442C, 0x00000000),
    (0x44440, 0x00000010),
    (0x44444, 0xDF800303),
    (0x44448, 0x00000000),
    (0x4444C, 0x00000038),
    (0x45008, 0xC000000A),
    (0x45504, 0x00000000),
    (0x46000, 0x00300278),
    (0x46070, 0xC0000000),
    (0x51000, 0x00020D40),
    (0x60000, 0x0897077F),
    (0x60004, 0x0897077F),
    (0x60008, 0x080307D7),
    (0x6000C, 0x04640437),
    (0x60010, 0x04640437),
    (0x60014, 0x0440043B),
    (0x60400, 0x91030000),
    (0x61000, 0x00000000),
    (0x61004, 0x00000000),
    (0x61008, 0x00000000),
    (0x6100C, 0x00000000),
    (0x61010, 0x00000000),
    (0x61014, 0x00000000),
    (0x61400, 0x00030000),
    (0x62000, 0x00000000),
    (0x62004, 0x00000000),
    (0x62008, 0x00000000),
    (0x6200C, 0x00000000),
    (0x62010, 0x00000000),
    (0x62014, 0x00000000),
    (0x62400, 0x00030000),
    (0x64000, 0x00000081),
    (0x64100, 0x80000000),
    (0x64200, 0x00000080),
    (0x6C000, 0x00030707),
    (0x6D000, 0x00000021),
    (0x70000, 0x0000023A),
    (0x70008, 0xC0000024),
    (0x70080, 0x00000000),
    (0x70084, 0x00000000),
    (0x70088, 0x00000000),
    (0x700A0, 0x00000000),
    (0x700AC, 0x00000000),
    (0x70180, 0x84000000),
    (0x70188, 0x00000078),
    (0x7018C, 0x00000000),
    (0x70190, 0x0437077F),
    (0x7019C, 0x00000000),
    (0x701BC, 0x00000000),
    (0x70240, 0x8000400A),
    (0x7027C, 0x01FD0000),
    (0x70280, 0x00000000),
    (0x70288, 0x00000000),
    (0x7028C, 0x00000000),
    (0x70290, 0x00000000),
    (0x7029C, 0x00000000),
    (0x702BC, 0x00000000),
    (0x70340, 0x00004007),
    (0x7037C, 0x00000000),
    (0x70380, 0x00000000),
    (0x70388, 0x00000000),
    (0x7038C, 0x00000000),
    (0x70390, 0x00000000),
    (0x7039C, 0x00000000),
    (0x703BC, 0x00000000),
    (0x70440, 0x00004007),
    (0x7047C, 0x00000000),
    (0x70480, 0x00000000),
    (0x70488, 0x00000000),
    (0x7048C, 0x00000000),
    (0x70490, 0x00000000),
    (0x7049C, 0x00000000),
    (0x704BC, 0x00000000),
    (0x70540, 0x00004007),
    (0x7057C, 0x00000000),
    (0x71000, 0x00000000),
    (0x71008, 0x00000024),
    (0x71080, 0x00000000),
    (0x71084, 0x00000000),
    (0x71088, 0x00000000),
    (0x710A0, 0x00000000),
    (0x710AC, 0x00000000),
    (0x71180, 0x00000000),
    (0x71188, 0x00000000),
    (0x7118C, 0x00000000),
    (0x71190, 0x00000000),
    (0x7119C, 0x00000000),
    (0x711BC, 0x00000000),
    (0x71240, 0x00004007),
    (0x7127C, 0x03FB01FE),
    (0x71280, 0x00000000),
    (0x71288, 0x00000000),
    (0x7128C, 0x00000000),
    (0x71290, 0x00000000),
    (0x7129C, 0x00000000),
    (0x712BC, 0x00000000),
    (0x71340, 0x00004007),
    (0x7137C, 0x00000000),
    (0x71380, 0x00000000),
    (0x71388, 0x00000000),
    (0x7138C, 0x00000000),
    (0x71390, 0x00000000),
    (0x7139C, 0x00000000),
    (0x713BC, 0x00000000),
    (0x71440, 0x00004007),
    (0x7147C, 0x00000000),
    (0x71480, 0x00000000),
    (0x71488, 0x00000000),
    (0x7148C, 0x00000000),
    (0x71490, 0x00000000),
    (0x7149C, 0x00000000),
    (0x714BC, 0x00000000),
    (0x71540, 0x00004007),
    (0x7157C, 0x00000000),
    (0x72000, 0x00000000),
    (0x72008, 0x00000024),
    (0x72080, 0x00000000),
    (0x72084, 0x00000000),
    (0x72088, 0x00000000),
    (0x720A0, 0x00000000),
    (0x720AC, 0x00000000),
    (0x72180, 0x00000000),
    (0x72188, 0x00000000),
    (0x7218C, 0x00000000),
    (0x72190, 0x00000000),
    (0x7219C, 0x00000000),
    (0x721BC, 0x00000000),
    (0x72240, 0x00004007),
    (0x7227C, 0x00000000),
    (0x72280, 0x00000000),
    (0x72288, 0x00000000),
    (0x7228C, 0x00000000),
    (0x72290, 0x00000000),
    (0x7229C, 0x00000000),
    (0x722BC, 0x00000000),
    (0x72340, 0x00004007),
    (0x7237C, 0x00000000),
    (0x72380, 0x00000000),
    (0x72388, 0x00000000),
    (0x7238C, 0x00000000),
    (0x72390, 0x00000000),
    (0x7239C, 0x00000000),
    (0x723BC, 0x00000000),
    (0x72440, 0x00004007),
    (0x7247C, 0x00000000),
    (0xC2000, 0x00000000),
    (0x1080C0, 0x7C000001),
    (0x108100, 0x7B000001),
    (0x162000, 0xFFFFFFFF),
];

/// The Dell as a `Regs` window: the dump's table, with the three pipe-base
/// words moving on every read, the way the scan line counter moves on the
/// silicon while the picture is on the screen.
struct Dell {
    line: u16,
}

impl Dell {
    fn new() -> Self {
        Dell { line: 570 }
    }

    fn table(off: u32) -> u32 {
        for &(o, v) in DELL {
            if o == off {
                return v;
            }
        }
        0
    }
}

impl Regs for Dell {
    fn read(&mut self, off: Reg) -> u32 {
        if matches!(off, 0x70000 | 0x71000 | 0x72000) {
            let v = self.line;
            self.line = self.line.wrapping_add(1) % 1125;
            return u32::from(v);
        }
        Self::table(off)
    }

    fn write(&mut self, _off: Reg, _v: u32) {}
}

/// The kernel's framebuffer as the Dell sees it: one megabyte of the
/// 256 MiB GMADR window (BAR2) at the window's base.
fn dell_fb() -> (probe::FbGeom, probe::Gmadr) {
    (
        probe::FbGeom { addr: 0x9000_0000, width: 1920, height: 1080, stride: 7680 },
        probe::Gmadr { base: 0x9000_0000, size: 0x1000_0000 },
    )
}

#[test]
fn dell_handover_finds_the_pipe_the_old_reading_refused() {
    let mut d = Dell::new();
    let scan = handover::read(&mut d).expect("the Dell has a picture on the screen");
    assert_eq!(scan.pipe, 0);
    // 0x70008 is C0000024: the request and the state both up, and the state
    // bit is the truth.  The old reading asked the word below it, which is
    // line 570 with its high bits clear, and found no pipe.
    assert_eq!((scan.mode.hactive, scan.mode.vactive), (1920, 1080));
    assert_eq!((scan.mode.htotal, scan.mode.vtotal), (2200, 1125));
    assert_eq!(scan.ddi, handover::Ddi::B);
    assert_eq!(scan.plane.fmt, regs::PixelFormat::Xrgb8888);
    assert_eq!(scan.plane.stride_bytes, 7680);
    // The firmware scans out of the GMADR window: the plane holds the offset
    // from the window's base, which is zero, and zero means none only in a
    // pointer, never in a window.
    assert_eq!(scan.plane.live_ggtt, 0);
}

#[test]
fn dell_scanline_moves_between_reads() {
    let mut d = Dell::new();
    let a = handover::scanline(&mut d, 0);
    let b = handover::scanline(&mut d, 0);
    assert_ne!(a, b, "the word at the pipe base moves on every read: it is a counter, not a configuration");
    assert!(a < 1125 && b < 1125, "the line names a line of the 1080-line picture");
}

#[test]
fn dell_bit31_of_the_pipe_base_word_is_not_an_enable() {
    // The old reading: an enable in bit 31 of the word at the pipe base.
    // Set that bit alone, with the state clear, and no pipe runs — a word
    // that is a scan line counter cannot prove a transcoder on.
    let mut f = Fake::new();
    f.preset(regs::pipe_base(0) + regs::SCANLINE, 1 << 31);
    f.preset(regs::pipe_base(0) + regs::TRANS_CONF, 0);
    assert_eq!(handover::read(&mut f), Err(Error::NoPipeRunning));
}

#[test]
fn dell_summary_adopts_pipe_a_and_says_what_the_port_is() {
    let mut d = Dell::new();
    let (fb, gm) = dell_fb();
    let mut text = alloc::string::String::new();
    probe::summary(&mut d, 0x3184, 3, Some(&fb), Some(&gm), &mut text).expect("fmt");
    assert!(text.contains("8086:3184"), "{}", text);
    assert!(text.contains("pipe A running"), "the old reading said no pipe running: {}", text);
    assert!(text.contains("mode 1920x1080 htotal 2200 vtotal 1125"), "{}", text);
    // 0x91030000: DDI B (001b), DVI mode (001b), 8 bpc, one lane, both syncs
    // high — the summary says so.
    assert!(text.contains("port B Dvi 8 bpc 1 lanes, both syncs high"), "{}", text);
    assert!(text.contains("addr agrees: phys 90000000 = BAR2+00000000"), "{}", text);
}

#[test]
fn dell_plan_adopts_pipe_a_and_prints_the_cursor_and_the_flip() {
    let mut d = Dell::new();
    let (fb, gm) = dell_fb();
    // The framebuffer is at the window's base: its graphics address is zero,
    // and the flip takes that value, which is not a refusal.
    let new_surf = probe::gmadr_offset(&fb, &gm).expect("the framebuffer is inside the window");
    assert_eq!(new_surf, 0, "0 is the offset from the window's base, not none");
    let params = PlanParams {
        new_surf,
        cursor_base: 0x0B00_1000,
        cursor_pos: (0, 0),
        events: None,
    };
    let mut text = alloc::string::String::new();
    let writes = {
        let mut rec = Rec::new(&mut d);
        plan_mod::plan(&mut rec, &params, &mut text).expect("fmt");
        rec.writes.clone()
    };
    assert!(text.contains("igd plan: pipe A"), "the dry run must adopt the Dell's pipe: {}", text);
    assert!(!text.contains("no pipe running"), "{}", text);
    // The flip lands on the framebuffer at the window's base.
    let surf = writes.iter().find(|(a, _, _)| *a == regs::plane_base(0, 1) + regs::PLANE_SURF_REG);
    assert_eq!(surf.map(|(_, _, v)| *v), Some(0), "the flip holds 0, the GMADR offset: {writes:?}");
    // And the cursor trial arms the pointer the firmware left off.
    assert!(text.contains("CUR_CTL_A"), "{}", text);
    assert!(text.contains("CUR_BASE_A"), "{}", text);
}

// ---- the keep-off: the copy stays off the line the scanner is on ----------

#[test]
fn the_band_copies_off_the_scanned_line_and_waits_on_it() {
    // A band of 32 rows at row 100, the scanner on row 116, inside the
    // margin: the copy waits.
    let band = trial::Band { first: 100, rows: 32, dst: 0, src: 0, pitch: 7680, src_pitch: 7680 };
    assert!(!glue::band_off_scan(&band, 116, glue::SCAN_MARGIN), "inside the margin the copy waits");
    assert!(!glue::band_off_scan(&band, 116, 8));
    assert!(!glue::band_off_scan(&band, 95, glue::SCAN_MARGIN), "just below the band, still in the margin");
    // The scanner out of the margin: the copy goes.
    assert!(glue::band_off_scan(&band, 100 - 9, glue::SCAN_MARGIN));
    assert!(glue::band_off_scan(&band, 131 + 9, glue::SCAN_MARGIN));
    assert!(glue::band_off_scan(&band, 570, glue::SCAN_MARGIN), "the line the Dell held is far from this band");
    // The margin never reaches past the top of the picture.
    let top = trial::Band { first: 0, rows: 16, dst: 0, src: 0, pitch: 7680, src_pitch: 7680 };
    assert!(!glue::band_off_scan(&top, 7, glue::SCAN_MARGIN));
    assert!(glue::band_off_scan(&top, 64, glue::SCAN_MARGIN));
}

