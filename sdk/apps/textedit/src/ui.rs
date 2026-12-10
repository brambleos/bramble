use bramble_draw::metrics::M;
use bramble_draw::{Face, Mask, Rect, Surface, fill_polygon, font, mix, rgb, theme, with_alpha};

#[derive(Clone, Copy)]
pub struct Pal {
    pub dark: bool,
    pub bar: u32,
    pub hair: u32,
    pub control: u32,
    pub control_border: u32,
    pub separator: u32,
    pub control_on: u32,
    pub pressed: u32,
    pub text: u32,
    pub dim: u32,
    pub faint: u32,
    pub page: u32,
    pub ink: u32,
    pub surround: u32,
    pub field: u32,
    pub field_border: u32,
    pub menu: u32,
    pub menu_border: u32,
    pub menu_sep: u32,
    pub sel: u32,
    pub sel_off: u32,
    pub find: u32,
    pub find_cur: u32,
    pub accent: u32,
    pub tab_off: u32,
    pub tab_sep: u32,
    pub sheet: u32,
    pub ruler: u32,
    pub tick: u32,
}

pub fn pal(focused: bool) -> Pal {
    let t = theme::get();
    let accent = theme::accent() | 0xFF00_0000;
    if t.dark {
        let page = rgb(30, 30, 32);
        Pal {
            dark: true,
            bar: if focused { t.title } else { t.title_off },
            hair: rgb(16, 16, 18),
            control: rgb(92, 92, 96),
            control_border: with_alpha(rgb(255, 255, 255), 22),
            separator: with_alpha(rgb(255, 255, 255), 40),
            control_on: rgb(132, 132, 138),
            pressed: rgb(118, 118, 124),
            text: rgb(228, 228, 232),
            dim: rgb(160, 160, 166),
            faint: rgb(98, 98, 104),
            page,
            ink: rgb(236, 236, 238),
            surround: rgb(56, 56, 60),
            field: rgb(40, 40, 43),
            field_border: with_alpha(rgb(255, 255, 255), 34),
            menu: t.menu,
            menu_border: t.menu_border,
            menu_sep: t.menu_sep,
            sel: mix(page, accent, 112),
            sel_off: rgb(72, 72, 76),
            find: rgb(102, 88, 24),
            find_cur: rgb(196, 164, 20),
            accent,
            tab_off: rgb(26, 26, 28),
            tab_sep: rgb(64, 64, 68),
            sheet: rgb(50, 50, 53),
            ruler: if focused { rgb(46, 46, 49) } else { rgb(40, 40, 42) },
            tick: rgb(150, 150, 156),
        }
    } else {
        let page = rgb(255, 255, 255);
        Pal {
            dark: false,
            bar: if focused { t.title } else { t.title_off },
            hair: rgb(204, 204, 207),
            control: rgb(255, 255, 255),
            control_border: with_alpha(rgb(0, 0, 0), 46),
            separator: with_alpha(rgb(0, 0, 0), 30),
            control_on: rgb(204, 204, 209),
            pressed: rgb(222, 222, 226),
            text: rgb(36, 36, 38),
            dim: rgb(124, 124, 130),
            faint: rgb(180, 180, 186),
            page,
            ink: rgb(0, 0, 0),
            surround: rgb(212, 212, 215),
            field: rgb(255, 255, 255),
            field_border: with_alpha(rgb(0, 0, 0), 52),
            menu: t.menu,
            menu_border: t.menu_border,
            menu_sep: t.menu_sep,
            sel: mix(page, accent, 76),
            sel_off: rgb(220, 220, 222),
            find: rgb(255, 238, 150),
            find_cur: rgb(255, 214, 10),
            accent,
            tab_off: rgb(212, 212, 215),
            tab_sep: rgb(188, 188, 192),
            sheet: rgb(238, 238, 239),
            ruler: if focused { rgb(250, 250, 250) } else { rgb(246, 246, 246) },
            tick: rgb(110, 110, 116),
        }
    }
}

pub fn text_y(r: Rect, size: f32, face: Face) -> i32 {
    let (asc, desc) = font::metrics(face, size);
    r.y + (r.h + asc - desc) / 2
}

pub fn label(s: &mut Surface, x: i32, r: Rect, size: f32, face: Face, text: &str, color: u32) -> i32 {
    let clip = s.bounds();
    font::draw(s, x as f32, text_y(r, size, face), face, size, text, color, clip) as i32
}

pub fn centered(s: &mut Surface, r: Rect, size: f32, face: Face, text: &str, color: u32) {
    let w = font::measure(face, size, text);
    label(s, r.x + (r.w - w) / 2, r, size, face, text, color);
}

pub fn fit(face: Face, size: f32, text: &str, width: i32) -> String {
    if font::measure(face, size, text) <= width {
        return String::from(text);
    }
    let mut t: String = text.chars().take(300).collect();
    while !t.is_empty() && font::measure(face, size, &format!("{t}\u{2026}")) > width {
        t.pop();
    }
    format!("{}\u{2026}", t.trim_end())
}

