use bramble_draw::{Rect, Surface};
use bramble_gui::Face;

use crate::layout::Metrics;
use crate::model::CharStyle;
use crate::rtf::{Names, family_of};

pub const DIR: &str = "/System/Library/Fonts/";
const FILES: [(&str, &str); 5] = [
    ("UI-Regular.ttf", "UI-Bold.ttf"),
    ("Mono-Regular.ttf", "Mono-Bold.ttf"),
    ("JetBrainsMono-Regular.ttf", "JetBrainsMono-Bold.ttf"),
    ("FiraMono-Regular.ttf", "FiraMono-Bold.ttf"),
    ("CourierPrime-Regular.ttf", "CourierPrime-Bold.ttf"),
];
const SLANT: f32 = 0.21;

pub struct FontSet {
    faces: Vec<[Option<Face>; 2]>,
    map: Vec<u8>,
    scratch: Vec<u32>,
}

fn load(name: &str) -> Option<Face> {
    let data = std::fs::read(format!("{DIR}{name}")).ok()?;
    Face::new(Box::leak(data.into_boxed_slice()))
}

impl FontSet {
    pub fn load() -> Option<FontSet> {
        let mut faces = Vec::new();
        for (r, b) in FILES {
            faces.push([load(r), load(b)]);
        }
        faces[0][0].as_ref()?;
        Some(FontSet { faces, map: Vec::new(), scratch: Vec::new() })
    }

