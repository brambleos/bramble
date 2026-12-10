#![no_std]

extern crate alloc;

pub mod art;
pub mod brand;
pub mod date;
pub mod fileicons;
pub mod font;
pub mod keymap;
mod lock;
pub mod metrics;
pub mod theme;
pub mod ui;

pub use lock::{Guard, Lock};

use alloc::vec;
use alloc::vec::Vec;

pub use font::Face;

pub const PI: f32 = core::f32::consts::PI;

pub fn sin(x: f32) -> f32 {
    let x = x - floor(x / (2.0 * PI) + 0.5) * 2.0 * PI;
    let x2 = x * x;
    x * (1.0 - x2 / 6.0 * (1.0 - x2 / 20.0 * (1.0 - x2 / 42.0 * (1.0 - x2 / 72.0 * (1.0 - x2 / 110.0)))))
}

pub fn cos(x: f32) -> f32 {
    sin(x + PI / 2.0)
}

pub fn fill_polygon(s: &mut Surface, pts: &[(f32, f32)], color: u32, clip: Rect) {
    if pts.len() < 3 {
        return;
    }
    let (mut x0, mut y0, mut x1, mut y1) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
    for &(x, y) in pts {
        x0 = x0.min(x);
        y0 = y0.min(y);
        x1 = x1.max(x);
        y1 = y1.max(y);
    }
    let (left, top) = (floor(x0) as i32 - 1, floor(y0) as i32 - 1);
    let (w, h) = ((ceil(x1) as i32 - left + 2) as usize, (ceil(y1) as i32 - top + 2) as usize);
    let mut r = Raster::new(w, h);
    let local: Vec<(f32, f32)> = pts.iter().map(|&(x, y)| (x - left as f32, y - top as f32)).collect();
    r.polygon(&local);
    s.mask(&r.mask(0.0), left, top, color, clip);
}

