use std::collections::HashMap;

use bramble_draw::{PI, Raster, Surface, blend, cos, rgb, sin, sqrt, with_alpha};
use glance_data::Condition;

const SUN: u32 = rgb(255, 199, 84);
const MOON: u32 = rgb(238, 234, 218);
const CLOUD: u32 = rgb(241, 244, 249);
const CLOUD_GREY: u32 = rgb(214, 221, 232);
const CLOUD_BACK: u32 = rgb(170, 182, 200);
const RAIN: u32 = rgb(118, 180, 255);
const SNOW: u32 = rgb(255, 255, 255);
const BOLT: u32 = rgb(255, 210, 72);
const FOG: u32 = rgb(222, 228, 236);

pub struct Cov {
    w: i32,
    h: i32,
    a: Vec<f32>,
}

impl Cov {
    fn new(w: i32, h: i32) -> Cov {
        Cov { w, h, a: vec![0.0; (w * h) as usize] }
    }

    fn each(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, mut f: impl FnMut(f32, f32, &mut f32)) {
        let (xa, ya) = ((x0.floor() as i32 - 1).max(0), (y0.floor() as i32 - 1).max(0));
        let (xb, yb) = ((x1.ceil() as i32 + 1).min(self.w), (y1.ceil() as i32 + 1).min(self.h));
        for y in ya..yb {
            for x in xa..xb {
                f(x as f32 + 0.5, y as f32 + 0.5, &mut self.a[(y * self.w + x) as usize]);
            }
        }
    }

    fn circle(&mut self, cx: f32, cy: f32, r: f32) {
        self.each(cx - r, cy - r, cx + r, cy + r, |x, y, a| {
            let (dx, dy) = (x - cx, y - cy);
            *a = a.max((r - sqrt(dx * dx + dy * dy) + 0.5).clamp(0.0, 1.0));
        });
    }

    fn cut_circle(&mut self, cx: f32, cy: f32, r: f32) {
        self.each(cx - r, cy - r, cx + r, cy + r, |x, y, a| {
            let (dx, dy) = (x - cx, y - cy);
            *a *= 1.0 - (r - sqrt(dx * dx + dy * dy) + 0.5).clamp(0.0, 1.0);
        });
    }

    fn capsule(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, r: f32) {
        let (dx, dy) = (x1 - x0, y1 - y0);
        let len2 = (dx * dx + dy * dy).max(1e-6);
        self.each(x0.min(x1) - r, y0.min(y1) - r, x0.max(x1) + r, y0.max(y1) + r, |x, y, a| {
            let (px, py) = (x - x0, y - y0);
            let t = ((px * dx + py * dy) / len2).clamp(0.0, 1.0);
            let (ex, ey) = (px - t * dx, py - t * dy);
            *a = a.max((r - sqrt(ex * ex + ey * ey) + 0.5).clamp(0.0, 1.0));
        });
    }

    fn polygon(&mut self, pts: &[(f32, f32)]) {
        let mut r = Raster::new(self.w as usize, self.h as usize);
        r.polygon(pts);
        for (a, c) in self.a.iter_mut().zip(r.coverage()) {
            *a = a.max(c);
        }
    }

    fn cut(&mut self, other: &Cov) {
        for (a, b) in self.a.iter_mut().zip(&other.a) {
            *a *= 1.0 - b;
        }
    }

    fn paint(&self, s: &mut Surface, color: u32) {
        for (p, &a) in s.px.iter_mut().zip(&self.a) {
            if a > 0.0 {
                *p = blend(*p, with_alpha(color, (a * 255.0 + 0.5) as u32));
            }
        }
    }
}

#[derive(Clone, Copy)]
struct Frame {
    x: f32,
    y: f32,
    k: f32,
}

impl Frame {
    fn p(&self, x: f32, y: f32) -> (f32, f32) {
        (self.x + x * self.k, self.y + y * self.k)
    }

