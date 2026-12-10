use bramble_draw::metrics::M;
use bramble_draw::ui::{self, draw_centered};
use bramble_draw::{Face, Rect, Surface, font, mix, rgb, rgba, theme, with_alpha};
use grapher::equation::Form;
use grapher::plot::{self, Frame, nice_step, ticks};
use grapher::pretty::pretty;

use crate::gfx::{self, Ink, draw_math, draw_run, math_width, run_width, shadow, stroke};
use crate::{App, COLOURS, Cache, Drag, Field, Hit, Key2, Layout, PARAM_MAX, PARAM_MIN, Popup, Sheet, colour};

const SIDEBAR: f32 = 280.0;
const TOOLBAR: f32 = 44.0;
const HEADER: f32 = 34.0;
const BOTTOM: f32 = 34.0;
const ROW: f32 = 52.0;
const RANGE: f32 = 32.0;
const PARAM_ROW: f32 = 34.0;
const EQ_SIZE: f32 = 14.0;

struct Plotted {
    bg: u32,
    minor: u32,
    major: u32,
    axis: u32,
    label: u32,
}

fn palette() -> Plotted {
    if theme::dark() {
        Plotted { bg: rgb(28, 28, 30), minor: rgb(37, 37, 40), major: rgb(52, 52, 56), axis: rgb(142, 142, 148), label: rgb(150, 150, 156) }
    } else {
        Plotted { bg: rgb(255, 255, 255), minor: rgb(242, 242, 245), major: rgb(224, 224, 229), axis: rgb(118, 118, 124), label: rgb(122, 122, 128) }
    }
}

fn error_red() -> u32 {
    if theme::dark() { rgb(255, 105, 97) } else { rgb(215, 40, 30) }
}

fn baseline(m: &M, face: Face, size: f32, r: Rect) -> i32 {
    let (asc, desc) = font::metrics(face, size);
    let _ = m;
    r.y + (r.h + asc - desc) / 2
}

pub fn layout(app: &mut App, w: i32, h: i32, m: &M) {
    let sw = m.p(SIDEBAR).min(w * 2 / 5).max(m.p(180.0));
    let tb = m.p(TOOLBAR);
    let used = app.used_params();
    let params_h = if used.is_empty() { 0 } else { m.p(HEADER) + used.len() as i32 * m.p(PARAM_ROW) + m.p(6.0) };
    let bottom = m.p(BOTTOM);
    let list_top = m.p(HEADER);
    let list = Rect::new(0, list_top, sw, (h - list_top - params_h - bottom).max(0));
    let params = Rect::new(0, list.bottom(), sw, params_h);
    let plot = Rect::new(sw + 1, tb + 1, (w - sw - 1).max(1), (h - tb - 1).max(1));
    let old = app.layout.plot;
    app.layout = Layout { w, h, toolbar: Rect::new(sw + 1, 0, w - sw - 1, tb), sidebar: Rect::new(0, 0, sw, h), plot, list, params };
    if !app.view_ready {
        app.view_ready = true;
        match app.pending.take() {
            Some((x, y)) => app.view = plot::View::from_ranges(x.0, x.1, y.0, y.1, plot.w as f64, plot.h as f64),
            None => app.view = plot::View::new(0.0, 0.0, 20.0 / plot.w.max(1) as f64),
        }
    } else if old.w > 0 && old != plot {
        app.snap = None;
    }
}

pub fn all(app: &mut App, s: &mut Surface, m: &M) {
    app.m = *m;
    layout(app, s.w, s.h, m);
    app.hits.clear();
    let t = theme::get();
    s.fill(s.bounds(), t.window);
    sidebar(app, s, m);
    toolbar(app, s, m);
    ensure(app, m);
    plot_area(app, s, m);
    if let Some(p) = app.popup {
        popup(app, s, m, p);
    }
    if app.sheet.is_some() {
        sheet(app, s, m);
    }
    log(app);
}

pub fn plot_only(app: &mut App, s: &mut Surface, m: &M) {
    ensure(app, m);
    plot_area(app, s, m);
}

fn log(app: &mut App) {
    let centre = |r: &Rect| format!("{},{}", r.x + r.w / 2, r.y + r.h / 2);
    let mut parts = vec![format!("plot={},{},{},{}", app.layout.plot.x, app.layout.plot.y, app.layout.plot.w, app.layout.plot.h)];
    for (r, h) in &app.hits {
        let name = match h {
            Hit::Add => "add".to_string(),
            Hit::Remove => "remove".to_string(),
            Hit::Fit => "fit".to_string(),
            Hit::Copy => "copy".to_string(),
            Hit::Export => "export".to_string(),
            Hit::Row(i) => format!("row{i}"),
            Hit::Check(i) => format!("check{i}"),
            Hit::Well(i) => format!("well{i}"),
            Hit::Field(Field::Eq(i)) => format!("eq{i}"),
            Hit::Field(Field::From(i)) => format!("from{i}"),
            Hit::Field(Field::To(i)) => format!("to{i}"),
            Hit::Field(Field::Name) => "name".to_string(),
            Hit::Slider(k) => {
                let tr = track_of(&app.m, *r);
                parts.push(format!("slider{}={},{},{}", ["a", "b", "c"][*k], tr.x, tr.right(), tr.y + tr.h / 2));
                continue;
            }
            Hit::AddForm(f) => format!("form{}", Form::ALL.iter().position(|x| x == f).unwrap_or(0)),
            Hit::Swatch(c) => format!("swatch{c}"),
            Hit::SheetOk => "ok".to_string(),
            Hit::SheetCancel => "cancel".to_string(),
            Hit::SheetFile(i) => format!("file{i}"),
            _ => continue,
        };
        parts.push(format!("{name}={}", centre(r)));
    }
    let line = parts.join(" ");
    if line != app.logged {
        println!("grapher: ui {line}");
        app.logged = line;
    }
}

