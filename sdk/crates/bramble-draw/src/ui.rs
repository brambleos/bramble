use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use crate::metrics::M;
use crate::theme;
use crate::{Face, Rect, Surface, font, rgb, rgba};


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

/// The glass capsule a toolbar's buttons lie on in Liquid Glass: round when it
/// holds one button, long when it holds a group. Drawn once with the toolbar.
pub fn capsule(s: &mut Surface, m: &M, r: Rect) {
    let round = r.h as f32 / 2.0;
    if !theme::dark() {
        s.rounded(r.offset(0, m.p(1.0)).grow(m.p(1.0)), round + m.p(1.0) as f32, rgba(0, 0, 0, 9));
    }
    crate::glass::lines(s, r, round, m, &theme::control_sheet());
}

/// The corners of a grouped card.
pub fn card_radius(m: &M) -> f32 {
    if theme::glass() { m.f(17.0) } else { m.f(8.0) }
}

/// The ink of a picked row in a sidebar. Liquid Glass picks with grey and keeps
/// the text as it is; the classic look picks with the accent and writes in white.
pub fn picked_ink(focused: bool) -> u32 {
    if focused && !theme::glass() { rgb(255, 255, 255) } else { theme::get().text }
}

/// Whether a picked row is filled with the accent, so marks on it must turn.
pub fn picked_accent(focused: bool) -> bool {
    focused && !theme::glass()
}

pub fn bezel(s: &mut Surface, m: &M, r: Rect, primary: bool, pressed: bool) {
    let t = theme::get();
    if theme::glass() {
        let base = if primary { theme::accent() } else { t.button };
        let fill = if pressed { crate::mix(base, rgb(0, 0, 0), if t.dark { 40 } else { 26 }) } else { base };
        s.rounded(r, m.f(6.0).min(r.h as f32 / 2.0), fill);
        return;
    }
    let rad = m.f(5.5).min(r.h as f32 / 2.0);
    s.rounded(r.offset(0, 1), rad, if t.dark { rgba(0, 0, 0, 70) } else { rgba(0, 0, 0, 34) });
    if primary {
        let base = if pressed { theme::accent_pressed() } else { theme::accent() };
        s.rounded_gradient(r, rad, crate::mix(base, rgb(255, 255, 255), 22), base);
        s.rounded_border(r, rad, 1.0, rgba(0, 0, 0, 30));
    } else {
        let fill = if pressed { crate::mix(t.button, rgb(0, 0, 0), if t.dark { 40 } else { 26 }) } else { t.button };
        s.rounded(r, rad, fill);
        s.rounded_border(r, rad, 1.0, t.button_border);
        if t.dark {
            s.blend_fill(Rect::new(r.x + rad as i32, r.y, r.w - 2 * rad as i32, 1), rgba(255, 255, 255, 34));
        }
    }
}

pub fn button(s: &mut Surface, m: &M, r: Rect, text: &str, primary: bool) {
    button_state(s, m, r, text, primary, false, true);
}

/// A button with words in a toolbar: a glass capsule of its own in Liquid Glass.
pub fn tool_button(s: &mut Surface, m: &M, r: Rect, text: &str) {
    tool_button_state(s, m, r, text, false, true);
}

pub fn tool_button_state(s: &mut Surface, m: &M, r: Rect, text: &str, pressed: bool, enabled: bool) {
    if !theme::glass() {
        return button_state(s, m, r, text, false, pressed, enabled);
    }
    capsule(s, m, r);
    if pressed && enabled {
        s.rounded(r, r.h as f32 / 2.0, theme::get().hover);
    }
    label(s, m, r, text, if enabled { theme::get().text } else { theme::get().faint });
}

/// The words of a toolbar button, for one that shares its capsule with others.
pub fn tool_label(s: &mut Surface, m: &M, r: Rect, text: &str) {
    label(s, m, r, text, theme::get().text);
}

