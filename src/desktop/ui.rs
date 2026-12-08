use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use super::{M, SysInfo, prefs, theme};
use crate::gfx::{Face, Rect, Surface, font, rgb, rgba};
use crate::timer;


#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Key {
    Char(char),
    Enter,
    Esc,
    Back,
    Delete,
    Tab,
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
    PageUp,
    PageDown,
}

pub fn button(s: &mut Surface, m: &M, r: Rect, text: &str, primary: bool) {
    if primary {
        s.rounded(r, m.f(6.0), prefs::accent());
    } else {
        s.rounded(r, m.f(6.0), theme::get().button);
        s.rounded_border(r, m.f(6.0), 1.0, theme::get().button_border);
    }
    let clip = s.bounds();
    let (asc, desc) = font::metrics(Face::Regular, m.font);
    let tw = font::measure(Face::Regular, m.font, text);
    font::draw(s, (r.x + (r.w - tw) / 2) as f32, r.y + (r.h + asc - desc) / 2, Face::Regular, m.font, text, if primary { rgb(255, 255, 255) } else { theme::get().text }, clip);
}

pub fn button_rect(m: &M, right: i32, top: i32, row_h: i32, text: &str) -> Rect {
    let w = font::measure(Face::Regular, m.font, text) + m.p(24.0);
    let h = m.p(22.0);
    Rect::new(right - w, top + (row_h - h) / 2, w, h)
}

pub fn human(bytes: u64) -> String {
    crate::vfs::human(bytes)
}

pub fn uptime(info: &SysInfo) -> String {
    let s = timer::ticks_to_us(timer::now().saturating_sub(info.boot)) / 1_000_000;
    let (d, h, m) = (s / 86_400, s / 3600 % 24, s / 60 % 60);
    match (d, h) {
        (0, 0) => format!("{m} min"),
        (0, _) => format!("{h} h {m} min"),
        _ => format!("{d} d {h} h"),
    }
}

pub fn mac(m: [u8; 6]) -> String {
    format!("{:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}", m[0], m[1], m[2], m[3], m[4], m[5])
}

pub fn ellipsize(face: Face, size: f32, text: &str, width: i32) -> String {
    if font::measure(face, size, text) <= width {
        return text.to_string();
    }
    let mut t: String = text.to_string();
    while !t.is_empty() && font::measure(face, size, &format!("{t}…")) > width {
        t.pop();
    }
    format!("{}…", t.trim_end())
}

pub struct Group<'a> {
    pub s: &'a mut Surface,
    pub m: &'a M,
    pub x: i32,
    pub w: i32,
    pub y: i32,
}

