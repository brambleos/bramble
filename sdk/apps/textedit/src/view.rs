use bramble_draw::metrics::M;
use bramble_draw::{Face, Rect, Surface, font, mix, rgb, with_alpha};

use crate::editor::{Tab, ViewGeom};
use crate::fonts::FontSet;
use crate::model::{Align, List};
use crate::rtf::Names;
use crate::ui::{self, Pal};
use crate::{Caret, Focus, Hit, Item, PopKind, Popup, Sheet, SheetKind, Win};

pub const TABBAR: f32 = 28.0;
pub const BAR: f32 = 36.0;
pub const RULER: f32 = 26.0;
pub const FINDROW: f32 = 32.0;
pub const STATUS: f32 = 22.0;
pub const PAGE_W: f32 = 595.0;
pub const PAGE_H: f32 = 842.0;
pub const MARGIN: f32 = 72.0;
pub const SIZES: [u16; 15] = [9, 10, 11, 12, 13, 14, 18, 24, 36, 48, 64, 72, 96, 144, 288];
pub const SPACINGS: [(u16, &str); 4] = [(240, "1.0"), (276, "1.15"), (360, "1.5"), (480, "2.0")];
pub const CM: f32 = 28.346_457;

pub struct Geo {
    pub tabbar: Option<Rect>,
    pub bar: Option<Rect>,
    pub ruler: Option<Rect>,
    pub find: Option<Rect>,
    pub status: Option<Rect>,
    pub text: Rect,
}

pub fn geo(m: &M, w: i32, h: i32, tabbar: bool, tab: &Tab, status: bool) -> Geo {
    let mut y = 0;
    let mut take = |hh: i32| {
        let r = Rect::new(0, y, w, hh);
        y += hh;
        r
    };
    let tabbar = tabbar.then(|| take(m.p(TABBAR)));
    let bar = tab.doc.rich.then(|| take(m.p(BAR)));
    let ruler = (tab.doc.rich && tab.ruler).then(|| take(m.p(RULER)));
    let find = tab.find.as_ref().map(|f| take(m.p(FINDROW) * if f.replace { 2 } else { 1 }));
    let sh = if status { m.p(STATUS) } else { 0 };
    let status = status.then(|| Rect::new(0, h - sh, w, sh));
    Geo { tabbar, bar, ruler, find, status, text: Rect::new(0, y, w, (h - y - sh).max(1)) }
}

#[derive(Clone, Copy)]
pub struct Place {
    pub vg: ViewGeom,
    pub origin: f32,
    pub page_x: f32,
    pub page_w: f32,
    pub page_h: f32,
    pub gap: f32,
    pub zs: f32,
}

pub fn place(m: &M, g: &Geo, tab: &Tab) -> Place {
    let zs = m.s * tab.zoom as f32 / 100.0;
    let pad = m.f(12.0);
    if tab.page {
        let page_w = (PAGE_W * zs).round();
        let page_h = (PAGE_H * zs).round();
        let margin = (MARGIN * zs).round();
        let gap = m.f(18.0).round();
        let page_x = (g.text.x as f32 + ((g.text.w as f32 - page_w) / 2.0).max(pad)).round();
        Place { vg: ViewGeom { width: page_w - 2.0 * margin, scale: zs, pages: Some((page_h, margin, margin, gap)), pad: 0.0 }, origin: page_x + margin, page_x, page_w, page_h, gap, zs }
    } else {
        let width = (g.text.w as f32 - 2.0 * pad).max(m.f(40.0)).round();
        Place { vg: ViewGeom { width, scale: zs, pages: None, pad: m.f(8.0) }, origin: g.text.x as f32 + pad, page_x: 0.0, page_w: 0.0, page_h: 0.0, gap: 0.0, zs }
    }
}

pub fn max_scroll(tab: &Tab, g: &Geo) -> f32 {
    (tab.flow().height - g.text.h as f32).max(0.0)
}

pub fn follow_caret(tab: &mut Tab, g: &Geo, m: &M) {
    let (_, y, l) = tab.caret(tab.sel.caret, tab.upstream);
    let h = l.height;
    let view = g.text.h as f32;
    let pad = m.f(4.0);
    if y - tab.scroll < 0.0 {
        tab.scroll = (y - pad).max(0.0);
    } else if y + h - tab.scroll > view {
        tab.scroll = y + h - view + pad;
    }
}

pub struct BarLayout {
    pub style: Rect,
    pub font: Rect,
    pub face: Rect,
    pub size_field: Rect,
    pub size_arrow: Rect,
    pub color: Rect,
    pub back: Rect,
    pub toggles: [Rect; 4],
    pub aligns: [Rect; 4],
    pub spacing: Rect,
    pub list: Rect,
}

pub fn bar_layout(m: &M, r: Rect) -> BarLayout {
    let h = m.p(22.0);
    let y = r.y + (r.h - h) / 2;
    let room = (r.w as f32 / m.s - 540.0).max(150.0);
    let face_w = (room * 0.45).clamp(84.0, 110.0);
    let font_w = (room - face_w).clamp(70.0, 170.0);
    let mut x = r.x + m.p(10.0);
    let mut next = |w: f32, gap: f32| {
        let rr = Rect::new(x, y, m.p(w), h);
        x += m.p(w) + m.p(gap);
        rr
    };
    let style = next(44.0, 8.0);
    let font = next(font_w, 6.0);
    let face = next(face_w, 8.0);
    let size = next(52.0, 8.0);
    let color = next(34.0, 4.0);
    let back = next(34.0, 8.0);
    let tog = next(96.0, 8.0);
    let al = next(104.0, 8.0);
    let spacing = next(46.0, 6.0);
    let list = next(46.0, 0.0);
    let arrow_w = m.p(16.0);
    let seg = |r: Rect, k: i32| {
        let w = r.w / 4;
        Rect::new(r.x + k * w, r.y, if k == 3 { r.right() - (r.x + 3 * w) } else { w }, r.h)
    };
    BarLayout {
        style,
        font,
        face,
        size_field: Rect::new(size.x, size.y, size.w - arrow_w, size.h),
        size_arrow: Rect::new(size.right() - arrow_w, size.y, arrow_w, size.h),
        color,
        back,
        toggles: [seg(tog, 0), seg(tog, 1), seg(tog, 2), seg(tog, 3)],
        aligns: [seg(al, 0), seg(al, 1), seg(al, 2), seg(al, 3)],
        spacing,
        list,
    }
}

pub struct FindLayout {
    pub field: Rect,
    pub opts: Rect,
    pub clear: Rect,
    pub prev: Rect,
    pub next: Rect,
    pub done: Rect,
    pub toggle: Rect,
    pub with: Rect,
    pub one: Rect,
    pub all: Rect,
}

pub fn find_layout(m: &M, r: Rect) -> FindLayout {
    let row = m.p(FINDROW);
    let h = m.p(22.0);
    let y0 = r.y + (row - h) / 2;
    let right_w = m.p(56.0 + 8.0 + 60.0 + 8.0 + 84.0 + 12.0);
    let field_w = (r.w - m.p(10.0) - right_w).max(m.p(120.0));
    let field = Rect::new(r.x + m.p(10.0), y0, field_w, h);
    let mut x = field.right() + m.p(8.0);
    let prev = Rect::new(x, y0, m.p(28.0), h);
    let next = Rect::new(x + m.p(28.0), y0, m.p(28.0), h);
    x += m.p(64.0);
    let done = Rect::new(x, y0, m.p(60.0), h);
    x += m.p(68.0);
    let toggle = Rect::new(x, y0, m.p(84.0), h);
    let y1 = y0 + row;
    let with = Rect::new(field.x, y1, field.w, h);
    let one = Rect::new(prev.x, y1, m.p(64.0) + m.p(28.0), h);
    let all = Rect::new(one.right() + m.p(8.0), y1, m.p(52.0), h);
    FindLayout {
        field,
        opts: Rect::new(field.x, field.y, m.p(30.0), h),
        clear: Rect::new(field.right() - m.p(22.0), field.y, m.p(22.0), h),
        prev,
        next,
        done,
        toggle,
        with,
        one,
        all,
    }
}