fn label(s: &mut Surface, m: &M, r: Rect, text: &str, ink: u32) {
    let clip = s.bounds();
    let (asc, desc) = font::metrics(Face::Regular, m.font);
    let tw = font::measure(Face::Regular, m.font, text);
    font::draw(s, (r.x + (r.w - tw) / 2) as f32, r.y + (r.h + asc - desc) / 2, Face::Regular, m.font, text, ink, clip);
}

#[allow(clippy::too_many_arguments)]
pub fn button_state(s: &mut Surface, m: &M, r: Rect, text: &str, primary: bool, pressed: bool, enabled: bool) {
    bezel(s, m, r, primary && enabled, pressed && enabled);
    let clip = s.bounds();
    let (asc, desc) = font::metrics(Face::Regular, m.font);
    let text = ellipsize(Face::Regular, m.font, text, r.w - m.p(12.0));
    let tw = font::measure(Face::Regular, m.font, &text);
    let ink = if primary && enabled { rgb(255, 255, 255) } else if enabled { theme::get().text } else { theme::get().faint };
    font::draw(s, (r.x + (r.w - tw) / 2) as f32, r.y + (r.h + asc - desc) / 2, Face::Regular, m.font, &text, ink, clip);
}

pub fn focus_ring(s: &mut Surface, m: &M, r: Rect, radius: f32) {
    let k = m.p(3.0);
    s.rounded_border(r.grow(k), radius + k as f32, m.f(3.5), theme::accent_ring());
}

pub fn double_chevron(s: &mut Surface, m: &M, cx: f32, cy: f32, size: f32, color: u32) {
    let k = size / 2.0;
    let lw = m.f(1.4);
    let g = size * 0.18;
    s.line(cx - k * 0.55, cy - g, cx, cy - g - k * 0.55, lw, color);
    s.line(cx, cy - g - k * 0.55, cx + k * 0.55, cy - g, lw, color);
    s.line(cx - k * 0.55, cy + g, cx, cy + g + k * 0.55, lw, color);
    s.line(cx, cy + g + k * 0.55, cx + k * 0.55, cy + g, lw, color);
}

pub fn popup_rect(m: &M, right: i32, top: i32, row_h: i32, text: &str) -> Rect {
    let w = font::measure(Face::Regular, m.font, text) + m.p(40.0);
    let h = m.p(22.0);
    Rect::new(right - w, top + (row_h - h) / 2, w, h)
}

pub fn popup(s: &mut Surface, m: &M, r: Rect, text: &str, enabled: bool) {
    if theme::glass() {
        let t = theme::get();
        let ink = if enabled { t.text } else { t.faint };
        let d = m.p(20.0).min(r.h);
        let (cx, cy) = (r.right() as f32 - d as f32 / 2.0, r.y as f32 + r.h as f32 / 2.0);
        s.circle(cx, cy, d as f32 / 2.0, t.button);
        double_chevron(s, m, cx, cy, m.f(9.0), ink);
        let (asc, desc) = font::metrics(Face::Regular, m.font);
        let inner = Rect::new(r.x, r.y, r.w - d - m.p(8.0), r.h);
        let text = ellipsize(Face::Regular, m.font, text, inner.w);
        let x = inner.right() - font::measure(Face::Regular, m.font, &text);
        let clip = inner.intersect(&s.bounds());
        font::draw(s, x as f32, r.y + (r.h + asc - desc) / 2, Face::Regular, m.font, &text, ink, clip);
        return;
    }
    bezel(s, m, r, false, false);
    let t = theme::get();
    let clip = s.bounds();
    let (asc, desc) = font::metrics(Face::Regular, m.font);
    let tip = Rect::new(r.right() - m.p(19.0), r.y + m.p(3.0), m.p(16.0), r.h - m.p(6.0));
    s.rounded(tip, m.f(4.0), if enabled { theme::accent() } else { t.faint });
    double_chevron(s, m, (tip.x + tip.w / 2) as f32, (tip.y + tip.h / 2) as f32, m.f(9.0), rgb(255, 255, 255));
    let inner = Rect::new(r.x + m.p(9.0), r.y, tip.x - r.x - m.p(12.0), r.h);
    let text = ellipsize(Face::Regular, m.font, text, inner.w);
    font::draw(s, inner.x as f32, r.y + (r.h + asc - desc) / 2, Face::Regular, m.font, &text, if enabled { t.text } else { t.faint }, inner.intersect(&clip));
}

