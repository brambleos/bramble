use alloc::boxed::Box;
use alloc::vec::Vec;

use crate::font::{Face, blend, rgb};
use crate::screen::Screen;

pub fn alpha(c: u32, a: u32) -> u32 {
    let a = ((c >> 24) * a.min(255) + 127) / 255;
    (c & 0x00FF_FFFF) | a << 24
}

pub const FONTS: &str = "/System/Library/Fonts/";

pub struct Fonts {
    pub regular: Face,
    pub bold: Face,
    pub mono: Face,
}

fn load(name: &str) -> Option<Face> {
    let data = crate::fs::read_file(&alloc::format!("{FONTS}{name}"), 8 << 20).ok()?;
    let data: &'static [u8] = Box::leak(data.into_boxed_slice());
    Face::new(data)
}

impl Fonts {
    pub fn system() -> Option<Fonts> {
        Some(Fonts { regular: load("UI-Regular.ttf")?, bold: load("UI-Bold.ttf")?, mono: load("Mono-Regular.ttf")? })
    }
}

#[derive(Clone, Copy)]
pub struct Theme {
    pub window: u32,
    pub panel: u32,
    pub text: u32,
    pub dim: u32,
    pub line: u32,
    pub accent: u32,
    pub accent_text: u32,
    pub button: u32,
    pub button_hi: u32,
}

pub const LIGHT: Theme = Theme {
    window: rgb(246, 246, 246),
    panel: rgb(255, 255, 255),
    text: rgb(30, 30, 30),
    dim: rgb(120, 120, 124),
    line: rgb(218, 218, 220),
    accent: rgb(10, 122, 255),
    accent_text: rgb(255, 255, 255),
    button: rgb(255, 255, 255),
    button_hi: rgb(232, 232, 236),
};

pub const DARK: Theme = Theme {
    window: rgb(40, 40, 42),
    panel: rgb(30, 30, 32),
    text: rgb(236, 236, 238),
    dim: rgb(152, 152, 158),
    line: rgb(70, 70, 74),
    accent: rgb(10, 132, 255),
    accent_text: rgb(255, 255, 255),
    button: rgb(80, 80, 84),
    button_hi: rgb(100, 100, 104),
};

/// The same for the windows of Liquid Glass, which are one plain page to the edge.
pub const LIGHT_GLASS: Theme = Theme { window: rgb(255, 255, 255), dim: rgb(108, 108, 113), line: rgb(235, 235, 235), button: rgb(228, 228, 228), button_hi: rgb(215, 215, 216), ..LIGHT };
pub const DARK_GLASS: Theme = Theme { window: rgb(29, 29, 31), panel: rgb(36, 36, 38), line: rgb(46, 46, 48), button: rgb(52, 52, 54), button_hi: rgb(69, 69, 72), ..DARK };

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Rect {
    pub const fn new(x: i32, y: i32, w: i32, h: i32) -> Rect {
        Rect { x, y, w, h }
    }

    pub fn contains(&self, x: i32, y: i32) -> bool {
        x >= self.x && y >= self.y && x < self.x + self.w && y < self.y + self.h
    }

    pub fn inset(&self, d: i32) -> Rect {
        Rect::new(self.x + d, self.y + d, (self.w - 2 * d).max(0), (self.h - 2 * d).max(0))
    }

    pub fn center(&self) -> (i32, i32) {
        (self.x + self.w / 2, self.y + self.h / 2)
    }
}

fn coverage(fx: f32, fy: f32, w: f32, h: f32, r: f32) -> f32 {
    let dx = (r - fx).max(fx - (w - r));
    let dy = (r - fy).max(fy - (h - r));
    if dx <= 0.0 || dy <= 0.0 {
        return 1.0;
    }
    let d = sqrt(dx * dx + dy * dy);
    (r - d + 0.5).clamp(0.0, 1.0)
}

pub fn sqrt(x: f32) -> f32 {
    if x <= 0.0 {
        return 0.0;
    }
    let mut g = if x > 1.0 { x / 2.0 } else { 1.0 };
    for _ in 0..12 {
        g = 0.5 * (g + x / g);
    }
    g
}

