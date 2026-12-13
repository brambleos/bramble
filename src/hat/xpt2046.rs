pub const START: u8 = 0x80;
pub const X: u8 = START | 0x50;
pub const Y: u8 = START | 0x10;
pub const Z1: u8 = START | 0x30;
pub const TEMP0: u8 = START | 0x04;
pub const VBAT: u8 = START | 0x24;
pub const REF_ON: u8 = 0x02;
pub const ADC_ON: u8 = 0x01;
pub const SAMPLES: usize = 7;
pub const PRESSURE_MIN: u16 = 120;

pub fn value(hi: u8, lo: u8) -> u16 {
    ((hi as u16) << 5 | (lo as u16) >> 3) & 0x0FFF
}

pub fn frame(cmds: &[u8], out: &mut [u8]) -> usize {
    let mut n = 0;
    for &c in cmds {
        out[n] = c;
        n += 1;
        out[n] = 0;
        n += 1;
    }
    out[n] = 0;
    n + 1
}

pub fn answers(rx: &[u8], count: usize, out: &mut [u16]) {
    for (i, slot) in out.iter_mut().enumerate().take(count) {
        *slot = value(rx[2 * i + 1], rx[2 * i + 2]);
    }
}

pub fn settle(samples: &mut [u16]) -> Option<u16> {
    if samples.len() < 3 {
        return None;
    }
    samples.sort_unstable();
    let mid = samples.len() / 2;
    let (a, b, c) = (samples[mid - 1] as u32, samples[mid] as u32, samples[mid + 1] as u32);
    if c - a > 48 {
        return None;
    }
    Some(((a + b + c) / 3) as u16)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Cal {
    pub x0: i32,
    pub x1: i32,
    pub y0: i32,
    pub y1: i32,
    pub swap: bool,
}

pub const CAL_DEFAULT: Cal = Cal { x0: 3900, x1: 200, y0: 3850, y1: 250, swap: true };

pub const MARGIN: i32 = 30;

impl Cal {
    pub fn map(&self, raw_x: u16, raw_y: u16, w: i32, h: i32) -> (i32, i32) {
        let (a, b) = if self.swap { (raw_y as i32, raw_x as i32) } else { (raw_x as i32, raw_y as i32) };
        let sx = scale(a, self.x0, self.x1, w);
        let sy = scale(b, self.y0, self.y1, h);
        (sx.clamp(0, w - 1), sy.clamp(0, h - 1))
    }

    pub fn from_taps(taps: [(u16, u16); 3], w: i32, h: i32) -> Option<Cal> {
        let [tl, tr, bl] = taps.map(|(x, y)| (x as i32, y as i32));
        let across = ((tr.0 - tl.0).abs(), (tr.1 - tl.1).abs());
        let down = ((bl.0 - tl.0).abs(), (bl.1 - tl.1).abs());
        let swap = across.1 > across.0;
        let pick = |p: (i32, i32), first: bool| if first != swap { p.0 } else { p.1 };
        let (ax, bx) = (pick(tl, true), pick(tr, true));
        let (ay, by) = (pick(tl, false), pick(bl, false));
        if (bx - ax).abs() < 400 || (by - ay).abs() < 300 || (swap && down.0 < down.1) || (!swap && down.1 < down.0) {
            return None;
        }
        let edge = |a: i32, b: i32, span: i32| {
            let per = (b - a) as i64 * 1000 / (span - 2 * MARGIN) as i64;
            let lo = a as i64 - per * MARGIN as i64 / 1000;
            let hi = b as i64 + per * MARGIN as i64 / 1000;
            (lo as i32, hi as i32)
        };
        let (x0, x1) = edge(ax, bx, w);
        let (y0, y1) = edge(ay, by, h);
        Some(Cal { x0, x1, y0, y1, swap })
    }
}

fn scale(v: i32, lo: i32, hi: i32, span: i32) -> i32 {
    if hi == lo {
        return 0;
    }
    ((v - lo) as i64 * span as i64 / (hi - lo) as i64) as i32
}

pub fn temperature_plausible(counts: &[u16]) -> bool {
    if counts.is_empty() {
        return false;
    }
    let lo = *counts.iter().min().unwrap_or(&0);
    let hi = *counts.iter().max().unwrap_or(&0);
    lo >= 500 && hi <= 1400 && hi - lo <= 64
}

pub fn millivolts(count: u16, vref_mv: u32) -> u32 {
    count as u32 * vref_mv / 4096
}