pub fn tab_rects(m: &M, r: Rect, n: usize) -> (Vec<Rect>, Rect) {
    let plus = m.p(30.0);
    let avail = (r.w - plus).max(m.p(60.0));
    let w = avail / n.max(1) as i32;
    let mut out = Vec::new();
    for k in 0..n {
        let x = r.x + k as i32 * w;
        let ww = if k + 1 == n { avail - k as i32 * w } else { w };
        out.push(Rect::new(x, r.y, ww, r.h));
    }
    (out, Rect::new(r.right() - plus, r.y, plus, r.h))
}

pub fn ruler_x(pl: &Place, twips: i32) -> f32 {
    pl.origin + twips as f32 / 20.0 * pl.zs
}

pub fn twips_at(pl: &Place, x: f32) -> i32 {
    ((x - pl.origin) / pl.zs * 20.0).round() as i32
}

pub fn shown_tabs(tab: &Tab) -> Vec<i32> {
    let ps = tab.shown_para();
    if ps.tabs.is_empty() { (1..=12).map(|k| k * crate::model::DEFAULT_TAB).collect() } else { ps.tabs.clone() }
}

fn hsl(h: f32, s: f32, l: f32) -> u32 {
    let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let hp = h / 60.0;
    let x = c * (1.0 - ((hp % 2.0) - 1.0).abs());
    let (r, g, b) = match hp as i32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let mm = l - c / 2.0;
    let f = |v: f32| ((v + mm) * 255.0).round().clamp(0.0, 255.0) as u32;
    f(r) << 16 | f(g) << 8 | f(b)
}

pub fn palette() -> Vec<u32> {
    let mut out = Vec::new();
    for k in 0..12 {
        let v = 255 - (k * 255 / 11);
        out.push((v << 16 | v << 8 | v) as u32);
    }
    let hues = [0.0, 24.0, 42.0, 56.0, 90.0, 140.0, 175.0, 200.0, 220.0, 255.0, 285.0, 325.0];
    for l in [0.86, 0.74, 0.62, 0.5, 0.4, 0.3, 0.2] {
        for h in hues {
            out.push(hsl(h, 0.85, l));
        }
    }
    out
}

pub const GRID_COLS: usize = 12;

pub fn popup_rect(m: &M, p: &Popup, w: i32, h: i32, fonts: &FontSet) -> Rect {
    let pad = m.p(5.0);
    if p.grid {
        let cell = m.p(20.0);
        let rows = p.items.len().div_ceil(GRID_COLS) as i32;
        let extra = m.p(28.0);
        let pw = GRID_COLS as i32 * cell + 2 * m.p(8.0);
        let ph = rows * cell + 2 * m.p(8.0) + extra;
        let x = (p.anchor.x).clamp(0, (w - pw).max(0));
        let y = p.anchor.bottom() + m.p(4.0);
        return Rect::new(x, y.min((h - ph).max(0)), pw, ph);
    }
    let size = m.f(13.0);
    let mut iw = 0;
    for it in &p.items {
        let lw = match it.family {
            Some(f) => fonts.measure_family(f, size, &it.label) as i32,
            None => font::measure(if it.style.is_some_and(|s| s.bold) { Face::Bold } else { Face::Regular }, size * it.style.map_or(1.0, |s| (s.points() / 12.0).clamp(0.8, 1.5)), &it.label),
        };
        iw = iw.max(lw);
    }
    let pw = (iw + m.p(48.0)).max(p.anchor.w + m.p(8.0)).min(w);
    let ih: i32 = p.items.iter().map(|it| item_h(m, it)).sum();
    let ph = (ih + 2 * pad).min(h);
    let checked = p.items.iter().position(|it| it.checked);
    let mut y = match checked {
        Some(k) if !matches!(p.kind, PopKind::FindOpts | PopKind::Spacing | PopKind::List) => {
            let above: i32 = p.items[..k].iter().map(|it| item_h(m, it)).sum();
            p.anchor.y + p.anchor.h / 2 - pad - above - item_h(m, &p.items[k]) / 2
        }
        _ => p.anchor.bottom() + m.p(3.0),
    };
    y = y.clamp(0, (h - ph).max(0));
    let x = (p.anchor.x - m.p(4.0)).clamp(0, (w - pw).max(0));
    Rect::new(x, y, pw, ph)
}

pub fn item_h(m: &M, it: &Item) -> i32 {
    if it.sep {
        return m.p(11.0);
    }
    match it.style {
        Some(s) if s.points() > 15.0 => m.p((s.points() * 1.35).min(40.0)),
        _ => m.p(22.0),
    }
}

pub fn draw(w: &mut Win, fonts: &mut FontSet, names: &Names, status: bool) {
    let (sw, sh) = (w.win.screen.w, w.win.screen.h);
    if sw <= 1 || sh <= 1 {
        return;
    }
    let m = M::scaled(w.win.scale);
    let p = ui::pal(w.focused);
    let mut s = Surface { w: sw, h: sh, px: std::mem::take(&mut w.win.screen.px) };
    w.hits.clear();
    w.caret = None;
    let n = w.tabs.len();
    let show_tabs = n > 1 || w.tabbar;
    let tab = &mut w.tabs[w.active];
    let g = geo(&m, sw, sh, show_tabs, tab, status);
    let pl = place(&m, &g, tab);
    tab.ensure(fonts, pl.vg);
    if tab.follow {
        follow_caret(tab, &g, &m);
        tab.follow = false;
    }
    tab.scroll = tab.scroll.clamp(0.0, max_scroll(tab, &g));
    let text_focus = w.focus == Focus::Text && w.popup.is_none() && tab.sheet.is_none();
    let caret = draw_doc(&mut s, &m, &p, fonts, tab, &g, &pl, w.focused, text_focus);
    w.hits.push((g.text, Hit::Text));
    draw_scroller(&mut s, &m, &p, tab, &g, w.scrolled.is_some_and(|t| crate::now_ms() < t + 1200), &mut w.hits);
    if let Some(r) = g.ruler {
        draw_ruler(&mut s, &m, &p, tab, r, &pl, &w.drag, &mut w.hits);
    }
    if let Some(r) = g.bar {
        draw_bar(&mut s, &m, &p, fonts, names, tab, r, w.press, w.popup.as_ref().map(|x| x.kind), w.focus == Focus::Size && w.focused, &w.size, &mut w.hits);
    }
    if let Some(r) = g.find {
        draw_find(&mut s, &m, &p, tab, r, w.focus, w.focused, w.press, &mut w.hits);
    }
    if let Some(r) = g.tabbar {
        draw_tabbar(&mut s, &m, &p, &w.tabs, w.active, r, w.hover, &mut w.hits);
    }
    let tab = &mut w.tabs[w.active];
    if let Some(r) = g.status {
        let (words, chars) = tab.counts();
        let (a, b) = tab.sel.range();
        let text = if a == b {
            format!("{} \u{b7} {}", count(words, "word"), count(chars, "character"))
        } else {
            let sel = &tab.doc.chars()[a..b];
            let sw = crate::model::words(sel);
            let sc = sel.iter().filter(|&&c| c != '\n').count();
            format!("{} of {} \u{b7} {} of {}", group(sw), count(words, "word"), group(sc), count(chars, "character"))
        };
        s.fill(r, p.bar);
        s.fill(Rect::new(r.x, r.y, r.w, 1), p.hair);
        ui::centered(&mut s, r, m.f(11.0), Face::Regular, &text, p.dim);
    }
    if let Some(c) = caret {
        let r = c.intersect(&g.text);
        if !r.is_empty() {
            let mut under = Vec::with_capacity((r.w * r.h) as usize);
            for y in r.y..r.bottom() {
                let row = (y * s.w) as usize;
                under.extend_from_slice(&s.px[row + r.x as usize..row + r.right() as usize]);
            }
            s.fill(r, p.accent);
            w.caret = Some(Caret { rect: r, under, on: true });
        }
    }
    if let Some(sheet) = &tab.sheet {
        draw_sheet(&mut s, &m, &p, sheet, tab, &g, w.press, &mut w.hits);
    }
    if let Some(pop) = &mut w.popup {
        draw_popup(&mut s, &m, &p, fonts, pop, &mut w.hits);
    }
    w.win.screen.px = s.px;
    w.win.present();
}