pub fn popup_inline(s: &mut Surface, m: &M, right: i32, cy: i32, text: &str) -> Rect {
    let t = theme::get();
    let clip = s.bounds();
    let (asc, desc) = font::metrics(Face::Regular, m.font);
    let tw = font::measure(Face::Regular, m.font, text);
    let cw = m.p(14.0);
    let x = right - cw - m.p(4.0) - tw;
    font::draw(s, x as f32, cy + (asc - desc) / 2, Face::Regular, m.font, text, t.dim, clip);
    double_chevron(s, m, (right - cw / 2) as f32, cy as f32, m.f(9.0), t.dim);
    Rect::new(x - m.p(6.0), cy - m.p(11.0), right - x + m.p(6.0), m.p(22.0))
}

#[allow(clippy::too_many_arguments)]
pub fn text_field(s: &mut Surface, m: &M, r: Rect, text: &str, placeholder: &str, focused: bool, secret: bool) -> i32 {
    let t = theme::get();
    let rad = m.f(5.0);
    if focused {
        focus_ring(s, m, r, rad);
    }
    s.rounded(r, rad, t.field);
    // Glass buttons have no border; a field without one could not be seen.
    let border = if !theme::glass() { t.button_border } else if t.dark { rgba(255, 255, 255, 44) } else { rgba(0, 0, 0, 40) };
    s.rounded_border(r, rad, 1.0, border);
    if !t.dark && !theme::glass() {
        s.blend_fill(Rect::new(r.x + rad as i32, r.y, r.w - 2 * rad as i32, 1), rgba(0, 0, 0, 22));
    }
    let (asc, desc) = font::metrics(Face::Regular, m.font);
    let base = r.y + (r.h + asc - desc) / 2;
    let inner = Rect::new(r.x + m.p(6.0), r.y, r.w - m.p(12.0), r.h).intersect(&s.bounds());
    let mut x = inner.x as f32;
    if text.is_empty() {
        font::draw(s, x, base, Face::Regular, m.font, placeholder, t.faint, inner);
        x -= m.f(2.0);
    } else if secret {
        let step = m.f(8.0);
        let cy = (r.y + r.h / 2) as f32;
        for _ in 0..text.chars().count().min(((inner.w as f32 - step) / step).max(0.0) as usize) {
            s.circle(x + step / 2.0, cy, m.f(3.0), t.text);
            x += step;
        }
    } else {
        let over = font::measure(Face::Regular, m.font, text) + m.p(3.0) - inner.w;
        if focused && over > 0 {
            x -= over as f32;
        }
        x = font::draw(s, x, base, Face::Regular, m.font, text, t.text, inner);
    }
    if focused {
        s.fill(Rect::new(x as i32 + m.p(1.0), r.y + m.p(4.0), m.p(1.0).max(1), r.h - m.p(8.0)), t.text);
    }
    x as i32
}

pub fn magnifier(s: &mut Surface, m: &M, cx: f32, cy: f32, size: f32, color: u32) {
    search_glass(s, cx - size * 0.1, cy - size * 0.1, size * 0.34, m.f(1.4), color);
}

pub fn search_glass(s: &mut Surface, cx: f32, cy: f32, r: f32, width: f32, color: u32) {
    let d = crate::round(2.0 * r).max(3);
    let ring = Rect::new(crate::round(cx - d as f32 / 2.0), crate::round(cy - d as f32 / 2.0), d, d);
    let lw = crate::snap_width(width) as f32;
    let r = d as f32 / 2.0;
    let (x, y) = (ring.x as f32 + r, ring.y as f32 + r);
    s.rounded_border(ring, r, lw, color);
    let k = (r - lw / 2.0) * core::f32::consts::FRAC_1_SQRT_2;
    s.line(x + k, y + k, x + r * 1.68, y + r * 1.68, lw + 0.35, color);
}