impl Group<'_> {
    pub fn heading(&mut self, text: &str) {
        let clip = self.s.bounds();
        self.y += self.m.p(6.0);
        font::draw(self.s, (self.x + self.m.p(4.0)) as f32, self.y + self.m.p(12.0), Face::Bold, self.m.small, text, theme::get().text, clip);
        self.y += self.m.p(20.0);
    }

    pub fn note(&mut self, text: &str) {
        let clip = self.s.bounds();
        for line in super::wrap(text, Face::Regular, self.m.small, self.w - self.m.p(8.0)) {
            font::draw(self.s, (self.x + self.m.p(4.0)) as f32, self.y + self.m.p(11.0), Face::Regular, self.m.small, &line, theme::get().dim, clip);
            self.y += self.m.p(15.0);
        }
        self.y += self.m.p(8.0);
    }

    pub fn card_rows(&mut self, heights: &[i32]) -> Vec<Rect> {
        let m = self.m;
        let total: i32 = heights.iter().sum();
        let r = Rect::new(self.x, self.y, self.w, total.max(1));
        self.s.rounded(r, m.f(9.0), theme::get().card);
        self.s.rounded_border(r, m.f(9.0), 1.0, theme::get().card_border);
        let mut out = Vec::new();
        let mut top = self.y;
        for (i, &h) in heights.iter().enumerate() {
            if i > 0 {
                self.s.fill(Rect::new(self.x + m.p(12.0), top, self.w - m.p(24.0), 1), theme::get().line);
            }
            out.push(Rect::new(self.x, top, self.w, h));
            top += h;
        }
        self.y += r.h + m.p(14.0);
        out
    }

    pub fn card(&mut self, n: usize) -> Vec<Rect> {
        let h = self.m.p(34.0);
        self.card_rows(&alloc::vec![h; n])
    }

    pub fn label(&mut self, r: Rect, text: &str, enabled: bool) {
        let m = self.m;
        let clip = self.s.bounds();
        let (asc, desc) = font::metrics(Face::Regular, m.font);
        font::draw(self.s, (r.x + m.p(12.0)) as f32, r.y + (r.h + asc - desc) / 2, Face::Regular, m.font, text, if enabled { theme::get().text } else { theme::get().faint }, clip);
    }

    pub fn label2(&mut self, r: Rect, text: &str, sub: &str) {
        let m = self.m;
        let clip = self.s.bounds();
        let mid = r.y + r.h / 2;
        font::draw(self.s, (r.x + m.p(12.0)) as f32, mid - m.p(2.0), Face::Regular, m.font, text, theme::get().text, clip);
        font::draw(self.s, (r.x + m.p(12.0)) as f32, mid + m.p(13.0), Face::Regular, m.small, sub, theme::get().dim, clip);
    }

    pub fn value(&mut self, r: Rect, text: &str) -> i32 {
        let m = self.m;
        let clip = self.s.bounds();
        let (asc, desc) = font::metrics(Face::Regular, m.font);
        let vw = font::measure(Face::Regular, m.font, text);
        let vx = r.right() - m.p(12.0) - vw;
        font::draw(self.s, vx as f32, r.y + (r.h + asc - desc) / 2, Face::Regular, m.font, text, theme::get().dim, clip);
        vx
    }

    pub fn rows(&mut self, rows: &[(String, String, Option<u32>)]) {
        let m = self.m;
        let rects = self.card(rows.len().max(1));
        for ((label, value, dot), r) in rows.iter().zip(rects) {
            self.label(r, label, true);
            let vx = self.value(r, value);
            if let Some(c) = dot {
                self.s.circle((vx - m.p(10.0)) as f32, (r.y + r.h / 2) as f32, m.f(4.0), *c);
            }
        }
    }
}

pub fn row(label: &str, value: impl Into<String>) -> (String, String, Option<u32>) {
    (label.to_string(), value.into(), None)
}

pub fn toggle_rect(m: &M, r: Rect) -> Rect {
    let (w, h) = (m.p(34.0), m.p(20.0));
    Rect::new(r.right() - m.p(12.0) - w, r.y + (r.h - h) / 2, w, h)
}

pub fn toggle(s: &mut Surface, m: &M, r: Rect, on: bool, enabled: bool) {
    let rad = r.h as f32 / 2.0;
    let t = theme::get();
    let bg = if on { prefs::accent() } else { t.control };
    s.rounded(r, rad, if enabled { bg } else { crate::gfx::mix(bg, t.window, 130) });
    if !on {
        s.rounded_border(r, rad, 1.0, t.card_border);
    }
    let k = rad - m.f(2.0);
    let cx = if on { r.right() as f32 - rad } else { r.x as f32 + rad };
    let cy = r.y as f32 + rad;
    s.circle(cx, cy + m.f(0.6), k + m.f(0.4), rgba(0, 0, 0, 40));
    s.circle(cx, cy, k, rgb(255, 255, 255));
}

pub fn slider_track(m: &M, r: Rect, left: i32) -> Rect {
    let w = (r.right() - m.p(22.0) - left).max(m.p(60.0));
    Rect::new(r.right() - m.p(22.0) - w, r.y + r.h / 2 - m.p(2.0), w, m.p(4.0).max(2))
}