pub fn track_of(m: &M, r: Rect) -> Rect {
    let x0 = r.x + m.p(40.0);
    let x1 = r.right() - m.p(64.0);
    Rect::new(x0, r.y + r.h / 2 - m.p(2.0), (x1 - x0).max(m.p(30.0)), m.p(4.0).max(2))
}

fn icon_button(s: &mut Surface, m: &M, r: Rect, pressed: bool) {
    let t = theme::get();
    s.rounded(r, m.f(5.0), if pressed { t.control } else { t.button });
    s.rounded_border(r, m.f(5.0), 1.0, t.button_border);
}

fn plus(s: &mut Surface, cx: f64, cy: f64, k: f64, lw: f64, color: u32, vertical: bool) {
    let clip = s.bounds();
    stroke(s, &[(cx - k, cy), (cx + k, cy)], lw, color, clip);
    if vertical {
        stroke(s, &[(cx, cy - k), (cx, cy + k)], lw, color, clip);
    }
}

fn sidebar(app: &mut App, s: &mut Surface, m: &M) {
    let t = theme::get();
    let l = app.layout;
    let sb = l.sidebar;
    s.fill(sb, t.sidebar);
    s.fill(Rect::new(sb.right(), 0, 1, sb.h), t.divider);
    let clip = s.bounds();
    font::draw(s, m.f(16.0), m.p(23.0), Face::Bold, m.small, "Equations", t.dim, clip);
    rows(app, s, m);
    if app.scroll > 0 {
        let list = app.layout.list;
        s.fill(Rect::new(0, list.y - 1, sb.w, 1), if t.dark { rgb(56, 56, 60) } else { rgb(218, 218, 222) });
    }
    params(app, s, m);
    let by = l.h - m.p(BOTTOM);
    s.fill(Rect::new(0, by, sb.w, 1), if t.dark { rgb(56, 56, 60) } else { rgb(218, 218, 222) });
    let bh = m.p(22.0);
    let add = Rect::new(m.p(10.0), by + (m.p(BOTTOM) - bh) / 2, m.p(40.0), bh);
    let rem = Rect::new(add.right() + m.p(6.0), add.y, m.p(28.0), bh);
    icon_button(s, m, add, app.popup == Some(Popup::Add));
    icon_button(s, m, rem, false);
    let lw = m.f(1.5) as f64;
    plus(s, (add.x + m.p(13.0)) as f64, (add.y + add.h / 2) as f64, m.f(4.5) as f64, lw, t.text, true);
    ui::chevron(s, m, (add.x + m.p(29.0)) as f32, (add.y + add.h / 2) as f32 + m.f(0.5), m.f(7.0), 2, t.dim);
    let enabled = app.selected.is_some();
    plus(s, (rem.x + rem.w / 2) as f64, (rem.y + rem.h / 2) as f64, m.f(4.5) as f64, lw, if enabled { t.text } else { t.faint }, false);
    app.hits.push((add, Hit::Add));
    app.hits.push((rem, Hit::Remove));
    let n = app.entries.len();
    let shown = app.entries.iter().filter(|e| e.shown).count();
    let note = match n {
        0 => String::new(),
        1 => String::from("1 equation"),
        _ if shown == n => format!("{n} equations"),
        _ => format!("{n} equations, {shown} shown"),
    };
    let nw = font::measure(Face::Regular, m.small, &note);
    font::draw(s, (sb.w - m.p(12.0) - nw) as f32, baseline(m, Face::Regular, m.small, Rect::new(0, by, sb.w, m.p(BOTTOM))), Face::Regular, m.small, &note, t.dim, clip);
}

fn row_height(app: &App, m: &M, i: usize) -> i32 {
    let e = &app.entries[i];
    let expanded = app.selected == Some(i) && e.form().is_some_and(|f| f.ranged());
    m.p(ROW) + if expanded { m.p(RANGE) } else { 0 }
}