pub fn search_field(s: &mut Surface, m: &M, r: Rect, text: &str, focused: bool) -> Option<Rect> {
    let t = theme::get();
    let rad = if theme::glass() { r.h as f32 / 2.0 } else { m.f(6.0).min(r.h as f32 / 2.0) };
    if focused {
        focus_ring(s, m, r, rad);
        s.rounded(r, rad, t.field);
        s.rounded_border(r, rad, 1.0, t.button_border);
    } else {
        s.rounded(r, rad, if t.dark { rgba(255, 255, 255, 22) } else { rgba(0, 0, 0, 14) });
    }
    let cy = (r.y + r.h / 2) as f32;
    magnifier(s, m, (r.x + m.p(13.0)) as f32, cy, m.f(13.0), t.dim);
    let (asc, desc) = font::metrics(Face::Regular, m.font);
    let base = r.y + (r.h + asc - desc) / 2;
    let clear = (!text.is_empty()).then(|| Rect::new(r.right() - m.p(21.0), r.y + (r.h - m.p(15.0)) / 2, m.p(15.0), m.p(15.0)));
    let right = clear.map_or(r.right() - m.p(6.0), |c| c.x - m.p(4.0));
    let inner = Rect::new(r.x + m.p(25.0), r.y, right - r.x - m.p(25.0), r.h).intersect(&s.bounds());
    let over = if focused { font::measure(Face::Regular, m.font, text) + m.p(3.0) - inner.w } else { 0 };
    let start = inner.x as f32 - over.max(0) as f32;
    let end = font::draw(s, start, base, Face::Regular, m.font, if text.is_empty() { "Search" } else { text }, if text.is_empty() { t.dim } else { t.text }, inner);
    if focused {
        let at = if text.is_empty() { inner.x - m.p(2.0) } else { end as i32 + m.p(1.0) };
        s.fill(Rect::new(at, r.y + m.p(4.0), m.p(1.0).max(1), r.h - m.p(8.0)), t.text);
    }
    if let Some(c) = clear {
        let (ccx, ccy) = ((c.x + c.w / 2) as f32, (c.y + c.h / 2) as f32);
        s.circle(ccx, ccy, c.w as f32 / 2.0, t.faint);
        let k = c.w as f32 * 0.2;
        let ink = if t.dark { rgb(40, 40, 42) } else { rgb(255, 255, 255) };
        s.line(ccx - k, ccy - k, ccx + k, ccy + k, m.f(1.3), ink);
        s.line(ccx - k, ccy + k, ccx + k, ccy - k, m.f(1.3), ink);
    }
    clear
}

pub fn stepper(s: &mut Surface, m: &M, r: Rect) -> (Rect, Rect) {
    let t = theme::get();
    bezel(s, m, r, false, false);
    let half = r.h / 2;
    s.fill(Rect::new(r.x + m.p(3.0), r.y + half, r.w - m.p(6.0), 1), t.line);
    let cx = (r.x + r.w / 2) as f32;
    let k = m.f(3.2);
    let lw = m.f(1.3);
    let up = (r.y + half / 2) as f32 + m.f(0.5);
    s.line(cx - k, up + k * 0.45, cx, up - k * 0.45, lw, t.glyph);
    s.line(cx, up - k * 0.45, cx + k, up + k * 0.45, lw, t.glyph);
    let dn = (r.y + half + half / 2) as f32 - m.f(0.5);
    s.line(cx - k, dn - k * 0.45, cx, dn + k * 0.45, lw, t.glyph);
    s.line(cx, dn + k * 0.45, cx + k, dn - k * 0.45, lw, t.glyph);
    (Rect::new(r.x, r.y, r.w, half), Rect::new(r.x, r.y + half, r.w, r.h - half))
}

