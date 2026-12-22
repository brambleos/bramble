use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

#[derive(Clone, PartialEq, Debug)]
pub enum Wallpaper {
    Theme(usize),
    Color(usize),
    Image(String),
}

use crate::brand;
use crate::{self as gfx, Face, Mask, PI, Rect, Surface, ceil, cos, fill_polygon, floor, font, rgb, rgba, sin};

const BAYER: [u32; 16] = [0, 8, 2, 10, 12, 4, 14, 6, 3, 11, 1, 9, 15, 7, 13, 5];

struct Ribbon {
    color: [f32; 3],
    center: f32,
    amp: f32,
    freq: f32,
    phase: f32,
    amp2: f32,
    freq2: f32,
    width: f32,
    strength: f32,
}

fn hex(c: u32) -> [f32; 3] {
    [((c >> 16) & 0xFF) as f32, ((c >> 8) & 0xFF) as f32, (c & 0xFF) as f32]
}

fn mixf(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t, a[2] + (b[2] - a[2]) * t]
}

pub struct Theme {
    pub name: &'static str,
    base: [u32; 4],
    ribbons: [u32; 4],
    phase: f32,
}

pub const THEMES: [Theme; 6] = [
    Theme { name: "Bramble", base: [0x0B1240, 0x221F66, 0x4B2472, 0x7A2E6E], ribbons: [0x3E8EF0, 0x8B63FF, 0xF0608F, 0xFFA36B], phase: 0.0 },
    Theme { name: "Lagoon", base: [0x04263A, 0x07445C, 0x0C6670, 0x1A8A7A], ribbons: [0x2FC3E6, 0x3EE0B0, 0x7AF0C8, 0xF5E28A], phase: 1.3 },
    Theme { name: "Ember", base: [0x1A0A12, 0x3D0F1E, 0x6E1A24, 0xA3342A], ribbons: [0xFF7A45, 0xFFB347, 0xFF4F6D, 0xFFD27A], phase: 2.4 },
    Theme { name: "Fern", base: [0x0A1A12, 0x123824, 0x1F5434, 0x3A6E3C], ribbons: [0x8BD46A, 0x4FB477, 0xC6E88A, 0xF2D06B], phase: 3.7 },
    Theme { name: "Dusk", base: [0x120F2E, 0x2A1F5A, 0x4D3A8C, 0x8E6FC4], ribbons: [0x6E8BFF, 0xB38CFF, 0xFF9AD5, 0xFFD1A1], phase: 4.6 },
    Theme { name: "Graphite", base: [0x101114, 0x1E2026, 0x2F323A, 0x4A4E58], ribbons: [0x7D8597, 0xA7AEBE, 0x5C6577, 0xC9CED8], phase: 5.5 },
];

pub const COLORS: [(&str, u32); 8] = [
    ("Midnight", 0x1C2340),
    ("Ocean", 0x1E5A8C),
    ("Teal", 0x1F7A74),
    ("Moss", 0x3F6B3A),
    ("Plum", 0x5A2D6E),
    ("Rust", 0x9A4A2A),
    ("Stone", 0x8A8A86),
    ("Silver", 0xC9CBD0),
];

fn base(theme: &Theme, v: f32) -> [f32; 3] {
    let b = theme.base;
    let stops = [(0.0, hex(b[0])), (0.35, hex(b[1])), (0.7, hex(b[2])), (1.0, hex(b[3]))];
    for i in 0..stops.len() - 1 {
        let (a, b) = (stops[i], stops[i + 1]);
        if v <= b.0 {
            return mixf(a.1, b.1, ((v - a.0) / (b.0 - a.0)).clamp(0.0, 1.0));
        }
    }
    stops[stops.len() - 1].1
}

fn small_wallpaper(theme: &Theme, sw: usize, sh: usize) -> Vec<[f32; 3]> {
    let (c, ph) = (theme.ribbons, theme.phase);
    let ribbons = [
        Ribbon { color: hex(c[0]), center: 0.36, amp: 0.06, freq: 1.1, phase: 0.6 + ph, amp2: 0.025, freq2: 2.7, width: 0.075, strength: 0.55 },
        Ribbon { color: hex(c[1]), center: 0.52, amp: 0.09, freq: 0.9, phase: 2.1 + ph, amp2: 0.03, freq2: 2.2, width: 0.11, strength: 0.7 },
        Ribbon { color: hex(c[2]), center: 0.68, amp: 0.07, freq: 1.3, phase: 4.0 + ph, amp2: 0.02, freq2: 3.1, width: 0.10, strength: 0.85 },
        Ribbon { color: hex(c[3]), center: 0.86, amp: 0.05, freq: 1.0, phase: 1.2 + ph, amp2: 0.02, freq2: 2.4, width: 0.10, strength: 0.75 },
    ];
    let mut cols = Vec::with_capacity(sw * ribbons.len());
    for x in 0..sw {
        let u = x as f32 / (sw - 1).max(1) as f32;
        for r in &ribbons {
            let c = r.center + r.amp * sin(r.freq * u * 2.0 * PI + r.phase) + r.amp2 * sin(r.freq2 * u * 2.0 * PI + r.phase * 1.7);
            let w = r.width * (1.0 + 0.35 * sin(1.7 * u * 2.0 * PI + r.phase * 0.5));
            cols.push((c, w));
        }
    }
    let mut out = vec![[0.0f32; 3]; sw * sh];
    for y in 0..sh {
        let v = y as f32 / (sh - 1).max(1) as f32;
        let b = base(theme, v);
        for x in 0..sw {
            let u = x as f32 / (sw - 1).max(1) as f32;
            let mut c = b;
            for (i, r) in ribbons.iter().enumerate() {
                let (center, width) = cols[x * ribbons.len() + i];
                let d = (v - center) / width;
                if d > -1.6 && d < 1.6 {
                    let core = (1.0 - d * d * 0.45).max(0.0);
                    let a = core * core * r.strength;
                    let edge = (1.0 - ((d + 0.55) * 3.0) * ((d + 0.55) * 3.0)).max(0.0) * 0.25;
                    c = mixf(c, r.color, a.min(1.0));
                    c = mixf(c, [255.0, 255.0, 255.0], edge * r.strength);
                }
            }
            let (du, dv) = (u - 0.5, v - 0.45);
            let vig = 1.0 - 0.35 * (du * du + dv * dv);
            out[y * sw + x] = [c[0] * vig, c[1] * vig, c[2] * vig];
        }
    }
    out
}

fn blur_small(img: &mut [[f32; 3]], w: usize, h: usize, r: usize) {
    let mut tmp = vec![[0.0f32; 3]; w.max(h)];
    for _ in 0..3 {
        for y in 0..h {
            box_line(img, y * w, 1, w, r, &mut tmp);
        }
        for x in 0..w {
            box_line(img, x, w, h, r, &mut tmp);
        }
    }
}

fn box_line(img: &mut [[f32; 3]], start: usize, stride: usize, n: usize, r: usize, tmp: &mut [[f32; 3]]) {
    let at = |i: isize| -> usize { start + (i.clamp(0, n as isize - 1) as usize) * stride };
    let div = (2 * r + 1) as f32;
    let mut sum = [0.0f32; 3];
    for i in -(r as isize)..=(r as isize) {
        let p = img[at(i)];
        for c in 0..3 {
            sum[c] += p[c];
        }
    }
    for (i, t) in tmp.iter_mut().enumerate().take(n) {
        *t = [sum[0] / div, sum[1] / div, sum[2] / div];
        let (add, sub) = (img[at(i as isize + r as isize + 1)], img[at(i as isize - r as isize)]);
        for c in 0..3 {
            sum[c] += add[c] - sub[c];
        }
    }
    for (i, t) in tmp.iter().enumerate().take(n) {
        img[start + i * stride] = *t;
    }
}

fn upscale(img: &[[f32; 3]], sw: usize, sh: usize, w: i32, h: i32, tint: Option<(u32, f32)>) -> Surface {
    let mut s = Surface::new(w, h, 0);
    let r = s.bounds();
    upscale_into(img, sw, sh, w, h, tint, &mut s, 0, 0, r);
    s
}