pub fn slider(s: &mut Surface, m: &M, track: Rect, value: f32, ends: Option<(&str, &str)>, enabled: bool) {
    let rad = track.h as f32 / 2.0;
    s.rounded(track, rad, theme::get().track);
    let v = value.clamp(0.0, 1.0);
    let kx = track.x as f32 + track.w as f32 * v;
    let fill = Rect::new(track.x, track.y, (kx as i32 - track.x).max(track.h), track.h);
    s.rounded(fill, rad, if enabled { prefs::accent() } else { theme::get().faint });
    let cy = track.y as f32 + rad;
    let kr = m.f(8.0);
    s.circle(kx, cy + m.f(0.8), kr + m.f(0.6), rgba(0, 0, 0, 45));
    s.circle(kx, cy, kr, rgb(255, 255, 255));
    if let Some((a, b)) = ends {
        let clip = s.bounds();
        let size = m.f(10.0);
        let y = track.bottom() + m.p(13.0);
        font::draw(s, track.x as f32, y, Face::Regular, size, a, theme::get().dim, clip);
        let bw = font::measure(Face::Regular, size, b);
        font::draw(s, (track.right() - bw) as f32, y, Face::Regular, size, b, theme::get().dim, clip);
    }
}

pub fn slider_value(track: Rect, x: i32) -> f32 {
    ((x - track.x) as f32 / track.w.max(1) as f32).clamp(0.0, 1.0)
}

pub fn segmented(s: &mut Surface, m: &M, r: Rect, labels: &[&str], selected: usize) -> Vec<Rect> {
    let t = theme::get();
    s.rounded(r, m.f(6.0), t.control);
    let n = labels.len().max(1) as i32;
    let w = r.w / n;
    let clip = s.bounds();
    let (asc, desc) = font::metrics(Face::Regular, m.small);
    let mut out = Vec::new();
    for (i, l) in labels.iter().enumerate() {
        let seg = Rect::new(r.x + i as i32 * w, r.y, if i as i32 == n - 1 { r.right() - (r.x + i as i32 * w) } else { w }, r.h);
        if i == selected {
            let k = seg.grow(-m.p(2.0));
            s.rounded(k, m.f(5.0), t.button);
            s.rounded_border(k, m.f(5.0), 1.0, t.button_border);
        }
        let tw = font::measure(Face::Regular, m.small, l);
        font::draw(s, (seg.x + (seg.w - tw) / 2) as f32, seg.y + (seg.h + asc - desc) / 2, Face::Regular, m.small, l, theme::get().text, clip);
        out.push(seg);
    }
    out
}

pub fn chevron(s: &mut Surface, m: &M, cx: f32, cy: f32, size: f32, dir: i32, color: u32) {
    let k = size / 2.0;
    let lw = m.f(1.6);
    match dir {
        0 => {
            s.line(cx + k * 0.5, cy - k, cx - k * 0.5, cy, lw, color);
            s.line(cx - k * 0.5, cy, cx + k * 0.5, cy + k, lw, color);
        }
        1 => {
            s.line(cx - k * 0.5, cy - k, cx + k * 0.5, cy, lw, color);
            s.line(cx + k * 0.5, cy, cx - k * 0.5, cy + k, lw, color);
        }
        2 => {
            s.line(cx - k, cy - k * 0.5, cx, cy + k * 0.5, lw, color);
            s.line(cx, cy + k * 0.5, cx + k, cy - k * 0.5, lw, color);
        }
        _ => {
            s.line(cx - k, cy + k * 0.5, cx, cy - k * 0.5, lw, color);
            s.line(cx, cy - k * 0.5, cx + k, cy + k * 0.5, lw, color);
        }
    }
}

pub fn eject_glyph(s: &mut Surface, cx: f32, cy: f32, size: f32, color: u32) {
    let clip = s.bounds();
    let k = size / 2.0;
    crate::gfx::fill_polygon(s, &[(cx, cy - k), (cx + k, cy + k * 0.2), (cx - k, cy + k * 0.2)], color, clip);
    s.fill(Rect::new((cx - k) as i32, (cy + k * 0.5) as i32, (2.0 * k) as i32, (k * 0.35).max(1.0) as i32), color);
}