pub fn sidebar_header(s: &mut Surface, m: &M, x: i32, base: i32, text: &str) {
    let clip = s.bounds();
    font::draw(s, x as f32, base, Face::Bold, m.small, text, theme::get().dim, clip);
}

pub fn sidebar_pill(s: &mut Surface, m: &M, r: Rect, focused: bool) {
    let t = theme::get();
    if theme::glass() {
        s.rounded(r, m.f(8.0), if focused { t.selection_off } else { t.hover });
        return;
    }
    s.rounded(r, m.f(5.0), if focused { theme::accent() } else { t.selection_off });
}

pub fn button_rect(m: &M, right: i32, top: i32, row_h: i32, text: &str) -> Rect {
    let w = font::measure(Face::Regular, m.font, text) + m.p(24.0);
    let h = m.p(22.0);
    Rect::new(right - w, top + (row_h - h) / 2, w, h)
}

pub fn human(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["bytes", "KB", "MB", "GB", "TB"];
    let mut v = bytes as f32;
    let mut n = 0;
    while v >= 1000.0 && n < UNITS.len() - 1 {
        v /= 1000.0;
        n += 1;
    }
    if n == 0 { format!("{bytes} bytes") } else { format!("{v:.1} {}", UNITS[n]) }
}

/// A size of memory, in powers of two, written the way macOS writes it:
/// whole GB above a gigabyte ("2 GB"), one decimal below ("79.8 MB").
/// Disks and files use `human`, which counts in powers of ten.
/// Integer arithmetic only: the kernel target has no float rounding.
pub fn mem_size(bytes: u64) -> String {
    if bytes < 1024 {
        return format!("{bytes} bytes");
    }
    let (whole, part, bits) = if bytes < 1 << 20 { (bytes >> 10, bytes & 1023, 10) }
        else if bytes < 1 << 30 { (bytes >> 20, bytes & ((1 << 20) - 1), 20) }
        else { (bytes >> 30, bytes & ((1 << 30) - 1), 30) };
    let unit = if bytes < 1 << 20 { "KB" } else if bytes < 1 << 30 { "MB" } else { "GB" };
    let mut frac = (part * 10 + (1 << (bits - 1))) >> bits;
    let mut whole = whole;
    if frac == 10 { frac = 0; whole += 1; }
    if frac == 0 { format!("{whole} {unit}") } else { format!("{whole}.{frac} {unit}") }
}

pub fn mac(m: [u8; 6]) -> String {
    format!("{:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}", m[0], m[1], m[2], m[3], m[4], m[5])
}

