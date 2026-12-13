use bramble_gui::ui::{self, Fonts, Rect, alpha, circle, rounded};
use bramble_gui::{Face, Screen, rgb};

pub const WHITE: u32 = rgb(255, 255, 255);
pub const BLACK: u32 = rgb(0, 0, 0);

pub struct Overlay {
    pub w: i32,
    pub h: i32,
    color: Vec<u32>,
    cover: Vec<u8>,
}

impl Overlay {
    pub fn render(w: i32, h: i32, mut draw: impl FnMut(&mut Screen)) -> Overlay {
        let mut dark = Screen::new(w, h, BLACK);
        let mut light = Screen::new(w, h, WHITE);
        draw(&mut dark);
        draw(&mut light);
        let mut cover = vec![0u8; dark.px.len()];
        for (i, c) in cover.iter_mut().enumerate() {
            let (d, l) = (dark.px[i], light.px[i]);
            let spread = |s: u32| ((l >> s) & 255) as i32 - ((d >> s) & 255) as i32;
            let open = (spread(16) + spread(8) + spread(0)) / 3;
            *c = (255 - open).clamp(0, 255) as u8;
        }
        Overlay { w: dark.w, h: dark.h, color: dark.px, cover }
    }

    pub fn put(&self, s: &mut Screen, x: i32, y: i32, fade: u32) {
        if fade == 0 {
            return;
        }
        let fade = fade.min(255);
        for row in 0..self.h {
            let ty = y + row;
            if ty < 0 || ty >= s.h {
                continue;
            }
            for col in 0..self.w {
                let tx = x + col;
                if tx < 0 || tx >= s.w {
                    continue;
                }
                let i = (row * self.w + col) as usize;
                let a = self.cover[i] as u32 * fade / 255;
                if a == 0 {
                    continue;
                }
                let c = self.color[i];
                let d = &mut s.px[(ty * s.w + tx) as usize];
                let keep = 255 - a;
                let mix = |sh: u32| (((c >> sh) & 255) * fade / 255 + ((*d >> sh) & 255) * keep / 255).min(255);
                *d = 0xFF00_0000 | mix(16) << 16 | mix(8) << 8 | mix(0);
            }
        }
    }
}

pub fn polygon(s: &mut Screen, pts: &[(f32, f32)], color: u32) {
    if pts.len() < 3 {
        return;
    }
    let x0 = pts.iter().map(|p| p.0).fold(f32::MAX, f32::min).floor() as i32;
    let x1 = pts.iter().map(|p| p.0).fold(f32::MIN, f32::max).ceil() as i32;
    let y0 = pts.iter().map(|p| p.1).fold(f32::MAX, f32::min).floor() as i32;
    let y1 = pts.iter().map(|p| p.1).fold(f32::MIN, f32::max).ceil() as i32;
    let inside = |x: f32, y: f32| {
        let mut on = false;
        let mut j = pts.len() - 1;
        for i in 0..pts.len() {
            let (a, b) = (pts[i], pts[j]);
            if (a.1 > y) != (b.1 > y) && x < (b.0 - a.0) * (y - a.1) / (b.1 - a.1) + a.0 {
                on = !on;
            }
            j = i;
        }
        on
    };
    for y in y0..=y1 {
        for x in x0..=x1 {
            let mut n = 0;
            for sy in 0..4 {
                for sx in 0..4 {
                    if inside(x as f32 + (sx as f32 + 0.5) / 4.0, y as f32 + (sy as f32 + 0.5) / 4.0) {
                        n += 1;
                    }
                }
            }
            if n > 0 {
                s.blend_at(x, y, alpha(color, n * 255 / 16));
            }
        }
    }
}

