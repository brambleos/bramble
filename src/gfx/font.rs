use alloc::collections::BTreeMap;
use alloc::vec::Vec;

use super::{Mask, Raster, Rect, Surface, ceil, floor};
use crate::sync::SpinLock;

static UI_REGULAR: &[u8] = include_bytes!("../../assets/fonts/ui-regular.ttf");
static UI_BOLD: &[u8] = include_bytes!("../../assets/fonts/ui-bold.ttf");
static MONO_REGULAR: &[u8] = include_bytes!("../../assets/fonts/mono-regular.ttf");
static MONO_BOLD: &[u8] = include_bytes!("../../assets/fonts/mono-bold.ttf");
static JET_REGULAR: &[u8] = include_bytes!("../../assets/fonts/jetbrains-regular.ttf");
static JET_BOLD: &[u8] = include_bytes!("../../assets/fonts/jetbrains-bold.ttf");
static FIRA_REGULAR: &[u8] = include_bytes!("../../assets/fonts/fira-regular.ttf");
static FIRA_BOLD: &[u8] = include_bytes!("../../assets/fonts/fira-bold.ttf");
static COURIER_REGULAR: &[u8] = include_bytes!("../../assets/fonts/courier-regular.ttf");
static COURIER_BOLD: &[u8] = include_bytes!("../../assets/fonts/courier-bold.ttf");

pub fn files() -> [(&'static str, &'static [u8]); 10] {
    [
        ("UI-Regular.ttf", UI_REGULAR),
        ("UI-Bold.ttf", UI_BOLD),
        ("Mono-Regular.ttf", MONO_REGULAR),
        ("Mono-Bold.ttf", MONO_BOLD),
        ("JetBrainsMono-Regular.ttf", JET_REGULAR),
        ("JetBrainsMono-Bold.ttf", JET_BOLD),
        ("FiraMono-Regular.ttf", FIRA_REGULAR),
        ("FiraMono-Bold.ttf", FIRA_BOLD),
        ("CourierPrime-Regular.ttf", COURIER_REGULAR),
        ("CourierPrime-Bold.ttf", COURIER_BOLD),
    ]
}
const ALL: [&[u8]; 10] = [UI_REGULAR, UI_BOLD, MONO_REGULAR, MONO_BOLD, JET_REGULAR, JET_BOLD, FIRA_REGULAR, FIRA_BOLD, COURIER_REGULAR, COURIER_BOLD];

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum Face {
    Regular = 0,
    Bold = 1,
    Mono = 2,
    MonoBold = 3,
    Jet = 4,
    JetBold = 5,
    Fira = 6,
    FiraBold = 7,
    Courier = 8,
    CourierBold = 9,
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
        };
        for c in 0..256u32 {
            font.ascii[c as usize] = font.lookup(c);
        }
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

fn rasterize(font: &Font, g: u16, size: f32) -> Glyph {
    let scale = size / font.units;
    let advance = font.advance(g) * scale;
    let mut contours = Vec::new();
    font.outline(g, [scale, 0.0, 0.0, -scale, 0.0, 0.0], &mut contours, 0);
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
    let mut r = Raster::new(w, h);
    let (ox, oy) = (left as f32, top as f32);
    for c in &contours {
        let n = c.len();
        if n < 2 {
            continue;
        }
        let pt = |i: usize| {
            let (x, y, on) = c[i % n];
            ((x - ox, y - oy), on)
        };
        let mid = |a: (f32, f32), b: (f32, f32)| ((a.0 + b.0) / 2.0, (a.1 + b.1) / 2.0);
        let start_idx = (0..n).find(|&i| c[i].2);
        let (start, first) = match start_idx {
            Some(i) => (pt(i).0, i),
            None => (mid(pt(0).0, pt(1).0), 0),
        };
        let mut cur = start;
        let mut ctrl: Option<(f32, f32)> = None;
        for k in 1..=n {
            let (p, on) = pt(first + k);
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
    Glyph { left, top, advance, mask: r.mask(0.3) }
}

struct Fonts {
    faces: Vec<Option<Font>>,
    cache: BTreeMap<u64, Glyph>,
}

static FONTS: SpinLock<Option<Fonts>> = SpinLock::new(None);
const CACHE_MAX: usize = 4096;

fn with_fonts<R>(f: impl FnOnce(&mut Fonts) -> R) -> R {
    let mut guard = FONTS.lock();
    let fonts = guard.get_or_insert_with(|| Fonts {
        faces: ALL.iter().map(|d| Font::parse(d)).collect(),
        cache: BTreeMap::new(),
    });
    f(fonts)
}

pub fn available() -> bool {
    with_fonts(|f| f.faces.iter().take(4).all(|x| x.is_some()))
}

fn key(face: Face, size: f32, g: u16) -> u64 {
    (face as u64) << 48 | ((size * 4.0) as u64 & 0xFFFF) << 16 | g as u64
}

fn glyph_do<R>(fonts: &mut Fonts, face: Face, size: f32, c: char, f: impl FnOnce(&Glyph) -> R) -> Option<R> {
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
    let k = key(face, size, g);
    if !fonts.cache.contains_key(&k) {
        if fonts.cache.len() >= CACHE_MAX {
            fonts.cache.clear();
        }
        let glyph = rasterize(fonts.faces[face as usize].as_ref()?, g, size);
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

pub fn advance(face: Face, size: f32, c: char) -> f32 {
    with_fonts(|f| glyph_do(f, face, size, c, |g| g.advance).unwrap_or(size / 2.0))
}

pub fn measure(face: Face, size: f32, text: &str) -> i32 {
    with_fonts(|f| {
        let mut x = 0.0;
        for c in text.chars() {
            x += glyph_do(f, face, size, c, |g| g.advance).unwrap_or(0.0);
        }
        ceil(x) as i32
    })
}

#[allow(clippy::too_many_arguments)]
pub fn draw(s: &mut Surface, x: f32, baseline: i32, face: Face, size: f32, text: &str, color: u32, clip: Rect) -> f32 {
    with_fonts(|f| {
        let mut pen = x;
        for c in text.chars() {
            let px = floor(pen + 0.5) as i32;
            pen += glyph_do(f, face, size, c, |g| {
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

#[allow(clippy::too_many_arguments)]
pub fn draw_char(s: &mut Surface, x: i32, baseline: i32, face: Face, size: f32, c: char, color: u32, clip: Rect) {
    with_fonts(|f| {
        glyph_do(f, face, size, c, |g| {
            if g.mask.w > 1 {
                s.mask(&g.mask, x + g.left, baseline + g.top, color, clip);
            }
        })
    });
}
