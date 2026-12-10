use alloc::collections::VecDeque;
use alloc::vec::Vec;

pub const TAPS: usize = 16;
pub const MAX_TAPS: usize = 64;
pub const PHASES: usize = 64;
const PI: f64 = core::f64::consts::PI;

pub type Frame = [i16; 2];

pub fn floor(x: f64) -> f64 {
    let i = x as i64 as f64;
    if i > x { i - 1.0 } else { i }
}

pub fn sin(x: f64) -> f64 {
    let mut r = x - 2.0 * PI * floor(x / (2.0 * PI) + 0.5);
    if r > PI / 2.0 {
        r = PI - r;
    } else if r < -PI / 2.0 {
        r = -PI - r;
    }
    let r2 = r * r;
    r * (1.0 - r2 / 6.0 * (1.0 - r2 / 20.0 * (1.0 - r2 / 42.0 * (1.0 - r2 / 72.0 * (1.0 - r2 / 110.0 * (1.0 - r2 / 156.0 * (1.0 - r2 / 210.0)))))))
}

pub fn cos(x: f64) -> f64 {
    sin(x + PI / 2.0)
}

pub fn exp(x: f64) -> f64 {
    if x < -700.0 {
        return 0.0;
    }
    let x = x.min(700.0);
    let ln2 = core::f64::consts::LN_2;
    let k = floor(x / ln2 + 0.5);
    let r = x - k * ln2;
    let mut term = 1.0;
    let mut sum = 1.0;
    for n in 1..16 {
        term *= r / n as f64;
        sum += term;
    }
    let bits = ((k as i64 + 1023) as u64) << 52;
    sum * f64::from_bits(bits)
}

pub fn volume_gain(volume: f32) -> f32 {
    let v = volume.clamp(0.0, 1.0);
    v * v
}

fn window(u: f64) -> f64 {
    if u.abs() >= 1.0 {
        return 0.0;
    }
    0.42 + 0.5 * cos(PI * u) + 0.08 * cos(2.0 * PI * u)
}

fn sinc(x: f64) -> f64 {
    if x.abs() < 1e-9 { 1.0 } else { sin(PI * x) / (PI * x) }
}

pub struct Resampler {
    step: u64,
    pos: u64,
    taps: usize,
    table: Vec<f32>,
}

impl Resampler {
    pub fn new(from: u32, to: u32) -> Self {
        let from = from.max(1);
        let to = to.max(1);
        let step = ((from as u64) << 32) / to as u64;
        if from == to {
            return Self { step, pos: 0, taps: 0, table: Vec::new() };
        }
        let taps = (TAPS * (from as usize).div_ceil(to as usize)).min(MAX_TAPS);
        let half = taps / 2;
        let cutoff = 0.95 * (to as f64 / from as f64).min(1.0);
        let mut table = Vec::with_capacity((PHASES + 1) * taps);
        for p in 0..=PHASES {
            let f = p as f64 / PHASES as f64;
            let row: Vec<f64> = (0..taps)
                .map(|k| {
                    let x = k as f64 - (half - 1) as f64 - f;
                    cutoff * sinc(cutoff * x) * window(x / half as f64)
                })
                .collect();
            let sum: f64 = row.iter().sum();
            table.extend(row.iter().map(|c| (c / sum) as f32));
        }
        Self { step, pos: 0, taps, table }
    }

    pub fn passthrough(&self) -> bool {
        self.table.is_empty()
    }

    pub fn history(&self) -> usize {
        if self.passthrough() { 0 } else { self.taps / 2 - 1 }
    }

    pub fn tail(&self) -> usize {
        if self.passthrough() { 0 } else { self.taps / 2 }
    }

    pub fn prime(&self, fifo: &mut VecDeque<Frame>) {
        for _ in 0..self.history() {
            fifo.push_front([0, 0]);
        }
    }

