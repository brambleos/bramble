use alloc::collections::BTreeMap;
use alloc::vec::Vec;

use crate::{Lock, Mask, Raster, Rect, Surface, abs, ceil, floor};

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum Face {
    Regular = 0,
    Bold = 1,
    Mono = 2,
    MonoBold = 3,
}

impl Face {
    fn fallback(self) -> Option<Face> {
        match self as usize {
            4..=9 if self as usize % 2 == 1 => Some(Face::MonoBold),
            4..=9 => Some(Face::Mono),
            _ => None,
        }
    }
}

struct Font {
    data: &'static [u8],
    units: f32,
    ascent: f32,
    descent: f32,
    long_loca: bool,
    hmetrics: usize,
    num_glyphs: usize,
    hmtx: usize,
    loca: usize,
    glyf: usize,
    cmap: usize,
    cmap_format: u16,
    ascii: [u16; 256],
    x_height: f32,
}

fn u16_at(d: &[u8], o: usize) -> u16 {
    d.get(o..o + 2).map_or(0, |b| u16::from_be_bytes([b[0], b[1]]))
}

fn i16_at(d: &[u8], o: usize) -> i16 {
    u16_at(d, o) as i16
}

fn u32_at(d: &[u8], o: usize) -> u32 {
    d.get(o..o + 4).map_or(0, |b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
}

impl Font {
    fn parse(data: &'static [u8]) -> Option<Font> {
        let tables = u16_at(data, 4) as usize;
        let find = |tag: &[u8; 4]| {
            (0..tables).map(|i| 12 + 16 * i).find(|&r| data.get(r..r + 4) == Some(tag)).map(|r| u32_at(data, r + 8) as usize)
        };
        let head = find(b"head")?;
        let hhea = find(b"hhea")?;
        let maxp = find(b"maxp")?;
        let hmtx = find(b"hmtx")?;
        let loca = find(b"loca")?;
        let glyf = find(b"glyf")?;
        let cmap = find(b"cmap")?;
        let subtables = u16_at(data, cmap + 2) as usize;
        let mut best = None;
        for i in 0..subtables {
            let rec = cmap + 4 + 8 * i;
            let (platform, encoding) = (u16_at(data, rec), u16_at(data, rec + 2));
            let off = cmap + u32_at(data, rec + 4) as usize;
            let format = u16_at(data, off);
            let rank = match (platform, encoding, format) {
                (3, 10, 12) | (0, 4, 12) => 3,
                (3, 1, 4) | (0, 3, 4) => 2,
                (0, _, 4) => 1,
                _ => 0,
            };
            if rank > 0 && best.is_none_or(|(r, _, _)| rank > r) {
                best = Some((rank, off, format));
            }
        }
        let (_, cmap_off, cmap_format) = best?;
        let mut font = Font {
            data,
            units: u16_at(data, head + 18) as f32,
            ascent: i16_at(data, hhea + 4) as f32,
            descent: i16_at(data, hhea + 6) as f32,
            long_loca: i16_at(data, head + 50) != 0,
            hmetrics: u16_at(data, hhea + 34) as usize,
            num_glyphs: u16_at(data, maxp + 4) as usize,
            hmtx,
            loca,
            glyf,
            cmap: cmap_off,
            cmap_format,
            ascii: [0; 256],
            x_height: 0.0,
        };
        for c in 0..256u32 {
            font.ascii[c as usize] = font.lookup(c);
        }
        font.x_height = font.range(font.ascii[b'x' as usize]).map_or(0.0, |(a, _)| i16_at(data, a + 8) as f32);
        Some(font)
    }

    fn lookup(&self, c: u32) -> u16 {
        let d = self.data;
        let t = self.cmap;
        if self.cmap_format == 12 {
            let groups = u32_at(d, t + 12) as usize;
            let (mut lo, mut hi) = (0, groups);
            while lo < hi {
                let mid = (lo + hi) / 2;
                let g = t + 16 + 12 * mid;
                let (start, end) = (u32_at(d, g), u32_at(d, g + 4));
                if c < start {
                    hi = mid;
                } else if c > end {
                    lo = mid + 1;
                } else {
                    return (u32_at(d, g + 8) + c - start) as u16;
                }
            }
            return 0;
        }
        if c > 0xFFFF {
            return 0;
        }
        let segs = u16_at(d, t + 6) as usize / 2;
        let ends = t + 14;
        let starts = ends + segs * 2 + 2;
        let deltas = starts + segs * 2;
        let ranges = deltas + segs * 2;
        for i in 0..segs {
            let end = u16_at(d, ends + 2 * i) as u32;
            if c > end {
                continue;
            }
            let start = u16_at(d, starts + 2 * i) as u32;
            if c < start {
                return 0;
            }
            let delta = u16_at(d, deltas + 2 * i);
            let range = u16_at(d, ranges + 2 * i) as usize;
            if range == 0 {
                return (c as u16).wrapping_add(delta);
            }
            let at = ranges + 2 * i + range + 2 * (c - start) as usize;
            let g = u16_at(d, at);
            return if g == 0 { 0 } else { g.wrapping_add(delta) };
        }
        0
    }

    fn glyph(&self, c: char) -> u16 {
        let c = c as u32;
        if c < 256 { self.ascii[c as usize] } else { self.lookup(c) }
    }

    fn y_scale(&self, size: f32) -> f32 {
        let s = size / self.units;
        let px = self.x_height * s;
        if px < 4.0 {
            return s;
        }
        let k = floor(px + 0.5) / px;
        if abs(k - 1.0) > 0.05 { s } else { s * k }
    }

    fn advance(&self, g: u16) -> f32 {
        let i = (g as usize).min(self.hmetrics.saturating_sub(1));
        u16_at(self.data, self.hmtx + 4 * i) as f32
    }

    fn range(&self, g: u16) -> Option<(usize, usize)> {
        let g = g as usize;
        if g >= self.num_glyphs {
            return None;
        }
        let (a, b) = if self.long_loca {
            (u32_at(self.data, self.loca + 4 * g) as usize, u32_at(self.data, self.loca + 4 * g + 4) as usize)
        } else {
            (u16_at(self.data, self.loca + 2 * g) as usize * 2, u16_at(self.data, self.loca + 2 * g + 2) as usize * 2)
        };
        (b > a).then_some((self.glyf + a, self.glyf + b))
    }

    fn outline(&self, g: u16, m: [f32; 6], out: &mut Vec<Vec<(f32, f32, bool)>>, depth: u32) {
        let Some((start, end)) = self.range(g) else { return };
        let d = &self.data[..end.min(self.data.len())];
        let contours = i16_at(d, start);
        if contours >= 0 {
            self.simple(d, start, contours as usize, m, out);
        } else if depth < 6 {
            self.composite(d, start + 10, m, out, depth);
        }
    }

    fn simple(&self, d: &[u8], start: usize, contours: usize, m: [f32; 6], out: &mut Vec<Vec<(f32, f32, bool)>>) {
        let mut p = start + 10;
        let mut ends = Vec::with_capacity(contours);
        for _ in 0..contours {
            ends.push(u16_at(d, p) as usize);
            p += 2;
        }
        let points = ends.last().map_or(0, |&e| e + 1);
        if points > 4096 {
            return;
        }
        p += 2 + u16_at(d, p) as usize;
        let mut flags = Vec::with_capacity(points);
        while flags.len() < points && p < d.len() {
            let f = d[p];
            p += 1;
            flags.push(f);
            if f & 8 != 0 && p < d.len() {
                let n = d[p];
                p += 1;
                for _ in 0..n {
                    if flags.len() < points {
                        flags.push(f);
                    }
                }
            }
        }
        if flags.len() < points {
            return;
        }
        let mut xs = Vec::with_capacity(points);
        let mut v = 0i32;
        for &f in &flags {
            if f & 2 != 0 {
                let dx = *d.get(p).unwrap_or(&0) as i32;
                p += 1;
                v += if f & 16 != 0 { dx } else { -dx };
            } else if f & 16 == 0 {
                v += i16_at(d, p) as i32;
                p += 2;
            }
            xs.push(v);
        }
        let mut ys = Vec::with_capacity(points);
        v = 0;
        for &f in &flags {
            if f & 4 != 0 {
                let dy = *d.get(p).unwrap_or(&0) as i32;
                p += 1;
                v += if f & 32 != 0 { dy } else { -dy };
            } else if f & 32 == 0 {
                v += i16_at(d, p) as i32;
                p += 2;
            }
            ys.push(v);
        }
        let mut first = 0;
        for &e in &ends {
            if e < first || e >= points {
                return;
            }
            let contour = (first..=e)
                .map(|i| {
                    let (x, y) = (xs[i] as f32, ys[i] as f32);
                    (m[0] * x + m[2] * y + m[4], m[1] * x + m[3] * y + m[5], flags[i] & 1 != 0)
                })
                .collect();
            out.push(contour);
            first = e + 1;
        }
    }

    fn composite(&self, d: &[u8], mut p: usize, m: [f32; 6], out: &mut Vec<Vec<(f32, f32, bool)>>, depth: u32) {
        loop {
            let flags = u16_at(d, p);
            let g = u16_at(d, p + 2);
            p += 4;
            let (dx, dy) = if flags & 1 != 0 {
                let v = (i16_at(d, p) as f32, i16_at(d, p + 2) as f32);
                p += 4;
                v
            } else {
                let v = (*d.get(p).unwrap_or(&0) as i8 as f32, *d.get(p + 1).unwrap_or(&0) as i8 as f32);
                p += 2;
                v
            };
            let f2 = |o: usize| i16_at(d, o) as f32 / 16384.0;
            let (mut a, mut b, mut c, mut e) = (1.0, 0.0, 0.0, 1.0);
            if flags & 8 != 0 {
                a = f2(p);
                e = a;
                p += 2;
            } else if flags & 0x40 != 0 {
                a = f2(p);
                e = f2(p + 2);
                p += 4;
            } else if flags & 0x80 != 0 {
                a = f2(p);
                b = f2(p + 2);
                c = f2(p + 4);
                e = f2(p + 6);
                p += 8;
            }
            let (dx, dy) = if flags & 2 != 0 { (dx, dy) } else { (0.0, 0.0) };
            let local = [a, b, c, e, dx, dy];
            let combined = [
                m[0] * local[0] + m[2] * local[1],
                m[1] * local[0] + m[3] * local[1],
                m[0] * local[2] + m[2] * local[3],
                m[1] * local[2] + m[3] * local[3],
                m[0] * local[4] + m[2] * local[5] + m[4],
                m[1] * local[4] + m[3] * local[5] + m[5],
            ];
            self.outline(g, combined, out, depth + 1);
            if flags & 0x20 == 0 || p >= d.len() {
                break;
            }
        }
    }
}

pub struct Glyph {
    pub left: i32,
    pub top: i32,
    pub advance: f32,
    pub mask: Mask,
}

const PHASES: f32 = 4.0;
const TONE_STEPS: [u32; 3] = [64, 128, 204];

fn tone(color: u32) -> usize {
    let (r, g, b) = ((color >> 16) & 0xFF, (color >> 8) & 0xFF, color & 0xFF);
    let y = (54 * r + 183 * g + 19 * b) >> 8;
    TONE_STEPS.iter().filter(|&&t| y >= t).count()
}

fn darkening(size: f32) -> (f32, f32) {
    let x = (0.2 + 0.012 * size).min(1.3);
    (x, x * 0.5)
}

fn area(c: &[(f32, f32, bool)]) -> f32 {
    let n = c.len();
    (0..n).map(|i| c[i].0 * c[(i + 1) % n].1 - c[(i + 1) % n].0 * c[i].1).sum()
}

fn overlapping(contours: &[Vec<(f32, f32, bool)>]) -> bool {
    if contours.len() < 2 {
        return false;
    }
    let boxes: Vec<(f32, f32, f32, f32, bool)> = contours
        .iter()
        .map(|c| {
            let (mut x0, mut y0, mut x1, mut y1) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
            for &(x, y, _) in c {
                x0 = x0.min(x);
                y0 = y0.min(y);
                x1 = x1.max(x);
                y1 = y1.max(y);
            }
            (x0, y0, x1, y1, area(c) >= 0.0)
        })
        .collect();
    boxes.iter().enumerate().any(|(i, a)| boxes[i + 1..].iter().any(|b| a.4 == b.4 && a.0 < b.2 && b.0 < a.2 && a.1 < b.3 && b.1 < a.3))
}

fn embolden(contours: &mut [Vec<(f32, f32, bool)>], sx: f32, sy: f32) {
    let total: f32 = contours.iter().map(|c| area(c)).sum();
    let sign = if total >= 0.0 { 0.5 } else { -0.5 };
    let unit = |dx: f32, dy: f32| {
        let l = crate::sqrt(dx * dx + dy * dy);
        if l < 1e-4 { None } else { Some((dx / l, dy / l)) }
    };
    for c in contours.iter_mut() {
        let n = c.len();
        if n < 3 {
            continue;
        }
        let pts: Vec<(f32, f32)> = c.iter().map(|p| (p.0, p.1)).collect();
        for i in 0..n {
            let cur = pts[i];
            let prev = (1..n).map(|k| pts[(i + n - k) % n]).find(|p| unit(cur.0 - p.0, cur.1 - p.1).is_some());
            let next = (1..n).map(|k| pts[(i + k) % n]).find(|p| unit(p.0 - cur.0, p.1 - cur.1).is_some());
            let (Some(prev), Some(next)) = (prev, next) else { continue };
            let (Some(a), Some(b)) = (unit(cur.0 - prev.0, cur.1 - prev.1), unit(next.0 - cur.0, next.1 - cur.1)) else { continue };
            let (n1, n2) = ((a.1, -a.0), (b.1, -b.0));
            let d = (1.0 + n1.0 * n2.0 + n1.1 * n2.1).max(0.5);
            let (ox, oy) = ((n1.0 + n2.0) / d, (n1.1 + n2.1) / d);
            c[i].0 += ox * sx * sign;
            c[i].1 += oy * sy * sign;
        }
    }
}

fn trace(r: &mut Raster, contours: &[Vec<(f32, f32, bool)>], ox: f32, oy: f32, k: f32) {
    for c in contours {
        let n = c.len();
        if n < 2 {
            continue;
        }
        let pt = |i: usize| {
            let (x, y, on) = c[i % n];
            (((x - ox) * k, (y - oy) * k), on)
        };
        let mid = |a: (f32, f32), b: (f32, f32)| ((a.0 + b.0) / 2.0, (a.1 + b.1) / 2.0);
        let start_idx = (0..n).find(|&i| c[i].2);
        let (start, first) = match start_idx {
            Some(i) => (pt(i).0, i),
            None => (mid(pt(0).0, pt(1).0), 0),
        };
        let mut cur = start;
        let mut ctrl: Option<(f32, f32)> = None;
        for j in 1..=n {
            let (p, on) = pt(first + j);
            if on {
                match ctrl.take() {
                    Some(cp) => r.quad(cur, cp, p),
                    None => r.line(cur.0, cur.1, p.0, p.1),
                }
                cur = p;
            } else if let Some(cp) = ctrl {
                let m = mid(cp, p);
                r.quad(cur, cp, m);
                cur = m;
                ctrl = Some(p);
            } else {
                ctrl = Some(p);
            }
        }
        match ctrl {
            Some(cp) => r.quad(cur, cp, start),
            None => r.line(cur.0, cur.1, start.0, start.1),
        }
    }
}

const FINE: usize = 4;

fn rasterize(font: &Font, g: u16, size: f32, phase: u32, tone: usize) -> Glyph {
    let scale = size / font.units;
    let advance = font.advance(g) * scale;
    let mut contours = Vec::new();
    font.outline(g, [scale, 0.0, 0.0, -font.y_scale(size), phase as f32 / PHASES, 0.0], &mut contours, 0);
    let (sx, sy) = darkening(size);
    embolden(&mut contours, sx, sy);
    let (mut x0, mut y0, mut x1, mut y1) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
    for c in &contours {
        for &(x, y, _) in c {
            x0 = x0.min(x);
            y0 = y0.min(y);
            x1 = x1.max(x);
            y1 = y1.max(y);
        }
    }
    if contours.is_empty() || x1 <= x0 || y1 <= y0 || x1 - x0 > 1024.0 || y1 - y0 > 1024.0 {
        return Glyph { left: 0, top: 0, advance, mask: Mask::new(1, 1) };
    }
    let left = floor(x0) as i32 - 1;
    let top = floor(y0) as i32 - 1;
    let w = (ceil(x1) as i32 - left + 2) as usize;
    let h = (ceil(y1) as i32 - top + 2) as usize;
    let table = &crate::tone::TONES[tone.min(3)];
    let (ox, oy) = (left as f32, top as f32);
    if !overlapping(&contours) {
        let mut r = Raster::new(w, h);
        trace(&mut r, &contours, ox, oy, 1.0);
        return Glyph { left, top, advance, mask: r.mask_with(table) };
    }
    let (fw, fh) = (w * FINE, h * FINE);
    let mut r = Raster::new(fw, fh);
    trace(&mut r, &contours, ox, oy, FINE as f32);
    let cover = r.coverage();
    let mut mask = Mask::new(w as i32, h as i32);
    let k = 1.0 / (FINE * FINE) as f32;
    for y in 0..h {
        for x in 0..w {
            let mut sum = 0.0;
            for fy in 0..FINE {
                let row = (y * FINE + fy) * fw + x * FINE;
                sum += cover[row..row + FINE].iter().sum::<f32>();
            }
            mask.a[y * w + x] = table[((sum * k).min(1.0) * 255.0 + 0.5) as usize];
        }
    }
    Glyph { left, top, advance, mask }
}

struct Fonts {
    faces: Vec<Option<Font>>,
    cache: BTreeMap<u64, Glyph>,
}

static FONTS: Lock<Option<Fonts>> = Lock::new(None);
static SOURCES: Lock<Vec<&'static [u8]>> = Lock::new(Vec::new());

pub fn install(sources: &[&'static [u8]]) {
    *SOURCES.lock() = sources.to_vec();
    *FONTS.lock() = None;
}
const CACHE_MAX: usize = 8192;

fn with_fonts<R>(f: impl FnOnce(&mut Fonts) -> R) -> R {
    let mut guard = FONTS.lock();
    let fonts = guard.get_or_insert_with(|| Fonts {
        faces: SOURCES.lock().iter().map(|d| Font::parse(d)).collect(),
        cache: BTreeMap::new(),
    });
    f(fonts)
}

pub fn available() -> bool {
    with_fonts(|f| f.faces.iter().take(4).all(|x| x.is_some()))
}

fn key(face: Face, size: f32, g: u16, phase: u32, tone: usize) -> u64 {
    (face as u64) << 48 | (tone as u64) << 44 | (phase as u64) << 40 | ((size * 4.0) as u64 & 0xFFFF) << 16 | g as u64
}

fn resolve(fonts: &Fonts, face: Face, c: char) -> Option<(Face, u16)> {
    let mut face = face;
    if fonts.faces.get(face as usize).is_none_or(|x| x.is_none()) {
        face = face.fallback()?;
    }
    let mut g = fonts.faces.get(face as usize)?.as_ref()?.glyph(c);
    if g == 0
        && c != ' '
        && let Some(fb) = face.fallback()
        && let Some(alt) = fonts.faces.get(fb as usize).and_then(|x| x.as_ref()).map(|x| x.glyph(c))
        && alt != 0
    {
        face = fb;
        g = alt;
    }
    if g == 0 && c != ' ' {
        g = fonts.faces[face as usize].as_ref()?.glyph('?');
    }
    Some((face, g))
}

fn advance_of(fonts: &Fonts, face: Face, size: f32, c: char) -> Option<f32> {
    let (face, g) = resolve(fonts, face, c)?;
    let font = fonts.faces[face as usize].as_ref()?;
    Some(font.advance(g) * size / font.units)
}

fn glyph_at<R>(fonts: &mut Fonts, face: Face, size: f32, c: char, phase: u32, tone: usize, f: impl FnOnce(&Glyph) -> R) -> Option<R> {
    let (face, g) = resolve(fonts, face, c)?;
    let k = key(face, size, g, phase, tone);
    if !fonts.cache.contains_key(&k) {
        if fonts.cache.len() >= CACHE_MAX {
            fonts.cache.clear();
        }
        let glyph = rasterize(fonts.faces[face as usize].as_ref()?, g, size, phase, tone);
        fonts.cache.insert(k, glyph);
    }
    fonts.cache.get(&k).map(f)
}

pub fn metrics(face: Face, size: f32) -> (i32, i32) {
    with_fonts(|f| {
        let font = f.faces.get(face as usize).and_then(|x| x.as_ref()).or_else(|| face.fallback().and_then(|fb| f.faces.get(fb as usize)).and_then(|x| x.as_ref()));
        font.map_or((size as i32, 0), |font| {
            let s = size / font.units;
            (ceil(font.ascent * s) as i32, ceil(-font.descent * s) as i32)
        })
    })
}

pub fn measure(face: Face, size: f32, text: &str) -> i32 {
    with_fonts(|f| {
        let mut x = 0.0;
        for c in text.chars() {
            x += advance_of(f, face, size, c).unwrap_or(0.0);
        }
        ceil(x) as i32
    })
}

#[allow(clippy::too_many_arguments)]
pub fn draw(s: &mut Surface, x: f32, baseline: i32, face: Face, size: f32, text: &str, color: u32, clip: Rect) -> f32 {
    let tone = tone(color);
    with_fonts(|f| {
        let mut pen = x;
        for c in text.chars() {
            let at = floor(pen * PHASES + 0.5);
            let px = floor(at / PHASES) as i32;
            let phase = (at - px as f32 * PHASES) as u32 % 4;
            pen += glyph_at(f, face, size, c, phase, tone, |g| {
                if g.mask.w > 1 {
                    s.mask(&g.mask, px + g.left, baseline + g.top, color, clip);
                }
                g.advance
            })
            .unwrap_or(0.0);
        }
        pen
    })
}