    fn d(&self, v: f32) -> f32 {
        v * self.k
    }
}

fn cloud(c: &mut Cov, f: Frame, grow: f32) {
    let g = f.d(grow);
    let (a, b) = (f.p(0.22, 0.63), f.p(0.78, 0.63));
    c.capsule(a.0, a.1, b.0, b.1, f.d(0.15) + g);
    for (x, y, r) in [(0.37, 0.52, 0.16), (0.58, 0.43, 0.215), (0.75, 0.56, 0.13)] {
        let p = f.p(x, y);
        c.circle(p.0, p.1, f.d(r) + g);
    }
}

fn sun(s: &mut Surface, f: Frame, cut: Option<&Cov>) {
    let mut c = Cov::new(s.w, s.h);
    let o = f.p(0.5, 0.5);
    c.circle(o.0, o.1, f.d(0.19));
    for i in 0..8 {
        let a = i as f32 * PI / 4.0;
        let (dx, dy) = (cos(a), sin(a));
        c.capsule(o.0 + dx * f.d(0.29), o.1 + dy * f.d(0.29), o.0 + dx * f.d(0.39), o.1 + dy * f.d(0.39), f.d(0.033).max(0.6));
    }
    if let Some(k) = cut {
        c.cut(k);
    }
    c.paint(s, SUN);
}

fn moon(s: &mut Surface, f: Frame, cut: Option<&Cov>) {
    let mut c = Cov::new(s.w, s.h);
    let o = f.p(0.5, 0.5);
    c.circle(o.0, o.1, f.d(0.3));
    let k = f.p(0.65, 0.37);
    c.cut_circle(k.0, k.1, f.d(0.26));
    if let Some(k) = cut {
        c.cut(k);
    }
    c.paint(s, MOON);
}

fn star(c: &mut Cov, x: f32, y: f32, r: f32) {
    let k = r * 0.28;
    c.polygon(&[(x, y - r), (x + k, y - k), (x + r, y), (x + k, y + k), (x, y + r), (x - k, y + k), (x - r, y), (x - k, y - k)]);
}

fn body(s: &mut Surface, f: Frame, day: bool, cut: Option<&Cov>) {
    if day { sun(s, f, cut) } else { moon(s, f, cut) }
}

fn cloud_paint(s: &mut Surface, f: Frame, color: u32) -> Cov {
    let mut c = Cov::new(s.w, s.h);
    cloud(&mut c, f, 0.0);
    c.paint(s, color);
    let mut gap = Cov::new(s.w, s.h);
    cloud(&mut gap, f, 0.055);
    gap
}

fn behind(s: &mut Surface, f: Frame, front: Frame, color: u32) {
    let mut gap = Cov::new(s.w, s.h);
    cloud(&mut gap, front, 0.05);
    let mut c = Cov::new(s.w, s.h);
    cloud(&mut c, f, 0.0);
    c.cut(&gap);
    c.paint(s, color);
}

fn peek(s: &mut Surface, size: f32, day: bool, front: Frame) {
    let mut gap = Cov::new(s.w, s.h);
    cloud(&mut gap, front, 0.06);
    body(s, Frame { x: 0.0, y: 0.0, k: size * 0.66 }, day, Some(&gap));
}

fn drops(s: &mut Surface, f: Frame, at: &[(f32, f32)], len: f32, r: f32, color: u32) {
    let mut c = Cov::new(s.w, s.h);
    for &(x, y) in at {
        let (a, b) = (f.p(x, y), f.p(x - len * 0.32, y + len));
        c.capsule(a.0, a.1, b.0, b.1, f.d(r).max(0.7));
    }
    c.paint(s, color);
}