pub fn ellipsize(face: Face, size: f32, text: &str, width: i32) -> String {
    if text.is_empty() || font::measure(face, size, text) <= width {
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
        font::draw(self.s, (self.x + self.m.p(2.0)) as f32, self.y + self.m.p(13.0), Face::Bold, self.m.font, text, theme::get().text, clip);
        self.y += self.m.p(23.0);
    }

    pub fn note(&mut self, text: &str) {
        let clip = self.s.bounds();
        for line in wrap(text, Face::Regular, self.m.small, self.w - self.m.p(8.0)) {
            font::draw(self.s, (self.x + self.m.p(4.0)) as f32, self.y + self.m.p(11.0), Face::Regular, self.m.small, &line, theme::get().dim, clip);
            self.y += self.m.p(15.0);
        }
        self.y += self.m.p(8.0);
    }

    pub fn card_rows(&mut self, heights: &[i32]) -> Vec<Rect> {
        let m = self.m;
        let total: i32 = heights.iter().sum();
        let r = Rect::new(self.x, self.y, self.w, total.max(1));
        self.s.rounded(r, card_radius(m), theme::get().card);
        self.s.rounded_border(r, card_radius(m), 1.0, theme::get().card_border);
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
        let h = self.m.p(36.0);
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
    let (w, h) = if theme::glass() { (m.p(36.0), m.p(16.0)) } else { (m.p(32.0), m.p(19.0)) };
    Rect::new(r.right() - m.p(12.0) - w, r.y + (r.h - h) / 2, w, h)
}

pub fn toggle(s: &mut Surface, m: &M, r: Rect, on: bool, enabled: bool) {
    let rad = r.h as f32 / 2.0;
    let t = theme::get();
    let bg = if on { theme::accent() } else if t.dark { rgba(255, 255, 255, 40) } else { rgba(0, 0, 0, 24) };
    s.rounded(r, rad, if enabled { bg } else { crate::with_alpha(bg, 110) });
    if theme::glass() {
        // A pill for a knob, three fifths of the switch long.
        let gap = m.p(1.5).max(1);
        let w = r.w * 3 / 5 - gap;
        let k = Rect::new(if on { r.right() - gap - w } else { r.x + gap }, r.y + gap, w, r.h - 2 * gap);
        s.rounded(k.offset(0, 1), k.h as f32 / 2.0, rgba(0, 0, 0, 30));
        s.rounded(k, k.h as f32 / 2.0, if enabled || !t.dark { rgb(255, 255, 255) } else { rgb(170, 170, 172) });
        return;
    }
    s.rounded_border(r, rad, 1.0, if on { rgba(0, 0, 0, 24) } else { t.card_border });
    let k = rad - m.f(1.5);
    let cx = if on { r.right() as f32 - rad } else { r.x as f32 + rad };
    let cy = r.y as f32 + rad;
    s.circle(cx, cy + m.f(0.7), k + m.f(0.5), rgba(0, 0, 0, 46));
    s.circle(cx, cy, k, if enabled || !t.dark { rgb(255, 255, 255) } else { rgb(170, 170, 172) });
}

pub fn slider_track(m: &M, r: Rect, left: i32) -> Rect {
    let left = left.max(r.x + r.w * 2 / 5);
    let w = (r.right() - m.p(22.0) - left).max(m.p(60.0));
    Rect::new(r.right() - m.p(22.0) - w, r.y + r.h / 2 - m.p(if theme::glass() { 3.0 } else { 2.0 }), w, m.p(if theme::glass() { 6.0 } else { 4.0 }).max(2))
}

pub fn slider(s: &mut Surface, m: &M, track: Rect, value: f32, ends: Option<(&str, &str)>, enabled: bool) {
    let rad = track.h as f32 / 2.0;
    s.rounded(track, rad, theme::get().track);
    let v = value.clamp(0.0, 1.0);
    let kx = track.x as f32 + track.w as f32 * v;
    let fill = Rect::new(track.x, track.y, (kx as i32 - track.x).max(track.h), track.h);
    s.rounded(fill, rad, if enabled { theme::accent() } else { theme::get().faint });
    let cy = track.y as f32 + rad;
    let kr = m.f(9.5);
    if theme::glass() {
        let k = Rect::new(crate::round(kx) - m.p(10.0), crate::round(cy) - m.p(8.0), m.p(20.0), m.p(16.0));
        s.rounded(k.offset(0, m.p(1.0)).grow(1), k.h as f32 / 2.0 + 1.0, rgba(0, 0, 0, 34));
        s.rounded(k, k.h as f32 / 2.0, rgb(255, 255, 255));
    } else {
    s.circle(kx, cy + m.f(0.8), kr + m.f(0.6), rgba(0, 0, 0, 40));
    s.circle(kx, cy, kr + m.f(0.5), theme::get().knob_edge);
    s.circle(kx, cy, kr, if theme::get().dark { rgb(206, 206, 208) } else { rgb(255, 255, 255) });
    }
    if let Some((a, b)) = ends {
        let clip = s.bounds();
        let size = m.f(10.0);
        let y = track.bottom() + m.p(13.0);
        font::draw(s, track.x as f32, y, Face::Regular, size, a, theme::get().dim, clip);
        let bw = font::measure(Face::Regular, size, b);
        font::draw(s, (track.right() - bw) as f32, y, Face::Regular, size, b, theme::get().dim, clip);
    }
}

pub fn scroller(s: &mut Surface, m: &M, area: Rect, view: i32, content: i32, offset: i32, alpha: u32) {
    let max = content - view;
    if max <= 0 || alpha == 0 || area.h < m.p(20.0) {
        return;
    }
    let inset = m.p(3.0);
    let track = area.h - 2 * inset;
    let len = (track * view / content.max(1)).max(m.p(28.0)).min(track);
    let pos = area.y + inset + (track - len) * offset.clamp(0, max) / max;
    let w = m.p(7.0);
    let r = Rect::new(area.right() - inset - w, pos, w, len);
    let a = alpha.min(255);
    let dark = theme::get().dark;
    s.rounded(r, w as f32 / 2.0, crate::with_alpha(if dark { rgba(255, 255, 255, 110) } else { rgba(0, 0, 0, 115) }, a));
    s.rounded_border(r, w as f32 / 2.0, 1.0, crate::with_alpha(if dark { rgba(0, 0, 0, 70) } else { rgba(255, 255, 255, 120) }, a));
}

pub fn scroller_alpha(idle_ms: u64) -> u32 {
    match idle_ms {
        0..=800 => 255,
        801..=1100 => (255 * (1100 - idle_ms) / 300) as u32,
        _ => 0,
    }
}

pub fn slider_value(track: Rect, x: i32) -> f32 {
    ((x - track.x) as f32 / track.w.max(1) as f32).clamp(0.0, 1.0)
}

/// The segments of a toolbar's view switch. In Liquid Glass they share one glass
/// capsule and the picked one is a grey capsule inside it.
pub fn segmented_bar(s: &mut Surface, m: &M, r: Rect, n: usize, selected: usize) -> Vec<Rect> {
    if !theme::glass() {
        return segmented(s, m, r, &alloc::vec![""; n], selected);
    }
    capsule(s, m, r);
    let (n, pad) = (n.max(1) as i32, m.p(4.0));
    let w = (r.w - 2 * pad) / n;
    (0..n)
        .map(|i| {
            let seg = Rect::new(r.x + pad + i * w, r.y, w, r.h);
            if i as usize == selected {
                let k = Rect::new(seg.x, r.y + pad, w, r.h - 2 * pad);
                s.rounded(k, k.h as f32 / 2.0, theme::get().hover);
            }
            seg
        })
        .collect()
}

pub fn segmented(s: &mut Surface, m: &M, r: Rect, labels: &[&str], selected: usize) -> Vec<Rect> {
    let t = theme::get();
    let glass = theme::glass();
    s.rounded(r, m.f(6.0), if glass { t.button } else { t.fill });
    let n = labels.len().max(1) as i32;
    let w = r.w / n;
    let clip = s.bounds();
    let fits = labels.iter().all(|l| font::measure(Face::Regular, m.font, l) + m.p(12.0) <= w);
    let size = if fits { m.font } else { m.small };
    let (asc, desc) = font::metrics(Face::Regular, size);
    let mut out = Vec::new();
    for (i, l) in labels.iter().enumerate() {
        let seg = Rect::new(r.x + i as i32 * w, r.y, if i as i32 == n - 1 { r.right() - (r.x + i as i32 * w) } else { w }, r.h);
        if i == selected && glass {
            s.rounded(seg, m.f(6.0), theme::accent());
        } else if glass {
            // Flat, and nothing between the parts.
        } else if i == selected {
            let k = seg.grow(-m.p(2.0));
            s.rounded(k.offset(0, 1), m.f(4.5), rgba(0, 0, 0, if t.dark { 60 } else { 26 }));
            s.rounded(k, m.f(4.5), if t.dark { rgb(100, 100, 104) } else { rgb(255, 255, 255) });
        } else if i > 0 && i - 1 != selected {
            s.fill(Rect::new(seg.x, seg.y + m.p(5.0), 1, seg.h - m.p(10.0)), t.divider);
        }
        let l = ellipsize(Face::Regular, size, l, seg.w - m.p(8.0));
        let tw = font::measure(Face::Regular, size, &l);
        font::draw(s, (seg.x + (seg.w - tw) / 2) as f32, seg.y + (seg.h + asc - desc) / 2, Face::Regular, size, &l, if glass && i == selected { rgb(255, 255, 255) } else { t.text }, clip);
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
    crate::fill_polygon(s, &[(cx, cy - k), (cx + k, cy + k * 0.2), (cx - k, cy + k * 0.2)], color, clip);
    s.fill(Rect::new((cx - k) as i32, (cy + k * 0.5) as i32, (2.0 * k) as i32, (k * 0.35).max(1.0) as i32), color);
}

pub fn wrap(text: &str, face: Face, size: f32, width: i32) -> Vec<String> {
    let mut lines = Vec::new();
    let mut line = String::new();
    for word in text.split(' ') {
        let candidate = if line.is_empty() { word.to_string() } else { format!("{line} {word}") };
        if font::measure(face, size, &candidate) > width && !line.is_empty() {
            lines.push(core::mem::take(&mut line));
            line = word.to_string();
        } else {
            line = candidate;
        }
    }
    if !line.is_empty() {
        lines.push(line);
    }
    lines
}

#[allow(clippy::too_many_arguments)]
pub fn draw_centered(s: &mut Surface, cx: i32, base: i32, face: Face, size: f32, text: &str, color: u32, clip: Rect) {
    let w = font::measure(face, size, text);
    font::draw(s, (cx - w / 2) as f32, base, face, size, text, color, clip);
}

/// Draw a panel of glass into an app's own surface.
///
/// The sheet is the desktop's, from [`crate::glass`], so a glass card in an app
/// and the Dock are cut from one material: the body, the rim along the top and
/// down the sides, the shade inside the bottom edge and the hairline all match,
/// and all of it follows the appearance and the Style setting.
///
/// What an app cannot do is gather: it has no pixels from behind its own window,
/// so the backdrop here is the surface as it already stands - the panel colour
/// the theme gave the app. The windowserver, which can see the screen, blurs a
/// plate and lays the same sheet over that instead. An app that draws a picture
/// of the desktop - a Settings thumbnail, say - passes a backdrop it painted,
/// which is why the caller fills `s` before asking for a sheet.
pub fn glass_sheet(s: &mut Surface, at: Rect, radius: f32, ink: &theme::Sheet, m: &M) {
    crate::glass::lines(s, at, radius, m, ink);
}

/// The corners of a glass panel, scaled with the interface like everything else.
pub fn glass_radius(m: &M, design: f32) -> f32 {
    m.f(design.max(1.0))
}

/// The sheet for the appearance in use.
pub fn glass_ink() -> theme::Sheet {
    theme::sheet()
}

/// The wallpaper as a backdrop to paint a small picture of the desktop on: a
/// theme by number, a colour by number, or a picture off the disk.
pub fn wallpaper_backdrop(w: i32, h: i32, key: &str) -> Surface {
    use crate::art;
    match key.split_once(' ') {
        Some(("theme", n)) => art::theme_thumb(n.parse::<usize>().unwrap_or(0).min(art::THEMES.len() - 1), w, h),
        Some(("color", n)) => {
            let mut s = Surface::new(w, h, art::COLORS[n.parse::<usize>().unwrap_or(0).min(art::COLORS.len() - 1)].1 | 0xFF00_0000);
            s.vgradient(s.bounds(), crate::with_alpha(rgb(255, 255, 255), 18), crate::with_alpha(rgb(0, 0, 0), 26));
            s
        }
        // A picture on the wall: the app hands the backdrop over in `key`'s
        // place by asking for it itself, since decoding is the GUI crate's job
        // and not this one's.
        Some(("picture", _)) => art::theme_thumb(0, w, h),
        _ => art::theme_thumb(0, w, h),
    }
}