pub fn arc(s: &mut Screen, (cx, cy): (f32, f32), r: f32, (from, to): (f32, f32), width: f32, color: u32) {
    let steps = ((to - from).abs() * r * 1.5) as i32 + 2;
    let mut mask = Screen::new(1, 1, 0);
    let pad = (r + width) as i32 + 2;
    mask.resize(pad * 2, pad * 2, 0);
    for i in 0..=steps {
        let a = from + (to - from) * i as f32 / steps as f32;
        circle(&mut mask, pad as f32 + r * a.cos(), pad as f32 + r * a.sin(), width / 2.0, WHITE);
    }
    let (ox, oy) = (cx as i32 - pad, cy as i32 - pad);
    for y in 0..mask.h {
        for x in 0..mask.w {
            let a = mask.px[(y * mask.w + x) as usize] & 255;
            if a > 0 {
                s.blend_at(ox + x, oy + y, alpha(color, a));
            }
        }
    }
}

pub fn rounded_polygon(s: &mut Screen, pts: &[(f32, f32)], r: f32, color: u32) {
    let n = pts.len();
    let mut out = Vec::new();
    for i in 0..n {
        let (p, a, b) = (pts[i], pts[(i + n - 1) % n], pts[(i + 1) % n]);
        let unit = |q: (f32, f32)| {
            let (dx, dy) = (q.0 - p.0, q.1 - p.1);
            let l = (dx * dx + dy * dy).sqrt().max(0.001);
            (dx / l, dy / l)
        };
        let (u, v) = (unit(a), unit(b));
        let half = ((u.0 * v.0 + u.1 * v.1).clamp(-1.0, 1.0)).acos() / 2.0;
        let d = r / half.tan().max(0.001);
        let (s0, s1) = ((p.0 + u.0 * d, p.1 + u.1 * d), (p.0 + v.0 * d, p.1 + v.1 * d));
        let (bx, by) = (u.0 + v.0, u.1 + v.1);
        let bl = (bx * bx + by * by).sqrt().max(0.001);
        let c = (p.0 + bx / bl * r / half.sin().max(0.001), p.1 + by / bl * r / half.sin().max(0.001));
        let (t0, mut t1) = ((s0.1 - c.1).atan2(s0.0 - c.0), (s1.1 - c.1).atan2(s1.0 - c.0));
        let pi = core::f32::consts::PI;
        while t1 - t0 > pi {
            t1 -= 2.0 * pi;
        }
        while t0 - t1 > pi {
            t1 += 2.0 * pi;
        }
        for k in 0..=8 {
            let t = t0 + (t1 - t0) * k as f32 / 8.0;
            out.push((c.0 + r * t.cos(), c.1 + r * t.sin()));
        }
    }
    polygon(s, &out, color);
}

pub fn play_glyph(s: &mut Screen, cx: f32, cy: f32, size: f32, color: u32) {
    let k = size / 2.0;
    rounded_polygon(s, &[(cx - k * 0.66, cy - k * 0.92), (cx - k * 0.66, cy + k * 0.92), (cx + k * 0.94, cy)], k * 0.2, color);
}

pub fn pause_glyph(s: &mut Screen, cx: f32, cy: f32, size: f32, color: u32) {
    let (bw, bh) = ((size * 0.24).round() as i32, (size * 0.84).round() as i32);
    let gap = (size * 0.2).round() as i32;
    let top = (cy - bh as f32 / 2.0).round() as i32;
    let left = (cx - gap as f32 / 2.0 - bw as f32).round() as i32;
    rounded(s, Rect::new(left, top, bw, bh), bw as f32 * 0.3, color);
    rounded(s, Rect::new(left + bw + gap, top, bw, bh), bw as f32 * 0.3, color);
}

