use std::cell::RefCell;
use std::collections::VecDeque;

use crate::ili9486::{self, Word, cmd, data};
use crate::spi::{Bcm, Dev, DwSsi, Regs, bcm, dw};
use crate::xpt2046::{self, Cal};

#[derive(Default)]
struct DwModel {
    regs: [u32; 32],
    log: Vec<(usize, u32)>,
    tx: Vec<u32>,
    rx: VecDeque<u32>,
    answers: VecDeque<u32>,
    full_reads: u32,
}

struct Dw(RefCell<DwModel>);

impl Regs for &Dw {
    fn read(&self, off: usize) -> u32 {
        let mut m = self.0.borrow_mut();
        match off {
            dw::SR => {
                let mut sr = dw::SR_TFE | dw::SR_TFNF;
                if !m.rx.is_empty() {
                    sr |= dw::SR_RFNE;
                }
                sr
            }
            dw::TXFLR => {
                if m.full_reads > 0 {
                    m.full_reads -= 1;
                    dw::FIFO
                } else {
                    0
                }
            }
            dw::RXFLR => m.rx.len() as u32,
            dw::DR => m.rx.pop_front().unwrap_or(0),
            _ => m.regs[off / 4],
        }
    }

    fn write(&self, off: usize, value: u32) {
        let mut m = self.0.borrow_mut();
        m.log.push((off, value));
        if off == dw::DR {
            assert_eq!(m.regs[dw::SSIENR / 4], 1, "data written while the SSI is disabled");
            assert_ne!(m.regs[dw::SER / 4], 0, "data written with no slave selected");
            m.tx.push(value);
            if (m.regs[dw::CTRLR0 / 4] >> 8) & 3 == 0 {
                let a = m.answers.pop_front().unwrap_or(0xFF);
                m.rx.push_back(a);
            }
            return;
        }
        if matches!(off, dw::CTRLR0 | dw::BAUDR) {
            assert_eq!(m.regs[dw::SSIENR / 4], 0, "CTRLR0 and BAUDR change only while the SSI is disabled");
        }
        m.regs[off / 4] = value;
    }
}

fn dw() -> Dw {
    Dw(RefCell::new(DwModel::default()))
}

#[test]
fn dw_lcd_frames_are_16_bit_transmit_only() {
    let model = dw();
    let mut b = DwSsi::new(&model, 200_000_000, 16_000_000, 1_000_000);
    b.reset();
    assert!(b.send16([0x002A, 0x0001, 0xF800].into_iter()));
    let m = model.0.borrow();
    let c = m.regs[dw::CTRLR0 / 4];
    assert_eq!((c >> 16) & 0x1F, 15);
    assert_eq!(c & 0xF, 15);
    assert_eq!((c >> 8) & 3, 1);
    assert_eq!(m.regs[dw::BAUDR / 4], 14);
    assert_eq!(m.tx, vec![0x002A, 0x0001, 0xF800]);
    let first_enable = m.log.iter().position(|&(o, v)| o == dw::SSIENR && v == 1).unwrap();
    let ctrl = m.log.iter().position(|&(o, _)| o == dw::CTRLR0).unwrap();
    let baud = m.log.iter().position(|&(o, _)| o == dw::BAUDR).unwrap();
    assert!(ctrl < first_enable && baud < first_enable);
}

#[test]
fn dw_divider_is_even_and_not_faster_than_asked() {
    assert_eq!(dw::baud(200_000_000, 16_000_000), 14);
    assert_eq!(dw::baud(200_000_000, 100_000_000), 2);
    assert_eq!(dw::baud(200_000_000, 300_000_000), 2);
    assert_eq!(dw::baud(200_000_000, 1_000_000), 200);
    for hz in [1_000_000u32, 7_000_000, 16_000_000, 20_000_000, 33_000_000] {
        let d = dw::baud(200_000_000, hz);
        assert_eq!(d % 2, 0);
        assert!(200_000_000 / d <= hz);
    }
}