fn rows(app: &mut App, s: &mut Surface, m: &M) {
    let t = theme::get();
    let list = app.layout.list;
    let total: i32 = (0..app.entries.len()).map(|i| row_height(app, m, i) + m.p(2.0)).sum();
    let max_scroll = (total - list.h + m.p(8.0)).max(0);
    app.scroll = app.scroll.clamp(0, max_scroll);
    app.hits.push((list, Hit::List));
    if app.entries.is_empty() {
        let clip = list;
        let y = list.y + m.p(30.0);
        draw_centered(s, list.w / 2, y, Face::Regular, m.font, "No equations", t.dim, clip);
        draw_centered(s, list.w / 2, y + m.p(20.0), Face::Regular, m.small, "Click + or start typing to add one", t.faint, clip);
        return;
    }
    let mut y = list.y + m.p(2.0) - app.scroll;
    let accent = theme::accent();
    for i in 0..app.entries.len() {
        let rh = row_height(app, m, i);
        let r = Rect::new(m.p(8.0), y, list.w - m.p(16.0), rh);
        y += rh + m.p(2.0);
        if r.bottom() < list.y || r.y > list.bottom() {
            continue;
        }
        let clip = list;
        let e = &app.entries[i];
        let selected = app.selected == Some(i);
        if selected {
            let c = if t.dark { with_alpha(accent, 82) } else { with_alpha(accent, 40) };
            s.rounded_in(r, m.f(7.0), c, clip);
        }
        app.hits.push((r.intersect(&clip), Hit::Row(i)));
        let col = colour(e.colour);
        let error = e.error();
        let cb = Rect::new(r.x + m.p(9.0), r.y + m.p(11.0), m.p(16.0), m.p(16.0));
        if e.shown {
            let c = if error.is_some() { mix(col, t.sidebar, 150) } else { col };
            s.rounded_in(cb, m.f(4.5), c, clip);
            gfx::check(s, (cb.x as f64) + cb.w as f64 / 2.0, (cb.y as f64) + cb.h as f64 / 2.0, m.f(11.0) as f64, rgb(255, 255, 255), clip);
        } else {
            s.rounded_in(cb, m.f(4.5), t.field, clip);
            s.rounded_border_in(cb, m.f(4.5), m.f(1.5).max(1.0), with_alpha(col, 200), clip);
        }
        app.hits.push((cb.grow(m.p(4.0)).intersect(&clip), Hit::Check(i)));
        let tx = r.x + m.p(33.0);
        let well_w = if selected { m.p(30.0) } else { m.p(6.0) };
        let field = Rect::new(tx - m.p(6.0), r.y + m.p(6.0), r.right() - well_w - (tx - m.p(6.0)), m.p(25.0));
        let size = m.f(EQ_SIZE);
        let editing = app.edit.as_ref().filter(|ed| ed.field == Field::Eq(i)).map(|ed| ed.caret);
        if let Some(caret) = editing {
            text_field(s, m, field, &e.text, Some(caret), placeholder(e), size, clip);
        } else {
            let area = Rect::new(tx, r.y, field.right() - tx, r.h).intersect(&clip);
            let base = baseline(m, Face::Regular, size, field);
            let ink = if e.shown { t.text } else { t.dim };
            if e.text.trim().is_empty() {
                draw_run(s, tx as f32, base, Face::Regular, size, placeholder(e), t.faint, area);
            } else {
                let p = pretty(&e.text);
                let w = math_width(Face::Regular, size, &p);
                draw_math(s, tx as f32, base, Face::Regular, size, &p, ink, area);
                if w > area.w as f32 {
                    let fade = m.p(18.0);
                    let bgc = if selected { mix(t.sidebar, accent, if t.dark { 82 } else { 40 }) } else { t.sidebar };
                    for k in 0..fade {
                        let a = (k * 255 / fade) as u32;
                        s.blend_fill(Rect::new(area.right() - fade + k, field.y, 1, field.h).intersect(&clip), with_alpha(bgc, a));
                    }
                }
            }
        }
        app.hits.push((field.intersect(&clip), Hit::Field(Field::Eq(i))));
        let sub_base = r.y + m.p(44.0);
        let small = m.small;
        match &error {
            Some(msg) if !(editing.is_some() && e.text.trim().len() <= 4) => {
                let cx = tx as f32 + m.f(5.5);
                let cy = sub_base as f32 - m.f(4.0);
                s.circle_in(cx, cy, m.f(5.5), error_red(), clip);
                s.fill(Rect::new(cx as i32 - m.p(0.6), cy as i32 - m.p(3.2), m.p(1.4).max(1), m.p(4.0)).intersect(&clip), rgb(255, 255, 255));
                s.fill(Rect::new(cx as i32 - m.p(0.6), cy as i32 + m.p(1.6), m.p(1.4).max(1), m.p(1.4).max(1)).intersect(&clip), rgb(255, 255, 255));
                let text = ui::ellipsize(Face::Regular, small, msg, r.right() - tx - m.p(24.0));
                draw_run(s, tx as f32 + m.f(15.0), sub_base, Face::Regular, small, &text, error_red(), clip);
            }
            _ => {
                let form = e.form();
                let mut label = form.map_or("", |f| f.label()).to_string();
                if let (Some(f), false) = (form, selected)
                    && f.ranged()
                {
                    label = format!("{label} · {} from {} to {}", f.range_var(), e.from.trim(), e.to.trim());
                }
                let p = pretty(&label);
                draw_math(s, tx as f32, sub_base, Face::Regular, small, &p, t.dim, Rect::new(tx, r.y, r.right() - tx - m.p(6.0), r.h).intersect(&clip));
            }
        }
        if selected {
            let wc = (r.right() - m.p(17.0), r.y + m.p(18.0));
            s.circle_in(wc.0 as f32, wc.1 as f32, m.f(8.0), if t.dark { rgb(90, 90, 96) } else { rgb(255, 255, 255) }, clip);
            s.circle_in(wc.0 as f32, wc.1 as f32, m.f(6.5), col, clip);
            let well = Rect::new(wc.0 - m.p(11.0), wc.1 - m.p(11.0), m.p(22.0), m.p(22.0));
            app.hits.push((well.intersect(&clip), Hit::Well(i)));
            if let Some(f) = e.form().filter(|f| f.ranged()) {
                let ry = r.y + m.p(ROW) - m.p(4.0);
                let fh = m.p(22.0);
                let var = f.range_var();
                let fs = m.f(12.0);
                let lbase = baseline(m, Face::Regular, small, Rect::new(0, ry, 0, fh));
                let mut x = tx as f32;
                x = draw_run(s, x, lbase, Face::Regular, small, var, t.dim, clip);
                x = draw_run(s, x + m.f(6.0), lbase, Face::Regular, small, "from", t.dim, clip);
                let fw = m.p(62.0);
                let fa = Rect::new(x as i32 + m.p(6.0), ry, fw, fh);
                let ea = app.edit.as_ref().filter(|ed| ed.field == Field::From(i)).map(|ed| ed.caret);
                range_field(s, m, fa, &e.from, ea, fs, clip);
                app.hits.push((fa.intersect(&clip), Hit::Field(Field::From(i))));
                let x2 = draw_run(s, (fa.right() + m.p(6.0)) as f32, lbase, Face::Regular, small, "to", t.dim, clip);
                let fb = Rect::new(x2 as i32 + m.p(6.0), ry, fw, fh);
                let eb = app.edit.as_ref().filter(|ed| ed.field == Field::To(i)).map(|ed| ed.caret);
                range_field(s, m, fb, &e.to, eb, fs, clip);
                app.hits.push((fb.intersect(&clip), Hit::Field(Field::To(i))));
            }
        }
    }
    if max_scroll > 0 {
        let track = list.h - m.p(8.0);
        let bar = (track as i64 * list.h as i64 / (total + m.p(8.0)) as i64) as i32;
        let pos = (track - bar) as i64 * app.scroll as i64 / max_scroll.max(1) as i64;
        let br = Rect::new(list.right() - m.p(7.0), list.y + m.p(4.0) + pos as i32, m.p(4.0), bar.max(m.p(20.0)));
        s.rounded(br, m.f(2.0), if t.dark { rgba(255, 255, 255, 70) } else { rgba(0, 0, 0, 70) });
    }
}