pub fn skip_glyph(s: &mut Screen, face: &mut Face, cx: f32, cy: f32, size: f32, forward: bool, color: u32) {
    let r = size * 0.42;
    let w = (size * 0.085).max(1.4);
    let pi = core::f32::consts::PI;
    let (from, to) = if forward { (-pi * 0.5 + 0.55, pi * 1.5 - 0.05) } else { (-pi * 0.5 - 0.55, -pi * 2.5 + 0.05) };
    arc(s, (cx, cy), r, (from, to), w, color);
    let tip = (cx + r * from.cos(), cy + r * from.sin());
    let dir = if forward { 1.0 } else { -1.0 };
    let h = size * 0.2;
    polygon(s, &[(tip.0 + dir * h * 0.15, tip.1 - h * 0.95), (tip.0 + dir * h * 0.15, tip.1 + h * 0.95), (tip.0 + dir * h * 1.25, tip.1)], color);
    let fs = size * 0.36;
    let tw = face.measure(fs, "15");
    let (asc, desc) = face.metrics(fs);
    s.text(face, (cx - tw as f32 / 2.0).round() as i32, (cy + (asc - desc.abs()) as f32 / 2.0).round() as i32, fs, "15", color);
}

pub fn speaker_glyph(s: &mut Screen, cx: f32, cy: f32, size: f32, level: u32, color: u32) {
    let k = size / 2.0;
    let left = cx - k * 0.95;
    rounded(s, Rect::new(left.round() as i32, (cy - k * 0.28).round() as i32, (k * 0.42).round() as i32, (k * 0.56).round() as i32), k * 0.08, color);
    polygon(s, &[(left + k * 0.3, cy - k * 0.28), (left + k * 0.86, cy - k * 0.72), (left + k * 0.86, cy + k * 0.72), (left + k * 0.3, cy + k * 0.28)], color);
    let w = (size * 0.075).max(1.3);
    let ox = left + k * 0.92;
    if level == 0 {
        let (x, d) = (ox + k * 0.55, k * 0.26);
        ui::line(s, x - d, cy - d, x + d, cy + d, w, color);
        ui::line(s, x - d, cy + d, x + d, cy - d, w, color);
        return;
    }
    let waves = if level > 66 { 3 } else if level > 33 { 2 } else { 1 };
    for i in 0..3 {
        let c = if i < waves { color } else { alpha(color, (color >> 24) / 3) };
        arc(s, (ox, cy), k * (0.3 + 0.27 * i as f32), (-0.75, 0.75), w, c);
    }
}

pub fn full_glyph(s: &mut Screen, cx: f32, cy: f32, size: f32, inward: bool, color: u32) {
    let k = size * 0.42;
    let a = size * 0.26;
    let w = (size * 0.08).max(1.3);
    for (sx, sy) in [(-1.0f32, -1.0f32), (1.0, 1.0)] {
        let (tx, ty) = if inward { (cx + sx * k * 0.18, cy + sy * k * 0.18) } else { (cx + sx * k, cy + sy * k) };
        let (ix, iy) = if inward { (sx, sy) } else { (-sx, -sy) };
        polygon(s, &[(tx, ty), (tx + ix * a, ty), (tx, ty + iy * a)], color);
        let (ex, ey) = if inward { (cx + sx * k, cy + sy * k) } else { (cx + sx * k * 0.25, cy + sy * k * 0.25) };
        ui::line(s, tx + ix * a * 0.3, ty + iy * a * 0.3, ex, ey, w, color);
    }
}

pub fn note_glyph(s: &mut Screen, cx: f32, cy: f32, size: f32, color: u32) {
    let k = size / 2.0;
    let w = (size * 0.09).max(1.5);
    let (l, r) = (cx - k * 0.42, cx + k * 0.5);
    let (top_l, top_r) = (cy - k * 0.62, cy - k * 0.8);
    ui::line(s, l, top_l, l, cy + k * 0.48, w, color);
    ui::line(s, r, top_r, r, cy + k * 0.3, w, color);
    polygon(s, &[(l - w / 2.0, top_l - w * 0.2), (r + w / 2.0, top_r - w * 0.2), (r + w / 2.0, top_r + k * 0.26), (l - w / 2.0, top_l + k * 0.26)], color);
    for (x, y) in [(l - k * 0.2, cy + k * 0.52), (r - k * 0.2, cy + k * 0.34)] {
        circle(s, x, y, k * 0.24, color);
    }
}

