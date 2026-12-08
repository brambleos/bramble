use alloc::string::String;

use super::ui;
use super::{M, draw_centered, theme};
use crate::gfx::{self, Face, Rect, Surface, font, rgb};

pub const MAX: usize = 12;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Hit {
    Tab(usize),
    Close(usize),
    New,
}

pub fn height(m: &M) -> i32 {
    m.p(28.0)
}

fn plus_rect(m: &M, bar: Rect) -> Rect {
    let w = m.p(30.0);
    Rect::new(bar.right() - w, bar.y, w, bar.h)
}

fn tab_rect(m: &M, bar: Rect, n: usize, i: usize) -> Rect {
    let room = (bar.w - plus_rect(m, bar).w).max(0);
    let n = n.max(1) as i32;
    let x0 = bar.x + room * i as i32 / n;
    let x1 = bar.x + room * (i as i32 + 1) / n;
    Rect::new(x0, bar.y, x1 - x0, bar.h)
}

fn close_rect(m: &M, tab: Rect) -> Rect {
    let s = m.p(16.0);
    Rect::new(tab.x + m.p(6.0), tab.y + (tab.h - s) / 2, s, s)
}

pub fn hit(m: &M, bar: Rect, n: usize, x: i32, y: i32) -> Option<Hit> {
    if n == 0 || !bar.contains(x, y) {
        return None;
    }
    if plus_rect(m, bar).contains(x, y) {
        return Some(Hit::New);
    }
    let i = (0..n).find(|&i| tab_rect(m, bar, n, i).contains(x, y))?;
    if close_rect(m, tab_rect(m, bar, n, i)).grow(m.p(2.0)).contains(x, y) { Some(Hit::Close(i)) } else { Some(Hit::Tab(i)) }
}

pub fn draw(s: &mut Surface, m: &M, bar: Rect, titles: &[String], active: usize, focused: bool, hover: Option<Hit>) {
    let t = theme::get();
    let base = if focused { t.toolbar } else { t.toolbar_off };
    let shade = gfx::mix(base, rgb(0, 0, 0), if t.dark { 46 } else { 16 });
    s.fill(bar, shade);
    let n = titles.len();
    let (asc, desc) = font::metrics(Face::Regular, m.small);
    for (i, title) in titles.iter().enumerate() {
        let r = tab_rect(m, bar, n, i);
        let on = i == active;
        let hovered = matches!(hover, Some(Hit::Tab(h) | Hit::Close(h)) if h == i);
        if on {
            s.fill(r, base);
        } else if hovered {
            s.fill(r, gfx::mix(shade, base, 120));
        }
        if i > 0 && !on && i != active + 1 {
            s.fill(Rect::new(r.x, r.y + m.p(6.0), 1, r.h - m.p(12.0)), t.divider);
        }
        let pad = m.p(26.0);
        let label = ui::ellipsize(Face::Regular, m.small, title, (r.w - 2 * pad).max(0));
        draw_centered(s, r.x + r.w / 2, r.y + (r.h + asc - desc) / 2, Face::Regular, m.small, &label, if on && focused { t.text } else { t.dim }, r);
        if hovered {
            let c = close_rect(m, r);
            if hover == Some(Hit::Close(i)) {
                s.rounded(c, m.f(4.0), t.hover);
            }
            let k = m.f(3.5);
            let (cx, cy) = (c.x as f32 + c.w as f32 / 2.0, c.y as f32 + c.h as f32 / 2.0);
            let lw = m.f(1.2).max(1.0);
            s.line(cx - k, cy - k, cx + k, cy + k, lw, t.dim);
            s.line(cx - k, cy + k, cx + k, cy - k, lw, t.dim);
        }
    }
    let p = plus_rect(m, bar);
    if active + 1 != n {
        s.fill(Rect::new(p.x, p.y + m.p(6.0), 1, p.h - m.p(12.0)), t.divider);
    }
    if hover == Some(Hit::New) {
        s.rounded(p.grow(-m.p(4.0)), m.f(4.0), t.hover);
    }
    let (cx, cy) = (p.x as f32 + p.w as f32 / 2.0, p.y as f32 + p.h as f32 / 2.0);
    let k = m.f(5.0);
    let lw = m.f(1.3).max(1.0);
    s.line(cx - k, cy, cx + k, cy, lw, t.glyph);
    s.line(cx, cy - k, cx, cy + k, lw, t.glyph);
    s.fill(Rect::new(bar.x, bar.y, bar.w, 1), t.line);
    s.fill(Rect::new(bar.x, bar.bottom() - 1, bar.w, 1), t.line);
}