fn group(n: usize) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

fn count(n: usize, thing: &str) -> String {
    format!("{} {thing}{}", group(n), if n == 1 { "" } else { "s" })
}

#[allow(clippy::too_many_arguments)]
fn draw_doc(s: &mut Surface, m: &M, p: &Pal, fonts: &mut FontSet, tab: &mut Tab, g: &Geo, pl: &Place, focused: bool, text_focus: bool) -> Option<Rect> {
    let clip = g.text;
    let scroll = tab.scroll;
    let top = g.text.y as f32 - scroll;
    if tab.page {
        s.fill(clip, p.surround);
        let pages = tab.flow().pages;
        for k in 0..pages {
            let y = top + pl.gap + k as f32 * (pl.page_h + pl.gap);
            if y > clip.bottom() as f32 || y + pl.page_h < clip.y as f32 {
                continue;
            }
            let r = Rect::new(pl.page_x as i32, y as i32, pl.page_w as i32, pl.page_h as i32);
            let sr = r.intersect(&clip);
            if !sr.is_empty() {
                s.blend_fill(Rect::new(r.x - 1, r.y - 1, r.w + 2, r.h + 2).intersect(&clip), with_alpha(rgb(0, 0, 0), if p.dark { 90 } else { 26 }));
                s.blend_fill(Rect::new(r.x, r.bottom() + 1, r.w, m.p(2.0)).intersect(&clip), with_alpha(rgb(0, 0, 0), if p.dark { 60 } else { 18 }));
                s.fill(sr, p.page);
            }
        }
    } else {
        s.fill(clip, p.page);
    }
    let (sa, sb) = tab.sel.range();
    let sel_color = if focused { p.sel } else { p.sel_off };
    let right_edge = pl.origin + pl.vg.width;
    let flow = tab.flow.as_ref().expect("flowed");
    let first = flow.at_y(scroll - 2.0);
    let matches: Vec<(usize, usize)> = tab.find.as_ref().map(|f| f.matches.clone()).unwrap_or_default();
    let current = tab.current_match();
    let mut mi = 0usize;
    for q in first..flow.placed.len() {
        let place = flow.placed[q];
        let para = tab.cache[place.para].as_ref().expect("laid out");
        let l = &para.lines[place.line];
        let ly = top + place.y;
        if ly > clip.bottom() as f32 {
            break;
        }
        if ly + l.height < clip.y as f32 {
            continue;
        }
        let start = tab.doc.para_start(place.para);
        let (la, lb) = (start + l.start, start + l.end);
        let line_y = ly.round() as i32;
        let lh = l.height.round() as i32;
        let x_of = |i: usize| pl.origin + l.x(i - start);
        if !matches.is_empty() {
            while mi < matches.len() && matches[mi].1 < la {
                mi += 1;
            }
            let mut k = mi;
            while k < matches.len() && matches[k].0 <= lb {
                let (a, b) = matches[k];
                let (x1, x2) = (x_of(a.max(la)), x_of(b.min(lb)));
                if x2 > x1 {
                    let c = if Some(k) == current { p.find_cur } else { p.find };
                    s.fill(Rect::new(x1 as i32, line_y, (x2 - x1).ceil() as i32, lh).intersect(&clip), c);
                }
                k += 1;
            }
        }
        if sb > sa && sa <= lb && sb > la {
            let x1 = x_of(sa.max(la));
            let past = sb > lb && (l.soft || lb < tab.doc.len());
            let x2 = if past { right_edge.max(x_of(lb)) } else { x_of(sb.min(lb)) };
            if x2 > x1 && current.is_none_or(|k| matches.get(k) != Some(&(sa, sb))) {
                s.fill(Rect::new(x1 as i32, line_y, (x2 - x1).ceil() as i32, lh).intersect(&clip), sel_color);
            }
        }
        let base = line_y + l.base as i32;
        for (ra, rb, id) in tab.doc.runs(la, lb) {
            let st = tab.doc.style(id);
            if let Some(bg) = st.back {
                let (x1, x2) = (x_of(ra), x_of(rb));
                s.fill(Rect::new(x1 as i32, line_y, (x2 - x1).ceil() as i32, lh).intersect(&clip), bg | 0xFF00_0000);
            }
        }
        for (ra, rb, id) in tab.doc.runs(la, lb) {
            let st = tab.doc.style(id);
            let px = st.points() * pl.zs;
            let color = st.color.map_or(p.ink, |c| c | 0xFF00_0000);
            let chars = &tab.doc.chars()[ra..rb];
            let xs: Vec<f32> = (ra..rb).map(&x_of).collect();
            fonts.draw_chars(s, &st, px, chars, &xs, base, color, Some(clip));
            if st.underline || st.strike {
                let mut end = rb;
                while end > ra && matches!(tab.doc.char_at(end - 1), ' ' | '\u{2028}' | '\u{c}') && end == lb {
                    end -= 1;
                }
                let (x1, x2) = (x_of(ra) as i32, x_of(end) as i32);
                let thick = ((px / 15.0).round() as i32).max(1);
                if st.underline && x2 > x1 {
                    let uy = base + ((px * 0.1).round() as i32).max(1);
                    s.fill(Rect::new(x1, uy, x2 - x1, thick).intersect(&clip), color);
                }
                if st.strike && x2 > x1 {
                    let (asc, _) = fonts.vm(&st, px);
                    let sy = base - (asc as f32 * 0.3).round() as i32;
                    s.fill(Rect::new(x1, sy, x2 - x1, thick).intersect(&clip), color);
                }
            }
        }
        if place.line == 0 {
            let ps = tab.doc.para(place.para);
            if ps.list != List::None {
                let n = tab.doc.list_number(place.para);
                let marker = ps.list.marker(n);
                let st = if lb > la { tab.doc.style_at(la) } else if lb < tab.doc.len() { tab.doc.style_at(lb) } else { tab.typing };
                let px = st.points() * pl.zs;
                let mut ms = st;
                ms.underline = false;
                ms.strike = false;
                ms.back = None;
                let w = fonts.measure(&ms, px, &marker);
                let mx = pl.origin + para.marker - w;
                let color = st.color.map_or(p.ink, |c| c | 0xFF00_0000);
                let chars: Vec<char> = marker.chars().collect();
                let mut xs = Vec::new();
                let mut x = mx;
                for &c in &chars {
                    xs.push(x);
                    x += crate::layout::Metrics::advance(fonts, &ms, px, c);
                }
                fonts.draw_chars(s, &ms, px, &chars, &xs, base, color, Some(clip));
            }
        }
        if l.page && !tab.page {
            let y = line_y + lh - m.p(2.0);
            let mut x = pl.origin as i32;
            while x < right_edge as i32 {
                s.fill(Rect::new(x, y, m.p(4.0), 1).intersect(&clip), p.faint);
                x += m.p(7.0);
            }
        }
    }
    if !(text_focus && sa == sb) {
        return None;
    }
    let (x, y, l) = tab.caret(tab.sel.caret, tab.upstream);
    let st = tab.typing;
    let px = st.points() * pl.zs;
    let (asc, desc) = fonts.vm(&st, px);
    let (asc, desc) = if tab.doc.is_empty() || (asc as f32) > l.ascent + 0.5 { (l.ascent as i32, l.descent as i32) } else { (asc, desc) };
    let base = (top + y + l.base).round() as i32;
    let cw = m.p(2.0).max(2);
    let cx = (pl.origin + x).round() as i32 - cw / 2;
    let cx = cx.min((right_edge as i32 + m.p(6.0)).max(cx.min(clip.right() - cw)));
    Some(Rect::new(cx, base - asc - m.p(1.0), cw, asc + desc + m.p(2.0)))
}