pub fn time(t: f64) -> String {
    let t = if t.is_finite() { t.max(0.0) as u64 } else { 0 };
    if t >= 3600 { format!("{}:{:02}:{:02}", t / 3600, t / 60 % 60, t % 60) } else { format!("{}:{:02}", t / 60, t % 60) }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Hit {
    Play,
    Back,
    Forward,
    Mute,
    Volume,
    Scrub,
    Full,
    Bar,
}

#[derive(Clone, Copy, Default, PartialEq, Debug)]
pub struct Bar {
    pub rect: Rect,
    pub play: Rect,
    pub back: Rect,
    pub forward: Rect,
    pub mute: Rect,
    pub volume: Rect,
    pub scrub: Rect,
    pub full: Rect,
    pub left_text: i32,
    pub right_text: i32,
    pub text_y: i32,
    pub u: f32,
}

impl Bar {
    pub fn new(rect: Rect, u: f32, full_button: bool) -> Bar {
        let p = |v: f32| (v * u).round() as i32;
        let (x, y, w) = (rect.x, rect.y, rect.w);
        let row1 = y + p(22.0);
        let row2 = y + p(47.0);
        let cx = x + w / 2;
        let sq = |c: i32, cy: i32, side: f32| Rect::new(c - p(side / 2.0), cy - p(side / 2.0), p(side), p(side));
        let wide = w >= p(330.0);
        let volume = if wide { Rect::new(x + p(38.0), row1 - p(8.0), p(64.0), p(16.0)) } else { Rect::default() };
        let full = if full_button { sq(x + w - p(24.0), row1, 26.0) } else { Rect::default() };
        let text_w = p(44.0);
        Bar {
            rect,
            play: sq(cx, row1, 30.0),
            back: sq(cx - p(46.0), row1, 30.0),
            forward: sq(cx + p(46.0), row1, 30.0),
            mute: sq(x + p(20.0), row1, 24.0),
            volume,
            scrub: Rect::new(x + p(14.0) + text_w, row2 - p(7.0), w - 2 * (p(14.0) + text_w), p(14.0)),
            full,
            left_text: x + p(14.0) + text_w - p(8.0),
            right_text: x + w - p(14.0) - text_w + p(8.0),
            text_y: row2,
            u,
        }
    }

    pub fn hit(&self, x: i32, y: i32) -> Option<Hit> {
        if !self.rect.contains(x, y) {
            return None;
        }
        let grow = |r: Rect, d: i32| Rect::new(r.x - d, r.y - d, r.w + 2 * d, r.h + 2 * d);
        let d = (4.0 * self.u) as i32;
        Some(if self.play.contains(x, y) {
            Hit::Play
        } else if self.back.contains(x, y) {
            Hit::Back
        } else if self.forward.contains(x, y) {
            Hit::Forward
        } else if self.mute.contains(x, y) {
            Hit::Mute
        } else if self.volume.w > 0 && grow(self.volume, d).contains(x, y) {
            Hit::Volume
        } else if grow(self.scrub, d).contains(x, y) {
            Hit::Scrub
        } else if self.full.w > 0 && self.full.contains(x, y) {
            Hit::Full
        } else {
            Hit::Bar
        })
    }

    pub fn track(&self) -> Rect {
        let h = ((4.0 * self.u).round() as i32).max(3);
        Rect::new(self.scrub.x, self.scrub.y + (self.scrub.h - h) / 2, self.scrub.w, h)
    }

    pub fn volume_track(&self) -> Rect {
        let h = ((4.0 * self.u).round() as i32).max(3);
        Rect::new(self.volume.x, self.volume.y + (self.volume.h - h) / 2, self.volume.w, h)
    }

    pub fn fraction(r: Rect, x: i32) -> f64 {
        ((x - r.x) as f64 / r.w.max(1) as f64).clamp(0.0, 1.0)
    }
}

#[derive(Clone, Copy, PartialEq)]
pub struct Ink {
    pub panel: Option<u32>,
    pub edge: u32,
    pub fg: u32,
    pub dim: u32,
    pub track: u32,
    pub fill: u32,
}

pub fn video_ink() -> Ink {
    Ink { panel: Some(0xC41C_1C1F), edge: 0x30FF_FFFF, fg: 0xF2FF_FFFF, dim: 0xB4FF_FFFF, track: 0x4CFF_FFFF, fill: 0xF0FF_FFFF }
}

pub fn audio_ink() -> Ink {
    let t = ui::theme();
    if ui::dark() {
        Ink { panel: Some(rgb(52, 52, 55)), edge: rgb(66, 66, 70), fg: t.text, dim: t.dim, track: rgb(84, 84, 88), fill: rgb(220, 220, 224) }
    } else {
        Ink { panel: Some(rgb(255, 255, 255)), edge: rgb(222, 222, 226), fg: rgb(38, 38, 40), dim: t.dim, track: rgb(214, 214, 218), fill: rgb(60, 60, 64) }
    }
}

pub struct Controls<'a> {
    pub bar: Bar,
    pub playing: bool,
    pub elapsed: f64,
    pub remaining: Option<f64>,
    pub volume: u32,
    pub full: bool,
    pub pressed: Option<Hit>,
    pub ink: Ink,
    pub fonts: &'a mut Fonts,
}

