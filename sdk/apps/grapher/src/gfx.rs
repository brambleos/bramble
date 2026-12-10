use bramble_draw::{Face, Rect, Surface, blend, font, with_alpha};
use grapher::pretty::Piece;

pub struct Ink {
    ox: i32,
    oy: i32,
    w: i32,
    h: i32,
    a: Vec<u8>,
    dirty: Option<(i32, i32, i32, i32)>,
}

fn clip_line(mut x0: f64, mut y0: f64, mut x1: f64, mut y1: f64, lo: (f64, f64), hi: (f64, f64)) -> Option<(f64, f64, f64, f64)> {
    let (dx, dy) = (x1 - x0, y1 - y0);
    let mut t0 = 0.0f64;
    let mut t1 = 1.0f64;
    for (p, q) in [(-dx, x0 - lo.0), (dx, hi.0 - x0), (-dy, y0 - lo.1), (dy, hi.1 - y0)] {
        if p == 0.0 {
            if q < 0.0 {
                return None;
            }
        } else {
            let r = q / p;
            if p < 0.0 {
                t0 = t0.max(r);
            } else {
                t1 = t1.min(r);
            }
            if t0 > t1 {
                return None;
            }
        }
    }
    let (sx, sy) = (x0, y0);
    x0 = sx + dx * t0;
    y0 = sy + dy * t0;
    x1 = sx + dx * t1;
    y1 = sy + dy * t1;
    Some((x0, y0, x1, y1))
}

impl Ink {
    pub fn new(r: Rect) -> Ink {
        Ink { ox: r.x, oy: r.y, w: r.w.max(1), h: r.h.max(1), a: vec![0; (r.w.max(1) * r.h.max(1)) as usize], dirty: None }
    }

    fn piece(&mut self, x0: f64, y0: f64, x1: f64, y1: f64, half: f64) {
        let bx0 = ((x0.min(x1) - half - 1.0).floor() as i32).max(0);
        let by0 = ((y0.min(y1) - half - 1.0).floor() as i32).max(0);
        let bx1 = ((x0.max(x1) + half + 1.0).ceil() as i32).min(self.w);
        let by1 = ((y0.max(y1) + half + 1.0).ceil() as i32).min(self.h);
        if bx0 >= bx1 || by0 >= by1 {
            return;
        }
        let (dx, dy) = (x1 - x0, y1 - y0);
        let len2 = (dx * dx + dy * dy).max(1e-12);
        for y in by0..by1 {
            let py = y as f64 + 0.5 - y0;
            let row = (y * self.w) as usize;
            for x in bx0..bx1 {
                let px = x as f64 + 0.5 - x0;
                let t = ((px * dx + py * dy) / len2).clamp(0.0, 1.0);
                let (ex, ey) = (px - t * dx, py - t * dy);
                let d = (ex * ex + ey * ey).sqrt();
                let cov = (half - d + 0.5).clamp(0.0, 1.0);
                if cov > 0.0 {
                    let v = (cov * 255.0 + 0.5) as u8;
                    let p = &mut self.a[row + x as usize];
                    if v > *p {
                        *p = v;
                    }
                }
            }
        }
        self.dirty = Some(match self.dirty {
            None => (bx0, by0, bx1, by1),
            Some((a, b, c, d)) => (a.min(bx0), b.min(by0), c.max(bx1), d.max(by1)),
        });
    }

    pub fn segment(&mut self, x0: f64, y0: f64, x1: f64, y1: f64, width: f64) {
        let half = width / 2.0;
        let (x0, y0, x1, y1) = (x0 - self.ox as f64, y0 - self.oy as f64, x1 - self.ox as f64, y1 - self.oy as f64);
        let m = half + 2.0;
        let Some((x0, y0, x1, y1)) = clip_line(x0, y0, x1, y1, (-m, -m), (self.w as f64 + m, self.h as f64 + m)) else { return };
        let len = ((x1 - x0).powi(2) + (y1 - y0).powi(2)).sqrt();
        let n = (len / 16.0).ceil().max(1.0) as usize;
        for i in 0..n {
            let (t0, t1) = (i as f64 / n as f64, (i + 1) as f64 / n as f64);
            self.piece(x0 + (x1 - x0) * t0, y0 + (y1 - y0) * t0, x0 + (x1 - x0) * t1, y0 + (y1 - y0) * t1, half);
        }
    }

    pub fn poly(&mut self, pts: &[(f64, f64)], width: f64) {
        if pts.len() == 1 {
            let p = pts[0];
            self.segment(p.0, p.1, p.0, p.1, width);
        }
        for s in pts.windows(2) {
            self.segment(s[0].0, s[0].1, s[1].0, s[1].1, width);
        }
    }

    pub fn flush(&mut self, s: &mut Surface, color: u32, clip: Rect) {
        let Some((x0, y0, x1, y1)) = self.dirty.take() else { return };
        let area = Rect::new(self.ox + x0, self.oy + y0, x1 - x0, y1 - y0).intersect(&clip).intersect(&s.bounds());
        for y in y0..y1 {
            let row = (y * self.w) as usize;
            let sy = self.oy + y;
            for x in x0..x1 {
                let a = self.a[row + x as usize];
                if a == 0 {
                    continue;
                }
                self.a[row + x as usize] = 0;
                let sx = self.ox + x;
                if area.contains(sx, sy) {
                    let p = &mut s.px[(sy * s.w + sx) as usize];
                    *p = blend(*p, with_alpha(color, a as u32));
                }
            }
        }
    }
}