fn draw_scroller(s: &mut Surface, m: &M, p: &Pal, tab: &Tab, g: &Geo, visible: bool, hits: &mut Vec<(Rect, Hit)>) {
    let total = tab.flow().height;
    let view = g.text.h as f32;
    if total <= view + 1.0 {
        return;
    }
    let track = Rect::new(g.text.right() - m.p(11.0), g.text.y + m.p(2.0), m.p(11.0), g.text.h - m.p(4.0));
    hits.push((track, Hit::Scroller));
    if !visible {
        return;
    }
    let th = ((view / total) * track.h as f32).max(m.f(24.0));
    let ty = track.y as f32 + (tab.scroll / (total - view)) * (track.h as f32 - th);
    let thumb = Rect::new(track.x + m.p(3.0), ty as i32, m.p(6.0), th as i32);
    s.rounded(thumb, m.f(3.0), if p.dark { with_alpha(rgb(255, 255, 255), 110) } else { with_alpha(rgb(0, 0, 0), 100) });
}

#[allow(clippy::too_many_arguments)]
fn draw_ruler(s: &mut Surface, m: &M, p: &Pal, tab: &Tab, r: Rect, pl: &Place, drag: &crate::Drag, hits: &mut Vec<(Rect, Hit)>) {
    s.fill(r, p.ruler);
    s.fill(Rect::new(r.x, r.bottom() - 1, r.w, 1), p.hair);
    hits.push((r, Hit::Ruler));
    let base = r.bottom() - m.p(9.0);
    let x0 = pl.origin;
    let width = pl.vg.width;
    let unit = CM * pl.zs;
    let mut k = 0;
    loop {
        let x = x0 + k as f32 * unit / 4.0;
        if x > x0 + width + 0.5 || x > r.right() as f32 {
            break;
        }
        let (len, label) = match k % 4 {
            0 => (m.p(6.0), true),
            2 => (m.p(4.0), false),
            _ => (m.p(2.0), false),
        };
        s.fill(Rect::new(x as i32, base - len, 1, len), p.tick);
        if label && k > 0 {
            let t = (k / 4).to_string();
            let tw = font::measure(Face::Regular, m.f(9.0), &t);
            let clip = s.bounds();
            font::draw(s, x - tw as f32 / 2.0, base - m.p(8.0), Face::Regular, m.f(9.0), &t, p.dim, clip);
        }
        k += 1;
    }
    s.fill(Rect::new(x0 as i32, base, width as i32, 1), p.tick);
    let ps = tab.shown_para();
    let (mut left, mut first, mut right) = (ps.indent(), ps.first_indent(), ps.right);
    let mut tabs = shown_tabs(tab);
    match *drag {
        crate::Drag::Marker { kind, x } => {
            let t = twips_at(pl, x).max(0);
            match kind {
                0 => left = t,
                1 => first = t,
                _ => right = ((width / pl.zs * 20.0) as i32 - t).max(0),
            }
        }
        crate::Drag::TabStop { index, x, gone } => {
            if index < tabs.len() {
                if gone {
                    tabs.remove(index);
                } else {
                    tabs[index] = twips_at(pl, x).max(0);
                }
            } else if !gone {
                tabs.push(twips_at(pl, x).max(0));
            }
        }
        _ => {}
    }
    let mark = p.text;
    for (i, &t) in tabs.iter().enumerate() {
        let x = ruler_x(pl, t);
        if x > x0 + width + 1.0 {
            continue;
        }
        let y = (base + m.p(1.0)) as f32;
        s.line(x, y, x, y + m.f(6.0), m.f(1.4), p.dim);
        s.line(x, y + m.f(6.0), x + m.f(5.0), y + m.f(6.0), m.f(1.4), p.dim);
        hits.push((Rect::new(x as i32 - m.p(3.0), base, m.p(9.0), m.p(9.0)), Hit::TabStop(i)));
    }
    let lx = ruler_x(pl, left);
    let fx = ruler_x(pl, first);
    let rx = pl.origin + width - right as f32 / 20.0 * pl.zs;
    ui::triangle_down(s, lx, (base - m.p(1.0)) as f32 + m.f(1.0), m.f(9.0), m.f(7.0), mark);
    s.fill(Rect::new((fx - m.f(4.0)) as i32, r.y + m.p(3.0), m.p(8.0), m.p(4.0)), mark);
    ui::triangle_down(s, rx, (base - m.p(1.0)) as f32 + m.f(1.0), m.f(9.0), m.f(7.0), mark);
    hits.push((Rect::new(lx as i32 - m.p(6.0), base - m.p(2.0), m.p(12.0), m.p(10.0)), Hit::Marker(0)));
    hits.push((Rect::new(fx as i32 - m.p(6.0), r.y, m.p(12.0), m.p(9.0)), Hit::Marker(1)));
    hits.push((Rect::new(rx as i32 - m.p(6.0), base - m.p(2.0), m.p(12.0), m.p(10.0)), Hit::Marker(2)));
    if let crate::Drag::Marker { x, .. } | crate::Drag::TabStop { x, .. } = *drag {
        s.blend_fill(Rect::new(x as i32, r.bottom(), 1, s.h - r.bottom()), with_alpha(p.accent, 150));
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_bar(s: &mut Surface, m: &M, p: &Pal, fonts: &mut FontSet, names: &Names, tab: &Tab, r: Rect, press: Option<Hit>, open: Option<PopKind>, size_focus: bool, size: &crate::field::Field, hits: &mut Vec<(Rect, Hit)>) {
    s.fill(r, p.bar);
    s.fill(Rect::new(r.x, r.bottom() - 1, r.w, 1), p.hair);
    let b = bar_layout(m, r);
    let st = tab.shown_style();
    let ps = tab.shown_para();
    let is_open = |k: PopKind| open == Some(k);
    let fits = |q: Rect| q.right() <= r.right() - m.p(4.0);
    ui::control(s, m, b.style, p, if is_open(PopKind::Style) { p.pressed } else { p.control });
    ui::pilcrow(s, m, b.style, p.text);
    ui::updown(s, m, (b.style.right() - m.p(11.0)) as f32, (b.style.y + b.style.h / 2) as f32, p.dim);
    hits.push((b.style, Hit::Pop(PopKind::Style)));
    let fam_name = names.name(st.font).to_string();
    ui::popup_button(s, m, b.font, p, &fam_name, is_open(PopKind::Font), true);
    hits.push((b.font, Hit::Pop(PopKind::Font)));
    let face_name = match (st.bold, st.italic) {
        (false, false) => "Regular",
        (false, true) => "Italic",
        (true, false) => "Bold",
        (true, true) => "Bold Italic",
    };
    ui::popup_button(s, m, b.face, p, face_name, is_open(PopKind::Face), true);
    hits.push((b.face, Hit::Pop(PopKind::Face)));
    let whole = Rect::new(b.size_field.x, b.size_field.y, b.size_arrow.right() - b.size_field.x, b.size_field.h);
    ui::control(s, m, whole, p, p.control);
    s.blend_fill(Rect::new(b.size_arrow.x, whole.y + m.p(4.0), 1, whole.h - m.p(8.0)), p.separator);
    ui::down(s, m, (b.size_arrow.x + b.size_arrow.w / 2) as f32, (whole.y + whole.h / 2) as f32, p.dim);
    let size_text = if size_focus { size.string() } else { fmt_size(st.points()) };
    let tx = b.size_field.x + m.p(7.0);
    ui::label(s, tx, b.size_field, m.f(12.0), Face::Regular, &size_text, p.text);
    if size_focus {
        let (a, bb) = size.range();
        let pre: String = size.text[..size.caret].iter().collect();
        let cx = tx + font::measure(Face::Regular, m.f(12.0), &pre);
        if a != bb {
            let xa = tx + font::measure(Face::Regular, m.f(12.0), &size.text[..a].iter().collect::<String>());
            let xb = tx + font::measure(Face::Regular, m.f(12.0), &size.text[..bb].iter().collect::<String>());
            s.fill(Rect::new(xa, whole.y + m.p(4.0), xb - xa, whole.h - m.p(8.0)), p.sel);
            ui::label(s, tx, b.size_field, m.f(12.0), Face::Regular, &size_text, p.text);
        } else {
            s.fill(Rect::new(cx, whole.y + m.p(4.0), m.p(1.5).max(1), whole.h - m.p(8.0)), p.accent);
        }
        s.rounded_border(whole.grow(m.p(2.0)), m.f(7.0), m.f(2.5), with_alpha(p.accent, 120));
    }
    hits.push((b.size_field, Hit::SizeField));
    hits.push((b.size_arrow, Hit::Pop(PopKind::Size)));
    if !fits(b.back) {
        return;
    }
    for (rect, kind, value) in [(b.color, PopKind::Color, st.color.or(Some(if p.dark { 0xFFFFFF } else { 0 }))), (b.back, PopKind::Back, st.back)] {
        ui::control(s, m, rect, p, if is_open(kind) { p.pressed } else { p.control });
        let sw = Rect::new(rect.x + m.p(6.0), rect.y + m.p(5.0), rect.w - m.p(20.0), rect.h - m.p(10.0));
        ui::swatch(s, m, sw, value, p);
        ui::down(s, m, (rect.right() - m.p(8.0)) as f32, (rect.y + rect.h / 2) as f32, p.dim);
        hits.push((rect, Hit::Pop(kind)));
    }
    let tog = Rect::new(b.toggles[0].x, b.toggles[0].y, b.toggles[3].right() - b.toggles[0].x, b.toggles[0].h);
    if !fits(tog) {
        return;
    }
    ui::control(s, m, tog, p, p.control);
    let on = [st.bold, st.italic, st.underline, st.strike];
    for k in 0..4 {
        let rr = b.toggles[k];
        let pressed = press == Some(Hit::Toggle(k as u8));
        if on[k] || pressed {
            let fill = if pressed { p.pressed } else { p.control_on };
            let inner = Rect::new(rr.x + 1, rr.y + 1, rr.w - 2, rr.h - 2);
            s.rounded(inner, m.f(4.0), fill);
        }
        if k > 0 && !on[k] && !on[k - 1] {
            s.blend_fill(Rect::new(rr.x, rr.y + m.p(5.0), 1, rr.h - m.p(10.0)), p.separator);
        }
        let size = m.f(13.0);
        let (face, label) = match k {
            0 => (Face::Bold, "B"),
            _ => (Face::Regular, ["B", "I", "U", "S"][k]),
        };
        if k == 1 {
            let mut cs = crate::model::CharStyle::RICH;
            cs.italic = true;
            cs.size = (size * 2.0 / m.s) as u16;
            let tw = fonts.measure(&cs, size, "I");
            let base = ui::text_y(rr, size, Face::Regular);
            fonts.draw_text(s, &cs, size, (rr.x + (rr.w - tw as i32) / 2) as f32, base, "I", p.text);
        } else {
            ui::centered(s, rr, size, face, label, p.text);
        }
        let tw = font::measure(face, size, label);
        let base = ui::text_y(rr, size, face);
        let lx = rr.x + (rr.w - tw) / 2;
        if k == 2 {
            s.fill(Rect::new(lx, base + m.p(2.0), tw, m.p(1.0).max(1)), p.text);
        }
        if k == 3 {
            s.fill(Rect::new(lx - m.p(1.0), base - m.p(4.5), tw + m.p(2.0), m.p(1.0).max(1)), p.text);
        }
        hits.push((rr, Hit::Toggle(k as u8)));
    }
    let al = Rect::new(b.aligns[0].x, b.aligns[0].y, b.aligns[3].right() - b.aligns[0].x, b.aligns[0].h);
    if !fits(al) {
        return;
    }
    ui::control(s, m, al, p, p.control);
    let cur = match ps.align {
        Align::Left => 0,
        Align::Center => 1,
        Align::Right => 2,
        Align::Justify => 3,
    };
    for k in 0..4 {
        let rr = b.aligns[k];
        if k == cur || press == Some(Hit::Align(k as u8)) {
            s.rounded(Rect::new(rr.x + 1, rr.y + 1, rr.w - 2, rr.h - 2), m.f(4.0), if k == cur { p.control_on } else { p.pressed });
        } else if k > 0 && k != cur + 1 {
            s.blend_fill(Rect::new(rr.x, rr.y + m.p(5.0), 1, rr.h - m.p(10.0)), p.separator);
        }
        ui::align_icon(s, m, rr, k as u8, p.text);
        hits.push((rr, Hit::Align(k as u8)));
    }
    if !fits(b.spacing) {
        return;
    }
    ui::control(s, m, b.spacing, p, if is_open(PopKind::Spacing) { p.pressed } else { p.control });
    ui::spacing_icon(s, m, Rect::new(b.spacing.x, b.spacing.y, b.spacing.w - m.p(12.0), b.spacing.h), p.text);
    ui::updown(s, m, (b.spacing.right() - m.p(10.0)) as f32, (b.spacing.y + b.spacing.h / 2) as f32, p.dim);
    hits.push((b.spacing, Hit::Pop(PopKind::Spacing)));
    if !fits(b.list) {
        return;
    }
    ui::control(s, m, b.list, p, if is_open(PopKind::List) { p.pressed } else { p.control });
    ui::list_icon(s, m, Rect::new(b.list.x, b.list.y, b.list.w - m.p(12.0), b.list.h), p.text);
    ui::updown(s, m, (b.list.right() - m.p(10.0)) as f32, (b.list.y + b.list.h / 2) as f32, p.dim);
    hits.push((b.list, Hit::Pop(PopKind::List)));
}

pub fn fmt_size(pt: f32) -> String {
    if (pt - pt.round()).abs() < 0.01 { format!("{}", pt.round() as i32) } else { format!("{pt:.1}") }
}

#[allow(clippy::too_many_arguments)]
fn field(s: &mut Surface, m: &M, p: &Pal, r: Rect, f: &crate::field::Field, placeholder: &str, focus: bool, left_pad: i32, right_pad: i32) {
    s.rounded(r, m.f(6.0), p.field);
    s.rounded_border(r, m.f(6.0), 1.0, p.field_border);
    if focus {
        s.rounded_border(r.grow(m.p(2.0)), m.f(8.0), m.f(3.0), with_alpha(p.accent, 120));
    }
    let size = m.f(12.5);
    let tx = r.x + left_pad;
    let room = r.w - left_pad - right_pad;
    if f.text.is_empty() {
        ui::label(s, tx, r, size, Face::Regular, placeholder, p.faint);
        if focus {
            s.fill(Rect::new(tx, r.y + m.p(4.0), m.p(1.5).max(1), r.h - m.p(8.0)), p.accent);
        }
        return;
    }
    let text: String = f.text.iter().collect();
    let caret_w = font::measure(Face::Regular, size, &f.text[..f.caret].iter().collect::<String>());
    let shift = (caret_w - room + m.p(4.0)).max(0);
    let (a, b) = f.range();
    if focus && a != b {
        let xa = tx - shift + font::measure(Face::Regular, size, &f.text[..a].iter().collect::<String>());
        let xb = tx - shift + font::measure(Face::Regular, size, &f.text[..b].iter().collect::<String>());
        s.fill(Rect::new(xa.max(tx), r.y + m.p(4.0), (xb.min(tx + room) - xa.max(tx)).max(0), r.h - m.p(8.0)), p.sel);
    }
    let mut sub = Surface::new(room.max(1), r.h, 0);
    let clip_rect = Rect::new(tx, r.y, room.max(1), r.h);
    for y in 0..r.h {
        let sy = r.y + y;
        if sy < 0 || sy >= s.h {
            continue;
        }
        for x in 0..room.max(1) {
            let sx = tx + x;
            if sx >= 0 && sx < s.w {
                sub.px[(y * sub.w + x) as usize] = s.px[(sy * s.w + sx) as usize];
            }
        }
    }
    let base = ui::text_y(Rect::new(0, 0, room, r.h), size, Face::Regular);
    let sb = sub.bounds();
    font::draw(&mut sub, -(shift as f32), base, Face::Regular, size, &text, p.text, sb);
    s.copy_from(&sub, clip_rect.x, clip_rect.y, clip_rect);
    if focus && a == b {
        s.fill(Rect::new(tx - shift + caret_w, r.y + m.p(4.0), m.p(1.5).max(1), r.h - m.p(8.0)), p.accent);
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_find(s: &mut Surface, m: &M, p: &Pal, tab: &Tab, r: Rect, focus: Focus, focused: bool, press: Option<Hit>, hits: &mut Vec<(Rect, Hit)>) {
    let Some(f) = &tab.find else { return };
    s.fill(r, p.bar);
    s.fill(Rect::new(r.x, r.bottom() - 1, r.w, 1), p.hair);
    let l = find_layout(m, r);
    let count = if f.query.text.is_empty() {
        String::new()
    } else if f.matches.is_empty() {
        String::from("Not found")
    } else {
        match tab.current_match() {
            Some(k) => format!("{} of {}", k + 1, f.matches.len()),
            None => format!("{} found", f.matches.len()),
        }
    };
    let cw = if count.is_empty() { 0 } else { font::measure(Face::Regular, m.f(11.0), &count) + m.p(8.0) };
    let clear_w = if f.query.text.is_empty() { 0 } else { m.p(20.0) };
    field(s, m, p, l.field, &f.query, "Search", focus == Focus::Find && focused, m.p(30.0), cw + clear_w + m.p(6.0));
    ui::magnifier(s, m, (l.field.x + m.p(12.0)) as f32, (l.field.y + l.field.h / 2) as f32, p.dim, p.field);
    ui::down(s, m, (l.field.x + m.p(22.0)) as f32, (l.field.y + l.field.h / 2) as f32 + m.f(1.0), p.dim);
    hits.push((l.field, Hit::FindField));
    hits.push((l.opts, Hit::Pop(PopKind::FindOpts)));
    if !count.is_empty() {
        let x = l.field.right() - clear_w - cw;
        ui::label(s, x, l.field, m.f(11.0), Face::Regular, &count, p.dim);
    }
    if clear_w > 0 {
        let (cx, cy) = ((l.clear.x + l.clear.w / 2) as f32, (l.clear.y + l.clear.h / 2) as f32);
        s.circle(cx, cy, m.f(6.5), p.faint);
        ui::close_x(s, m, cx, cy, p.field);
        hits.push((l.clear, Hit::FindClear));
    }
    let seg = Rect::new(l.prev.x, l.prev.y, l.next.right() - l.prev.x, l.prev.h);
    ui::control(s, m, seg, p, p.control);
    for (rr, hit, dir) in [(l.prev, Hit::FindPrev, 0), (l.next, Hit::FindNext, 1)] {
        if press == Some(hit) {
            s.rounded(Rect::new(rr.x + 1, rr.y + 1, rr.w - 2, rr.h - 2), m.f(4.0), p.pressed);
        }
        bramble_draw::ui::chevron(s, m, (rr.x + rr.w / 2) as f32, (rr.y + rr.h / 2) as f32, m.f(9.0), dir, if f.matches.is_empty() { p.faint } else { p.text });
        hits.push((rr, hit));
    }
    s.blend_fill(Rect::new(l.next.x, seg.y + m.p(5.0), 1, seg.h - m.p(10.0)), p.separator);
    ui::button(s, m, l.done, p, "Done", false, press == Some(Hit::FindDone));
    hits.push((l.done, Hit::FindDone));
    ui::checkbox(s, m, l.toggle, p, f.replace);
    ui::label(s, l.toggle.x + m.p(20.0), l.toggle, m.f(13.0), Face::Regular, "Replace", p.text);
    hits.push((l.toggle, Hit::ReplaceToggle));
    if f.replace {
        field(s, m, p, l.with, &f.with, "Replace", focus == Focus::Replace && focused, m.p(8.0), m.p(6.0));
        hits.push((l.with, Hit::ReplaceField));
        ui::button(s, m, l.one, p, "Replace", false, press == Some(Hit::ReplaceOne));
        ui::button(s, m, l.all, p, "All", false, press == Some(Hit::ReplaceAll));
        hits.push((l.one, Hit::ReplaceOne));
        hits.push((l.all, Hit::ReplaceAll));
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_tabbar(s: &mut Surface, m: &M, p: &Pal, tabs: &[Tab], active: usize, r: Rect, hover: Option<Hit>, hits: &mut Vec<(Rect, Hit)>) {
    s.fill(r, p.tab_off);
    s.fill(Rect::new(r.x, r.y, r.w, 1), p.hair);
    s.fill(Rect::new(r.x, r.bottom() - 1, r.w, 1), p.hair);
    let (rects, plus) = tab_rects(m, r, tabs.len());
    for (k, rr) in rects.iter().enumerate() {
        let on = k == active;
        if on {
            s.fill(Rect::new(rr.x, rr.y + 1, rr.w, rr.h - 1), p.bar);
        } else if hover == Some(Hit::Tab(k)) || hover == Some(Hit::TabClose(k)) {
            s.fill(Rect::new(rr.x, rr.y + 1, rr.w, rr.h - 2), mix(p.tab_off, p.bar, 110));
        }
        if k > 0 {
            s.fill(Rect::new(rr.x, rr.y + 1, 1, rr.h - 2), p.tab_sep);
        }
        let t = &tabs[k];
        let title = ui::fit(Face::Regular, m.f(12.0), &t.title, rr.w - m.p(56.0));
        ui::centered(s, *rr, m.f(12.0), Face::Regular, &title, if on { p.text } else { p.dim });
        let close = Rect::new(rr.x + m.p(6.0), rr.y + (rr.h - m.p(18.0)) / 2, m.p(18.0), m.p(18.0));
        let (cx, cy) = ((close.x + close.w / 2) as f32, (close.y + close.h / 2) as f32);
        let hovering = hover == Some(Hit::Tab(k)) || hover == Some(Hit::TabClose(k));
        if hover == Some(Hit::TabClose(k)) {
            s.rounded(close, m.f(4.0), with_alpha(if p.dark { rgb(255, 255, 255) } else { rgb(0, 0, 0) }, 24));
        }
        if hovering {
            ui::close_x(s, m, cx, cy, p.dim);
        } else if t.edited() {
            s.circle(cx, cy, m.f(3.5), p.dim);
        }
        hits.push((close, Hit::TabClose(k)));
        hits.push((*rr, Hit::Tab(k)));
    }
    let (cx, cy) = ((plus.x + plus.w / 2) as f32, (plus.y + plus.h / 2) as f32);
    s.fill(Rect::new(plus.x, plus.y + 1, 1, plus.h - 2), p.tab_sep);
    let k = m.f(5.0);
    s.line(cx - k, cy, cx + k, cy, m.f(1.3), p.dim);
    s.line(cx, cy - k, cx, cy + k, m.f(1.3), p.dim);
    hits.push((plus, Hit::TabNew));
}

pub fn sheet_rect(m: &M, sheet: &Sheet, g: &Geo, w: i32) -> Rect {
    let (sw, sh) = match &sheet.kind {
        SheetKind::Save { .. } => (440.0, 178.0),
        SheetKind::Open => (480.0, 330.0),
        SheetKind::Close => (440.0, 126.0),
        _ => (420.0, 126.0),
    };
    let sw = m.p(sw).min(w - m.p(16.0));
    let top = g.tabbar.map_or(0, |r| r.bottom()) + m.p(6.0);
    Rect::new((w - sw) / 2, top, sw, m.p(sh))
}

pub struct SheetLayout {
    pub buttons: Vec<(Rect, &'static str, bool)>,
    pub name: Rect,
    pub folder: Rect,
    pub list: Rect,
}

pub fn sheet_layout(m: &M, sheet: &Sheet, r: Rect) -> SheetLayout {
    let bh = m.p(24.0);
    let by = r.bottom() - m.p(16.0) - bh;
    let labels: Vec<(&'static str, bool)> = match &sheet.kind {
        SheetKind::Save { .. } => vec![("Cancel", false), ("Save", true)],
        SheetKind::Plain => vec![("Cancel", false), ("OK", true)],
        SheetKind::Close => vec![("Don\u{2019}t Save", false), ("Cancel", false), ("Save", true)],
        SheetKind::Replace { .. } => vec![("Cancel", false), ("Replace", true)],
        SheetKind::Revert => vec![("Cancel", false), ("Revert", true)],
        SheetKind::Open => vec![("Cancel", false), ("Open", true)],
        SheetKind::Note(..) => vec![("OK", true)],
    };
    let mut buttons = Vec::new();
    let mut x = r.right() - m.p(16.0);
    let n = labels.len();
    for (k, (label, primary)) in labels.iter().enumerate().rev() {
        let w = (font::measure(Face::Regular, m.f(13.0), label) + m.p(28.0)).max(m.p(76.0));
        let bx = if n == 3 && k == 0 { r.x + m.p(16.0) } else { x - w };
        buttons.push((Rect::new(bx, by, w, bh), *label, *primary));
        if !(n == 3 && k == 0) {
            x -= w + m.p(10.0);
        }
    }
    buttons.reverse();
    let lx = r.x + m.p(110.0);
    SheetLayout {
        buttons,
        name: Rect::new(lx, r.y + m.p(18.0), r.right() - lx - m.p(24.0), m.p(22.0)),
        folder: Rect::new(lx, r.y + m.p(52.0), m.p(200.0).min(r.right() - lx - m.p(24.0)), m.p(22.0)),
        list: Rect::new(r.x + m.p(16.0), r.y + m.p(52.0), r.w - m.p(32.0), by - m.p(12.0) - (r.y + m.p(52.0))),
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_sheet(s: &mut Surface, m: &M, p: &Pal, sheet: &Sheet, tab: &Tab, g: &Geo, press: Option<Hit>, hits: &mut Vec<(Rect, Hit)>) {
    let r = sheet_rect(m, sheet, g, s.w);
    ui::panel(s, m, r, p, p.sheet, m.f(10.0));
    hits.push((Rect::new(0, 0, s.w, s.h), Hit::Blocker));
    let l = sheet_layout(m, sheet, r);
    let size = m.f(13.0);
    match &sheet.kind {
        SheetKind::Save { .. } => {
            let row = |y: i32| Rect::new(r.x, y, m.p(100.0), m.p(22.0));
            let right = |s: &mut Surface, rr: Rect, t: &str| {
                let w = font::measure(Face::Regular, size, t);
                ui::label(s, rr.right() - w, rr, size, Face::Regular, t, p.text);
            };
            right(s, row(l.name.y), "Save As:");
            field(s, m, p, l.name, &sheet.name, "Untitled", true, m.p(7.0), m.p(6.0));
            hits.push((l.name, Hit::SheetName));
            right(s, row(l.folder.y), "Where:");
            let folder = sheet.folders.get(sheet.folder).map_or("Documents", |f| f.0.as_str());
            ui::popup_button(s, m, l.folder, p, folder, false, true);
            hits.push((l.folder, Hit::Pop(PopKind::Folder)));
            s.fill(Rect::new(r.x + m.p(16.0), r.y + m.p(88.0), r.w - m.p(32.0), 1), p.hair);
            let fy = Rect::new(r.x, r.y + m.p(98.0), m.p(100.0), m.p(22.0));
            right(s, fy, "File Format:");
            let fmt = if tab.doc.rich { "Rich Text Document (.rtf)" } else { "Plain Text, Unicode (UTF-8)" };
            ui::label(s, l.name.x, fy, size, Face::Regular, fmt, p.dim);
        }
        SheetKind::Open => {
            ui::label(s, r.x + m.p(16.0), Rect::new(r.x, r.y + m.p(14.0), r.w, m.p(22.0)), size, Face::Bold, "Open", p.text);
            let folder = sheet.folders.get(sheet.folder).map_or("Documents", |f| f.0.as_str());
            let fr = Rect::new(r.right() - m.p(16.0) - m.p(180.0), r.y + m.p(14.0), m.p(180.0), m.p(22.0));
            ui::popup_button(s, m, fr, p, folder, false, true);
            hits.push((fr, Hit::Pop(PopKind::Folder)));
            let lr = l.list;
            s.fill(lr, p.page);
            s.rounded_border(lr, m.f(1.0), 1.0, p.field_border);
            let row = m.p(22.0);
            let visible = (lr.h / row).max(1) as usize;
            for (k, (name, dir)) in sheet.files.iter().enumerate().skip(sheet.top as usize).take(visible) {
                let y = lr.y + (k as i32 - sheet.top) * row;
                let rr = Rect::new(lr.x + 1, y, lr.w - 2, row);
                let picked = sheet.pick == Some(k);
                if picked {
                    s.fill(rr, p.accent);
                } else if k % 2 == 1 {
                    s.fill(rr, if p.dark { rgb(36, 36, 38) } else { rgb(244, 245, 247) });
                }
                let color = if picked { rgb(255, 255, 255) } else if *dir { p.text } else { p.text };
                let label = if *dir { format!("{name}  \u{25b8}") } else { name.clone() };
                ui::label(s, rr.x + m.p(10.0), rr, m.f(12.5), Face::Regular, &label, color);
                hits.push((rr, Hit::File(k)));
            }
            if sheet.files.is_empty() {
                ui::centered(s, lr, size, Face::Regular, "No documents", p.dim);
            }
        }
        kind => {
            crate::ui::doc_icon(s, m, r.x + m.p(20.0), r.y + m.p(18.0), m.p(52.0), p);
            let (title, msg) = match kind {
                SheetKind::Plain => (String::from("Convert this document to plain text?"), String::from("Making a rich text document plain will lose all text styles (such as fonts and colours) and lists.")),
                SheetKind::Close => (format!("Do you want to save the changes made to the document \u{201c}{}\u{201d}?", tab.title), String::from("Your changes will be lost if you don\u{2019}t save them.")),
                SheetKind::Replace { target, .. } => (
                    format!("\u{201c}{}\u{201d} already exists. Do you want to replace it?", target.file_name().map_or(String::new(), |n| n.to_string_lossy().into_owned())),
                    String::from("A file with the same name already exists. Replacing it will overwrite its current contents."),
                ),
                SheetKind::Revert => (format!("Revert to the saved version of \u{201c}{}\u{201d}?", tab.title), String::from("Your current changes will be lost.")),
                SheetKind::Note(t, mm) => (t.clone(), mm.clone()),
                _ => (String::new(), String::new()),
            };
            let tx = r.x + m.p(88.0);
            let tw = r.right() - tx - m.p(20.0);
            let mut y = r.y + m.p(30.0);
            for line in bramble_draw::ui::wrap(&title, Face::Bold, size, tw).iter().take(3) {
                let clip = s.bounds();
                font::draw(s, tx as f32, y, Face::Bold, size, line, p.text, clip);
                y += m.p(17.0);
            }
            y += m.p(3.0);
            for line in bramble_draw::ui::wrap(&msg, Face::Regular, m.f(11.5), tw).iter().take(3) {
                let clip = s.bounds();
                font::draw(s, tx as f32, y, Face::Regular, m.f(11.5), line, p.text, clip);
                y += m.p(15.0);
            }
        }
    }
    for (k, (br, label, primary)) in l.buttons.iter().enumerate() {
        ui::button(s, m, *br, p, label, *primary, press == Some(Hit::Button(k as u8)));
        hits.push((*br, Hit::Button(k as u8)));
    }
}

fn draw_popup(s: &mut Surface, m: &M, p: &Pal, fonts: &mut FontSet, pop: &mut Popup, hits: &mut Vec<(Rect, Hit)>) {
    let r = popup_rect(m, pop, s.w, s.h, fonts);
    pop.rect = r;
    ui::panel(s, m, r, p, p.menu, m.f(7.0));
    s.rounded_border(r, m.f(7.0), 1.0, p.menu_border);
    if pop.grid {
        let cell = m.p(20.0);
        let mut y0 = r.y + m.p(8.0);
        {
            let nr = Rect::new(r.x + m.p(8.0), y0, r.w - m.p(16.0), m.p(22.0));
            let hov = pop.hover == Some(usize::MAX);
            if hov {
                s.rounded(nr, m.f(4.0), p.accent);
            }
            let auto = if pop.kind == PopKind::Back { None } else { Some(if p.dark { 0xFFFFFF } else { 0 }) };
            ui::swatch(s, m, Rect::new(nr.x + m.p(6.0), nr.y + m.p(5.0), m.p(18.0), m.p(12.0)), auto, p);
            let label = if pop.kind == PopKind::Back { "No Colour" } else { "Automatic" };
            ui::label(s, nr.x + m.p(32.0), nr, m.f(12.5), Face::Regular, label, if hov { rgb(255, 255, 255) } else { p.text });
            hits.push((nr, Hit::Item(usize::MAX)));
            y0 += m.p(28.0);
        }
        for (k, it) in pop.items.iter().enumerate() {
            let (col, row) = ((k % GRID_COLS) as i32, (k / GRID_COLS) as i32);
            let rr = Rect::new(r.x + m.p(8.0) + col * cell, y0 + row * cell, cell, cell);
            let c = it.color.unwrap_or(0) | 0xFF00_0000;
            s.fill(rr.grow(-1), c);
            if it.checked || pop.hover == Some(k) {
                s.rounded_border(rr.grow(1), m.f(3.0), m.f(2.0), if pop.hover == Some(k) { p.accent } else { p.text });
            }
            hits.push((rr, Hit::Item(k)));
        }
        return;
    }
    let pad = m.p(5.0);
    let mut y = r.y + pad;
    for (k, it) in pop.items.iter().enumerate() {
        let h = item_h(m, it);
        let rr = Rect::new(r.x + m.p(5.0), y, r.w - m.p(10.0), h);
        y += h;
        if it.sep {
            s.fill(Rect::new(rr.x + m.p(6.0), rr.y + h / 2, rr.w - m.p(12.0), 1), p.menu_sep);
            continue;
        }
        let hov = pop.hover == Some(k) && it.enabled;
        if hov {
            s.rounded(rr, m.f(4.0), p.accent);
        }
        let color = if !it.enabled { p.faint } else if hov { rgb(255, 255, 255) } else { p.text };
        if it.checked {
            ui::check(s, m, (rr.x + m.p(6.0)) as f32, (rr.y + rr.h / 2) as f32, color);
        }
        let x = rr.x + m.p(24.0);
        let size = m.f(13.0);
        match (it.family, it.style) {
            (Some(f), _) => {
                let base = ui::text_y(rr, size, Face::Regular);
                fonts.draw_family(s, f, false, size, x as f32, base, &it.label, color);
            }
            (None, Some(st)) => {
                let mut st = st;
                let px = (st.points() * m.s).clamp(m.f(10.0), m.f(26.0));
                st.color = None;
                let (asc, desc) = fonts.vm(&st, px);
                let base = rr.y + (rr.h + asc - desc) / 2;
                fonts.draw_text(s, &st, px, x as f32, base, &it.label, color);
            }
            _ => {
                ui::label(s, x, rr, size, Face::Regular, &it.label, color);
            }
        }
        if let Some(c) = it.color {
            ui::swatch(s, m, Rect::new(rr.right() - m.p(30.0), rr.y + m.p(5.0), m.p(22.0), rr.h - m.p(10.0)), Some(c), p);
        }
        if it.enabled {
            hits.push((rr, Hit::Item(k)));
        }
    }
}

pub fn spacing_items(ps: &crate::model::ParaStyle) -> Vec<Item> {
    let mut items: Vec<Item> = SPACINGS.iter().map(|(v, l)| Item::text(l).checked(ps.line == *v)).collect();
    items.push(Item::sep());
    items.push(Item::text("Space Before Paragraph").checked(ps.before > 0));
    items.push(Item::text("Space After Paragraph").checked(ps.after > 0));
    items
}

pub fn list_items(ps: &crate::model::ParaStyle) -> Vec<Item> {
    List::ALL.iter().map(|l| Item::text(l.label()).checked(ps.list == *l)).collect()
}
