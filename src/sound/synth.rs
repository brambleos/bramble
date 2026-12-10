use alloc::vec;
use alloc::vec::Vec;

use super::dsp::{cos, exp, sin};

pub const ALERTS: [&str; 4] = ["Chime", "Ping", "Pop", "Bloom"];
const TAU: f64 = core::f64::consts::TAU;

struct Partial {
    freq: f64,
    amp: f64,
    decay: f64,
    start: f64,
}

struct Osc {
    re: f64,
    im: f64,
    cw: f64,
    sw: f64,
}

impl Osc {
    fn new(freq: f64, rate: u32) -> Self {
        let w = TAU * freq / rate as f64;
        Self { re: 1.0, im: 0.0, cw: cos(w), sw: sin(w) }
    }

    fn next(&mut self) -> f64 {
        let v = self.im;
        let re = self.re * self.cw - self.im * self.sw;
        self.im = self.re * self.sw + self.im * self.cw;
        self.re = re;
        v
    }
}

fn render(rate: u32, seconds: f64, attack: f64, level: f64, partials: &[Partial]) -> Vec<i16> {
    let n = (rate as f64 * seconds) as usize;
    let mut acc = vec![0f64; n];
    let dt = 1.0 / rate as f64;
    let fade = (rate as f64 * 0.02) as usize;
    for p in partials {
        let first = ((p.start * rate as f64) as usize).min(n);
        let fall = exp(-dt / p.decay);
        let mut osc = Osc::new(p.freq, rate);
        let mut env = p.amp;
        let rise = (attack * rate as f64).max(1.0);
        for (k, a) in acc[first..].iter_mut().enumerate() {
            let r = if (k as f64) < rise { k as f64 / rise } else { 1.0 };
            *a += osc.next() * env * r;
            env *= fall;
        }
    }
    let mut out = vec![0i16; n * 2];
    for (i, a) in acc.iter().enumerate() {
        let tail = if n - i < fade { (n - i) as f64 / fade as f64 } else { 1.0 };
        let s = (a * tail * level * 32767.0).clamp(-32768.0, 32767.0) as i16;
        out[2 * i] = s;
        out[2 * i + 1] = s;
    }
    out
}

fn bell(freq: f64, amp: f64, start: f64, decay: f64) -> [Partial; 4] {
    [
        Partial { freq, amp, decay, start },
        Partial { freq: freq * 2.0, amp: amp * 0.32, decay: decay * 0.6, start },
        Partial { freq: freq * 2.76, amp: amp * 0.18, decay: decay * 0.35, start },
        Partial { freq: freq * 5.4, amp: amp * 0.06, decay: decay * 0.2, start },
    ]
}

pub fn alert(which: usize, rate: u32) -> Vec<i16> {
    match which % ALERTS.len() {
        0 => {
            let mut p: Vec<Partial> = Vec::new();
            p.extend(bell(1318.5, 0.5, 0.0, 0.22));
            p.extend(bell(987.8, 0.55, 0.11, 0.3));
            render(rate, 0.75, 0.003, 0.7, &p)
        }
        1 => render(rate, 0.5, 0.002, 0.7, &bell(1760.0, 0.6, 0.0, 0.12)),
        2 => {
            let n = (rate as f64 * 0.12) as usize;
            let mut out = vec![0i16; n * 2];
            let mut phase = 0.0;
            for i in 0..n {
                let t = i as f64 / rate as f64;
                let f = 900.0 * exp(-t / 0.035) + 220.0;
                phase += TAU * f / rate as f64;
                let tail = ((n - i) as f64 / (rate as f64 * 0.02)).min(1.0);
                let env = (t / 0.002).min(1.0) * exp(-t / 0.03) * tail;
                let s = (sin(phase) * env * 0.6 * 32767.0) as i16;
                out[2 * i] = s;
                out[2 * i + 1] = s;
            }
            out
        }
        _ => {
            let notes = [523.25, 659.25, 783.99];
            let p: Vec<Partial> = notes
                .iter()
                .enumerate()
                .flat_map(|(i, &f)| [Partial { freq: f, amp: 0.3, decay: 0.45, start: i as f64 * 0.06 }, Partial { freq: f * 2.0, amp: 0.08, decay: 0.25, start: i as f64 * 0.06 }])
                .collect();
            render(rate, 0.9, 0.03, 0.75, &p)
        }
    }
}

pub fn startup(rate: u32) -> Vec<i16> {
    let notes = [130.81, 196.0, 261.63, 329.63, 392.0, 523.25];
    let p: Vec<Partial> = notes
        .iter()
        .enumerate()
        .flat_map(|(i, &f)| {
            let amp = 0.22 - i as f64 * 0.02;
            [Partial { freq: f, amp, decay: 1.1, start: 0.0 }, Partial { freq: f * 2.0, amp: amp * 0.25, decay: 0.5, start: 0.0 }, Partial { freq: f * 3.0, amp: amp * 0.08, decay: 0.3, start: 0.0 }]
        })
        .collect();
    render(rate, 2.2, 0.08, 0.8, &p)
}

pub fn tone(freq: f64, seconds: f64, rate: u32, level: f64) -> Vec<i16> {
    let n = (rate as f64 * seconds) as usize;
    let edge = ((rate as f64 * 0.005) as usize).max(1);
    let mut out = vec![0i16; n * 2];
    let mut osc = Osc::new(freq, rate);
    for i in 0..n {
        let ramp = (i.min(n - 1 - i) as f64 / edge as f64).min(1.0);
        let s = (osc.next() * level * ramp * 32767.0) as i16;
        out[2 * i] = s;
        out[2 * i + 1] = s;
    }
    out
}
