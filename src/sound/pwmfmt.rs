pub const PLLD_HZ: u32 = 500_000_000;
pub const PLLD_DIVISOR: u32 = 5;
pub const OVERSAMPLE: u32 = 4;
const MARGIN: f32 = 4.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Plan {
    pub clock: u32,
    pub range: u32,
    pub oversample: u32,
    pub rate: u32,
    pub actual: f64,
}

pub fn plan(clock: u32, rate: u32, oversample: u32) -> Plan {
    let os = oversample.max(1);
    let range = ((clock as u64 + (rate as u64 * os as u64) / 2) / (rate as u64 * os as u64)) as u32;
    let actual = clock as f64 / (range as f64 * os as f64);
    Plan { clock, range, oversample: os, rate, actual }
}

pub fn bits(range: u32) -> f64 {
    let mut b = 0.0;
    let mut r = range as f64;
    while r >= 2.0 {
        r /= 2.0;
        b += 1.0;
    }
    b + (r - 1.0)
}

pub struct Shaper {
    range: u32,
    mid: f32,
    span: f32,
    os: u32,
    prev: [f32; 2],
    e1: [f32; 2],
    e2: [f32; 2],
    seed: u32,
}

impl Shaper {
    pub fn new(range: u32, oversample: u32) -> Self {
        let r = range.max(16) as f32;
        Self { range: range.max(16), mid: r / 2.0, span: r / 2.0 - MARGIN, os: oversample.max(1), prev: [0.0; 2], e1: [0.0; 2], e2: [0.0; 2], seed: 0x1234_5678 }
    }

    pub fn words_per_frame(&self) -> usize {
        2 * self.os as usize
    }

    fn random(&mut self) -> f32 {
        self.seed ^= self.seed << 13;
        self.seed ^= self.seed >> 17;
        self.seed ^= self.seed << 5;
        (self.seed >> 8) as f32 / 16_777_216.0 - 0.5
    }

    fn quantise(&mut self, c: usize, v: f32) -> u32 {
        let dither = (self.random() + self.random()) * 0.5;
        let u = v - 2.0 * self.e1[c] + self.e2[c];
        let y = (u + dither + 0.5) as i32;
        let y = y.clamp(0, self.range as i32);
        let e = (y as f32 - u).clamp(-2.0, 2.0);
        self.e2[c] = self.e1[c];
        self.e1[c] = e;
        y as u32
    }

    pub fn fill(&mut self, pcm: &[i16], out: &mut [u32]) -> usize {
        let per = self.words_per_frame();
        let n = (pcm.len() / 2).min(out.len() / per);
        let os = self.os as usize;
        for i in 0..n {
            let cur = [pcm[2 * i] as f32 / 32768.0, pcm[2 * i + 1] as f32 / 32768.0];
            for k in 1..=os {
                let t = k as f32 / os as f32;
                for c in 0..2 {
                    let x = self.prev[c] + (cur[c] - self.prev[c]) * t;
                    let v = self.mid + x * self.span;
                    out[i * per + 2 * (k - 1) + c] = self.quantise(c, v);
                }
            }
            self.prev = cur;
        }
        n
    }
}