pub enum Fill {
    Solid(u32),
    Gradient { from: (f32, f32), to: (f32, f32), stops: &'static [(f32, u32)] },
}

fn gradient_color(stops: &[(f32, u32)], t: f32) -> u32 {
    if stops.len() < 2 {
        return stops.first().map(|s| s.1).unwrap_or(0);
    }
    for pair in stops.windows(2) {
        let (o0, c0) = pair[0];
        let (o1, c1) = pair[1];
        if t <= o1 {
            let f = if o1 > o0 { (t - o0) / (o1 - o0) } else { 0.0 };
            return lerp(c0, c1, (f * 255.0 + 0.5) as u32);
        }
    }
    stops[stops.len() - 1].1
}

pub fn fill_shape(s: &mut Surface, contours: &[&[(f32, f32)]], fill: Fill, clip: Rect) {
    let (mut x0, mut y0, mut x1, mut y1) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
    for c in contours {
        for &(x, y) in *c {
            x0 = x0.min(x);
            y0 = y0.min(y);
            x1 = x1.max(x);
            y1 = y1.max(y);
        }
    }
    if x0 > x1 {
        return;
    }
    let (left, top) = (floor(x0) as i32 - 1, floor(y0) as i32 - 1);
    let (w, h) = ((ceil(x1) as i32 - left + 2) as usize, (ceil(y1) as i32 - top + 2) as usize);
    let mut r = Raster::new(w, h);
    for c in contours {
        if c.len() < 3 {
            continue;
        }
        let local: Vec<(f32, f32)> = c.iter().map(|&(x, y)| (x - left as f32, y - top as f32)).collect();
        r.polygon(&local);
    }
    match fill {
        Fill::Solid(color) => s.mask(&r.mask(0.0), left, top, color, clip),
        Fill::Gradient { from, to, stops } => {
            let cov = r.coverage();
            let (dx, dy) = (to.0 - from.0, to.1 - from.1);
            let len2 = dx * dx + dy * dy;
            let dst = Rect::new(left, top, w as i32, h as i32).intersect(&clip).intersect(&s.bounds());
            if dst.is_empty() {
                return;
            }
            let (sx, sy) = (dst.x - left, dst.y - top);
            for row in 0..dst.h {
                let d = ((dst.y + row) as usize) * s.w as usize + dst.x as usize;
                let cy = top as f32 + sy as f32 + row as f32 + 0.5;
                for col in 0..dst.w {
                    let a = cov[(sy as usize + row as usize) * w + sx as usize + col as usize];
                    if a <= 0.0 {
                        continue;
                    }
                    let cx = left as f32 + sx as f32 + col as f32 + 0.5;
                    let t = if len2 > 0.0 { ((cx - from.0) * dx + (cy - from.1) * dy) / len2 } else { 0.0 };
                    let color = gradient_color(stops, t.clamp(0.0, 1.0));
                    s.px[d + col as usize] = blend(s.px[d + col as usize], with_alpha(color, (a * 255.0 + 0.5) as u32));
                }
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Rect {
    pub const fn new(x: i32, y: i32, w: i32, h: i32) -> Self {
        Self { x, y, w, h }
    }

    pub fn is_empty(&self) -> bool {
        self.w <= 0 || self.h <= 0
    }

    pub fn right(&self) -> i32 {
        self.x + self.w
    }

    pub fn bottom(&self) -> i32 {
        self.y + self.h
    }

    pub fn contains(&self, x: i32, y: i32) -> bool {
        x >= self.x && y >= self.y && x < self.right() && y < self.bottom()
    }

    pub fn intersect(&self, o: &Rect) -> Rect {
        let x = self.x.max(o.x);
        let y = self.y.max(o.y);
        let r = self.right().min(o.right());
        let b = self.bottom().min(o.bottom());
        Rect::new(x, y, (r - x).max(0), (b - y).max(0))
    }

    pub fn union(&self, o: &Rect) -> Rect {
        if self.is_empty() {
            return *o;
        }
        if o.is_empty() {
            return *self;
        }
        let x = self.x.min(o.x);
        let y = self.y.min(o.y);
        Rect::new(x, y, self.right().max(o.right()) - x, self.bottom().max(o.bottom()) - y)
    }

    pub fn grow(&self, d: i32) -> Rect {
        Rect::new(self.x - d, self.y - d, self.w + 2 * d, self.h + 2 * d)
    }

    pub fn offset(&self, dx: i32, dy: i32) -> Rect {
        Rect::new(self.x + dx, self.y + dy, self.w, self.h)
    }

    pub fn area(&self) -> i64 {
        if self.is_empty() { 0 } else { self.w as i64 * self.h as i64 }
    }
}

pub const fn rgb(r: u8, g: u8, b: u8) -> u32 {
    0xFF00_0000 | (r as u32) << 16 | (g as u32) << 8 | b as u32
}

pub fn rgba(r: u8, g: u8, b: u8, a: u8) -> u32 {
    let m = |c: u8| div255(c as u32 * a as u32);
    (a as u32) << 24 | m(r) << 16 | m(g) << 8 | m(b)
}

pub fn with_alpha(c: u32, a: u32) -> u32 {
    let a = a.min(255);
    let rb = (c & 0x00FF_00FF) * a + 0x0080_0080;
    let rb = ((rb + ((rb >> 8) & 0x00FF_00FF)) >> 8) & 0x00FF_00FF;
    let ag = ((c >> 8) & 0x00FF_00FF) * a + 0x0080_0080;
    let ag = (ag + ((ag >> 8) & 0x00FF_00FF)) & 0xFF00_FF00;
    rb | ag
}

#[inline(always)]
pub fn div255(x: u32) -> u32 {
    (x + 1 + (x >> 8)) >> 8
}

#[inline(always)]
pub fn blend(dst: u32, src: u32) -> u32 {
    let a = src >> 24;
    if a == 255 {
        return src;
    }
    if a == 0 {
        return dst;
    }
    let ia = 255 - a;
    let rb = (dst & 0x00FF_00FF) * ia + 0x0080_0080;
    let rb = ((rb + ((rb >> 8) & 0x00FF_00FF)) >> 8) & 0x00FF_00FF;
    let ag = ((dst >> 8) & 0x00FF_00FF) * ia + 0x0080_0080;
    let ag = (ag + ((ag >> 8) & 0x00FF_00FF)) & 0xFF00_FF00;
    src + (rb | ag)
}

pub fn mix(a: u32, b: u32, t: u32) -> u32 {
    let t = t.min(255);
    blend(a, with_alpha(b, t))
}

pub fn floor(x: f32) -> f32 {
    let i = x as i32 as f32;
    if i > x { i - 1.0 } else { i }
}

pub fn ceil(x: f32) -> f32 {
    let i = x as i32 as f32;
    if i < x { i + 1.0 } else { i }
}

pub fn abs(x: f32) -> f32 {
    if x < 0.0 { -x } else { x }
}

pub fn sqrt(x: f32) -> f32 {
    if x <= 0.0 {
        return 0.0;
    }
    let mut y = f32::from_bits((x.to_bits() >> 1) + 0x1FBD_1DF5);
    y = 0.5 * (y + x / y);
    y = 0.5 * (y + x / y);
    0.5 * (y + x / y)
}

pub fn round(x: f32) -> i32 {
    floor(x + 0.5) as i32
}

pub struct Surface {
    pub w: i32,
    pub h: i32,
    pub px: Vec<u32>,
}

fn corner_coverage(dx: f32, dy: f32, r: f32) -> f32 {
    let d = sqrt(dx * dx + dy * dy);
    (r - d + 0.5).clamp(0.0, 1.0)
}

pub fn rounded_coverage(w: i32, h: i32, r: f32, x: i32, y: i32) -> f32 {
    let (fx, fy) = (x as f32 + 0.5, y as f32 + 0.5);
    let dx = (r - fx).max(fx - (w as f32 - r));
    let dy = (r - fy).max(fy - (h as f32 - r));
    if dx <= 0.0 || dy <= 0.0 {
        return 1.0;
    }
    corner_coverage(dx, dy, r)
}

impl Surface {
    pub fn new(w: i32, h: i32, color: u32) -> Self {
        let (w, h) = (w.max(1), h.max(1));
        Self { w, h, px: vec![color; (w * h) as usize] }
    }

    pub fn bounds(&self) -> Rect {
        Rect::new(0, 0, self.w, self.h)
    }

    #[inline(always)]
    pub fn at(&mut self, x: i32, y: i32) -> &mut u32 {
        &mut self.px[(y * self.w + x) as usize]
    }

    pub fn fill(&mut self, r: Rect, color: u32) {
        let r = r.intersect(&self.bounds());
        for y in r.y..r.bottom() {
            let row = (y * self.w) as usize;
            self.px[row + r.x as usize..row + r.right() as usize].fill(color);
        }
    }

    pub fn blend_fill(&mut self, r: Rect, color: u32) {
        if color >> 24 == 255 {
            return self.fill(r, color);
        }
        let r = r.intersect(&self.bounds());
        for y in r.y..r.bottom() {
            let row = (y * self.w) as usize;
            for p in &mut self.px[row + r.x as usize..row + r.right() as usize] {
                *p = blend(*p, color);
            }
        }
    }

    pub fn vgradient(&mut self, r: Rect, top: u32, bottom: u32) {
        let r = r.intersect(&self.bounds());
        let h = r.h.max(1);
        for y in r.y..r.bottom() {
            let t = ((y - r.y) * 255 / h) as u32;
            let c = mix(top | 0xFF00_0000, bottom | 0xFF00_0000, t);
            let row = (y * self.w) as usize;
            self.px[row + r.x as usize..row + r.right() as usize].fill(c);
        }
    }

    pub fn rounded(&mut self, r: Rect, radius: f32, color: u32) {
        self.rounded_gradient(r, radius, color, color);
    }

    pub fn rounded_gradient(&mut self, r: Rect, radius: f32, top: u32, bottom: u32) {
        self.rounded_gradient_in(r, radius, top, bottom, self.bounds());
    }

    pub fn rounded_in(&mut self, r: Rect, radius: f32, color: u32, area: Rect) {
        self.rounded_gradient_in(r, radius, color, color, area);
    }

    fn rounded_gradient_in(&mut self, r: Rect, radius: f32, top: u32, bottom: u32, area: Rect) {
        let clip = r.intersect(&self.bounds()).intersect(&area);
        let rad = radius.min(r.w as f32 / 2.0).min(r.h as f32 / 2.0);
        let ri = ceil(rad) as i32;
        let h = r.h.max(1);
        for y in clip.y..clip.bottom() {
            let ly = y - r.y;
            let c = if top == bottom { top } else { lerp(top, bottom, (ly * 256 / h) as u32) };
            let row = (y * self.w) as usize;
            let in_band = ly >= ri && ly < r.h - ri;
            for x in clip.x..clip.right() {
                let lx = x - r.x;
                let p = &mut self.px[row + x as usize];
                if in_band || (lx >= ri && lx < r.w - ri) {
                    *p = blend(*p, c);
                } else {
                    let cov = rounded_coverage(r.w, r.h, rad, lx, ly);
                    if cov > 0.0 {
                        *p = blend(*p, with_alpha(c, (cov * 255.0) as u32));
                    }
                }
            }
        }
    }

    pub fn rounded_border(&mut self, r: Rect, radius: f32, width: f32, color: u32) {
        self.rounded_border_in(r, radius, width, color, self.bounds());
    }

    pub fn rounded_border_in(&mut self, r: Rect, radius: f32, width: f32, color: u32, area: Rect) {
        let clip = r.intersect(&self.bounds()).intersect(&area);
        let rad = radius.min(r.w as f32 / 2.0).min(r.h as f32 / 2.0);
        let inner_rad = (rad - width).max(0.0);
        let wi = ceil(width) as i32;
        let ri = ceil(rad) as i32;
        for y in clip.y..clip.bottom() {
            let ly = y - r.y;
            let row = (y * self.w) as usize;
            for x in clip.x..clip.right() {
                let lx = x - r.x;
                let near_corner = (lx < ri || lx >= r.w - ri) && (ly < ri || ly >= r.h - ri);
                let cov = if near_corner {
                    let outer = rounded_coverage(r.w, r.h, rad, lx, ly);
                    let inner = if lx >= wi - 1 && ly >= wi - 1 && lx < r.w - wi + 1 && ly < r.h - wi + 1 {
                        let w2 = r.w as f32 - 2.0 * width;
                        let h2 = r.h as f32 - 2.0 * width;
                        let fx = lx as f32 + 0.5 - width;
                        let fy = ly as f32 + 0.5 - width;
                        if fx < 0.0 || fy < 0.0 || fx > w2 || fy > h2 {
                            0.0
                        } else {
                            let cx = fx.clamp(inner_rad, (w2 - inner_rad).max(inner_rad));
                            let cy = fy.clamp(inner_rad, (h2 - inner_rad).max(inner_rad));
                            corner_coverage(fx - cx, fy - cy, inner_rad)
                        }
                    } else {
                        0.0
                    };
                    (outer - inner).max(0.0)
                } else if lx < wi || ly < wi || lx >= r.w - wi || ly >= r.h - wi {
                    1.0
                } else {
                    continue;
                };
                if cov > 0.0 {
                    let p = &mut self.px[row + x as usize];
                    *p = blend(*p, with_alpha(color, (cov * 255.0) as u32));
                }
            }
        }
    }

    pub fn circle(&mut self, cx: f32, cy: f32, r: f32, color: u32) {
        self.circle_in(cx, cy, r, color, self.bounds());
    }

    pub fn circle_in(&mut self, cx: f32, cy: f32, r: f32, color: u32, area: Rect) {
        let x0 = floor(cx - r - 1.0) as i32;
        let y0 = floor(cy - r - 1.0) as i32;
        let x1 = ceil(cx + r + 1.0) as i32;
        let y1 = ceil(cy + r + 1.0) as i32;
        let clip = Rect::new(x0, y0, x1 - x0, y1 - y0).intersect(&self.bounds()).intersect(&area);
        for y in clip.y..clip.bottom() {
            for x in clip.x..clip.right() {
                let cov = corner_coverage(x as f32 + 0.5 - cx, y as f32 + 0.5 - cy, r);
                if cov > 0.0 {
                    let p = self.at(x, y);
                    *p = blend(*p, with_alpha(color, (cov * 255.0) as u32));
                }
            }
        }
    }

    pub fn line(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, width: f32, color: u32) {
        self.line_in(x0, y0, x1, y1, width, color, self.bounds());
    }

    #[allow(clippy::too_many_arguments)]
    pub fn line_in(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, width: f32, color: u32, area: Rect) {
        let (dx, dy) = (x1 - x0, y1 - y0);
        let len2 = (dx * dx + dy * dy).max(1e-6);
        let half = width / 2.0;
        let bx0 = floor(x0.min(x1) - half - 1.0) as i32;
        let by0 = floor(y0.min(y1) - half - 1.0) as i32;
        let bx1 = ceil(x0.max(x1) + half + 1.0) as i32;
        let by1 = ceil(y0.max(y1) + half + 1.0) as i32;
        let clip = Rect::new(bx0, by0, bx1 - bx0, by1 - by0).intersect(&self.bounds()).intersect(&area);
        for y in clip.y..clip.bottom() {
            for x in clip.x..clip.right() {
                let (px, py) = (x as f32 + 0.5 - x0, y as f32 + 0.5 - y0);
                let t = ((px * dx + py * dy) / len2).clamp(0.0, 1.0);
                let (ex, ey) = (px - t * dx, py - t * dy);
                let d = sqrt(ex * ex + ey * ey);
                let cov = (half - d + 0.5).clamp(0.0, 1.0);
                if cov > 0.0 {
                    let p = self.at(x, y);
                    *p = blend(*p, with_alpha(color, (cov * 255.0) as u32));
                }
            }
        }
    }

    pub fn blit(&mut self, src: &Surface, x: i32, y: i32, clip: Rect) {
        self.blit_part(src, src.bounds(), x, y, clip);
    }

    pub fn blit_part(&mut self, src: &Surface, part: Rect, x: i32, y: i32, clip: Rect) {
        let dst = Rect::new(x, y, part.w, part.h).intersect(&clip).intersect(&self.bounds());
        if dst.is_empty() {
            return;
        }
        let (sx, sy) = (part.x + dst.x - x, part.y + dst.y - y);
        for row in 0..dst.h {
            let d = ((dst.y + row) * self.w + dst.x) as usize;
            let s = ((sy + row) * src.w + sx) as usize;
            let drow = &mut self.px[d..d + dst.w as usize];
            let srow = &src.px[s..s + dst.w as usize];
            for (dp, &sp) in drow.iter_mut().zip(srow) {
                *dp = blend(*dp, sp);
            }
        }
    }

    pub fn copy_from(&mut self, src: &Surface, x: i32, y: i32, clip: Rect) {
        let dst = Rect::new(x, y, src.w, src.h).intersect(&clip).intersect(&self.bounds());
        if dst.is_empty() {
            return;
        }
        let (sx, sy) = (dst.x - x, dst.y - y);
        for row in 0..dst.h {
            let d = ((dst.y + row) * self.w + dst.x) as usize;
            let s = ((sy + row) * src.w + sx) as usize;
            self.px[d..d + dst.w as usize].copy_from_slice(&src.px[s..s + dst.w as usize]);
        }
    }

    pub fn mask(&mut self, m: &Mask, x: i32, y: i32, color: u32, clip: Rect) {
        let dst = Rect::new(x, y, m.w, m.h).intersect(&clip).intersect(&self.bounds());
        if dst.is_empty() {
            return;
        }
        let (sx, sy) = (dst.x - x, dst.y - y);
        for row in 0..dst.h {
            let d = ((dst.y + row) * self.w + dst.x) as usize;
            let s = ((sy + row) * m.w + sx) as usize;
            for (dp, &a) in self.px[d..d + dst.w as usize].iter_mut().zip(&m.a[s..s + dst.w as usize]) {
                if a != 0 {
                    *dp = blend(*dp, with_alpha(color, a as u32));
                }
            }
        }
    }

}

pub fn lerp(a: u32, b: u32, t: u32) -> u32 {
    let mut out = 0;
    for s in [0, 8, 16, 24] {
        let ca = (a >> s) & 0xFF;
        let cb = (b >> s) & 0xFF;
        let c = (ca * (256 - t) + cb * t) >> 8;
        out |= c << s;
    }
    out
}

fn blur_line(px: &mut [u32], stride: usize, n: usize, r: usize, shift: u32, tmp: &mut [u32]) {
    let get = |i: usize, px: &[u32]| (px[i.min(n - 1) * stride] >> shift) & 0xFF;
    let div = (2 * r + 1) as u32;
    let mut sum: u32 = 0;
    for i in 0..=r {
        sum += get(i, px);
    }
    sum += get(0, px) * r as u32;
    for (i, t) in tmp.iter_mut().enumerate().take(n) {
        *t = sum / div;
        let add = get(i + r + 1, px);
        let sub = get(i.saturating_sub(r), px);
        sum = sum + add - sub;
    }
    for (i, &t) in tmp.iter().enumerate().take(n) {
        let p = &mut px[i * stride];
        *p = (*p & !(0xFF << shift)) | (t << shift);
    }
}

pub struct Raster {
    w: usize,
    h: usize,
    acc: Vec<f32>,
}

impl Raster {
    pub fn new(w: usize, h: usize) -> Self {
        Self { w, h, acc: vec![0.0; w * h + w + 2] }
    }

    pub fn polygon(&mut self, pts: &[(f32, f32)]) {
        for i in 0..pts.len() {
            let (a, b) = (pts[i], pts[(i + 1) % pts.len()]);
            self.line(a.0, a.1, b.0, b.1);
        }
    }

    pub fn mask(&self, boost: f32) -> Mask {
        let mut mask = Mask::new(self.w as i32, self.h as i32);
        let mut sum = 0.0f32;
        for (i, a) in mask.a.iter_mut().enumerate() {
            sum += self.acc[i];
            let v = abs(sum).min(1.0);
            let v = v + boost * v * (1.0 - v);
            *a = (v * 255.0 + 0.5) as u8;
        }
        mask
    }

    pub fn coverage(&self) -> Vec<f32> {
        let mut out = vec![0.0; self.w * self.h];
        let mut sum = 0.0f32;
        for (i, a) in out.iter_mut().enumerate() {
            sum += self.acc[i];
            *a = abs(sum).min(1.0);
        }
        out
    }

    pub fn line(&mut self, x0: f32, y0: f32, x1: f32, y1: f32) {
        if abs(y0 - y1) < 1e-6 {
            return;
        }
        let (dir, x0, y0, x1, y1) = if y0 < y1 { (1.0, x0, y0, x1, y1) } else { (-1.0, x1, y1, x0, y0) };
        let dxdy = (x1 - x0) / (y1 - y0);
        let mut x = x0;
        let ystart = if y0 < 0.0 {
            x -= y0 * dxdy;
            0
        } else {
            y0 as usize
        };
        let yend = (ceil(y1) as usize).min(self.h);
        let wmax = self.w as f32 - 1.001;
        for y in ystart..yend {
            let dy = ((y + 1) as f32).min(y1) - (y as f32).max(y0);
            let xnext = x + dxdy * dy;
            let d = dy * dir;
            let (xa, xb) = if x < xnext { (x, xnext) } else { (xnext, x) };
            let (xa, xb) = (xa.clamp(0.0, wmax), xb.clamp(0.0, wmax));
            let row = y * self.w;
            let xaf = floor(xa);
            let xai = xaf as usize;
            let xbc = ceil(xb);
            let xbi = xbc as usize;
            if xbi <= xai + 1 {
                let xmf = 0.5 * (xa + xb) - xaf;
                self.acc[row + xai] += d - d * xmf;
                self.acc[row + xai + 1] += d * xmf;
            } else {
                let s = 1.0 / (xb - xa);
                let xaf2 = xa - xaf;
                let a0 = 0.5 * s * (1.0 - xaf2) * (1.0 - xaf2);
                let xbf = xb - xbc + 1.0;
                let am = 0.5 * s * xbf * xbf;
                self.acc[row + xai] += d * a0;
                if xbi == xai + 2 {
                    self.acc[row + xai + 1] += d * (1.0 - a0 - am);
                } else {
                    let a1 = s * (1.5 - xaf2);
                    self.acc[row + xai + 1] += d * (a1 - a0);
                    for xi in xai + 2..xbi - 1 {
                        self.acc[row + xi] += d * s;
                    }
                    let a2 = a1 + (xbi - xai - 3) as f32 * s;
                    self.acc[row + xbi - 1] += d * (1.0 - a2 - am);
                }
                self.acc[row + xbi] += d * am;
            }
            x = xnext;
        }
    }

    pub fn quad(&mut self, p0: (f32, f32), p1: (f32, f32), p2: (f32, f32)) {
        let devx = p0.0 - 2.0 * p1.0 + p2.0;
        let devy = p0.1 - 2.0 * p1.1 + p2.1;
        let devsq = devx * devx + devy * devy;
        if devsq < 0.333 {
            self.line(p0.0, p0.1, p2.0, p2.1);
            return;
        }
        let target = 3.0 * devsq;
        let mut n = 1u32;
        while ((n * n * n * n) as f32) < target && n < 24 {
            n += 1;
        }
        let mut prev = p0;
        for i in 1..=n {
            let t = i as f32 / n as f32;
            let mt = 1.0 - t;
            let p = (
                mt * mt * p0.0 + 2.0 * mt * t * p1.0 + t * t * p2.0,
                mt * mt * p0.1 + 2.0 * mt * t * p1.1 + t * t * p2.1,
            );
            self.line(prev.0, prev.1, p.0, p.1);
            prev = p;
        }
    }
}

pub struct Mask {
    pub w: i32,
    pub h: i32,
    pub a: Vec<u8>,
}

impl Mask {
    pub fn new(w: i32, h: i32) -> Self {
        let (w, h) = (w.max(1), h.max(1));
        Self { w, h, a: vec![0; (w * h) as usize] }
    }

    pub fn shadow(w: i32, h: i32, radius: f32, blur: i32, strength: u32) -> Self {
        let pad = blur * 2;
        let mut m = Mask::new(w + 2 * pad, h + 2 * pad);
        for y in 0..h {
            for x in 0..w {
                let cov = rounded_coverage(w, h, radius, x, y);
                m.a[((y + pad) * m.w + x + pad) as usize] = (cov * strength as f32) as u8;
            }
        }
        m.blur(blur);
        m
    }

    pub fn dilate(&self, r: i32) -> Mask {
        let mut out = Mask::new(self.w, self.h);
        for y in 0..self.h {
            for x in 0..self.w {
                let mut v = 0u8;
                for dy in -r..=r {
                    for dx in -r..=r {
                        let (sx, sy) = (x + dx, y + dy);
                        if sx >= 0 && sy >= 0 && sx < self.w && sy < self.h && dx * dx + dy * dy <= r * r + r {
                            v = v.max(self.a[(sy * self.w + sx) as usize]);
                        }
                    }
                }
                out.a[(y * self.w + x) as usize] = v;
            }
        }
        out
    }

    pub fn blur(&mut self, r: i32) {
        if r <= 0 {
            return;
        }
        let (w, h) = (self.w as usize, self.h as usize);
        let mut line = vec![0u32; w.max(h)];
        let mut buf: Vec<u32> = self.a.iter().map(|&a| a as u32).collect();
        let r1 = (r / 2).max(1) as usize;
        for _ in 0..3 {
            for y in 0..h {
                blur_line(&mut buf[y * w..(y + 1) * w], 1, w, r1, 0, &mut line);
            }
            for x in 0..w {
                blur_line(&mut buf[x..], w, h, r1, 0, &mut line);
            }
        }
        for (d, s) in self.a.iter_mut().zip(buf) {
            *d = s.min(255) as u8;
        }
    }
}