pub fn draw_controls(s: &mut Screen, c: &mut Controls, ox: i32, oy: i32) {
    let b = c.bar;
    let u = b.u;
    let at = |r: Rect| Rect::new(r.x - ox, r.y - oy, r.w, r.h);
    let ink = c.ink;
    if let Some(panel) = ink.panel {
        let r = at(b.rect);
        let radius = 13.0 * u;
        rounded(s, r, radius, ink.edge);
        rounded(s, r.inset(1), radius - 1.0, panel);
    }
    let tint = |h: Hit| if c.pressed == Some(h) { alpha(ink.fg, (ink.fg >> 24) * 6 / 10) } else { ink.fg };
    let (px, py) = at(b.play).center();
    if c.playing {
        pause_glyph(s, px as f32, py as f32, 19.0 * u, tint(Hit::Play));
    } else {
        play_glyph(s, px as f32 + u, py as f32, 21.0 * u, tint(Hit::Play));
    }
    let (bx, by) = at(b.back).center();
    skip_glyph(s, &mut c.fonts.bold, bx as f32, by as f32, 23.0 * u, false, tint(Hit::Back));
    let (fx, fy) = at(b.forward).center();
    skip_glyph(s, &mut c.fonts.bold, fx as f32, fy as f32, 23.0 * u, true, tint(Hit::Forward));
    let (mx, my) = at(b.mute).center();
    speaker_glyph(s, mx as f32, my as f32, 17.0 * u, c.volume, tint(Hit::Mute));
    if b.full.w > 0 {
        let (cx, cy) = at(b.full).center();
        full_glyph(s, cx as f32, cy as f32, 15.0 * u, c.full, tint(Hit::Full));
    }
    let size = 11.0 * u;
    let face = &mut c.fonts.regular;
    let (asc, desc) = face.metrics(size);
    let base = b.text_y - oy + (asc - desc.abs()) / 2;
    let left = time(c.elapsed);
    let lw = face.measure(size, &left);
    s.text(face, b.left_text - ox - lw, base, size, &left, ink.dim);
    let right = c.remaining.map_or(String::from("--:--"), |r| format!("-{}", time(r)));
    s.text(face, b.right_text - ox, base, size, &right, ink.dim);
}