pub fn rounded(s: &mut Screen, r: Rect, radius: f32, color: u32) {
    let radius = radius.min(r.w as f32 / 2.0).min(r.h as f32 / 2.0).max(0.0);
    let ri = radius as i32 + 1;
    for y in 0..r.h {
        let edge_y = y < ri || y >= r.h - ri;
        if !edge_y {
            s.fill(r.x, r.y + y, r.w, 1, color);
            continue;
        }
        for x in 0..r.w {
            let c = coverage(x as f32 + 0.5, y as f32 + 0.5, r.w as f32, r.h as f32, radius);
            if c > 0.0 {
                s.blend_at(r.x + x, r.y + y, alpha(color, (c * 255.0) as u32));
            }
        }
    }
}

pub fn circle(s: &mut Screen, cx: f32, cy: f32, radius: f32, color: u32) {
    let (x0, x1) = ((cx - radius - 1.0) as i32, (cx + radius + 1.0) as i32);
    let (y0, y1) = ((cy - radius - 1.0) as i32, (cy + radius + 1.0) as i32);
    for y in y0..=y1 {
        for x in x0..=x1 {
            let (dx, dy) = (x as f32 + 0.5 - cx, y as f32 + 0.5 - cy);
            let c = (radius - sqrt(dx * dx + dy * dy) + 0.5).clamp(0.0, 1.0);
            if c > 0.0 {
                s.blend_at(x, y, alpha(color, (c * 255.0) as u32));
            }
        }
    }
}

pub fn line(s: &mut Screen, x0: f32, y0: f32, x1: f32, y1: f32, width: f32, color: u32) {
    let (dx, dy) = (x1 - x0, y1 - y0);
    let len = sqrt(dx * dx + dy * dy).max(0.001);
    let steps = (len * 2.0) as i32 + 1;
    for i in 0..=steps {
        let t = i as f32 / steps as f32;
        circle(s, x0 + dx * t, y0 + dy * t, width / 2.0, color);
    }
}

pub fn text_width(face: &Face, size: f32, text: &str) -> i32 {
    face.measure(size, text)
}

pub fn text(s: &mut Screen, face: &mut Face, x: i32, y: i32, size: f32, text: &str, color: u32) -> i32 {
    let (ascent, _) = face.metrics(size);
    s.text(face, x, y + ascent, size, text, color)
}

pub fn text_centered(s: &mut Screen, face: &mut Face, r: Rect, size: f32, label: &str, color: u32) {
    let (ascent, descent) = face.metrics(size);
    let w = face.measure(size, label);
    let h = ascent + descent.abs();
    s.text(face, r.x + (r.w - w) / 2, r.y + (r.h - h) / 2 + ascent, size, label, color);
}

pub fn shade(color: u32, amount: i32) -> u32 {
    let f = |c: u32| ((c as i32 + amount).clamp(0, 255)) as u32;
    0xFF00_0000 | f(color >> 16 & 0xFF) << 16 | f(color >> 8 & 0xFF) << 8 | f(color & 0xFF)
}

pub fn mix(a: u32, b: u32, t: u32) -> u32 {
    blend(a, alpha(b, t))
}

pub fn button(s: &mut Screen, fonts: &mut Fonts, r: Rect, label: &str, size: f32, fill: u32, text_color: u32, radius: f32) {
    rounded(s, r, radius, fill);
    text_centered(s, &mut fonts.regular, r, size, label, text_color);
}

pub fn wrap(face: &Face, size: f32, text: &str, width: i32) -> Vec<alloc::string::String> {
    let mut lines = Vec::new();
    for para in text.split('\n') {
        let mut line = alloc::string::String::new();
        for word in para.split(' ') {
            let candidate = if line.is_empty() { alloc::string::String::from(word) } else { alloc::format!("{line} {word}") };
            if face.measure(size, &candidate) > width && !line.is_empty() {
                lines.push(core::mem::take(&mut line));
                line = alloc::string::String::from(word);
            } else {
                line = candidate;
            }
        }
        lines.push(line);
    }
    lines
}