fn placeholder(e: &crate::Entry) -> &'static str {
    let _ = e;
    "y = f(x), r = f(θ), (x(t), y(t)) …"
}

fn range_field(s: &mut Surface, m: &M, r: Rect, text: &str, caret: Option<usize>, size: f32, clip: Rect) {
    if caret.is_some() {
        text_field(s, m, r, text, caret, "", size, clip);
        return;
    }
    let t = theme::get();
    s.rounded_in(r, m.f(5.0), t.field, clip);
    s.rounded_border_in(r, m.f(5.0), 1.0, t.button_border, clip);
    let inner = Rect::new(r.x + m.p(6.0), r.y, r.w - m.p(12.0), r.h).intersect(&clip);
    let p = pretty(text);
    draw_math(s, inner.x as f32, baseline(m, Face::Regular, size, r), Face::Regular, size, &p, t.text, inner);
}

fn scroll_for(text: &str, caret: usize, inner_w: i32, size: f32) -> f32 {
    let prefix: String = text.chars().take(caret).collect();
    let cx = run_width(Face::Regular, size, &prefix);
    (cx - (inner_w as f32 - 3.0)).max(0.0)
}

#[allow(clippy::too_many_arguments)]
fn text_field(s: &mut Surface, m: &M, r: Rect, text: &str, caret: Option<usize>, hint: &str, size: f32, clip: Rect) {
    let t = theme::get();
    if caret.is_some() {
        s.rounded_border_in(r.grow(m.p(3.0)), m.f(8.0), m.f(3.0), with_alpha(theme::accent(), 120), clip);
    }
    s.rounded_in(r, m.f(5.0), t.field, clip);
    s.rounded_border_in(r, m.f(5.0), 1.0, if caret.is_some() { with_alpha(theme::accent(), 200) } else { t.button_border }, clip);
    let pad = m.p(6.0);
    let inner = Rect::new(r.x + pad, r.y, r.w - 2 * pad, r.h).intersect(&clip);
    let base = baseline(m, Face::Regular, size, r);
    let c = caret.unwrap_or(0).min(text.chars().count());
    let scroll = scroll_for(text, c, inner.w, size);
    if text.is_empty() && !hint.is_empty() {
        draw_run(s, inner.x as f32, base, Face::Regular, size, hint, t.faint, inner);
    }
    draw_run(s, inner.x as f32 - scroll, base, Face::Regular, size, text, t.text, inner);
    if caret.is_some() {
        let prefix: String = text.chars().take(c).collect();
        let x = inner.x as f32 + run_width(Face::Regular, size, &prefix) - scroll;
        let (asc, desc) = font::metrics(Face::Regular, size);
        let cw = m.p(1.6).max(1);
        s.fill(Rect::new(x.round() as i32, base - asc, cw, asc + desc).intersect(&clip.grow(1)), theme::accent());
    }
}

pub fn caret_at(app: &App, f: Field, x: i32) -> Option<usize> {
    let (r, _) = app.hits.iter().rev().find(|(_, h)| *h == Hit::Field(f))?;
    let m = app.m;
    let size = match f {
        Field::Eq(_) => m.f(EQ_SIZE),
        Field::Name => m.font,
        _ => m.f(12.0),
    };
    let text = app.field_text(f);
    let pad = m.p(6.0);
    let inner_w = r.w - 2 * pad;
    let caret = app.edit.as_ref().filter(|e| e.field == f).map(|e| e.caret);
    let scroll = caret.map_or(0.0, |c| scroll_for(&text, c, inner_w, size));
    let rel = (x - r.x - pad) as f32 + scroll;
    let n = text.chars().count();
    let mut best = (f32::MAX, n);
    for i in 0..=n {
        let prefix: String = text.chars().take(i).collect();
        let d = (run_width(Face::Regular, size, &prefix) - rel).abs();
        if d < best.0 {
            best = (d, i);
        }
    }
    Some(best.1)
}