    pub fn available(&self, fifo_len: usize) -> usize {
        let need = self.taps.max(1);
        if fifo_len < need {
            return 0;
        }
        let span = ((fifo_len - need) as u64) << 32 | 0xFFFF_FFFF;
        if span < self.pos {
            return 0;
        }
        ((span - self.pos) / self.step) as usize + 1
    }

    pub fn run(&mut self, fifo: &mut VecDeque<Frame>, out: &mut [[f32; 2]], gain: [f32; 2]) -> usize {
        let n = self.available(fifo.len()).min(out.len());
        let (gl, gr) = (gain[0] / 32768.0, gain[1] / 32768.0);
        if self.passthrough() {
            for (o, f) in out[..n].iter_mut().zip(fifo.drain(..n)) {
                o[0] += f[0] as f32 * gl;
                o[1] += f[1] as f32 * gr;
            }
            return n;
        }
        let taps = self.taps;
        let (a, b) = fifo.as_slices();
        let at = |i: usize| if i < a.len() { a[i] } else { b[i - a.len()] };
        let mut coef = [0f32; MAX_TAPS];
        for o in out[..n].iter_mut() {
            let ip = (self.pos >> 32) as usize;
            let frac = (self.pos & 0xFFFF_FFFF) as f32 / 4_294_967_296.0;
            let pf = frac * PHASES as f32;
            let p0 = (pf as usize).min(PHASES - 1);
            let t = pf - p0 as f32;
            let r0 = &self.table[p0 * taps..p0 * taps + taps];
            let r1 = &self.table[(p0 + 1) * taps..(p0 + 1) * taps + taps];
            for k in 0..taps {
                coef[k] = r0[k] + (r1[k] - r0[k]) * t;
            }
            let (mut l, mut r) = (0f32, 0f32);
            for (k, c) in coef[..taps].iter().enumerate() {
                let f = at(ip + k);
                l += f[0] as f32 * c;
                r += f[1] as f32 * c;
            }
            o[0] += l * gl;
            o[1] += r * gr;
            self.pos += self.step;
        }
        let drop = ((self.pos >> 32) as usize).min(fifo.len());
        fifo.drain(..drop);
        self.pos -= (drop as u64) << 32;
        n
    }
}

pub struct Ramp {
    now: f32,
}

impl Ramp {
    pub const fn new(gain: f32) -> Self {
        Self { now: gain }
    }

    pub fn finish(&mut self, mix: &[[f32; 2]], target: f32, out: &mut [i16]) {
        let n = mix.len().min(out.len() / 2);
        let start = self.now;
        let step = if n > 0 { (target - start) / n as f32 } else { 0.0 };
        for (i, m) in mix[..n].iter().enumerate() {
            let g = start + step * (i + 1) as f32;
            out[2 * i] = to_i16(m[0] * g);
            out[2 * i + 1] = to_i16(m[1] * g);
        }
        if n > 0 {
            self.now = target;
        }
    }
}

pub fn to_i16(x: f32) -> i16 {
    let v = x * 32768.0;
    if v >= 32767.0 {
        32767
    } else if v <= -32768.0 {
        -32768
    } else if v >= 0.0 {
        (v + 0.5) as i16
    } else {
        (v - 0.5) as i16
    }
}

pub fn frames_from(pcm: &[u8], channels: u8) -> impl Iterator<Item = Frame> + '_ {
    let width = 2 * channels.max(1) as usize;
    pcm.chunks_exact(width).map(move |c| {
        let l = i16::from_le_bytes([c[0], c[1]]);
        let r = if channels >= 2 { i16::from_le_bytes([c[2], c[3]]) } else { l };
        [l, r]
    })
}

#[derive(Clone, Copy)]
pub struct Pacer {
    rate: u32,
    per: u32,
    acc: u32,
}

impl Pacer {
    pub fn new(rate: u32, per_second: u32) -> Self {
        Self { rate, per: per_second.max(1), acc: 0 }
    }

    pub fn next(&mut self) -> usize {
        self.acc += self.rate;
        let n = self.acc / self.per;
        self.acc -= n * self.per;
        n as usize
    }
}