static DARK_ON: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
static ACCENT: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(rgb(10, 122, 255));
/// The desktop material, 0 Classic and 1 Liquid Glass, and a hash of the
/// wallpaper line that goes with it. Both arrive on the same page the dark
/// mode and the accent come from, and both are part of `sync_appearance`'s
/// answer, so an app that redraws for light and dark redraws for these too.
static STYLE: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
static WALL_KEY: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

pub fn dark() -> bool {
    DARK_ON.load(core::sync::atomic::Ordering::Relaxed)
}

/// The body of a toolbar's glass capsule.
pub fn capsule_fill() -> u32 {
    if dark() { rgb(50, 50, 53) } else { rgb(255, 255, 255) }
}

/// A glass capsule under toolbar buttons: a hairline, the bright line inside it in
/// dark, and the body. `u` is the scale.
pub fn capsule(s: &mut Screen, r: Rect, u: f32) {
    let k = (u + 0.5).max(1.0) as i32;
    let round = r.h as f32 / 2.0;
    if dark() {
        rounded(s, r, round, rgb(96, 96, 100));
        rounded(s, r.inset(k), round - k as f32, capsule_fill());
    } else {
        rounded(s, Rect::new(r.x - k, r.y, r.w + 2 * k, r.h + 2 * k), round + k as f32, 0x0A00_0000);
        rounded(s, r, round, rgb(228, 228, 229));
        rounded(s, r.inset(1), round - 1.0, capsule_fill());
    }
}

/// True when the desktop is in Liquid Glass, so chrome can pick the glass
/// sheet rather than the flat fill.
pub fn glass() -> bool {
    STYLE.load(core::sync::atomic::Ordering::Relaxed) == 1
}

/// Changes whenever the wallpaper behind the glass changes. An app that keeps
/// a blurred copy of the backdrop makes a new one when this moves; it reads
/// the `wallpaper=` line off the same page to find out what to draw.
pub fn backdrop_key() -> u64 {
    WALL_KEY.load(core::sync::atomic::Ordering::Relaxed)
}

/// The style, for the one app that changes it. Every other app reads it; the
/// Settings pane that writes it has to show the new look in its own chrome a
/// frame before the desktop's reply comes back.
pub fn set_style(on: u32) -> bool {
    STYLE.swap(on.min(1), core::sync::atomic::Ordering::Relaxed) != on.min(1)
}

/// A stable 64-bit hash of the backdrop's name.
fn key_of(text: &str) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for b in text.bytes() {
        h = (h ^ b as u64).wrapping_mul(0x1000_0000_01b3);
    }
    h
}

pub fn accent() -> u32 {
    ACCENT.load(core::sync::atomic::Ordering::Relaxed)
}

pub fn theme() -> &'static Theme {
    match (glass(), dark()) {
        (false, false) => &LIGHT,
        (false, true) => &DARK,
        (true, false) => &LIGHT_GLASS,
        (true, true) => &DARK_GLASS,
    }
}

pub fn sync_appearance() -> bool {
    use core::sync::atomic::Ordering::Relaxed;
    let Ok(text) = crate::fs::read_text("/proc/bramble/desktop", 4096) else { return false };
    let mut changed = false;
    for line in text.lines() {
        match line.split_once('=') {
            Some(("dark", v)) => changed |= DARK_ON.swap(v == "1", Relaxed) != (v == "1"),
            Some(("style", v)) => {
                let on = (v.trim_end() == "1") as u32;
                changed |= STYLE.swap(on, Relaxed) != on;
            }
            Some(("wallpaper", v)) => {
                let key = key_of(v.trim_end());
                changed |= WALL_KEY.swap(key, Relaxed) != key;
            }
            Some(("accent", v)) => {
                let c = u32::from_str_radix(v, 16).unwrap_or(0x000A_7AFF) | 0xFF00_0000;
                changed |= ACCENT.swap(c, Relaxed) != c;
            }
            _ => {}
        }
    }
    changed
}