fn params(app: &mut App, s: &mut Surface, m: &M) {
    let area = app.layout.params;
    if area.h <= 0 {
        return;
    }
    let t = theme::get();
    let clip = s.bounds();
    s.fill(Rect::new(m.p(12.0), area.y, area.w - m.p(24.0), 1), if t.dark { rgb(56, 56, 60) } else { rgb(218, 218, 222) });
    font::draw(s, m.f(16.0), area.y + m.p(23.0), Face::Bold, m.small, "Parameters", t.dim, clip);
    let mut y = area.y + m.p(HEADER);
    for k in app.used_params() {
        let r = Rect::new(m.p(8.0), y, area.w - m.p(16.0), m.p(PARAM_ROW));
        y += r.h;
        let name = ["a", "b", "c"][k];
        let base = baseline(m, Face::Bold, m.font, r);
        font::draw(s, (r.x + m.p(12.0)) as f32, base, Face::Bold, m.f(14.0), name, t.text, clip);
        let track = track_of(m, r);
        let v = app.params[k];
        let at = |v: f64| track.x as f32 + ((v - PARAM_MIN) / (PARAM_MAX - PARAM_MIN)) as f32 * track.w as f32;
        let rad = track.h as f32 / 2.0;
        s.rounded(track, rad, t.track);
        let (z, kx) = (at(0.0), at(v));
        let fill = Rect::new(z.min(kx) as i32, track.y, ((z - kx).abs() as i32).max(1), track.h);
        s.rounded(fill, rad, theme::accent());
        for tick in [PARAM_MIN, 0.0, PARAM_MAX] {
            let x = at(tick).round() as i32;
            s.fill(Rect::new(x.min(track.right() - 1), track.bottom() + m.p(4.0), 1, m.p(4.0)), t.faint);
        }
        let cy = track.y as f32 + rad;
        s.circle(kx, cy + m.f(0.8), m.f(8.6), rgba(0, 0, 0, 45));
        s.circle(kx, cy, m.f(8.0), if t.dark { rgb(220, 220, 224) } else { rgb(255, 255, 255) });
        let text = format!("{v:.2}").replace('-', "−");
        let tw = font::measure(Face::Regular, m.font, &text);
        font::draw(s, (r.right() - m.p(10.0) - tw) as f32, base, Face::Regular, m.font, &text, t.dim, clip);
        app.hits.push((r, Hit::Slider(k)));
    }
}

fn toolbar(app: &mut App, s: &mut Surface, m: &M) {
    let t = theme::get();
    let tb = app.layout.toolbar;
    s.fill(tb, t.toolbar);
    s.fill(Rect::new(tb.x, tb.bottom(), tb.w, 1), t.divider);
    let clip = s.bounds();
    let title = app.name();
    let base = baseline(m, Face::Bold, m.f(15.0), tb);
    let tx = tb.x + m.p(18.0);
    let after = font::draw(s, tx as f32, base, Face::Bold, m.f(15.0), &title, t.text, clip);
    if app.modified {
        font::draw(s, after + m.f(8.0), base, Face::Regular, m.small, "Edited", t.dim, clip);
    }
    let mut right = tb.right() - m.p(14.0);
    for (label, hit) in [("Export PNG", Hit::Export), ("Copy", Hit::Copy), ("Fit", Hit::Fit)] {
        let r = ui::button_rect(m, right, tb.y, tb.h, label);
        let r = Rect::new(r.x - m.p(4.0), r.y, r.w + m.p(4.0), r.h);
        ui::button(s, m, r, label, false);
        app.hits.push((r, hit));
        right = r.x - m.p(8.0);
    }
}

fn plot_colours(entry_colour: usize) -> u32 {
    colour(entry_colour)
}

fn ensure(app: &mut App, m: &M) {
    let p = app.layout.plot;
    let key = Key2 { generation: app.generation, view: app.view, w: p.w, h: p.h, params: app.params, dark: theme::dark(), grid: app.grid, scale: m.s };
    if app.cache.as_ref().is_some_and(|c| c.key == key) {
        return;
    }
    let mut layer = match app.cache.take() {
        Some(c) if c.layer.w == p.w && c.layer.h == p.h => c.layer,
        _ => Surface::new(p.w, p.h, 0),
    };
    let lines = render_plot(app, &mut layer, m);
    app.cache = Some(Cache { key, layer, lines });
}