#[test]
fn dw_waits_for_fifo_room() {
    let model = dw();
    model.0.borrow_mut().full_reads = 3;
    let mut b = DwSsi::new(&model, 200_000_000, 16_000_000, 1_000_000);
    assert!(b.send16(0..40u16));
    assert_eq!(model.0.borrow().tx.len(), 40);
}

#[test]
fn dw_touch_reads_back_each_byte() {
    let model = dw();
    model.0.borrow_mut().answers = [0x00, 0x7F, 0xF8, 0x00].into_iter().collect();
    let mut b = DwSsi::new(&model, 200_000_000, 16_000_000, 1_000_000);
    b.select(Dev::Lcd);
    let mut rx = [0u8; 4];
    assert!(b.xfer8(&[xpt2046::X, 0, 0, 0], &mut rx));
    let m = model.0.borrow();
    let c = m.regs[dw::CTRLR0 / 4];
    assert_eq!((c >> 16) & 0x1F, 7);
    assert_eq!((c >> 8) & 3, 0);
    assert_eq!(m.regs[dw::BAUDR / 4], 200);
    assert_eq!(rx, [0x00, 0x7F, 0xF8, 0x00]);
    assert_eq!(xpt2046::value(rx[1], rx[2]), 4095);
}

#[derive(Default)]
struct BcmModel {
    cs: u32,
    clk: u32,
    log: Vec<(usize, u32)>,
    tx: Vec<u8>,
    rx: VecDeque<u8>,
    answers: VecDeque<u8>,
    sessions: Vec<(u32, u32, Vec<u8>)>,
}

struct Bc(RefCell<BcmModel>);

impl Regs for &Bc {
    fn read(&self, off: usize) -> u32 {
        let mut m = self.0.borrow_mut();
        match off {
            bcm::CS => {
                let mut v = m.cs | bcm::CS_TXD | bcm::CS_DONE;
                if !m.rx.is_empty() {
                    v |= bcm::CS_RXD;
                }
                v
            }
            bcm::FIFO => m.rx.pop_front().unwrap_or(0) as u32,
            bcm::CLK => m.clk,
            _ => 0,
        }
    }

    fn write(&self, off: usize, value: u32) {
        let mut m = self.0.borrow_mut();
        m.log.push((off, value));
        match off {
            bcm::CS => {
                if value & bcm::CS_CLEAR != 0 {
                    m.rx.clear();
                }
                let prev = m.cs;
                m.cs = value & !bcm::CS_CLEAR;
                if prev & bcm::CS_TA != 0 && value & bcm::CS_TA == 0 {
                    let tx = std::mem::take(&mut m.tx);
                    let s = (prev & 3, m.clk, tx);
                    m.sessions.push(s);
                }
            }
            bcm::CLK => {
                assert_eq!(m.cs & bcm::CS_TA, 0, "clock changed during a transfer");
                m.clk = value;
            }
            bcm::FIFO => {
                assert_ne!(m.cs & bcm::CS_TA, 0, "FIFO written without TA");
                m.tx.push(value as u8);
                let a = m.answers.pop_front().unwrap_or(0);
                m.rx.push_back(a);
            }
            _ => {}
        }
    }
}

#[test]
fn bcm_lcd_words_go_high_byte_first_on_ce0() {
    let model = Bc(RefCell::new(BcmModel::default()));
    let mut b = Bcm::new(&model, 250_000_000, 16_000_000, 1_000_000);
    assert!(b.send16([0x002C, 0xF81F].into_iter()));
    let m = model.0.borrow();
    assert_eq!(m.sessions.len(), 1);
    let (cs, clk, tx) = &m.sessions[0];
    assert_eq!(*cs, 0);
    assert_eq!(*clk, 16);
    assert_eq!(tx, &vec![0x00, 0x2C, 0xF8, 0x1F]);
    assert!(m.rx.is_empty(), "receive FIFO left full");
}