#[allow(clippy::too_many_arguments)]
fn upscale_into(img: &[[f32; 3]], sw: usize, sh: usize, w: i32, h: i32, tint: Option<(u32, f32)>, dst: &mut Surface, ox: i32, oy: i32, r: Rect) {
    let r = r.intersect(&dst.bounds()).intersect(&Rect::new(ox, oy, w, h));
    if r.is_empty() {
        return;
    }
    let fx = (sw - 1) as f32 / (w - 1).max(1) as f32;
    let fy = (sh - 1) as f32 / (h - 1).max(1) as f32;
    let tint = tint.map(|(c, a)| (hex(c), a));
    let (x0, x1) = (r.x - ox, r.x + r.w - ox);
    let lo = ((x0 as f32 * fx) as usize).min(sw - 1);
    let hi = (((x1 - 1) as f32 * fx) as usize + 2).min(sw);
    let mut row = vec![[0.0f32; 3]; sw];
    for dy in r.y..r.y + r.h {
        let y = dy - oy;
        let syf = y as f32 * fy;
        let sy = (syf as usize).min(sh - 1);
        let sy2 = (sy + 1).min(sh - 1);
        let ty = syf - sy as f32;
        for (x, v) in row.iter_mut().enumerate().take(hi).skip(lo) {
            let (a, b) = (img[sy * sw + x], img[sy2 * sw + x]);
            *v = mixf(a, b, ty);
            if let Some((c, t)) = tint {
                *v = mixf(*v, c, t);
            }
        }
        let start = (dy * dst.w + r.x) as usize;
        let line = &mut dst.px[start..start + r.w as usize];
        for (i, p) in line.iter_mut().enumerate() {
            let x = x0 + i as i32;
            let sxf = x as f32 * fx;
            let sx = (sxf as usize).min(sw - 1);
            let sx2 = (sx + 1).min(sw - 1);
            let c = mixf(row[sx], row[sx2], sxf - sx as f32);
            let d = BAYER[(y as usize & 3) * 4 + (x as usize & 3)] as f32 / 16.0;
            let q = |v: f32| (v + d).clamp(0.0, 255.0) as u32;
            *p = 0xFF00_0000 | q(c[0]) << 16 | q(c[1]) << 8 | q(c[2]);
        }
    }
}

pub const FROSTED: Option<(u32, f32)> = Some((0xF2F2F7, 0.0));
pub const DIMMED: Option<(u32, f32)> = Some((0x05060F, 0.28));

pub struct Soft {
    img: Vec<[f32; 3]>,
    sw: usize,
    sh: usize,
    pub w: i32,
    pub h: i32,
}

impl Soft {
    pub fn paint(&self, dst: &mut Surface, ox: i32, oy: i32, r: Rect, tint: Option<(u32, f32)>) {
        upscale_into(&self.img, self.sw, self.sh, self.w, self.h, tint, dst, ox, oy, r);
    }

    pub fn surface(&self, tint: Option<(u32, f32)>) -> Surface {
        upscale(&self.img, self.sw, self.sh, self.w, self.h, tint)
    }
}

pub struct Backdrop {
    pub sharp: Surface,
    pub soft: Soft,
    pub light_top: bool,
}

pub fn backdrop(w: i32, h: i32, choice: &Wallpaper) -> Backdrop {
    let (sw, sh) = ((w / 4).max(2) as usize, (h / 4).max(2) as usize);
    let img = small_image(choice, sw, sh);
    let sharp = upscale(&img, sw, sh, w, h, None);
    soften(sharp, img, sw, sh)
}

pub fn backdrop_from(sharp: Surface) -> Backdrop {
    let (sw, sh) = ((sharp.w / 4).max(2) as usize, (sharp.h / 4).max(2) as usize);
    let img = shrink(&sharp, sw, sh);
    soften(sharp, img, sw, sh)
}

fn small_image(choice: &Wallpaper, sw: usize, sh: usize) -> Vec<[f32; 3]> {
    match choice {
        Wallpaper::Color(i) => vec![hex(COLORS[(*i).min(COLORS.len() - 1)].1); sw * sh],
        Wallpaper::Theme(i) => small_wallpaper(&THEMES[(*i).min(THEMES.len() - 1)], sw, sh),
        Wallpaper::Image(_) => small_wallpaper(&THEMES[0], sw, sh),
    }
}

fn shrink(sharp: &Surface, sw: usize, sh: usize) -> Vec<[f32; 3]> {
    let (w, h) = (sharp.w, sharp.h);
    let mut img = vec![[0.0f32; 3]; sw * sh];
    for (y, row) in img.chunks_mut(sw).enumerate() {
        for (x, out) in row.iter_mut().enumerate() {
            let mut acc = [0.0f32; 3];
            let mut n = 0.0;
            for dy in 0..4 {
                for dx in 0..4 {
                    let (px, py) = ((x * 4 + dx) as i32, (y * 4 + dy) as i32);
                    if px < w && py < h {
                        let c = sharp.px[(py * w + px) as usize];
                        acc[0] += ((c >> 16) & 0xFF) as f32;
                        acc[1] += ((c >> 8) & 0xFF) as f32;
                        acc[2] += (c & 0xFF) as f32;
                        n += 1.0;
                    }
                }
            }
            let n: f32 = if n > 0.0 { n } else { 1.0 };
            *out = [acc[0] / n, acc[1] / n, acc[2] / n];
        }
    }
    img
}

fn soften(sharp: Surface, mut img: Vec<[f32; 3]>, sw: usize, sh: usize) -> Backdrop {
    let (w, h) = (sharp.w, sharp.h);
    blur_small(&mut img, sw, sh, 5);
    let band = (sh / 30).max(1);
    let mut lum = 0.0f32;
    for p in &img[..band * sw] {
        lum += 0.2126 * p[0] + 0.7152 * p[1] + 0.0722 * p[2];
    }
    let light_top = lum / (band * sw) as f32 > 168.0;
    Backdrop { sharp, soft: Soft { img, sw, sh, w, h }, light_top }
}

pub struct Wallpapers {
    pub sharp: Surface,
    pub frosted: Surface,
    pub dim: Surface,
    pub light_top: bool,
}

pub fn wallpapers(w: i32, h: i32, choice: &Wallpaper) -> Wallpapers {
    let (sw, sh) = ((w / 4).max(2) as usize, (h / 4).max(2) as usize);
    let img = match choice {
        Wallpaper::Color(i) => vec![hex(COLORS[(*i).min(COLORS.len() - 1)].1); sw * sh],
        Wallpaper::Theme(i) => small_wallpaper(&THEMES[(*i).min(THEMES.len() - 1)], sw, sh),
        Wallpaper::Image(_) => small_wallpaper(&THEMES[0], sw, sh),
    };
    let sharp = upscale(&img, sw, sh, w, h, None);
    finish(sharp, img, sw, sh)
}

pub fn wallpapers_from(sharp: Surface) -> Wallpapers {
    let (w, h) = (sharp.w, sharp.h);
    let (sw, sh) = ((w / 4).max(2) as usize, (h / 4).max(2) as usize);
    let mut img = vec![[0.0f32; 3]; sw * sh];
    for (y, row) in img.chunks_mut(sw).enumerate() {
        for (x, out) in row.iter_mut().enumerate() {
            let mut acc = [0.0f32; 3];
            let mut n = 0.0;
            for dy in 0..4 {
                for dx in 0..4 {
                    let (px, py) = ((x * 4 + dx) as i32, (y * 4 + dy) as i32);
                    if px < w && py < h {
                        let c = sharp.px[(py * w + px) as usize];
                        acc[0] += ((c >> 16) & 0xFF) as f32;
                        acc[1] += ((c >> 8) & 0xFF) as f32;
                        acc[2] += (c & 0xFF) as f32;
                        n += 1.0;
                    }
                }
            }
            let n: f32 = if n > 0.0 { n } else { 1.0 };
            *out = [acc[0] / n, acc[1] / n, acc[2] / n];
        }
    }
    finish(sharp, img, sw, sh)
}

fn finish(sharp: Surface, mut img: Vec<[f32; 3]>, sw: usize, sh: usize) -> Wallpapers {
    let (w, h) = (sharp.w, sharp.h);
    blur_small(&mut img, sw, sh, 5);
    let band = (sh / 30).max(1);
    let mut lum = 0.0f32;
    for p in &img[..band * sw] {
        lum += 0.2126 * p[0] + 0.7152 * p[1] + 0.0722 * p[2];
    }
    let light_top = lum / (band * sw) as f32 > 168.0;
    let frosted = upscale(&img, sw, sh, w, h, Some((0xF2F2F7, 0.0)));
    let dim = upscale(&img, sw, sh, w, h, Some((0x05060F, 0.28)));
    Wallpapers { sharp, frosted, dim, light_top }
}

pub fn theme_thumb(i: usize, w: i32, h: i32) -> Surface {
    let (sw, sh) = ((w / 3).max(2) as usize, (h / 3).max(2) as usize);
    let img = small_wallpaper(&THEMES[i.min(THEMES.len() - 1)], sw, sh);
    upscale(&img, sw, sh, w, h, None)
}