fn render_plot(app: &App, s: &mut Surface, m: &M) -> Vec<(usize, Vec<plot::Line>)> {
    let pal = palette();
    let (w, h) = (s.w as f64, s.h as f64);
    let v = app.view;
    s.fill(s.bounds(), pal.bg);
    let (x0, x1) = v.x_range(w);
    let (y0, y1) = v.y_range(h);
    let target = m.f(92.0) as f64;
    let (sx, nx) = nice_step(x1 - x0, w, target);
    let (sy, ny) = nice_step(y1 - y0, h, target * 0.8);
    let colx = |x: f64| -> i32 { (w / 2.0 + (x - v.cx) / v.ux).floor() as i32 };
    let rowy = |y: f64| -> i32 { (h / 2.0 - (y - v.cy) / v.uy).floor() as i32 };
    if app.grid {
        for x in ticks(x0, x1, sx / nx as f64) {
            s.fill(Rect::new(colx(x), 0, 1, s.h), pal.minor);
        }
        for y in ticks(y0, y1, sy / ny as f64) {
            s.fill(Rect::new(0, rowy(y), s.w, 1), pal.minor);
        }
        for x in ticks(x0, x1, sx) {
            s.fill(Rect::new(colx(x), 0, 1, s.h), pal.major);
        }
        for y in ticks(y0, y1, sy) {
            s.fill(Rect::new(0, rowy(y), s.w, 1), pal.major);
        }
    }
    let ax = colx(0.0);
    let ay = rowy(0.0);
    let x_axis = ay >= 0 && ay < s.h;
    let y_axis = ax >= 0 && ax < s.w;
    if x_axis {
        s.fill(Rect::new(0, ay, s.w, 1), pal.axis);
        for x in ticks(x0, x1, sx) {
            s.fill(Rect::new(colx(x), ay - m.p(2.0), 1, m.p(5.0)), pal.axis);
        }
    }
    if y_axis {
        s.fill(Rect::new(ax, 0, 1, s.h), pal.axis);
        for y in ticks(y0, y1, sy) {
            s.fill(Rect::new(ax - m.p(2.0), rowy(y), m.p(5.0), 1), pal.axis);
        }
    }
    let size = m.small;
    let (asc, desc) = font::metrics(Face::Regular, size);
    let clip = s.bounds();
    let halo = |s: &mut Surface, x: f32, base: i32, w: f32| {
        let r = Rect::new(x as i32 - m.p(2.0), base - asc - m.p(1.0), w as i32 + m.p(4.0), asc + desc + m.p(2.0));
        s.rounded(r, m.f(3.0), with_alpha(pal.bg, 225));
    };
    let lx_base = if x_axis { (ay + m.p(5.0) + asc).min(s.h - desc - m.p(3.0)) } else if ay < 0 { asc + m.p(4.0) } else { s.h - desc - m.p(4.0) };
    for x in ticks(x0, x1, sx) {
        if x.abs() < sx * 1e-6 && x_axis && y_axis {
            continue;
        }
        let p = pretty(&plot::label(x, sx));
        let tw = math_width(Face::Regular, size, &p);
        let cx = colx(x) as f32 - tw / 2.0;
        if cx < m.f(2.0) || cx + tw > w as f32 - m.f(2.0) {
            continue;
        }
        if y_axis && (cx - ax as f32).abs() < tw && lx_base > ay {
            continue;
        }
        halo(s, cx, lx_base, tw);
        draw_math(s, cx, lx_base, Face::Regular, size, &p, pal.label, clip);
    }
    for y in ticks(y0, y1, sy) {
        if y.abs() < sy * 1e-6 && x_axis && y_axis {
            continue;
        }
        let p = pretty(&plot::label(y, sy));
        let tw = math_width(Face::Regular, size, &p);
        let base = rowy(y) + (asc - desc) / 2;
        if base - asc < m.p(2.0) || base + desc > s.h - m.p(2.0) {
            continue;
        }
        if x_axis && (base - asc / 2 - ay).abs() < asc + m.p(4.0) {
            continue;
        }
        let lx = if y_axis { (ax as f32 - m.f(6.0) - tw).max(m.f(4.0)) } else if ax < 0 { m.f(5.0) } else { w as f32 - tw - m.f(5.0) };
        halo(s, lx, base, tw);
        draw_math(s, lx, base, Face::Regular, size, &p, pal.label, clip);
    }
    if x_axis && y_axis {
        let tw = font::measure(Face::Regular, size, "0") as f32;
        let lx = ax as f32 - m.f(6.0) - tw;
        let base = ay + m.p(5.0) + asc;
        halo(s, lx, base, tw);
        font::draw(s, lx, base, Face::Regular, size, "0", pal.label, clip);
    }
    let fr = Frame { view: v, w, h };
    let mut ink = Ink::new(s.bounds());
    let mut out = Vec::new();
    let width = m.f(2.3) as f64;
    let cell = (m.f(3.0) as f64).max(2.0);
    for (i, e) in app.entries.iter().enumerate() {
        if !e.shown {
            continue;
        }
        let Some((eq, range)) = e.drawable() else { continue };
        let lines = plot::lines(eq, app.params, &fr, range, cell);
        for l in &lines {
            ink.poly(l, width);
        }
        ink.flush(s, plot_colours(e.colour), clip);
        out.push((i, lines));
    }
    out
}