#[test]
fn bcm_touch_uses_ce1_and_slow_clock() {
    let model = Bc(RefCell::new(BcmModel::default()));
    model.0.borrow_mut().answers = [0, 0x40, 0x00, 0].into_iter().collect();
    let mut b = Bcm::new(&model, 500_000_000, 16_000_000, 1_000_000);
    let mut rx = [0u8; 4];
    assert!(b.xfer8(&[xpt2046::Y, 0, 0, 0], &mut rx));
    let m = model.0.borrow();
    let (cs, clk, tx) = &m.sessions[0];
    assert_eq!(*cs, 1);
    assert_eq!(*clk, 500);
    assert_eq!(tx, &vec![xpt2046::Y, 0, 0, 0]);
    assert_eq!(xpt2046::value(rx[1], rx[2]), 0x800);
}

#[test]
fn bcm_stream_keeps_ce0_down_across_rows() {
    let model = Bc(RefCell::new(BcmModel::default()));
    let mut b = Bcm::new(&model, 250_000_000, 16_000_000, 1_000_000);
    b.start_lcd();
    assert!(b.fill([1u16, 2].into_iter()));
    assert!(b.fill([3u16].into_iter()));
    assert!(b.finish());
    let m = model.0.borrow();
    assert_eq!(m.sessions.len(), 1);
    assert_eq!(m.sessions[0].2, vec![0, 1, 0, 2, 0, 3]);
}

#[test]
fn bcm_divider() {
    assert_eq!(bcm::cdiv(250_000_000, 16_000_000), 16);
    assert_eq!(bcm::cdiv(500_000_000, 16_000_000), 32);
    assert_eq!(bcm::cdiv(400_000_000, 16_000_000), 26);
}

#[test]
fn commands_and_parameters_are_16_bit_words_with_dc() {
    assert_eq!(cmd(0x2A), Word::Cmd(0x002A));
    assert!(!cmd(0x2A).dc());
    assert!(data(0x55).dc());
    assert_eq!(data(0xFF).bits(), 0x00FF);
}

#[test]
fn setup_sequence() {
    let s = ili9486::setup(ili9486::MODE_DEFAULT);
    assert_eq!(s, [cmd(0x3A), data(0x55), cmd(0x36), data(0x28), cmd(0x20), cmd(0x13)]);
    assert_eq!(ili9486::madctl(1), 0xE0);
    assert_eq!(ili9486::madctl(2 | ili9486::MODE_BGR), 0x68);
    assert_eq!(ili9486::setup(ili9486::MODE_INVERT)[4], cmd(0x21));
}

#[test]
fn window_covers_only_the_damage() {
    let w = ili9486::window(400, 300, 80, 20);
    assert_eq!(w, [cmd(0x2A), data(0x01), data(0x90), data(0x01), data(0xDF), cmd(0x2B), data(0x01), data(0x2C), data(0x01), data(0x3F), cmd(0x2C)]);
    let one = ili9486::window(0, 0, 1, 1);
    assert_eq!(one[3..5], [data(0), data(0)]);
}

#[test]
fn clipping_and_row_budget() {
    assert_eq!(ili9486::clip(-10, -5, 30, 20), Some(ili9486::Rect { x: 0, y: 0, w: 20, h: 15 }));
    assert_eq!(ili9486::clip(470, 310, 50, 50), Some(ili9486::Rect { x: 470, y: 310, w: 10, h: 10 }));
    assert_eq!(ili9486::clip(480, 0, 10, 10), None);
    assert_eq!(ili9486::clip(0, 0, 0, 10), None);
    assert_eq!(ili9486::rows_within(480, 16_384), 34);
    assert_eq!(ili9486::rows_within(10, 16_384), 320);
    assert_eq!(ili9486::rows_within(480, 100), 1);
}

#[test]
fn rgb565() {
    assert_eq!(ili9486::rgb565(0x00FF_0000), 0xF800);
    assert_eq!(ili9486::rgb565(0x0000_FF00), 0x07E0);
    assert_eq!(ili9486::rgb565(0x0000_00FF), 0x001F);
    assert_eq!(ili9486::rgb565(0xFFFF_FFFF), 0xFFFF);
    assert_eq!(ili9486::rgb565(0x0084_8484), 0x8430);
    assert_eq!(ili9486::test_pixel(0, 0), 0x0000);
    assert_eq!(ili9486::test_pixel(100, 100), 0xFFE0);
    assert_eq!(ili9486::test_pixel(479, 100), 0x0000);
}