pub fn draw_track(s: &mut Screen, r: Rect, frac: f64, knob: bool, ink: Ink, fade: u32, u: f32) {
    let fa = |c: u32| alpha(c, fade);
    let rad = r.h as f32 / 2.0;
    rounded(s, r, rad, fa(ink.track));
    let w = ((r.w as f64 * frac.clamp(0.0, 1.0)).round() as i32).max(0);
    if w > 0 {
        rounded(s, Rect::new(r.x, r.y, w.max(r.h), r.h), rad, fa(ink.fill));
    }
    if knob {
        let (cx, cy) = (r.x as f32 + w as f32, r.y as f32 + r.h as f32 / 2.0);
        circle(s, cx, cy + 0.5 * u, 6.5 * u, fa(0x40000000));
        circle(s, cx, cy, 6.0 * u, fa(WHITE));
    }
}

pub fn title_band(s: &mut Screen, fonts: &mut Fonts, title: &str, u: f32) {
    let h = s.h;
    for y in 0..h {
        let t = y as f32 / h as f32;
        let a = (150.0 * (1.0 - t) * (1.0 - t)) as u32;
        s.fill(0, y, s.w, 1, alpha(BLACK, a));
    }
    let size = 13.0 * u;
    let pad = (76.0 * u) as i32;
    let text = fit(&fonts.bold, size, title, s.w - 2 * pad);
    let tw = fonts.bold.measure(size, &text);
    let (asc, desc) = fonts.bold.metrics(size);
    let base = (26.0 * u) as i32 + (asc - desc.abs()) / 2;
    s.text(&mut fonts.bold, (s.w - tw) / 2, base, size, &text, 0xF0FF_FFFF);
}

pub fn fit(face: &Face, size: f32, text: &str, width: i32) -> String {
    if face.measure(size, text) <= width {
        return text.to_string();
    }
    let chars: Vec<char> = text.chars().collect();
    let mut n = chars.len();
    while n > 1 {
        n -= 1;
        let t: String = chars[..n].iter().collect::<String>() + "…";
        if face.measure(size, &t) <= width {
            return t;
        }
    }
    String::from("…")
}

pub fn art_tile(s: &mut Screen, r: Rect, u: f32) {
    let radius = 14.0 * u;
    let mut tile = Screen::new(r.w, r.h, 0);
    for y in 0..r.h {
        let t = y as f32 / r.h.max(1) as f32;
        let mix = |a: f32, b: f32| (a + (b - a) * t) as u8;
        tile.clear(0, y, r.w, 1, rgb(mix(88.0, 236.0), mix(70.0, 96.0), mix(196.0, 120.0)));
    }
    note_glyph(&mut tile, r.w as f32 / 2.0, r.h as f32 / 2.0, r.w as f32 * 0.5, 0xF4FF_FFFF);
    let mut mask = Screen::new(r.w, r.h, 0);
    rounded(&mut mask, Rect::new(0, 0, r.w, r.h), radius, WHITE);
    for y in 0..r.h {
        for x in 0..r.w {
            let a = mask.px[(y * r.w + x) as usize] & 255;
            if a > 0 {
                let c = tile.px[(y * r.w + x) as usize];
                s.blend_at(r.x + x, r.y + y, alpha(c | 0xFF00_0000, a));
            }
        }
    }
}

pub fn button(s: &mut Screen, fonts: &mut Fonts, r: Rect, label: &str, primary: bool, u: f32) {
    let t = ui::theme();
    let radius = 6.0 * u;
    if primary {
        rounded(s, r, radius, ui::accent());
        ui::text_centered(s, &mut fonts.regular, r, 13.0 * u, label, WHITE);
    } else {
        rounded(s, Rect::new(r.x, r.y + 1, r.w, r.h), radius, if ui::dark() { 0x40000000 } else { 0x26000000 });
        rounded(s, r, radius, if ui::dark() { rgb(100, 100, 104) } else { WHITE });
        ui::text_centered(s, &mut fonts.regular, r, 13.0 * u, label, t.text);
    }
}