fn plot_area(app: &mut App, s: &mut Surface, m: &M) {
    let p = app.layout.plot;
    let Some(c) = &app.cache else { return };
    s.copy_from(&c.layer, p.x, p.y, p);
    let t = theme::get();
    let pal = palette();
    if app.entries.is_empty() {
        draw_centered(s, p.x + p.w / 2, p.y + p.h / 2, Face::Regular, m.font, "Add an equation to see its graph", t.dim, p);
    }
    let dragging = matches!(app.drag, Drag::Pan { .. });
    if let Some(sn) = app.snap.filter(|_| !dragging) {
        let col = app.entries.get(sn.entry).map_or(t.text, |e| colour(e.colour));
        let (x, y) = ((p.x as f64 + sn.px) as f32, (p.y as f64 + sn.py) as f32);
        s.circle_in(x, y, m.f(7.0), with_alpha(col, 60), p);
        s.circle_in(x, y, m.f(5.0), pal.bg, p);
        s.circle_in(x, y, m.f(3.6), col, p);
        let text = format!("({}, {})", plot::coord(sn.x, app.view.ux), plot::coord(sn.y, app.view.uy));
        let size = m.small;
        let tw = font::measure(Face::Regular, size, &text);
        let (asc, desc) = font::metrics(Face::Regular, size);
        let bw = tw + m.p(26.0);
        let bh = asc + desc + m.p(10.0);
        let mut bx = x as i32 + m.p(12.0);
        let mut by = y as i32 - m.p(12.0) - bh;
        if bx + bw > p.right() - m.p(4.0) {
            bx = x as i32 - m.p(12.0) - bw;
        }
        if by < p.y + m.p(4.0) {
            by = y as i32 + m.p(12.0);
        }
        let r = Rect::new(bx, by, bw, bh);
        shadow(s, r, m.f(6.0), m.p(4.0), 50, m.p(1.0), p);
        s.rounded_in(r, m.f(6.0), if t.dark { rgb(52, 52, 56) } else { rgb(255, 255, 255) }, p);
        s.rounded_border_in(r, m.f(6.0), 1.0, t.card_border, p);
        s.circle_in((r.x + m.p(11.0)) as f32, (r.y + r.h / 2) as f32, m.f(3.5), col, p);
        font::draw(s, (r.x + m.p(19.0)) as f32, baseline(m, Face::Regular, size, r), Face::Regular, size, &text, t.text, p);
    }
    if let Some((hx, hy)) = app.hover.filter(|(x, y)| p.contains(*x, *y)) {
        let (w, h) = (p.w as f64, p.h as f64);
        let (dx, dy) = app.view.data((hx - p.x) as f64 + 0.5, (hy - p.y) as f64 + 0.5, w, h);
        let text = format!("x  {}     y  {}", plot::coord(dx, app.view.ux), plot::coord(dy, app.view.uy));
        let size = m.small;
        let tw = font::measure(Face::Regular, size, &text);
        let (asc, desc) = font::metrics(Face::Regular, size);
        let r = Rect::new(p.x + m.p(10.0), p.bottom() - m.p(10.0) - (asc + desc + m.p(8.0)), tw + m.p(16.0), asc + desc + m.p(8.0));
        s.rounded_in(r, m.f(r.h as f32 / 2.0 / m.s), if t.dark { rgba(44, 44, 48, 225) } else { rgba(246, 246, 248, 230) }, p);
        s.rounded_border_in(r, m.f(r.h as f32 / 2.0 / m.s), 1.0, t.card_border, p);
        font::draw(s, (r.x + m.p(8.0)) as f32, baseline(m, Face::Regular, size, r), Face::Regular, size, &text, t.dim, p);
    }
    if let Some((msg, _)) = &app.toast {
        let size = m.font;
        let tw = font::measure(Face::Regular, size, msg);
        let (asc, desc) = font::metrics(Face::Regular, size);
        let bh = asc + desc + m.p(14.0);
        let r = Rect::new(p.x + (p.w - tw - m.p(32.0)) / 2, p.bottom() - m.p(24.0) - bh, tw + m.p(32.0), bh);
        shadow(s, r, bh as f32 / 2.0, m.p(6.0), 60, m.p(2.0), p);
        s.rounded_in(r, bh as f32 / 2.0, if t.dark { rgba(70, 70, 76, 245) } else { rgba(40, 40, 44, 235) }, p);
        font::draw(s, (r.x + m.p(16.0)) as f32, baseline(m, Face::Regular, size, r), Face::Regular, size, msg, rgb(255, 255, 255), p);
    }
}

fn panel(s: &mut Surface, m: &M, r: Rect) {
    let t = theme::get();
    let clip = s.bounds();
    shadow(s, r, m.f(9.0), m.p(10.0), 70, m.p(4.0), clip);
    s.rounded(r, m.f(9.0), if t.dark { rgb(44, 44, 48) } else { rgb(250, 250, 251) });
    s.rounded_border(r, m.f(9.0), 1.0, t.menu_border);
}

fn popup(app: &mut App, s: &mut Surface, m: &M, p: Popup) {
    let t = theme::get();
    let clip = s.bounds();
    match p {
        Popup::Add => {
            let anchor = app.hits.iter().find(|(_, h)| *h == Hit::Add).map(|(r, _)| *r).unwrap_or_default();
            let ih = m.p(30.0);
            let w = m.p(270.0);
            let h = ih * 5 + m.p(30.0);
            let r = Rect::new(anchor.x, anchor.y - m.p(6.0) - h, w, h);
            panel(s, m, r);
            app.hits.push((r, Hit::Popup));
            font::draw(s, (r.x + m.p(14.0)) as f32, r.y + m.p(19.0), Face::Bold, m.small, "Add an equation", t.dim, clip);
            let mut y = r.y + m.p(26.0);
            let hover = app.mouse;
            for f in Form::ALL {
                let ir = Rect::new(r.x + m.p(5.0), y, r.w - m.p(10.0), ih);
                let hot = ir.contains(hover.0, hover.1);
                if hot {
                    s.rounded(ir, m.f(5.0), theme::accent());
                }
                let fg = if hot { rgb(255, 255, 255) } else { t.text };
                let dim = if hot { rgba(255, 255, 255, 210) } else { t.dim };
                let base = baseline(m, Face::Regular, m.font, ir);
                draw_math(s, (ir.x + m.p(10.0)) as f32, base, Face::Regular, m.font, &pretty(f.pattern()), fg, clip);
                let lw = font::measure(Face::Regular, m.small, f.label());
                font::draw(s, (ir.right() - m.p(10.0) - lw) as f32, base, Face::Regular, m.small, f.label(), dim, clip);
                app.hits.push((ir, Hit::AddForm(f)));
                y += ih;
            }
        }
        Popup::Colour(i) => {
            let anchor = app.hits.iter().find(|(_, h)| *h == Hit::Well(i)).map(|(r, _)| *r).unwrap_or_default();
            let d = m.p(22.0);
            let gap = m.p(8.0);
            let cols = 5;
            let w = cols * d + (cols - 1) * gap + m.p(24.0);
            let h = 2 * d + gap + m.p(24.0);
            let mut x = anchor.x + anchor.w / 2 - w / 2;
            x = x.clamp(m.p(4.0), app.layout.w - w - m.p(4.0));
            let r = Rect::new(x, anchor.bottom() + m.p(4.0), w, h);
            panel(s, m, r);
            app.hits.push((r, Hit::Popup));
            let cur = app.entries.get(i).map_or(0, |e| e.colour);
            for (k, _) in COLOURS.iter().enumerate() {
                let (cx, cy) = (r.x + m.p(12.0) + (k as i32 % cols) * (d + gap) + d / 2, r.y + m.p(12.0) + (k as i32 / cols) * (d + gap) + d / 2);
                if k == cur {
                    s.circle(cx as f32, cy as f32, d as f32 / 2.0 + m.f(3.0), t.text);
                    s.circle(cx as f32, cy as f32, d as f32 / 2.0 + m.f(1.5), if t.dark { rgb(44, 44, 48) } else { rgb(250, 250, 251) });
                }
                s.circle(cx as f32, cy as f32, d as f32 / 2.0, colour(k));
                app.hits.push((Rect::new(cx - d / 2 - gap / 2, cy - d / 2 - gap / 2, d + gap, d + gap), Hit::Swatch(k)));
            }
        }
    }
}