#[test]
fn xpt2046_frame_overlaps_commands() {
    let mut tx = [0u8; 7];
    let n = xpt2046::frame(&[xpt2046::X, xpt2046::Y, xpt2046::Z1], &mut tx);
    assert_eq!(n, 7);
    assert_eq!(tx, [0xD0, 0, 0x90, 0, 0xB0, 0, 0]);
    let rx = [0, 0x12, 0x38, 0x7F, 0xF8, 0x00, 0x08];
    let mut v = [0u16; 3];
    xpt2046::answers(&rx, 3, &mut v);
    assert_eq!(v, [0x247, 0xFFF, 0x001]);
    assert_eq!(xpt2046::TEMP0 | xpt2046::REF_ON | xpt2046::ADC_ON, 0x87);
    assert_eq!(xpt2046::VBAT | xpt2046::REF_ON | xpt2046::ADC_ON, 0xA7);
}

#[test]
fn xpt2046_averaging_rejects_noise() {
    let mut a = [2000, 2003, 1998, 2001, 3900, 100, 2002];
    assert_eq!(xpt2046::settle(&mut a), Some(2001));
    let mut b = [100, 900, 1700, 2500, 3300, 4000, 50];
    assert_eq!(xpt2046::settle(&mut b), None);
    assert_eq!(xpt2046::settle(&mut [1, 2]), None);
}

#[test]
fn calibration_maps_corners() {
    let c = Cal { x0: 3900, x1: 200, y0: 3850, y1: 250, swap: true };
    assert_eq!(c.map(2000, 3900, 480, 320), (0, 164));
    assert_eq!(c.map(250, 200, 480, 320), (479, 319));
    let s = Cal { x0: 200, x1: 3900, y0: 300, y1: 3800, swap: false };
    assert_eq!(s.map(200, 300, 480, 320), (0, 0));
    assert_eq!(s.map(2050, 2050, 480, 320), (240, 160));
}

#[test]
fn calibration_from_three_taps() {
    let truth = Cal { x0: 3900, x1: 200, y0: 3850, y1: 250, swap: true };
    let inv = |sx: i32, sy: i32| {
        let a = truth.x0 + (truth.x1 - truth.x0) * sx / 480;
        let b = truth.y0 + (truth.y1 - truth.y0) * sy / 320;
        (b as u16, a as u16)
    };
    let m = xpt2046::MARGIN;
    let taps = [inv(m, m), inv(480 - m, m), inv(m, 320 - m)];
    let c = Cal::from_taps(taps, 480, 320).unwrap();
    assert!(c.swap);
    assert!((c.x0 - truth.x0).abs() <= 3 && (c.x1 - truth.x1).abs() <= 3);
    assert!((c.y0 - truth.y0).abs() <= 3 && (c.y1 - truth.y1).abs() <= 3);
    for (sx, sy) in [(10, 10), (240, 160), (470, 300)] {
        let (rx, ry) = inv(sx, sy);
        let (x, y) = c.map(rx, ry, 480, 320);
        assert!((x - sx).abs() <= 2 && (y - sy).abs() <= 2, "{sx},{sy} -> {x},{y}");
    }
    assert_eq!(Cal::from_taps([(2000, 2000), (2010, 2005), (1990, 2003)], 480, 320), None);
}

#[test]
fn detection_plausibility() {
    assert!(xpt2046::temperature_plausible(&[980, 990, 985]));
    assert!(!xpt2046::temperature_plausible(&[0, 0, 0]));
    assert!(!xpt2046::temperature_plausible(&[4095, 4095, 4095]));
    assert!(!xpt2046::temperature_plausible(&[700, 1200, 900]));
    assert_eq!(xpt2046::millivolts(983, 2500), 599);
}