pub fn control(s: &mut Surface, m: &M, r: Rect, p: &Pal, fill: u32) {
    let rad = m.f(5.0);
    if !p.dark {
        s.rounded(r.offset(0, 1), rad, with_alpha(rgb(0, 0, 0), 14));
    }
    s.rounded(r, rad, fill);
    s.rounded_border(r, rad, 1.0, p.control_border);
}

pub fn updown(s: &mut Surface, m: &M, cx: f32, cy: f32, color: u32) {
    let k = m.f(2.6);
    let lw = m.f(1.25);
    s.line(cx - k, cy - m.f(1.6), cx, cy - m.f(1.6) - k, lw, color);
    s.line(cx, cy - m.f(1.6) - k, cx + k, cy - m.f(1.6), lw, color);
    s.line(cx - k, cy + m.f(1.6), cx, cy + m.f(1.6) + k, lw, color);
    s.line(cx, cy + m.f(1.6) + k, cx + k, cy + m.f(1.6), lw, color);
}

pub fn down(s: &mut Surface, m: &M, cx: f32, cy: f32, color: u32) {
    let k = m.f(3.0);
    let lw = m.f(1.3);
    s.line(cx - k, cy - k / 2.0, cx, cy + k / 2.0, lw, color);
    s.line(cx, cy + k / 2.0, cx + k, cy - k / 2.0, lw, color);
}

pub fn check(s: &mut Surface, m: &M, x: f32, cy: f32, color: u32) {
    let lw = m.f(1.6);
    s.line(x, cy, x + m.f(3.2), cy + m.f(3.4), lw, color);
    s.line(x + m.f(3.2), cy + m.f(3.4), x + m.f(9.0), cy - m.f(4.2), lw, color);
}

#[allow(clippy::too_many_arguments)]
pub fn popup_button(s: &mut Surface, m: &M, r: Rect, p: &Pal, text: &str, pressed: bool, enabled: bool) {
    control(s, m, r, p, if pressed { p.pressed } else { p.control });
    let size = m.f(12.0);
    let room = r.w - m.p(26.0);
    let t = fit(Face::Regular, size, text, room);
    label(s, r.x + m.p(8.0), r, size, Face::Regular, &t, if enabled { p.text } else { p.faint });
    updown(s, m, (r.right() - m.p(11.0)) as f32, (r.y + r.h / 2) as f32, if enabled { p.dim } else { p.faint });
}

pub fn shadow(s: &mut Surface, m: &M, r: Rect, radius: f32, strength: u32) {
    let blur = m.p(10.0).max(4);
    let sh = Mask::shadow(r.w, r.h, radius, blur, strength);
    let pad = blur * 2;
    let clip = s.bounds();
    s.mask(&sh, r.x - pad, r.y - pad + m.p(4.0), rgb(0, 0, 0), clip);
}

pub fn panel(s: &mut Surface, m: &M, r: Rect, p: &Pal, fill: u32, radius: f32) {
    shadow(s, m, r, radius, if p.dark { 150 } else { 70 });
    s.rounded(r, radius, fill);
    s.rounded_border(r, radius, 1.0, if p.dark { with_alpha(rgb(255, 255, 255), 30) } else { with_alpha(rgb(0, 0, 0), 40) });
}

pub fn button(s: &mut Surface, m: &M, r: Rect, p: &Pal, text: &str, primary: bool, pressed: bool) {
    if primary {
        let fill = if pressed { mix(p.accent, rgb(0, 0, 0), 40) } else { p.accent };
        if !p.dark {
            s.rounded(r.offset(0, 1), m.f(5.0), with_alpha(rgb(0, 0, 0), 20));
        }
        s.rounded(r, m.f(5.0), fill);
        centered(s, r, m.f(13.0), Face::Regular, text, rgb(255, 255, 255));
    } else {
        control(s, m, r, p, if pressed { p.pressed } else { p.control });
        centered(s, r, m.f(13.0), Face::Regular, text, p.text);
    }
}

pub fn checkbox(s: &mut Surface, m: &M, r: Rect, p: &Pal, on: bool) {
    let b = Rect::new(r.x, r.y + (r.h - m.p(14.0)) / 2, m.p(14.0), m.p(14.0));
    if on {
        s.rounded(b, m.f(3.5), p.accent);
        check(s, m, b.x as f32 + m.f(2.5), b.y as f32 + m.f(7.5), rgb(255, 255, 255));
    } else {
        control(s, m, b, p, p.control);
    }
}

pub fn magnifier(s: &mut Surface, m: &M, cx: f32, cy: f32, color: u32, back: u32) {
    s.circle(cx - m.f(1.0), cy - m.f(1.0), m.f(4.6), color);
    s.circle(cx - m.f(1.0), cy - m.f(1.0), m.f(3.3), back);
    s.line(cx + m.f(2.2), cy + m.f(2.2), cx + m.f(5.2), cy + m.f(5.2), m.f(1.6), color);
}