pub fn squircle_radius(size: f32) -> f32 {
    // The continuous curve of Liquid Glass begins its bend earlier.
    let smooth = size * 0.225 * crate::SMOOTH_REACH;
    if smooth >= 16.0 && crate::theme::glass() { smooth } else { size * 0.225 }
}

pub fn icon_canvas(size: i32) -> (Surface, Rect) {
    let mut s = Surface::new(size, size, 0);
    let m = (size as f32 * 0.08) as i32;
    let body = Rect::new(m, m - (size as f32 * 0.01) as i32, size - 2 * m, size - 2 * m);
    let blur = (size / 28).max(1);
    let shadow = Mask::shadow(body.w, body.h, squircle_radius(body.w as f32), blur, 110);
    let clip = s.bounds();
    s.mask(&shadow, body.x - 2 * blur, body.y - 2 * blur + (size / 48).max(1), rgb(0, 0, 0), clip);
    (s, body)
}

pub fn app_icon(size: i32, name: &str) -> Surface {
    let (mut s, body) = icon_canvas(size);
    let r = squircle_radius(body.w as f32);
    let h = name.bytes().fold(2166136261u32, |h, b| (h ^ b as u32).wrapping_mul(16777619));
    const HUES: [(u32, u32); 8] = [
        (0xFF5A_9CF8, 0xFF1F_5FD6),
        (0xFF6B_D6A0, 0xFF1E_9A62),
        (0xFFFF_B347, 0xFFE0_6A12),
        (0xFFFF_6F7D, 0xFFD0_2E48),
        (0xFFB2_8CFF, 0xFF6E_44D8),
        (0xFF5F_D8E0, 0xFF1C_8FA6),
        (0xFFFF_8FC8, 0xFFC8_3A8E),
        (0xFF9C_A3AF, 0xFF4B_5260),
    ];
    let (top, bottom) = HUES[(h % HUES.len() as u32) as usize];
    s.rounded_gradient(body, r, top, bottom);
    s.rounded_border(body, r, 1.0, rgba(255, 255, 255, 60));
    let letter: alloc::string::String = name.chars().find(|c| c.is_alphanumeric()).map(|c| c.to_uppercase().collect()).unwrap_or_default();
    let fs = body.w as f32 * 0.52;
    let (asc, desc) = font::metrics(Face::Bold, fs);
    let tw = font::measure(Face::Bold, fs, &letter);
    let base = body.y + (body.h + asc - desc) / 2;
    let clip = s.bounds();
    font::draw(&mut s, (body.x + (body.w - tw) / 2) as f32, base + (size / 64).max(1), Face::Bold, fs, &letter, rgba(0, 0, 0, 50), clip);
    font::draw(&mut s, (body.x + (body.w - tw) / 2) as f32, base, Face::Bold, fs, &letter, rgb(255, 255, 255), clip);
    s
}


pub fn launchpad_icon(size: i32) -> Surface {
    let (mut s, body) = icon_canvas(size);
    let r = squircle_radius(body.w as f32);
    s.rounded_gradient(body, r, rgb(236, 238, 244), rgb(196, 200, 212));
    s.rounded_border(body, r, 1.0, rgba(255, 255, 255, 90));
    const TILES: [u32; 9] = [0xFFFF_6F7D, 0xFFFF_B347, 0xFFFF_D84A, 0xFF6B_D6A0, 0xFF5F_D8E0, 0xFF5A_9CF8, 0xFFB2_8CFF, 0xFFFF_8FC8, 0xFF9C_A3AF];
    let cell = body.w as f32 * 0.22;
    let gap = body.w as f32 * 0.07;
    let start_x = body.x as f32 + (body.w as f32 - 3.0 * cell - 2.0 * gap) / 2.0;
    let start_y = body.y as f32 + (body.h as f32 - 3.0 * cell - 2.0 * gap) / 2.0;
    for (i, c) in TILES.iter().enumerate() {
        let x = start_x + (i % 3) as f32 * (cell + gap);
        let y = start_y + (i / 3) as f32 * (cell + gap);
        s.rounded(Rect::new(x as i32, y as i32, cell as i32, cell as i32), cell * 0.28, *c);
    }
    s
}

fn gear(cx: f32, cy: f32, r_out: f32, r_in: f32, teeth: usize) -> Vec<(f32, f32)> {
    let mut pts = Vec::with_capacity(teeth * 4);
    let pitch = 2.0 * PI / teeth as f32;
    for k in 0..teeth {
        let a = k as f32 * pitch;
        for (da, r) in [(-0.30, r_in), (-0.17, r_out), (0.17, r_out), (0.30, r_in)] {
            let ang = a + da * pitch;
            pts.push((cx + r * cos(ang), cy + r * sin(ang)));
        }
    }
    pts
}

pub fn settings_icon(size: i32) -> Surface {
    let (mut s, body) = icon_canvas(size);
    let r = squircle_radius(body.w as f32);
    s.rounded_gradient(body, r, rgb(176, 178, 186), rgb(112, 114, 122));
    s.rounded_border(body, r, 1.0, rgba(255, 255, 255, 60));
    let clip = s.bounds();
    let (cx, cy) = (body.x as f32 + body.w as f32 / 2.0, body.y as f32 + body.h as f32 / 2.0);
    let bw = body.w as f32;
    fill_polygon(&mut s, &gear(cx, cy + bw * 0.01, bw * 0.40, bw * 0.31, 14), rgba(0, 0, 0, 60), clip);
    fill_polygon(&mut s, &gear(cx, cy, bw * 0.40, bw * 0.31, 14), rgb(60, 62, 68), clip);
    s.circle(cx, cy, bw * 0.27, rgb(150, 152, 160));
    s.circle(cx, cy, bw * 0.235, rgb(84, 86, 92));
    fill_polygon(&mut s, &gear(cx, cy, bw * 0.20, bw * 0.15, 8), rgb(196, 198, 204), clip);
    s.circle(cx, cy, bw * 0.075, rgb(84, 86, 92));
    s
}

static BIN_EMPTY: &[u8] = include_bytes!("../../../../assets/icons/bin-empty.bri");
static BIN_FULL: &[u8] = include_bytes!("../../../../assets/icons/bin-full.bri");

pub fn bin_icon(size: i32, full: bool) -> Surface {
    match unpack(if full { BIN_FULL } else { BIN_EMPTY }) {
        Some(img) => scale(&img, size, size),
        None => drawn_bin(size, full),
    }
}