fn flakes(s: &mut Surface, f: Frame, at: &[(f32, f32)], r: f32) {
    let mut c = Cov::new(s.w, s.h);
    let small = f.d(r) < 3.0;
    for &(x, y) in at {
        let o = f.p(x, y);
        if small {
            c.circle(o.0, o.1, f.d(r * 0.7).max(1.0));
            continue;
        }
        for i in 0..3 {
            let a = i as f32 * PI / 3.0 + PI / 2.0;
            let (dx, dy) = (cos(a) * f.d(r), sin(a) * f.d(r));
            c.capsule(o.0 - dx, o.1 - dy, o.0 + dx, o.1 + dy, f.d(r * 0.2).max(0.7));
        }
    }
    c.paint(s, SNOW);
}

fn dots(s: &mut Surface, f: Frame, at: &[(f32, f32)], r: f32, color: u32) {
    let mut c = Cov::new(s.w, s.h);
    for &(x, y) in at {
        let o = f.p(x, y);
        c.circle(o.0, o.1, f.d(r).max(0.9));
    }
    c.paint(s, color);
}

fn bolt(s: &mut Surface, f: Frame) {
    let mut c = Cov::new(s.w, s.h);
    let pts: Vec<(f32, f32)> = [(0.55, 0.50), (0.38, 0.75), (0.50, 0.75), (0.43, 0.95), (0.65, 0.66), (0.53, 0.66), (0.61, 0.50)].iter().map(|&(x, y)| f.p(x, y)).collect();
    c.polygon(&pts);
    c.paint(s, BOLT);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Fall {
    None,
    Drizzle,
    Rain,
    Heavy,
    Freezing,
    Sleet,
    Snow,
    HeavySnow,
    Thunder,
    Hail,
}

fn index(c: &Condition) -> u8 {
    match c {
        Condition::Clear => 0,
        Condition::MostlyClear => 1,
        Condition::PartlyCloudy => 2,
        Condition::Overcast => 3,
        Condition::Fog => 4,
        Condition::Drizzle => 5,
        Condition::Rain => 6,
        Condition::HeavyRain => 7,
        Condition::FreezingRain => 8,
        Condition::Sleet => 9,
        Condition::Snow => 10,
        Condition::HeavySnow => 11,
        Condition::Showers => 12,
        Condition::SnowShowers => 13,
        Condition::Thunder => 14,
        Condition::ThunderHail => 15,
    }
}

pub fn draw(cond: &Condition, day: bool, size: i32) -> Surface {
    let mut s = Surface::new(size, size, 0);
    let z = size as f32;
    let full = Frame { x: 0.0, y: 0.0, k: z };
    let high = Frame { x: z * 0.02, y: -z * 0.1, k: z * 0.96 };
    let fall = match cond {
        Condition::Clear => {
            body(&mut s, full, day, None);
            if !day {
                let mut c = Cov::new(size, size);
                star(&mut c, z * 0.8, z * 0.22, z * 0.07);
                star(&mut c, z * 0.86, z * 0.45, z * 0.045);
                c.paint(&mut s, MOON);
            }
            Fall::None
        }
        Condition::MostlyClear => {
            let front = Frame { x: z * 0.34, y: z * 0.38, k: z * 0.62 };
            let mut gap = Cov::new(size, size);
            cloud(&mut gap, front, 0.07);
            body(&mut s, Frame { x: -z * 0.04, y: -z * 0.04, k: z * 0.9 }, day, Some(&gap));
            cloud_paint(&mut s, front, CLOUD);
            Fall::None
        }
        Condition::PartlyCloudy => {
            let front = Frame { x: z * 0.12, y: z * 0.2, k: z * 0.86 };
            peek(&mut s, z, day, front);
            cloud_paint(&mut s, front, CLOUD);
            Fall::None
        }
        Condition::Overcast => {
            let front = Frame { x: 0.0, y: z * 0.12, k: z * 0.94 };
            behind(&mut s, Frame { x: z * 0.22, y: -z * 0.06, k: z * 0.74 }, front, CLOUD_BACK);
            cloud_paint(&mut s, front, CLOUD);
            Fall::None
        }
        Condition::Fog => {
            cloud_paint(&mut s, Frame { x: z * 0.06, y: -z * 0.12, k: z * 0.88 }, CLOUD_GREY);
            let mut c = Cov::new(size, size);
            for (x0, x1, y) in [(0.16, 0.84, 0.70), (0.26, 0.92, 0.81), (0.10, 0.70, 0.92)] {
                c.capsule(z * x0, z * y, z * x1, z * y, (z * 0.032).max(0.8));
            }
            c.paint(&mut s, with_alpha(FOG, 230));
            Fall::None
        }
        Condition::Drizzle => Fall::Drizzle,
        Condition::Rain => Fall::Rain,
        Condition::HeavyRain => Fall::Heavy,
        Condition::FreezingRain => Fall::Freezing,
        Condition::Sleet => Fall::Sleet,
        Condition::Snow => Fall::Snow,
        Condition::HeavySnow => Fall::HeavySnow,
        Condition::Showers | Condition::SnowShowers => {
            let front = Frame { x: z * 0.1, y: z * 0.06, k: z * 0.86 };
            peek(&mut s, z * 0.9, day, front);
            cloud_paint(&mut s, front, CLOUD_GREY);
            let f = Frame { x: z * 0.08, y: 0.0, k: z * 0.92 };
            if matches!(cond, Condition::Showers) {
                drops(&mut s, f, &[(0.42, 0.78), (0.64, 0.78)], 0.13, 0.032, RAIN);
            } else {
                flakes(&mut s, f, &[(0.40, 0.85), (0.64, 0.85)], 0.075);
            }
            Fall::None
        }
        Condition::Thunder => Fall::Thunder,
        Condition::ThunderHail => Fall::Hail,
    };
    if fall == Fall::None {
        return s;
    }
    let dark = matches!(fall, Fall::Heavy | Fall::Thunder | Fall::Hail);
    let high = if dark { Frame { x: 0.0, y: -z * 0.04, k: z * 0.9 } } else { high };
    if dark {
        behind(&mut s, Frame { x: z * 0.26, y: -z * 0.1, k: z * 0.72 }, high, CLOUD_BACK);
    }
    cloud_paint(&mut s, high, CLOUD_GREY);
    match fall {
        Fall::Drizzle => dots(&mut s, full, &[(0.30, 0.78), (0.50, 0.75), (0.70, 0.78), (0.40, 0.90), (0.60, 0.90)], 0.028, RAIN),
        Fall::Rain => drops(&mut s, full, &[(0.34, 0.74), (0.54, 0.74), (0.74, 0.74)], 0.15, 0.034, RAIN),
        Fall::Heavy => drops(&mut s, full, &[(0.28, 0.73), (0.44, 0.73), (0.60, 0.73), (0.76, 0.73)], 0.2, 0.038, RAIN),
        Fall::Freezing => {
            drops(&mut s, full, &[(0.34, 0.74), (0.62, 0.74)], 0.14, 0.034, RAIN);
            dots(&mut s, full, &[(0.48, 0.80), (0.76, 0.80)], 0.035, SNOW);
        }
        Fall::Sleet => {
            drops(&mut s, full, &[(0.32, 0.74), (0.66, 0.74)], 0.14, 0.034, RAIN);
            flakes(&mut s, full, &[(0.48, 0.86)], 0.075);
        }
        Fall::Snow => flakes(&mut s, full, &[(0.30, 0.82), (0.52, 0.86), (0.74, 0.82)], 0.075),
        Fall::HeavySnow => flakes(&mut s, full, &[(0.26, 0.78), (0.50, 0.78), (0.74, 0.78), (0.38, 0.92), (0.62, 0.92)], 0.065),
        Fall::Thunder => {
            drops(&mut s, full, &[(0.30, 0.74), (0.78, 0.74)], 0.13, 0.032, RAIN);
            bolt(&mut s, full);
        }
        Fall::Hail => {
            dots(&mut s, full, &[(0.30, 0.80), (0.78, 0.80), (0.36, 0.93)], 0.038, SNOW);
            bolt(&mut s, full);
        }
        Fall::None => {}
    }
    s
}

pub fn moon_phase(size: i32, phase: f32) -> Surface {
    let mut s = Surface::new(size, size, 0);
    let r = size as f32 * 0.44;
    let c = size as f32 / 2.0;
    let k = cos(phase * 2.0 * PI);
    let waxing = phase < 0.5;
    for y in 0..size {
        for x in 0..size {
            let (dx, dy) = (x as f32 + 0.5 - c, y as f32 + 0.5 - c);
            let edge = (r - sqrt(dx * dx + dy * dy) + 0.5).clamp(0.0, 1.0);
            if edge <= 0.0 {
                continue;
            }
            let half = sqrt((r * r - dy * dy).max(0.0));
            let t = k * half;
            let lit = if waxing { (dx - t + 0.5).clamp(0.0, 1.0) } else { (-t - dx + 0.5).clamp(0.0, 1.0) };
            let dark = with_alpha(MOON, 46);
            let p = &mut s.px[(y * size + x) as usize];
            *p = blend(*p, with_alpha(dark, (edge * 255.0) as u32));
            *p = blend(*p, with_alpha(MOON, (edge * lit * 255.0) as u32));
        }
    }
    s
}

pub fn gear(size: i32, color: u32) -> Surface {
    let mut s = Surface::new(size, size, 0);
    let mut c = Cov::new(size, size);
    let z = size as f32;
    let o = z / 2.0;
    let (outer, inner) = (z * 0.46, z * 0.34);
    let mut pts = Vec::new();
    let teeth = 8;
    for i in 0..teeth * 4 {
        let a = i as f32 * PI * 2.0 / (teeth * 4) as f32 - PI / (teeth * 4) as f32;
        let r = if (i / 2) % 2 == 0 { outer } else { inner };
        pts.push((o + cos(a) * r, o + sin(a) * r));
    }
    c.polygon(&pts);
    c.circle(o, o, z * 0.36);
    c.cut_circle(o, o, z * 0.15);
    c.paint(&mut s, color);
    s
}

pub struct Cache {
    icons: HashMap<(u8, bool, i32), Surface>,
    moons: HashMap<(i32, u16), Surface>,
    gears: HashMap<(i32, u32), Surface>,
}

impl Cache {
    pub fn new() -> Cache {
        Cache { icons: HashMap::new(), moons: HashMap::new(), gears: HashMap::new() }
    }

    pub fn clear(&mut self) {
        self.icons.clear();
        self.moons.clear();
        self.gears.clear();
    }

    pub fn icon(&mut self, cond: &Condition, day: bool, size: i32) -> &Surface {
        let size = size.max(8);
        let day = day || matches!(cond, Condition::Overcast | Condition::Fog | Condition::Drizzle | Condition::Rain | Condition::HeavyRain | Condition::FreezingRain | Condition::Sleet | Condition::Snow | Condition::HeavySnow | Condition::Thunder | Condition::ThunderHail);
        if self.icons.len() > 96 {
            self.icons.clear();
        }
        self.icons.entry((index(cond), day, size)).or_insert_with(|| draw(cond, day, size))
    }

    pub fn moon(&mut self, size: i32, phase: f32) -> &Surface {
        let key = (size.max(8), (phase.clamp(0.0, 1.0) * 200.0) as u16);
        if self.moons.len() > 8 {
            self.moons.clear();
        }
        self.moons.entry(key).or_insert_with(|| moon_phase(key.0, phase))
    }

    pub fn gear(&mut self, size: i32, color: u32) -> &Surface {
        self.gears.entry((size.max(8), color)).or_insert_with(|| gear(size.max(8), color))
    }
}