pub fn stroke(s: &mut Surface, pts: &[(f64, f64)], width: f64, color: u32, clip: Rect) {
    if pts.is_empty() {
        return;
    }
    let (mut x0, mut y0, mut x1, mut y1) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
    for p in pts {
        x0 = x0.min(p.0);
        y0 = y0.min(p.1);
        x1 = x1.max(p.0);
        y1 = y1.max(p.1);
    }
    let pad = width + 2.0;
    let r = Rect::new((x0 - pad).floor() as i32, (y0 - pad).floor() as i32, (x1 - x0 + 2.0 * pad).ceil() as i32 + 1, (y1 - y0 + 2.0 * pad).ceil() as i32 + 1);
    let r = r.intersect(&clip.grow(2));
    if r.is_empty() {
        return;
    }
    let mut ink = Ink::new(r);
    ink.poly(pts, width);
    ink.flush(s, color, clip);
}

pub fn ellipse(cx: f64, cy: f64, rx: f64, ry: f64, n: usize) -> Vec<(f64, f64)> {
    (0..=n).map(|i| {
        let a = i as f64 / n as f64 * std::f64::consts::TAU;
        (cx + rx * a.cos(), cy + ry * a.sin())
    }).collect()
}

const SUP: f32 = 0.7;

fn glyph_width(c: char, size: f32) -> f32 {
    match c {
        'θ' => size * 0.56,
        'π' => size * 0.62,
        _ => 0.0,
    }
}

fn draw_glyph(s: &mut Surface, c: char, x: f32, base: f32, size: f32, color: u32, clip: Rect) {
    let k = size as f64;
    let (x, b) = (x as f64, base as f64);
    let lw = (k * 0.085).max(1.0);
    match c {
        'θ' => {
            let (cx, cy) = (x + k * 0.28, b - k * 0.36);
            stroke(s, &ellipse(cx, cy, k * 0.2, k * 0.355, 28), lw, color, clip);
            stroke(s, &[(cx - k * 0.19, cy), (cx + k * 0.19, cy)], lw, color, clip);
        }
        'π' => {
            let top = b - k * 0.5;
            stroke(s, &[(x + k * 0.05, top + k * 0.03), (x + k * 0.14, top - k * 0.01), (x + k * 0.58, top - k * 0.01)], lw, color, clip);
            stroke(s, &[(x + k * 0.22, top), (x + k * 0.2, b - k * 0.18), (x + k * 0.13, b)], lw, color, clip);
            stroke(s, &[(x + k * 0.44, top), (x + k * 0.43, b - k * 0.1), (x + k * 0.47, b), (x + k * 0.56, b - k * 0.03)], lw, color, clip);
        }
        _ => {}
    }
}

fn special(c: char) -> bool {
    c == 'θ' || c == 'π'
}

pub fn run_width(face: Face, size: f32, text: &str) -> f32 {
    let mut w = 0.0;
    let mut buf = String::new();
    for c in text.chars() {
        if special(c) {
            if !buf.is_empty() {
                w += font::measure(face, size, &buf) as f32;
                buf.clear();
            }
            w += glyph_width(c, size);
        } else {
            buf.push(c);
        }
    }
    if !buf.is_empty() {
        w += font::measure(face, size, &buf) as f32;
    }
    w
}

#[allow(clippy::too_many_arguments)]
pub fn draw_run(s: &mut Surface, x: f32, base: i32, face: Face, size: f32, text: &str, color: u32, clip: Rect) -> f32 {
    let mut pen = x;
    let mut buf = String::new();
    for c in text.chars() {
        if special(c) {
            if !buf.is_empty() {
                pen = font::draw(s, pen, base, face, size, &buf, color, clip);
                buf.clear();
            }
            draw_glyph(s, c, pen, base as f32, size, color, clip);
            pen += glyph_width(c, size);
        } else {
            buf.push(c);
        }
    }
    if !buf.is_empty() {
        pen = font::draw(s, pen, base, face, size, &buf, color, clip);
    }
    pen
}

fn level_size(size: f32, level: u8) -> f32 {
    size * SUP.powi(level as i32)
}

fn level_raise(size: f32, level: u8) -> f32 {
    (0..level).map(|l| level_size(size, l) * 0.42).sum()
}

pub fn math_width(face: Face, size: f32, pieces: &[Piece]) -> f32 {
    pieces.iter().map(|p| run_width(face, level_size(size, p.level), &p.text) + if p.level > 0 { size * 0.04 } else { 0.0 }).sum()
}

#[allow(clippy::too_many_arguments)]
pub fn draw_math(s: &mut Surface, x: f32, base: i32, face: Face, size: f32, pieces: &[Piece], color: u32, clip: Rect) -> f32 {
    let mut pen = x;
    for p in pieces {
        let sz = level_size(size, p.level);
        let b = base - level_raise(size, p.level).round() as i32;
        pen = draw_run(s, pen, b, face, sz, &p.text, color, clip);
        if p.level > 0 {
            pen += size * 0.04;
        }
    }
    pen
}

pub fn shadow(s: &mut Surface, r: Rect, radius: f32, blur: i32, strength: u32, dy: i32, clip: Rect) {
    let m = bramble_draw::Mask::shadow(r.w, r.h, radius, blur, strength);
    let pad = blur * 2;
    s.mask(&m, r.x - pad, r.y - pad + dy, bramble_draw::rgb(0, 0, 0), clip);
}

pub fn check(s: &mut Surface, cx: f64, cy: f64, k: f64, color: u32, clip: Rect) {
    stroke(s, &[(cx - k * 0.42, cy + k * 0.02), (cx - k * 0.12, cy + k * 0.32), (cx + k * 0.44, cy - k * 0.34)], (k * 0.2).max(1.4), color, clip);
}