pub fn align_icon(s: &mut Surface, m: &M, r: Rect, kind: u8, color: u32) {
    let (cx, cy) = (r.x + r.w / 2, r.y + r.h / 2);
    let full = m.p(14.0);
    let short = m.p(9.0);
    let lw = m.p(1.0).max(1);
    for (k, wide) in [true, false, true, false].into_iter().enumerate() {
        let w = if wide || kind == 3 { full } else { short };
        let y = cy - m.p(5.0) + k as i32 * m.p(3.3);
        let x = match kind {
            0 => cx - full / 2,
            1 => cx - w / 2,
            2 => cx + full / 2 - w,
            _ => cx - full / 2,
        };
        s.fill(Rect::new(x, y, w, lw.max(m.p(1.4))), color);
    }
}

pub fn spacing_icon(s: &mut Surface, m: &M, r: Rect, color: u32) {
    let (cx, cy) = (r.x + r.w / 2 - m.p(5.0), r.y + r.h / 2);
    let lw = m.p(1.4).max(1);
    for k in 0..3 {
        s.fill(Rect::new(cx, cy - m.p(5.0) + k * m.p(4.5), m.p(11.0), lw), color);
    }
    let ax = (cx - m.p(4.0)) as f32;
    let (t, b) = ((cy - m.p(6.0)) as f32, (cy + m.p(6.0)) as f32);
    s.line(ax, t, ax, b, m.f(1.2), color);
    s.line(ax - m.f(2.2), t + m.f(2.4), ax, t, m.f(1.2), color);
    s.line(ax + m.f(2.2), t + m.f(2.4), ax, t, m.f(1.2), color);
    s.line(ax - m.f(2.2), b - m.f(2.4), ax, b, m.f(1.2), color);
    s.line(ax + m.f(2.2), b - m.f(2.4), ax, b, m.f(1.2), color);
}

pub fn list_icon(s: &mut Surface, m: &M, r: Rect, color: u32) {
    let (cx, cy) = (r.x + r.w / 2 - m.p(6.0), r.y + r.h / 2);
    for k in 0..3 {
        let y = cy - m.p(4.5) + k * m.p(4.5);
        s.circle((cx - m.p(3.0)) as f32, y as f32 + m.f(0.6), m.f(1.3), color);
        s.fill(Rect::new(cx + m.p(1.0), y, m.p(10.0), m.p(1.4).max(1)), color);
    }
}

pub fn pilcrow(s: &mut Surface, m: &M, r: Rect, color: u32) {
    centered(s, Rect::new(r.x - m.p(5.0), r.y, r.w, r.h), m.f(14.0), Face::Regular, "\u{b6}", color);
}

pub fn swatch(s: &mut Surface, m: &M, r: Rect, color: Option<u32>, p: &Pal) {
    match color {
        Some(c) => s.rounded(r, m.f(2.5), c | 0xFF00_0000),
        None => {
            s.rounded(r, m.f(2.5), rgb(255, 255, 255));
            s.line_in(r.x as f32 + 1.0, r.bottom() as f32 - 1.0, r.right() as f32 - 1.0, r.y as f32 + 1.0, m.f(1.3), rgb(226, 40, 40), r);
        }
    }
    s.rounded_border(r, m.f(2.5), 1.0, if p.dark { with_alpha(rgb(255, 255, 255), 60) } else { with_alpha(rgb(0, 0, 0), 60) });
}

pub fn triangle_down(s: &mut Surface, cx: f32, top: f32, w: f32, h: f32, color: u32) {
    let clip = s.bounds();
    fill_polygon(s, &[(cx - w / 2.0, top), (cx + w / 2.0, top), (cx, top + h)], color, clip);
}

pub fn close_x(s: &mut Surface, m: &M, cx: f32, cy: f32, color: u32) {
    let k = m.f(3.2);
    s.line(cx - k, cy - k, cx + k, cy + k, m.f(1.3), color);
    s.line(cx - k, cy + k, cx + k, cy - k, m.f(1.3), color);
}

pub fn doc_icon(s: &mut Surface, m: &M, x: i32, y: i32, size: i32, p: &Pal) {
    let w = size * 3 / 4;
    let r = Rect::new(x + (size - w) / 2, y, w, size);
    shadow(s, m, r, m.f(3.0), 60);
    s.rounded(r, m.f(3.0), rgb(255, 255, 255));
    s.rounded_border(r, m.f(3.0), 1.0, with_alpha(rgb(0, 0, 0), 50));
    let lw = m.p(1.6).max(1);
    for k in 0..7 {
        let lx = r.x + m.p(6.0);
        let ly = r.y + m.p(8.0) + k * m.p(5.0);
        let len = if k % 3 == 2 { r.w / 2 } else { r.w - m.p(12.0) };
        s.fill(Rect::new(lx, ly, len, lw), rgb(170, 170, 176));
    }
    let (px0, py0) = ((r.right() - m.p(4.0)) as f32, (r.y + m.p(14.0)) as f32);
    let (px1, py1) = (px0 - m.f(16.0), py0 + m.f(26.0));
    s.line(px0, py0, px1, py1, m.f(4.6), rgb(48, 48, 52));
    s.line(px0, py0, px0 - m.f(3.0), py0 + m.f(5.0), m.f(4.6), p.accent);
    s.line(px1 + m.f(1.0), py1 - m.f(2.0), px1, py1 + m.f(1.0), m.f(2.0), rgb(30, 30, 30));
}