fn unpack(data: &[u8]) -> Option<Surface> {
    let word = |at: usize| data.get(at..at + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
    if data.get(..4)? != b"BRI1" {
        return None;
    }
    let (w, h) = (word(4)?, word(8)?);
    let n = (w as usize).checked_mul(h as usize)?;
    let mut px: Vec<u32> = Vec::new();
    px.try_reserve_exact(n).ok()?;
    let mut at = 12;
    while px.len() < n {
        let head = data.get(at..at + 2).map(|b| u16::from_le_bytes([b[0], b[1]]))?;
        at += 2;
        let count = (head & 0x7FFF) as usize;
        if count == 0 || px.len() + count > n {
            return None;
        }
        if head & 0x8000 != 0 {
            let v = word(at)?;
            at += 4;
            px.resize(px.len() + count, v);
        } else {
            for _ in 0..count {
                px.push(word(at)?);
                at += 4;
            }
        }
    }
    Some(Surface { w: w as i32, h: h as i32, px })
}

fn drawn_bin(size: i32, full: bool) -> Surface {
    let mut s = Surface::new(size, size, 0);
    let clip = s.bounds();
    let f = size as f32;
    let (top, bottom) = (f * 0.22, f * 0.93);
    let (tl, tr, bl, br) = (f * 0.2, f * 0.8, f * 0.27, f * 0.73);
    fill_polygon(&mut s, &[(tl + 2.0, top + 3.0), (tr + 2.0, top + 3.0), (br + 2.0, bottom + 2.0), (bl + 2.0, bottom + 2.0)], rgba(0, 0, 0, 60), clip);
    if full {
        for (cx, cy, r) in [(0.36, 0.2, 0.11), (0.5, 0.15, 0.12), (0.63, 0.21, 0.1), (0.44, 0.24, 0.1), (0.57, 0.25, 0.09)] {
            s.circle(f * cx, f * cy, f * r, rgb(248, 248, 250));
            s.circle(f * cx, f * cy, f * r * 0.55, rgb(232, 234, 238));
        }
    }
    fill_polygon(&mut s, &[(tl, top), (tr, top), (br, bottom), (bl, bottom)], rgba(222, 226, 232, 235), clip);
    fill_polygon(&mut s, &[(tl, top), (f * 0.32, top), (f * 0.36, bottom), (bl, bottom)], rgba(255, 255, 255, 120), clip);
    let ribs = 7;
    for i in 1..ribs {
        let t = i as f32 / ribs as f32;
        let (x0, x1) = (tl + (tr - tl) * t, bl + (br - bl) * t);
        s.line(x0, top + f * 0.06, x1, bottom - f * 0.03, (f * 0.012).max(1.0), rgba(90, 96, 108, 110));
    }
    let rim = Rect::new((tl - f * 0.03) as i32, (top - f * 0.025) as i32, (tr - tl + f * 0.06) as i32, (f * 0.06) as i32);
    s.rounded(rim, f * 0.03, rgb(196, 200, 208));
    s.rounded_border(rim, f * 0.03, 1.0, rgba(0, 0, 0, 50));
    s.line(bl, bottom, br, bottom, (f * 0.015).max(1.0), rgba(90, 96, 108, 160));
    s
}

/// A chip with pins and an "i" on it, for System Information.
pub fn sysinfo_icon(size: i32) -> Surface {
    let (mut s, body) = icon_canvas(size);
    let r = squircle_radius(body.w as f32);
    s.rounded_gradient(body, r, rgb(70, 78, 100), rgb(28, 34, 50));
    s.rounded_border(body, r, 1.0, rgba(255, 255, 255, 40));
    let bw = body.w as f32;
    let (cx, cy) = (body.x as f32 + bw / 2.0, body.y as f32 + bw / 2.0);
    let half = bw * 0.26;
    let pin = (bw * 0.05).max(1.0);
    let reach = bw * 0.11;
    let silver = rgb(200, 206, 218);
    for i in -1..=1 {
        let at = i as f32 * half * 0.6;
        s.fill(Rect::new((cx + at - pin / 2.0) as i32, (cy - half - reach) as i32, pin as i32, reach as i32), silver);
        s.fill(Rect::new((cx + at - pin / 2.0) as i32, (cy + half) as i32, pin as i32, reach as i32), silver);
        s.fill(Rect::new((cx - half - reach) as i32, (cy + at - pin / 2.0) as i32, reach as i32, pin as i32), silver);
        s.fill(Rect::new((cx + half) as i32, (cy + at - pin / 2.0) as i32, reach as i32, pin as i32), silver);
    }
    let chip = Rect::new((cx - half) as i32, (cy - half) as i32, (2.0 * half) as i32, (2.0 * half) as i32);
    s.rounded_gradient(chip, half * 0.22, rgb(228, 232, 240), rgb(158, 166, 182));
    s.rounded_border(chip, half * 0.22, 1.0, rgba(0, 0, 0, 70));
    let clip = s.bounds();
    let fs = half * 1.3;
    let (asc, desc) = font::metrics(Face::Bold, fs);
    let tw = font::measure(Face::Bold, fs, "i") as f32;
    font::draw(&mut s, cx - tw / 2.0, (cy + (asc - desc) as f32 / 2.0) as i32, Face::Bold, fs, "i", rgb(48, 56, 74), clip);
    s
}

pub enum Look { Light, Dark, Mono(u32) }

fn mono_color(look: Look) -> Option<u32> {
    match look {
        Look::Mono(c) => Some(c),
        _ => None,
    }
}

fn draw_art(s: &mut Surface, art: &brand::Art, x: f32, y: f32, scale: f32, mono: Option<u32>) {
    let clip = s.bounds();
    for shape in art.shapes {
        let fill = match mono {
            Some(c) => gfx::Fill::Solid(c),
            None => match &shape.paint {
                brand::Paint::Solid(c) => gfx::Fill::Solid(*c),
                brand::Paint::Current => continue,
                brand::Paint::Linear { from, to, stops } => gfx::Fill::Gradient { from: *from, to: *to, stops },
            },
        };
        let scaled: Vec<Vec<(f32, f32)>> = shape.contours.iter().map(|c| c.iter().map(|&(px, py)| (x + px * scale, y + py * scale)).collect()).collect();
        let pts: Vec<&[(f32, f32)]> = scaled.iter().map(|v| v.as_slice()).collect();
        gfx::fill_shape(s, &pts, fill, clip);
    }
}

pub fn mark(s: &mut Surface, x: f32, y: f32, size: f32, look: Look) {
    let art = match look {
        Look::Light => &brand::MARK,
        Look::Dark => &brand::MARK_DARK,
        Look::Mono(_) => &brand::MARK_MONO,
    };
    draw_art(s, art, x, y, size / art.width, mono_color(look));
}

pub fn wordmark(s: &mut Surface, x: f32, y: f32, height: f32, look: Look) -> f32 {
    let art = match look {
        Look::Dark => &brand::LOGO_DARK,
        Look::Light | Look::Mono(_) => &brand::LOGO,
    };
    let scale = height / art.height;
    draw_art(s, art, x, y, scale, mono_color(look));
    art.width * scale
}

pub fn avatar(size: i32, name: &str) -> Surface {
    let mut s = Surface::new(size, size, 0);
    let r = size as f32 / 2.0;
    s.circle(r, r, r, rgb(150, 154, 166));
    let mut grad = Surface::new(size, size, 0);
    grad.vgradient(grad.bounds(), rgb(176, 180, 192), rgb(124, 128, 140));
    for y in 0..size {
        for x in 0..size {
            let i = (y * size + x) as usize;
            let a = s.px[i] >> 24;
            s.px[i] = gfx::with_alpha(grad.px[i], a);
        }
    }
    let initial: alloc::string::String = name.chars().take(1).flat_map(|c| c.to_uppercase()).collect();
    let fs = size as f32 * 0.46;
    let tw = font::measure(Face::Bold, fs, &initial);
    let (asc, desc) = font::metrics(Face::Bold, fs);
    let base = (size + asc - desc) / 2 - (fs * 0.06) as i32;
    let clip = s.bounds();
    font::draw(&mut s, ((size - tw) / 2) as f32, base, Face::Bold, fs, &initial, rgb(255, 255, 255), clip);
    s
}

pub struct Cursor {
    pub surface: Surface,
    pub hot: (i32, i32),
}

fn outlined(mask: Mask, scale: f32, hot: (i32, i32)) -> Cursor {
    let r = gfx::round(1.1 * scale).max(1);
    let white = mask.dilate(r);
    let mut shadow = white.dilate(0);
    shadow.blur((2.0 * scale) as i32);
    let pad = (3.0 * scale) as i32;
    let mut s = Surface::new(mask.w + 2 * pad, mask.h + 2 * pad, 0);
    let clip = s.bounds();
    s.mask(&shadow, pad, pad + (scale as i32).max(1), rgba(0, 0, 0, 90), clip);
    s.mask(&white, pad, pad, rgb(255, 255, 255), clip);
    s.mask(&mask, pad, pad, rgb(0, 0, 0), clip);
    Cursor { surface: s, hot: (hot.0 + pad, hot.1 + pad) }
}

fn poly_mask(pts: &[(f32, f32)], w: i32, h: i32) -> Mask {
    let mut r = gfx::Raster::new(w as usize, h as usize);
    r.polygon(pts);
    r.mask(0.0)
}

pub fn arrow_cursor(scale: f32) -> Cursor {
    let k = scale * 1.15;
    let o = 3.0 * scale;
    let pts: Vec<(f32, f32)> =
        [(0.0, 0.0), (0.0, 16.0), (3.9, 12.3), (6.6, 18.4), (9.2, 17.3), (6.6, 11.4), (11.6, 11.4)].iter().map(|&(x, y)| (o + x * k, o + y * k)).collect();
    let size = (24.0 * k + 2.0 * o) as i32;
    outlined(poly_mask(&pts, size, size), scale, (o as i32, o as i32))
}

fn double_arrow(angle: f32, scale: f32) -> Cursor {
    let k = scale * 1.05;
    let size = (26.0 * k) as i32;
    let c = size as f32 / 2.0;
    let (ca, sa) = (cos(angle), sin(angle));
    let pts: Vec<(f32, f32)> = [(-9.0, 0.0), (-4.5, -4.5), (-4.5, -1.4), (4.5, -1.4), (4.5, -4.5), (9.0, 0.0), (4.5, 4.5), (4.5, 1.4), (-4.5, 1.4), (-4.5, 4.5)]
        .iter()
        .map(|&(x, y)| (c + (x * ca - y * sa) * k, c + (x * sa + y * ca) * k))
        .collect();
    outlined(poly_mask(&pts, size, size), scale, (c as i32, c as i32))
}

pub struct Cursors {
    pub arrow: Cursor,
    pub ew: Cursor,
    pub ns: Cursor,
    pub nwse: Cursor,
    pub nesw: Cursor,
    pub text: Cursor,
    pub hand: Cursor,
}

/// The bar shown over text that can be edited.
fn text_cursor(scale: f32) -> Cursor {
    let k = scale * 1.05;
    let (w, h) = ((11.0 * k) as i32, (20.0 * k) as i32);
    let (c, b) = (w as f32 / 2.0, h as f32 - 1.0 * k);
    let t = 0.75 * k;
    let arm = 3.6 * k;
    let pts = [
        (c - arm, k), (c + arm, k), (c + arm, k + 2.0 * t), (c + t, k + 2.0 * t), (c + t, b - 2.0 * t), (c + arm, b - 2.0 * t),
        (c + arm, b), (c - arm, b), (c - arm, b - 2.0 * t), (c - t, b - 2.0 * t), (c - t, k + 2.0 * t), (c - arm, k + 2.0 * t),
    ];
    outlined(poly_mask(&pts, w, h), scale, (c as i32, h / 2))
}

/// The hand shown over links and buttons that ask for it.
fn hand_cursor(scale: f32) -> Cursor {
    let k = scale * 1.05;
    let pts: Vec<(f32, f32)> = [
        (6.0, 1.0), (7.6, 1.0), (8.4, 2.0), (8.4, 7.4), (10.6, 7.0), (11.4, 8.0), (13.4, 7.7), (14.2, 8.8), (16.0, 8.7), (17.0, 9.8), (17.0, 14.0), (15.4, 18.0), (15.4, 20.0),
        (7.0, 20.0), (6.6, 18.2), (2.2, 12.8), (1.6, 11.4), (2.4, 10.4), (3.8, 10.6), (5.4, 12.0), (5.4, 2.0),
    ]
    .iter()
    .map(|&(x, y)| (x * k, y * k))
    .collect();
    outlined(poly_mask(&pts, (19.0 * k) as i32, (22.0 * k) as i32), scale, ((7.0 * k) as i32, (1.0 * k) as i32))
}

pub fn cursors(scale: f32) -> Cursors {
    Cursors {
        arrow: arrow_cursor(scale),
        ew: double_arrow(0.0, scale),
        ns: double_arrow(PI / 2.0, scale),
        nwse: double_arrow(PI / 4.0, scale),
        nesw: double_arrow(-PI / 4.0, scale),
        text: text_cursor(scale),
        hand: hand_cursor(scale),
    }
}

pub fn wifi(s: &mut Surface, cx: f32, bottom: f32, size: f32, bars: u32, color: u32, dim: u32) {
    let clip = s.bounds();
    let (a0, a1) = (-PI * 0.75, -PI * 0.25);
    for i in 0..3u32 {
        let ro = size * (0.42 + 0.29 * i as f32);
        let ri = ro - size * 0.17;
        let n = 14;
        let mut pts = Vec::with_capacity(2 * n + 2);
        for k in 0..=n {
            let a = a0 + (a1 - a0) * k as f32 / n as f32;
            pts.push((cx + ro * cos(a), bottom + ro * sin(a)));
        }
        for k in (0..=n).rev() {
            let a = a0 + (a1 - a0) * k as f32 / n as f32;
            pts.push((cx + ri * cos(a), bottom + ri * sin(a)));
        }
        fill_polygon(s, &pts, if i < bars { color } else { dim }, clip);
    }
    let r = size * 0.24;
    let tip = [(cx, bottom), (cx + r * cos(a0), bottom + r * sin(a0)), (cx + r * cos(-PI / 2.0), bottom - r), (cx + r * cos(a1), bottom + r * sin(a1))];
    fill_polygon(s, &tip, if bars > 0 { color } else { dim }, clip);
}

pub fn folder_icon(size: i32) -> Surface {
    let mut s = Surface::new(size, size, 0);
    let f = size as f32;
    let r = f * 0.07;
    let clip = s.bounds();
    let shadow = Mask::shadow((f * 0.86) as i32, (f * 0.6) as i32, r, (size / 40).max(1), 60);
    s.mask(&shadow, (f * 0.07) as i32 - 2 * (size / 40).max(1), (f * 0.27) as i32 - 2 * (size / 40).max(1) + (size / 50).max(1), rgb(0, 0, 0), clip);
    let tab = Rect::new((f * 0.07) as i32, (f * 0.17) as i32, (f * 0.36) as i32, (f * 0.2) as i32);
    s.rounded(tab, r, rgb(78, 152, 222));
    let back = Rect::new((f * 0.07) as i32, (f * 0.23) as i32, (f * 0.86) as i32, (f * 0.62) as i32);
    s.rounded(back, r, rgb(84, 160, 228));
    let front = Rect::new((f * 0.07) as i32, (f * 0.32) as i32, (f * 0.86) as i32, (f * 0.53) as i32);
    s.rounded_gradient(front, r, rgb(134, 200, 248), rgb(100, 174, 238));
    s.blend_fill(Rect::new(front.x + (r as i32), front.y, front.w - 2 * r as i32, (f * 0.012).max(1.0) as i32), rgba(255, 255, 255, 120));
    s
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum DocKind {
    Text,
    Image,
    Other,
}

pub fn doc_icon(size: i32, kind: DocKind) -> Surface {
    let mut s = Surface::new(size, size, 0);
    let f = size as f32;
    let clip = s.bounds();
    let (x0, y0, x1, y1) = (f * 0.2, f * 0.07, f * 0.8, f * 0.93);
    let fold = f * 0.17;
    let page = [(x0, y0), (x1 - fold, y0), (x1, y0 + fold), (x1, y1), (x0, y1)];
    let sh: Vec<(f32, f32)> = page.iter().map(|&(x, y)| (x + f * 0.01, y + f * 0.02)).collect();
    fill_polygon(&mut s, &sh, rgba(0, 0, 0, 40), clip);
    fill_polygon(&mut s, &page, rgb(206, 206, 210), clip);
    let k = (f * 0.012).max(1.0);
    let inner = [(x0 + k, y0 + k), (x1 - fold, y0 + k), (x1 - k, y0 + fold), (x1 - k, y1 - k), (x0 + k, y1 - k)];
    fill_polygon(&mut s, &inner, rgb(255, 255, 255), clip);
    fill_polygon(&mut s, &[(x1 - fold, y0), (x1 - fold, y0 + fold), (x1, y0 + fold)], rgb(222, 222, 226), clip);
    match kind {
        DocKind::Text => {
            let lw = (f * 0.022).max(1.0);
            for i in 0..6 {
                let y = y0 + f * 0.3 + i as f32 * f * 0.085;
                let w = if i == 5 { 0.22 } else if i % 2 == 0 { 0.44 } else { 0.38 };
                s.line(x0 + f * 0.09, y, x0 + f * (0.09 + w), y, lw, rgb(170, 170, 176));
            }
        }
        DocKind::Image => {
            let pic = Rect::new((x0 + f * 0.07) as i32, (y0 + f * 0.3) as i32, (x1 - x0 - f * 0.14) as i32, (f * 0.36) as i32);
            s.fill(pic, rgb(120, 186, 240));
            s.circle(pic.x as f32 + pic.w as f32 * 0.72, pic.y as f32 + pic.h as f32 * 0.3, f * 0.045, rgb(255, 214, 90));
            let (px, py, pw, ph) = (pic.x as f32, pic.y as f32, pic.w as f32, pic.h as f32);
            fill_polygon(&mut s, &[(px, py + ph), (px + pw * 0.35, py + ph * 0.35), (px + pw * 0.65, py + ph), ], rgb(76, 160, 92), clip);
            fill_polygon(&mut s, &[(px + pw * 0.4, py + ph), (px + pw * 0.7, py + ph * 0.55), (px + pw, py + ph * 0.85), (px + pw, py + ph)], rgb(56, 136, 76), clip);
        }
        DocKind::Other => {}
    }
    s
}

pub fn drive_icon(size: i32, external: bool) -> Surface {
    let mut s = Surface::new(size, size, 0);
    let f = size as f32;
    let clip = s.bounds();
    let body = Rect::new((f * 0.08) as i32, (f * 0.3) as i32, (f * 0.84) as i32, (f * 0.42) as i32);
    let blur = (size / 32).max(1);
    let shadow = Mask::shadow(body.w, body.h, f * 0.07, blur, 90);
    s.mask(&shadow, body.x - 2 * blur, body.y - 2 * blur + (size / 40).max(1), rgb(0, 0, 0), clip);
    s.rounded_gradient(body, f * 0.07, rgb(246, 246, 248), rgb(198, 198, 206));
    let band = Rect::new(body.x, body.y + body.h * 7 / 10, body.w, body.h * 3 / 10);
    if external {
        s.rounded_gradient(band, f * 0.07, rgb(244, 164, 64), rgb(220, 128, 34));
        s.fill(Rect::new(band.x, band.y, band.w, (f * 0.05) as i32), rgb(238, 152, 52));
    } else {
        s.rounded_gradient(band, f * 0.07, rgb(150, 152, 160), rgb(120, 122, 130));
        s.fill(Rect::new(band.x, band.y, band.w, (f * 0.05) as i32), rgb(142, 144, 152));
    }
    s.rounded_border(body, f * 0.07, 1.0, rgba(0, 0, 0, 50));
    s.circle(body.right() as f32 - f * 0.1, body.y as f32 + body.h as f32 * 0.36, f * 0.025, rgb(52, 199, 89));
    s
}

pub fn network_drive_icon(size: i32) -> Surface {
    let mut s = Surface::new(size, size, 0);
    let f = size as f32;
    let clip = s.bounds();
    let body = Rect::new((f * 0.08) as i32, (f * 0.2) as i32, (f * 0.84) as i32, (f * 0.42) as i32);
    let blur = (size / 32).max(1);
    let shadow = Mask::shadow(body.w, body.h, f * 0.07, blur, 90);
    s.mask(&shadow, body.x - 2 * blur, body.y - 2 * blur + (size / 40).max(1), rgb(0, 0, 0), clip);
    let cable = rgb(128, 130, 138);
    let lw = (f * 0.05).max(1.5);
    let cx = (body.x + body.w / 2) as f32;
    let floor = f * 0.82;
    s.line(cx, body.bottom() as f32 - lw, cx, floor, lw, cable);
    s.rounded(Rect::new((f * 0.16) as i32, (floor - lw / 2.0) as i32, (f * 0.68) as i32, (lw as i32).max(2)), lw / 2.0, cable);
    s.circle(cx, floor, lw * 1.1, cable);
    s.rounded_gradient(body, f * 0.07, rgb(246, 246, 248), rgb(198, 198, 206));
    let band = Rect::new(body.x, body.y + body.h * 7 / 10, body.w, body.h * 3 / 10);
    s.rounded_gradient(band, f * 0.07, rgb(98, 166, 242), rgb(52, 120, 220));
    s.fill(Rect::new(band.x, band.y, band.w, (f * 0.05) as i32), rgb(84, 152, 236));
    s.rounded_border(body, f * 0.07, 1.0, rgba(0, 0, 0, 50));
    let (gx, gy, gr) = (body.x as f32 + f * 0.15, body.y as f32 + body.h as f32 * 0.36, f * 0.07);
    let ink = rgb(120, 122, 132);
    let k = (f * 0.014).max(1.0);
    s.circle(gx, gy, gr, ink);
    s.circle(gx, gy, gr - k, rgb(232, 232, 236));
    s.line(gx - gr, gy, gx + gr, gy, k, ink);
    s.line(gx, gy - gr, gx, gy + gr, k, ink);
    s.circle(body.right() as f32 - f * 0.1, body.y as f32 + body.h as f32 * 0.36, f * 0.025, rgb(52, 199, 89));
    s
}

pub fn server_icon(size: i32) -> Surface {
    let mut s = Surface::new(size, size, 0);
    let f = size as f32;
    let clip = s.bounds();
    let frame = Rect::new((f * 0.1) as i32, (f * 0.14) as i32, (f * 0.8) as i32, (f * 0.54) as i32);
    let blur = (size / 32).max(1);
    let shadow = Mask::shadow(frame.w, frame.h, f * 0.06, blur, 80);
    s.mask(&shadow, frame.x - 2 * blur, frame.y - 2 * blur + (size / 40).max(1), rgb(0, 0, 0), clip);
    let (cx, top, foot) = ((frame.x + frame.w / 2) as f32, frame.bottom() as f32, f * 0.84);
    fill_polygon(&mut s, &[(cx - f * 0.08, top - 1.0), (cx + f * 0.08, top - 1.0), (cx + f * 0.12, foot), (cx - f * 0.12, foot)], rgb(190, 190, 198), clip);
    s.rounded_gradient(Rect::new((cx - f * 0.2) as i32, foot as i32 - (f * 0.02) as i32, (f * 0.4) as i32, (f * 0.05).max(2.0) as i32), f * 0.02, rgb(214, 214, 220), rgb(176, 176, 184));
    s.rounded_gradient(frame, f * 0.06, rgb(240, 240, 244), rgb(206, 206, 214));
    s.rounded_border(frame, f * 0.06, 1.0, rgba(0, 0, 0, 50));
    let glass = Rect::new(frame.x + (f * 0.04) as i32, frame.y + (f * 0.04) as i32, frame.w - (f * 0.08) as i32, frame.h - (f * 0.1) as i32);
    s.rounded_gradient(glass, f * 0.025, rgb(86, 156, 238), rgb(36, 92, 186));
    s.blend_fill(Rect::new(glass.x, glass.y, glass.w, (glass.h / 2).max(1)), rgba(255, 255, 255, 26));
    s
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Glyph {
    Home,
    Doc,
    Download,
    Picture,
    Drive,
    NetDrive,
    Computer,
    Clock,
    Appearance,
    Dock,
    Keyboard,
    Mouse,
    Person,
    Display,
    Globe,
    Bin,
    Info,
    Chip,
    Memory,
    Gear,
    Speaker,
}

pub fn glyph(s: &mut Surface, g: Glyph, cx: f32, cy: f32, size: f32, color: u32, bg: u32) {
    let clip = s.bounds();
    let k = size / 2.0;
    let lw = (size * 0.1).max(1.0);
    match g {
        Glyph::Home => {
            fill_polygon(s, &[(cx, cy - k), (cx + k, cy - k * 0.05), (cx - k, cy - k * 0.05)], color, clip);
            s.fill(Rect::new((cx - k * 0.7) as i32, (cy - k * 0.1) as i32, (k * 1.4) as i32, (k * 1.05) as i32), color);
            s.fill(Rect::new((cx - k * 0.2) as i32, (cy + k * 0.35) as i32, (k * 0.4) as i32, (k * 0.6) as i32), bg);
        }
        Glyph::Doc => {
            let r = Rect::new((cx - k * 0.72) as i32, (cy - k) as i32, (k * 1.44) as i32, (2.0 * k) as i32);
            s.rounded(r, k * 0.15, color);
            let inner = r.grow(-(lw as i32).max(1));
            s.rounded(inner, k * 0.1, bg);
            for i in 0..3 {
                let y = cy - k * 0.35 + i as f32 * k * 0.45;
                s.line(cx - k * 0.38, y, cx + k * 0.38, y, lw * 0.8, color);
            }
        }
        Glyph::Bin => {
            s.fill(Rect::new((cx - k * 0.8) as i32, (cy - k * 0.72) as i32, (k * 1.6) as i32, lw.max(1.0) as i32), color);
            s.fill(Rect::new((cx - k * 0.25) as i32, (cy - k * 0.95) as i32, (k * 0.5) as i32, lw.max(1.0) as i32), color);
            let body = [(cx - k * 0.62, cy - k * 0.55), (cx + k * 0.62, cy - k * 0.55), (cx + k * 0.5, cy + k), (cx - k * 0.5, cy + k)];
            fill_polygon(s, &body, color, clip);
            let inner = [(cx - k * 0.62 + lw, cy - k * 0.55 + lw), (cx + k * 0.62 - lw, cy - k * 0.55 + lw), (cx + k * 0.5 - lw, cy + k - lw), (cx - k * 0.5 + lw, cy + k - lw)];
            fill_polygon(s, &inner, bg, clip);
            for dx in [-0.22, 0.0, 0.22] {
                s.line(cx + k * dx, cy - k * 0.3, cx + k * dx * 0.85, cy + k * 0.75, lw * 0.8, color);
            }
        }
        Glyph::Download => {
            s.circle(cx, cy, k, color);
            s.circle(cx, cy, k - lw, bg);
            s.line(cx, cy - k * 0.5, cx, cy + k * 0.4, lw, color);
            s.line(cx - k * 0.4, cy, cx, cy + k * 0.45, lw, color);
            s.line(cx + k * 0.4, cy, cx, cy + k * 0.45, lw, color);
        }
        Glyph::Picture | Glyph::Display => {
            let r = Rect::new((cx - k) as i32, (cy - k * 0.75) as i32, (2.0 * k) as i32, (k * 1.5) as i32);
            s.rounded(r, k * 0.18, color);
            let inner = r.grow(-(lw as i32).max(1));
            s.rounded(inner, k * 0.1, bg);
            if g == Glyph::Picture {
                fill_polygon(s, &[(cx - k * 0.75, cy + k * 0.5), (cx - k * 0.2, cy - k * 0.15), (cx + k * 0.25, cy + k * 0.5)], color, clip);
                fill_polygon(s, &[(cx, cy + k * 0.5), (cx + k * 0.38, cy + k * 0.05), (cx + k * 0.78, cy + k * 0.5)], color, clip);
                s.circle(cx + k * 0.42, cy - k * 0.3, k * 0.15, color);
            } else {
                s.fill(Rect::new((cx - k * 0.1) as i32, r.bottom(), (k * 0.2).max(1.0) as i32, (k * 0.22) as i32), color);
                s.fill(Rect::new((cx - k * 0.45) as i32, r.bottom() + (k * 0.2) as i32, (k * 0.9) as i32, lw as i32), color);
            }
        }
        Glyph::Drive | Glyph::Computer => {
            let r = Rect::new((cx - k) as i32, (cy - k * 0.5) as i32, (2.0 * k) as i32, (k * 1.0) as i32);
            s.rounded(r, k * 0.22, color);
            let inner = r.grow(-(lw as i32).max(1));
            s.rounded(inner, k * 0.15, bg);
            s.circle(cx + k * 0.55, cy + k * 0.1, k * 0.13, color);
            if g == Glyph::Computer {
                s.line(cx - k * 0.6, cy + k * 0.1, cx + k * 0.2, cy + k * 0.1, lw * 0.8, color);
            }
        }
        Glyph::NetDrive => {
            let r = Rect::new((cx - k) as i32, (cy - k * 0.9) as i32, (2.0 * k) as i32, (k * 0.95) as i32);
            s.rounded(r, k * 0.22, color);
            s.rounded(r.grow(-(lw as i32).max(1)), k * 0.15, bg);
            s.circle(cx + k * 0.55, r.y as f32 + r.h as f32 / 2.0, k * 0.13, color);
            let floor = cy + k * 0.72;
            s.line(cx, r.bottom() as f32 - lw * 0.5, cx, floor, lw, color);
            s.line(cx - k, floor, cx + k, floor, lw, color);
        }
        Glyph::Clock => {
            s.circle(cx, cy, k, color);
            s.circle(cx, cy, k - lw, bg);
            s.line(cx, cy, cx, cy - k * 0.6, lw, color);
            s.line(cx, cy, cx + k * 0.45, cy + k * 0.1, lw, color);
        }
        Glyph::Appearance => {
            s.circle(cx, cy, k, color);
            s.circle(cx, cy, k - lw, bg);
            for y in (cy - k) as i32..=(cy + k) as i32 {
                let dy = y as f32 + 0.5 - cy;
                let half = gfx::sqrt((k * k - dy * dy).max(0.0));
                s.fill(Rect::new(cx as i32, y, half as i32, 1), color);
            }
        }
        Glyph::Dock => {
            let r = Rect::new((cx - k) as i32, (cy - k * 0.75) as i32, (2.0 * k) as i32, (k * 1.5) as i32);
            s.rounded(r, k * 0.18, color);
            s.rounded(r.grow(-(lw as i32).max(1)), k * 0.1, bg);
            s.rounded(Rect::new((cx - k * 0.6) as i32, (cy + k * 0.3) as i32, (k * 1.2) as i32, (k * 0.25).max(1.0) as i32), k * 0.1, color);
        }
        Glyph::Keyboard => {
            let r = Rect::new((cx - k) as i32, (cy - k * 0.6) as i32, (2.0 * k) as i32, (k * 1.2) as i32);
            s.rounded(r, k * 0.18, color);
            s.rounded(r.grow(-(lw as i32).max(1)), k * 0.1, bg);
            for row in 0..2 {
                for c in 0..4 {
                    s.circle(cx - k * 0.6 + c as f32 * k * 0.4, cy - k * 0.2 + row as f32 * k * 0.35, k * 0.09, color);
                }
            }
            s.line(cx - k * 0.4, cy + k * 0.38, cx + k * 0.4, cy + k * 0.38, lw * 0.8, color);
        }
        Glyph::Mouse => {
            let r = Rect::new((cx - k * 0.6) as i32, (cy - k) as i32, (k * 1.2) as i32, (2.0 * k) as i32);
            s.rounded(r, k * 0.6, color);
            s.rounded(r.grow(-(lw as i32).max(1)), k * 0.5, bg);
            s.line(cx, cy - k * 0.75, cx, cy - k * 0.3, lw, color);
        }
        Glyph::Person => {
            s.circle(cx, cy - k * 0.35, k * 0.38, color);
            let r = Rect::new((cx - k * 0.75) as i32, (cy + k * 0.15) as i32, (k * 1.5) as i32, (k * 0.85) as i32);
            s.rounded(r, k * 0.4, color);
        }
        Glyph::Globe => {
            s.circle(cx, cy, k, color);
            s.circle(cx, cy, k - lw, bg);
            s.line(cx - k, cy, cx + k, cy, lw * 0.8, color);
            s.line(cx, cy - k, cx, cy + k, lw * 0.8, color);
        }
        Glyph::Info => {
            s.circle(cx, cy, k, color);
            s.circle(cx, cy, k - lw, bg);
            s.circle(cx, cy - k * 0.45, (lw * 0.8).max(k * 0.12), color);
            s.line(cx, cy - k * 0.12, cx, cy + k * 0.55, (lw * 1.1).max(1.0), color);
        }
        Glyph::Chip => {
            let body = Rect::new((cx - k * 0.62) as i32, (cy - k * 0.62) as i32, (k * 1.24) as i32, (k * 1.24) as i32);
            s.rounded(body, k * 0.16, color);
            s.rounded(body.grow(-(lw as i32).max(1)), k * 0.1, bg);
            s.rounded(Rect::new((cx - k * 0.28) as i32, (cy - k * 0.28) as i32, (k * 0.56) as i32, (k * 0.56) as i32), k * 0.08, color);
            let pin = (k * 0.14).max(1.0);
            for i in -1..=1 {
                let at = i as f32 * k * 0.42;
                s.fill(Rect::new((cx + at - pin / 2.0) as i32, (cy - k) as i32, pin as i32, (k - k * 0.62) as i32 + 1), color);
                s.fill(Rect::new((cx + at - pin / 2.0) as i32, (cy + k * 0.62) as i32, pin as i32, (k - k * 0.62) as i32 + 1), color);
                s.fill(Rect::new((cx - k) as i32, (cy + at - pin / 2.0) as i32, (k - k * 0.62) as i32 + 1, pin as i32), color);
                s.fill(Rect::new((cx + k * 0.62) as i32, (cy + at - pin / 2.0) as i32, (k - k * 0.62) as i32 + 1, pin as i32), color);
            }
        }
        Glyph::Memory => {
            let body = Rect::new((cx - k) as i32, (cy - k * 0.6) as i32, (2.0 * k) as i32, (k * 1.2) as i32);
            s.rounded(body, k * 0.14, color);
            for i in 0..4 {
                let x = body.x + (k * 0.28) as i32 + i * (k * 0.44) as i32;
                s.fill(Rect::new(x, body.y + (k * 0.28) as i32, (k * 0.22).max(1.0) as i32, (k * 0.62) as i32), bg);
            }
            s.fill(Rect::new(body.x + (k * 0.4) as i32, body.bottom() - (k * 0.2) as i32, (k * 1.2) as i32, (k * 0.2).max(1.0) as i32), bg);
        }
        Glyph::Gear => {
            let tooth = (k * 0.3).max(1.0);
            for i in 0..8 {
                let a = i as f32 * PI / 4.0;
                s.line(cx + cos(a) * k * 0.62, cy + sin(a) * k * 0.62, cx + cos(a) * k, cy + sin(a) * k, tooth, color);
            }
            s.circle(cx, cy, k * 0.68, color);
            s.circle(cx, cy, k * 0.68 - lw, bg);
            s.circle(cx, cy, k * 0.3, color);
        }
        Glyph::Speaker => speaker(s, cx, cy, size * 1.1, 2, false, color, color),
    }
}

pub fn bluetooth(s: &mut Surface, cx: f32, cy: f32, size: f32, color: u32) {
    let h = size / 2.0;
    let w = size * 0.25;
    let lw = (size * 0.1).max(1.2);
    let pts = [(cx - w, cy + h / 2.0), (cx + w, cy - h / 2.0), (cx, cy - h), (cx, cy + h), (cx + w, cy + h / 2.0), (cx - w, cy - h / 2.0)];
    for p in pts.windows(2) {
        s.line(p[0].0, p[0].1, p[1].0, p[1].1, lw, color);
    }
}

#[allow(clippy::too_many_arguments)]
pub fn speaker(s: &mut Surface, cx: f32, cy: f32, size: f32, waves: u32, muted: bool, color: u32, dim: u32) {
    let clip = s.bounds();
    let k = size / 2.0;
    let left = cx - k * 0.87;
    let body = [(left, cy - k * 0.22), (left + k * 0.3, cy - k * 0.22), (left + k * 0.74, cy - k * 0.6), (left + k * 0.74, cy + k * 0.6), (left + k * 0.3, cy + k * 0.22), (left, cy + k * 0.22)];
    fill_polygon(s, &body, color, clip);
    let ox = left + k * 0.62;
    let (a0, a1) = (-PI * 0.27, PI * 0.27);
    for i in 0..3u32 {
        let ro = k * (0.52 + 0.3 * i as f32);
        let ri = ro - (k * 0.13).max(0.9);
        let n = 12;
        let mut pts = Vec::with_capacity(2 * n + 2);
        for j in 0..=n {
            let a = a0 + (a1 - a0) * j as f32 / n as f32;
            pts.push((ox + ro * cos(a), cy + ro * sin(a)));
        }
        for j in (0..=n).rev() {
            let a = a0 + (a1 - a0) * j as f32 / n as f32;
            pts.push((ox + ri * cos(a), cy + ri * sin(a)));
        }
        if muted || (i >= waves && dim >> 24 == 0) {
            continue;
        }
        fill_polygon(s, &pts, if i < waves { color } else { dim }, clip);
    }
    if muted {
        let x = ox + k * 0.45;
        let r = k * 0.28;
        let w = (k * 0.14).max(1.0);
        s.line(x - r, cy - r, x + r, cy + r, w, color);
        s.line(x - r, cy + r, x + r, cy - r, w, color);
    }
}

const ONE: u32 = 1 << 14;

struct Taps {
    first: Vec<u32>,
    count: Vec<u32>,
    weights: Vec<u32>,
    at: Vec<u32>,
}

fn taps(from: i32, to: i32) -> Taps {
    let (n, m) = (from.max(1), to.max(1));
    let ratio = n as f32 / m as f32;
    let mut t = Taps { first: Vec::with_capacity(m as usize), count: Vec::with_capacity(m as usize), weights: Vec::new(), at: Vec::with_capacity(m as usize) };
    let mut raw: Vec<f32> = Vec::new();
    for i in 0..m {
        raw.clear();
        let first;
        if ratio > 1.0 {
            let (lo, hi) = (i as f32 * ratio, (i + 1) as f32 * ratio);
            first = (floor(lo) as i32).clamp(0, n - 1);
            let last = ((ceil(hi) as i32) - 1).clamp(first, n - 1);
            for j in first..=last {
                raw.push(((j + 1) as f32).min(hi) - (j as f32).max(lo));
            }
        } else {
            let c = ((i as f32 + 0.5) * ratio - 0.5).clamp(0.0, (n - 1) as f32);
            first = (floor(c) as i32).min(n - 1);
            let f = c - first as f32;
            raw.push(1.0 - f);
            if first + 1 < n && f > 0.0 {
                raw.push(f);
            }
        }
        let total: f32 = raw.iter().sum::<f32>().max(1e-6);
        t.first.push(first as u32);
        t.count.push(raw.len() as u32);
        t.at.push(t.weights.len() as u32);
        let mut left = ONE;
        for (k, &v) in raw.iter().enumerate() {
            let wv = if k + 1 == raw.len() { left } else { ((v / total * ONE as f32 + 0.5) as u32).min(left) };
            left -= wv;
            t.weights.push(wv);
        }
    }
    t
}

#[inline(always)]
fn pack(acc: [u32; 4]) -> u32 {
    let c = |v: u32| ((v + ONE / 2) >> 14).min(255);
    let a = c(acc[0]);
    a << 24 | c(acc[1]).min(a) << 16 | c(acc[2]).min(a) << 8 | c(acc[3]).min(a)
}

#[inline(always)]
fn add(acc: &mut [u32; 4], p: u32, w: u32) {
    acc[0] += (p >> 24) * w;
    acc[1] += ((p >> 16) & 0xFF) * w;
    acc[2] += ((p >> 8) & 0xFF) * w;
    acc[3] += (p & 0xFF) * w;
}

pub fn scale(src: &Surface, w: i32, h: i32) -> Surface {
    let (w, h) = (w.max(1), h.max(1));
    if src.w <= 0 || src.h <= 0 {
        return Surface::new(w, h, 0);
    }
    if src.w == w && src.h == h {
        return Surface { w, h, px: src.px.clone() };
    }
    let tx = taps(src.w, w);
    let ty = taps(src.h, h);
    let mut mid = Surface::new(w, src.h, 0);
    for y in 0..src.h as usize {
        let row = &src.px[y * src.w as usize..(y + 1) * src.w as usize];
        let out = &mut mid.px[y * w as usize..(y + 1) * w as usize];
        for (x, o) in out.iter_mut().enumerate() {
            let (f, n, at) = (tx.first[x] as usize, tx.count[x] as usize, tx.at[x] as usize);
            let mut acc = [0u32; 4];
            for k in 0..n {
                add(&mut acc, row[f + k], tx.weights[at + k]);
            }
            *o = pack(acc);
        }
    }
    let mut out = Surface::new(w, h, 0);
    let mut acc = vec![[0u32; 4]; w as usize];
    for y in 0..h as usize {
        let (f, n, at) = (ty.first[y] as usize, ty.count[y] as usize, ty.at[y] as usize);
        acc.fill([0; 4]);
        for k in 0..n {
            let wk = ty.weights[at + k];
            let row = &mid.px[(f + k) * w as usize..(f + k + 1) * w as usize];
            for (a, &p) in acc.iter_mut().zip(row) {
                add(a, p, wk);
            }
        }
        for (o, a) in out.px[y * w as usize..(y + 1) * w as usize].iter_mut().zip(&acc) {
            *o = pack(*a);
        }
    }
    out
}

pub fn files_icon(size: i32) -> Surface {
    let (mut s, body) = icon_canvas(size);
    let r = squircle_radius(body.w as f32);
    s.rounded_gradient(body, r, rgb(110, 192, 255), rgb(22, 112, 232));
    s.rounded_border(body, r, 1.0, rgba(255, 255, 255, 70));
    let bw = body.w as f32;
    let f = folder_icon((bw * 0.78) as i32);
    let clip = s.bounds();
    let x = body.x + (body.w - f.w) / 2;
    let y = body.y + (body.h - f.h) / 2 + (bw * 0.02) as i32;
    let mut white = Surface::new(f.w, f.h, 0);
    for (o, p) in white.px.iter_mut().zip(&f.px) {
        let a = *p >> 24;
        let l = (((*p >> 16) & 0xFF) + ((*p >> 8) & 0xFF) + (*p & 0xFF)) / 3;
        let v = (200 + l / 5).min(255);
        *o = if a == 0 { 0 } else { gfx::with_alpha(rgb(v as u8, v as u8, v as u8), a) };
    }
    s.blit(&white, x, y, clip);
    s
}

pub fn calendar_icon(size: i32, day: u32, weekday: &str) -> Surface {
    let (mut s, body) = icon_canvas(size);
    let r = squircle_radius(body.w as f32);
    s.rounded_gradient(body, r, rgb(255, 255, 255), rgb(236, 236, 240));
    s.rounded_border(body, r, 1.0, rgba(0, 0, 0, 30));
    let clip = s.bounds();
    let bw = body.w as f32;
    let cx = body.x + body.w / 2;
    let wd = weekday.to_ascii_uppercase();
    let fs = bw * 0.17;
    let tw = font::measure(Face::Bold, fs, &wd);
    font::draw(&mut s, (cx - tw / 2) as f32, body.y + (bw * 0.27) as i32, Face::Bold, fs, &wd, rgb(240, 64, 56), clip);
    let n = alloc::format!("{day}");
    let fs = bw * 0.5;
    let tw = font::measure(Face::Regular, fs, &n);
    font::draw(&mut s, (cx - tw / 2) as f32, body.y + (bw * 0.8) as i32, Face::Regular, fs, &n, rgb(40, 40, 44), clip);
    s
}