    pub fn sources() -> Vec<&'static [u8]> {
        let mut out = Vec::new();
        for name in ["UI-Regular.ttf", "UI-Bold.ttf", "Mono-Regular.ttf", "Mono-Bold.ttf"] {
            if let Ok(d) = std::fs::read(format!("{DIR}{name}")) {
                out.push(&*Box::leak(d.into_boxed_slice()));
            }
        }
        out
    }

    pub fn sync(&mut self, names: &Names) {
        self.map = names.list.iter().map(|n| family_of(n) as u8).collect();
    }

    pub fn family(&self, font: u16) -> usize {
        let f = self.map.get(font as usize).copied().unwrap_or(0) as usize;
        if self.faces.get(f).is_some_and(|x| x[0].is_some()) { f } else { 0 }
    }

    pub fn available(&self, family: usize) -> bool {
        self.faces.get(family).is_some_and(|x| x[0].is_some())
    }

    fn face(&self, font: u16, bold: bool) -> &Face {
        let f = &self.faces[self.family(font)];
        let pick = if bold { f[1].as_ref().or(f[0].as_ref()) } else { f[0].as_ref() };
        pick.or(self.faces[0][0].as_ref()).expect("font")
    }

    fn face_mut(&mut self, font: u16, bold: bool) -> &mut Face {
        let fam = self.family(font);
        let has_bold = self.faces[fam][1].is_some();
        let k = usize::from(bold && has_bold);
        if self.faces[fam][k].is_some() {
            return self.faces[fam][k].as_mut().expect("face");
        }
        self.faces[0][0].as_mut().expect("face")
    }

    pub fn measure(&self, s: &CharStyle, px: f32, text: &str) -> f32 {
        let f = self.face(s.font, s.bold);
        text.chars().map(|c| f.advance(px, c)).sum()
    }

    #[allow(clippy::too_many_arguments)]
    pub fn draw_text(&mut self, dst: &mut Surface, s: &CharStyle, px: f32, x: f32, base: i32, text: &str, color: u32) -> f32 {
        let mut xs = Vec::with_capacity(text.len() + 1);
        let mut chars = Vec::with_capacity(text.len());
        let mut pen = x;
        {
            let f = self.face(s.font, s.bold);
            for c in text.chars() {
                xs.push(pen);
                chars.push(c);
                pen += f.advance(px, c);
            }
        }
        self.draw_chars(dst, s, px, &chars, &xs, base, color, None);
        pen
    }

    #[allow(clippy::too_many_arguments)]
    pub fn draw_chars(&mut self, dst: &mut Surface, s: &CharStyle, px: f32, chars: &[char], xs: &[f32], base: i32, color: u32, clip: Option<Rect>) {
        if chars.is_empty() {
            return;
        }
        let (asc, desc) = self.face(s.font, s.bold).metrics(px);
        let clip = clip.unwrap_or(dst.bounds()).intersect(&dst.bounds());
        if base + desc < clip.y || base - asc > clip.bottom() {
            return;
        }
        if !s.italic {
            let (w, h) = (dst.w, dst.h);
            let face = self.face_mut(s.font, s.bold);
            let mut buf = [0u8; 4];
            for (k, &c) in chars.iter().enumerate() {
                if c.is_control() || c == ' ' || c == '\u{2028}' {
                    continue;
                }
                let x = xs[k];
                if x > clip.right() as f32 || x + px * 2.0 < clip.x as f32 {
                    continue;
                }
                face.draw(&mut dst.px, w, h, x, base, px, c.encode_utf8(&mut buf), color);
            }
            return;
        }
        let x0 = xs[0].floor() as i32 - 2;
        let last = *xs.last().unwrap_or(&xs[0]);
        let tail = self.face(s.font, s.bold).advance(px, *chars.last().unwrap_or(&' '));
        let slant = ((asc as f32) * SLANT).ceil() as i32 + 2;
        let sw = ((last + tail).ceil() as i32 - x0 + slant + 4).max(1);
        let sh = asc + desc + 4;
        let top = base - asc - 2;
        let need = (sw * sh) as usize;
        if need > 4 << 20 {
            return;
        }
        let mut scratch = std::mem::take(&mut self.scratch);
        scratch.clear();
        scratch.resize(need, 0xFF00_0000);
        {
            let face = self.face_mut(s.font, s.bold);
            let mut buf = [0u8; 4];
            for (k, &c) in chars.iter().enumerate() {
                if c.is_control() || c == ' ' || c == '\u{2028}' {
                    continue;
                }
                face.draw(&mut scratch, sw, sh, xs[k] - x0 as f32, base - top, px, c.encode_utf8(&mut buf), 0xFFFF_FFFF);
            }
        }
        let (r, g, b) = (color >> 16 & 0xFF, color >> 8 & 0xFF, color & 0xFF);
        for row in 0..sh {
            let y = top + row;
            if y < clip.y || y >= clip.bottom() {
                continue;
            }
            let shift = (base - y) as f32 * SLANT;
            let whole = shift.floor() as i32;
            let frac = shift - whole as f32;
            let line = &scratch[(row * sw) as usize..((row + 1) * sw) as usize];
            for col in 0..sw + 1 {
                let a0 = if col < sw { (line[col as usize] >> 16 & 0xFF) as f32 } else { 0.0 };
                let a1 = if col > 0 { (line[col as usize - 1] >> 16 & 0xFF) as f32 } else { 0.0 };
                let a = a0 * (1.0 - frac) + a1 * frac;
                if a < 1.0 {
                    continue;
                }
                let x = x0 + col + whole;
                if x < clip.x || x >= clip.right() {
                    continue;
                }
                let i = (y * dst.w + x) as usize;
                let d = dst.px[i];
                let al = a as u32;
                let mixc = |dc: u32, sc: u32| (sc * al + dc * (255 - al) + 127) / 255;
                dst.px[i] = 0xFF00_0000 | mixc(d >> 16 & 0xFF, r) << 16 | mixc(d >> 8 & 0xFF, g) << 8 | mixc(d & 0xFF, b);
            }
        }
        self.scratch = scratch;
    }

    pub fn vm(&self, s: &CharStyle, px: f32) -> (i32, i32) {
        self.face(s.font, s.bold).metrics(px)
    }

    pub fn draw_family(&mut self, dst: &mut Surface, family: usize, bold: bool, px: f32, x: f32, base: i32, text: &str, color: u32) -> f32 {
        let fam = if self.available(family) { family } else { 0 };
        let k = usize::from(bold && self.faces[fam][1].is_some());
        let (w, h) = (dst.w, dst.h);
        match self.faces[fam][k].as_mut() {
            Some(f) => f.draw(&mut dst.px, w, h, x, base, px, text, color),
            None => x,
        }
    }

    pub fn measure_family(&self, family: usize, px: f32, text: &str) -> f32 {
        let fam = if self.available(family) { family } else { 0 };
        self.faces[fam][0].as_ref().map_or(0.0, |f| text.chars().map(|c| f.advance(px, c)).sum())
    }
}

impl Metrics for FontSet {
    fn advance(&self, s: &CharStyle, px: f32, c: char) -> f32 {
        if c == '\u{2028}' || c == '\u{c}' || c == '\n' {
            return 0.0;
        }
        self.face(s.font, s.bold).advance(px, c)
    }

    fn vmetrics(&self, s: &CharStyle, px: f32) -> (f32, f32) {
        let (a, d) = self.face(s.font, s.bold).metrics(px);
        (a as f32, d as f32)
    }
}