fn sheet(app: &mut App, s: &mut Surface, m: &M) {
    let t = theme::get();
    let clip = s.bounds();
    s.blend_fill(s.bounds(), if t.dark { rgba(0, 0, 0, 60) } else { rgba(0, 0, 0, 22) });
    let w = m.p(400.0).min(app.layout.w - m.p(20.0));
    let x = (app.layout.w - w) / 2;
    match &app.sheet {
        Some(Sheet::Save { name, .. }) => {
            let h = m.p(150.0);
            let r = Rect::new(x, 0, w, h);
            panel(s, m, Rect::new(r.x, r.y - m.p(10.0), r.w, r.h + m.p(10.0)));
            app.hits.push((r, Hit::Sheet));
            font::draw(s, (r.x + m.p(20.0)) as f32, r.y + m.p(30.0), Face::Bold, m.font, "Save this graph", t.text, clip);
            let lb = r.y + m.p(64.0);
            font::draw(s, (r.x + m.p(20.0)) as f32, lb, Face::Regular, m.font, "Save as:", t.text, clip);
            let fx = r.x + m.p(90.0);
            let fr = Rect::new(fx, lb - m.p(17.0), r.right() - m.p(20.0) - fx, m.p(24.0));
            let caret = app.edit.as_ref().filter(|e| e.field == Field::Name).map(|e| e.caret);
            text_field(s, m, fr, name, caret, "Untitled", m.font, clip);
            app.hits.push((fr, Hit::Field(Field::Name)));
            font::draw(s, fx as f32, fr.bottom() + m.p(16.0), Face::Regular, m.small, "Saved as a .grapher document in Documents", t.dim, clip);
            buttons(app, s, m, r, "Save", true);
        }
        Some(Sheet::Open { files, picked }) => {
            let rows = files.len().clamp(1, 7) as i32;
            let rh = m.p(26.0);
            let h = m.p(100.0) + rows * rh;
            let r = Rect::new(x, 0, w, h);
            panel(s, m, Rect::new(r.x, r.y - m.p(10.0), r.w, r.h + m.p(10.0)));
            app.hits.push((r, Hit::Sheet));
            font::draw(s, (r.x + m.p(20.0)) as f32, r.y + m.p(30.0), Face::Bold, m.font, "Open a graph", t.text, clip);
            let lr = Rect::new(r.x + m.p(20.0), r.y + m.p(44.0), r.w - m.p(40.0), rows * rh + m.p(4.0));
            s.rounded(lr, m.f(6.0), t.field);
            s.rounded_border(lr, m.f(6.0), 1.0, t.button_border);
            if files.is_empty() {
                draw_centered(s, lr.x + lr.w / 2, baseline(m, Face::Regular, m.small, lr), Face::Regular, m.small, "No .grapher documents in Documents, Desktop or Home", t.dim, clip);
            }
            let home = std::env::var("HOME").unwrap_or_default();
            for (i, f) in files.iter().take(7).enumerate() {
                let ir = Rect::new(lr.x + m.p(2.0), lr.y + m.p(2.0) + i as i32 * rh, lr.w - m.p(4.0), rh);
                let on = *picked == Some(i);
                if on {
                    s.rounded(ir, m.f(5.0), theme::accent());
                }
                let name = f.file_stem().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                let dir = f.parent().map(|d| d.display().to_string()).unwrap_or_default();
                let dir = if dir == home { String::from("Home") } else { dir.rsplit('/').next().unwrap_or("").to_string() };
                let base = baseline(m, Face::Regular, m.font, ir);
                font::draw(s, (ir.x + m.p(10.0)) as f32, base, Face::Regular, m.font, &name, if on { rgb(255, 255, 255) } else { t.text }, clip);
                let dw = font::measure(Face::Regular, m.small, &dir);
                font::draw(s, (ir.right() - m.p(10.0) - dw) as f32, base, Face::Regular, m.small, &dir, if on { rgba(255, 255, 255, 210) } else { t.dim }, clip);
                app.hits.push((ir, Hit::SheetFile(i)));
            }
            buttons(app, s, m, r, "Open", picked.is_some());
        }
        None => {}
    }
}

fn buttons(app: &mut App, s: &mut Surface, m: &M, r: Rect, ok: &str, enabled: bool) {
    let by = r.bottom() - m.p(44.0);
    let okr = ui::button_rect(m, r.right() - m.p(20.0), by, m.p(32.0), ok);
    let okr = Rect::new(okr.x - m.p(10.0), okr.y, okr.w + m.p(10.0), okr.h);
    ui::button(s, m, okr, ok, enabled);
    let cr = ui::button_rect(m, okr.x - m.p(10.0), by, m.p(32.0), "Cancel");
    let cr = Rect::new(cr.x - m.p(6.0), cr.y, cr.w + m.p(6.0), cr.h);
    ui::button(s, m, cr, "Cancel", false);
    app.hits.push((okr, Hit::SheetOk));
    app.hits.push((cr, Hit::SheetCancel));
}
