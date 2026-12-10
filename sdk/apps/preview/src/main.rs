use std::fs;
use std::path::{Path, PathBuf};

use bramble_gui::ui::{self, Fonts, Rect, rounded, text_centered};
use bramble_gui::window::{ALT, CMD, Event, Key, Menu, MenuItem, SEAMLESS, Window};
use bramble_gui::{Screen, image, rgb};
use hayro::hayro_interpret::InterpreterSettings;
use hayro::hayro_syntax::Pdf;
use hayro::vello_cpu::color::palette::css::WHITE;
use hayro::{PixmapSettings, RenderCache, RenderSettings};

const MAX_FILE: u64 = 64 << 20;
const MAX_SIDE: u32 = 4096;
const IMAGES: [&str; 7] = ["png", "jpg", "jpeg", "bmp", "gif", "jpe", "pdf"];
const PDF_SCALE: f32 = 2.0;
const TOOLBAR: f32 = 44.0;
const SIDEBAR: f32 = 150.0;
const INSPECTOR: f32 = 240.0;
const THUMB: f32 = 104.0;
const CELL: f32 = 150.0;

struct Pal {
    backdrop: u32,
    side_bg: u32,
    shadow: u32,
    picked: u32,
}

const LIGHT_PAL: Pal = Pal {
    backdrop: rgb(229, 229, 232),
    side_bg: rgb(242, 242, 244),
    shadow: rgb(204, 204, 208),
    picked: rgb(214, 214, 219),
};

const DARK_PAL: Pal = Pal {
    backdrop: rgb(36, 36, 38),
    side_bg: rgb(44, 44, 47),
    shadow: rgb(18, 18, 20),
    picked: rgb(74, 74, 78),
};

fn pal() -> &'static Pal {
    if ui::dark() { &DARK_PAL } else { &LIGHT_PAL }
}

struct Picture {
    path: PathBuf,
    shot: Screen,
    source: (u32, u32),
    format: &'static str,
    bytes: u64,
    doc: Option<Doc>,
}

struct Doc {
    pdf: Pdf,
    page: usize,
    pages: usize,
}

#[derive(Clone, PartialEq)]
enum Target {
    Page(usize),
    File(PathBuf),
}

struct Item {
    target: Target,
    label: String,
    thumb: Option<Screen>,
    failed: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Ctl {
    Sidebar,
    ZoomOut,
    ZoomIn,
    Rotate,
    Inspector,
}

fn render_page(pdf: &Pdf, index: usize, scale: f32) -> Result<(Screen, (u32, u32)), String> {
    let pages = pdf.pages();
    let page = pages.get(index).ok_or("the page is missing")?;
    let (w, h) = page.render_dimensions();
    if !(w.is_finite() && h.is_finite()) || w < 1.0 || h < 1.0 {
        return Err(String::from("the page has no size"));
    }
    let k = scale.min(MAX_SIDE as f32 / w.max(h));
    let settings = PixmapSettings { x_scale: k, y_scale: k, bg_color: WHITE };
    let pix = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| hayro::render(page, &RenderCache::new(), &InterpreterSettings::default(), &RenderSettings::default(), &settings)))
        .map_err(|_| String::from("the page could not be drawn"))?;
    let mut shot = Screen::new(pix.width() as i32, pix.height() as i32, 0xFFFF_FFFF);
    for (d, p) in shot.px.iter_mut().zip(pix.data()) {
        *d = 0xFF00_0000 | (p.r as u32) << 16 | (p.g as u32) << 8 | p.b as u32;
    }
    Ok((shot, (w.round() as u32, h.round() as u32)))
}

fn load_pdf(path: &Path, data: Vec<u8>) -> Result<Picture, String> {
    let bytes = data.len() as u64;
    let pdf = Pdf::new(data).map_err(|e| format!("{} is not a readable PDF ({e:?})", path.display()))?;
    let pages = pdf.pages().len();
    if pages == 0 {
        return Err(format!("{} has no pages", path.display()));
    }
    let (shot, source) = render_page(&pdf, 0, PDF_SCALE).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(Picture { path: path.to_path_buf(), shot, source, format: "PDF document", bytes, doc: Some(Doc { pdf, page: 0, pages }) })
}

fn is_image(p: &Path) -> bool {
    p.extension().and_then(|e| e.to_str()).is_some_and(|e| IMAGES.contains(&e.to_lowercase().as_str()))
}

fn siblings(p: &Path) -> Vec<PathBuf> {
    let Some(dir) = p.parent() else { return Vec::new() };
    let mut v: Vec<PathBuf> = fs::read_dir(dir).map(|r| r.filter_map(|e| e.ok()).map(|e| e.path()).filter(|p| is_image(p)).collect()).unwrap_or_default();
    v.sort_by_key(|p| p.file_name().map(|n| n.to_string_lossy().to_lowercase()));
    v
}

fn read(path: &Path) -> Result<Vec<u8>, String> {
    let meta = fs::metadata(path).map_err(|e| format!("{}: {e}", path.display()))?;
    if meta.len() > MAX_FILE {
        return Err(format!("{} is larger than 64 MB", path.display()));
    }
    fs::read(path).map_err(|e| format!("{}: {e}", path.display()))
}

fn decode(path: &Path, data: &[u8], max: u32) -> Result<(Screen, &'static str, (u32, u32)), String> {
    let (format, w, h) = image::probe(data).ok_or_else(|| format!("{} is not a PNG, JPEG, BMP or GIF picture", path.display()))?;
    let (ww, wh) = if w > max || h > max {
        let k = w.max(h).div_ceil(max);
        (w / k, h / k)
    } else {
        (0, 0)
    };
    let decoded = image::decode(data, ww, wh).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok((Screen::from_image(&decoded, rgb(255, 255, 255)), format.name(), (w, h)))
}

fn load(path: &Path) -> Result<Picture, String> {
    let data = read(path)?;
    if data.starts_with(b"%PDF") || path.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("pdf")) {
        return load_pdf(path, data);
    }
    let (shot, format, source) = decode(path, &data, MAX_SIDE)?;
    Ok(Picture { path: path.to_path_buf(), shot, source, format, bytes: data.len() as u64, doc: None })
}

fn first_picture() -> Option<PathBuf> {
    let home = PathBuf::from(std::env::var("HOME").ok()?);
    for dir in ["Pictures", "Desktop", "Downloads", ""] {
        let d = home.join(dir);
        let mut v: Vec<PathBuf> = fs::read_dir(&d).ok()?.filter_map(|e| e.ok()).map(|e| e.path()).filter(|p| is_image(p)).collect();
        v.sort();
        if let Some(p) = v.into_iter().next() {
            return Some(p);
        }
    }
    None
}

fn fit_into(src: &Screen, w: i32, h: i32) -> Screen {
    let k = (w as f32 / src.w as f32).min(h as f32 / src.h as f32).min(1.0);
    let (dw, dh) = (((src.w as f32 * k) as i32).max(1), ((src.h as f32 * k) as i32).max(1));
    let mut out = Screen::new(dw, dh, 0xFFFF_FFFF);
    for y in 0..dh {
        let y0 = (y as f32 / k) as i32;
        let y1 = (((y + 1) as f32 / k) as i32).max(y0 + 1).min(src.h);
        for x in 0..dw {
            let x0 = (x as f32 / k) as i32;
            let x1 = (((x + 1) as f32 / k) as i32).max(x0 + 1).min(src.w);
            let (mut r, mut g, mut b, mut n) = (0u32, 0u32, 0u32, 0u32);
            let step = ((y1 - y0).max(x1 - x0) / 4).max(1);
            let mut yy = y0;
            while yy < y1 {
                let mut xx = x0;
                while xx < x1 {
                    let c = src.px[(yy * src.w + xx) as usize];
                    r += c >> 16 & 255;
                    g += c >> 8 & 255;
                    b += c & 255;
                    n += 1;
                    xx += step;
                }
                yy += step;
            }
            let n = n.max(1);
            out.px[(y * dw + x) as usize] = 0xFF00_0000 | (r / n) << 16 | (g / n) << 8 | (b / n);
        }
    }
    out
}

fn turn(s: &Screen, quarters: u8) -> Screen {
    let mut out = Screen { w: s.w, h: s.h, px: s.px.clone() };
    for _ in 0..quarters % 4 {
        let mut o = Screen::new(out.h, out.w, 0);
        for y in 0..out.h {
            for x in 0..out.w {
                o.px[(x * o.w + (out.h - 1 - y)) as usize] = out.px[(y * out.w + x) as usize];
            }
        }
        out = o;
    }
    out
}

fn human(n: u64) -> String {
    match n {
        0..1000 => format!("{n} bytes"),
        1000..1_000_000 => format!("{:.0} KB", n as f64 / 1000.0),
        _ => format!("{:.1} MB", n as f64 / 1_000_000.0),
    }
}

struct Viewer {
    pic: Option<Picture>,
    error: String,
    zoom: Option<f32>,
    pan: (f32, f32),
    drag: Option<(i32, i32, f32, f32)>,
    turns: u8,
    sidebar: bool,
    inspector: bool,
    items: Vec<Item>,
    side_scroll: i32,
}

impl Viewer {
    fn open(&mut self, path: &Path) {
        match load(path) {
            Ok(p) => {
                let same_folder = self.pic.as_ref().is_some_and(|q| q.doc.is_none() && p.doc.is_none() && q.path.parent() == p.path.parent());
                self.pic = Some(p);
                self.error.clear();
                if !same_folder {
                    self.rebuild_items();
                }
            }
            Err(e) => self.error = e,
        }
        self.turns = 0;
        self.zoom = None;
        self.pan = (0.0, 0.0);
    }

    fn rebuild_items(&mut self) {
        self.side_scroll = 0;
        self.items = match &self.pic {
            Some(Picture { doc: Some(d), .. }) => (0..d.pages).map(|i| Item { target: Target::Page(i), label: format!("{}", i + 1), thumb: None, failed: false }).collect(),
            Some(p) => siblings(&p.path)
                .into_iter()
                .map(|f| Item { label: f.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned()), target: Target::File(f), thumb: None, failed: false })
                .collect(),
            None => Vec::new(),
        };
        if self.items.len() < 2 {
            self.items.clear();
        }
        self.sidebar = self.pic.as_ref().is_some_and(|p| p.doc.as_ref().is_some_and(|d| d.pages > 1));
    }

    fn current(&self) -> Option<Target> {
        let p = self.pic.as_ref()?;
        Some(match &p.doc {
            Some(d) => Target::Page(d.page),
            None => Target::File(p.path.clone()),
        })
    }

    fn title(&self) -> String {
        match &self.pic {
            Some(p) => {
                let name = p.path.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
                match &p.doc {
                    Some(d) => format!("{name} — Page {} of {}", d.page + 1, d.pages),
                    None => name,
                }
            }
            None => String::from("Preview"),
        }
    }

    fn subtitle(&self) -> String {
        match &self.pic {
            Some(Picture { doc: Some(d), .. }) => format!("Page {} of {}", d.page + 1, d.pages),
            Some(p) => {
                let (w, h) = if self.turns % 2 == 1 { (p.source.1, p.source.0) } else { p.source };
                format!("{w} × {h} pixels")
            }
            None => String::new(),
        }
    }

    fn margin(&self, win: &Window) -> i32 {
        if self.pic.as_ref().is_some_and(|p| p.doc.is_some()) { win.px(18.0) } else { win.px(8.0) }
    }

    fn fit(&self, win: &Window, area: Rect) -> f32 {
        let Some(p) = &self.pic else { return 1.0 };
        let m = 2 * self.margin(win);
        ((area.w - m).max(16) as f32 / p.shot.w as f32).min((area.h - m).max(16) as f32 / p.shot.h as f32).min(if p.doc.is_some() { 4.0 } else { 1.0 })
    }

    fn scale(&self, win: &Window, area: Rect) -> f32 {
        self.zoom.unwrap_or_else(|| self.fit(win, area))
    }

    fn actual(&self) -> f32 {
        if self.pic.as_ref().is_some_and(|p| p.doc.is_some()) { 1.0 / PDF_SCALE } else { 1.0 }
    }

    fn next_file(&mut self, step: i32) {
        let Some(p) = &self.pic else { return };
        let list = siblings(&p.path);
        let Some(i) = list.iter().position(|q| q == &p.path) else { return };
        let j = (i as i32 + step).rem_euclid(list.len() as i32) as usize;
        if j != i {
            let next = list[j].clone();
            self.open(&next);
        }
    }

    fn page(&mut self, step: i32) {
        let Some(p) = &mut self.pic else { return };
        let Some(d) = &mut p.doc else {
            self.next_file(step);
            return;
        };
        let want = (d.page as i32 + step).clamp(0, d.pages as i32 - 1);
        self.goto(want as usize);
    }

    fn goto(&mut self, index: usize) {
        let turns = self.turns;
        let Some(p) = &mut self.pic else { return };
        let Some(d) = &mut p.doc else { return };
        let index = index.min(d.pages - 1);
        if index == d.page {
            return;
        }
        match render_page(&d.pdf, index, PDF_SCALE) {
            Ok((shot, source)) => {
                d.page = index;
                p.shot = turn(&shot, turns);
                p.source = source;
                self.error.clear();
            }
            Err(e) => self.error = format!("page {}: {e}", index + 1),
        }
        self.zoom = None;
        self.pan = (0.0, 0.0);
    }

    fn rotate(&mut self, quarters: u8) {
        if let Some(p) = &mut self.pic {
            p.shot = turn(&p.shot, quarters);
            self.turns = (self.turns + quarters) % 4;
            self.pan = (0.0, 0.0);
            for it in &mut self.items {
                if it.target == Target::Page(p.doc.as_ref().map_or(usize::MAX, |d| d.page)) || it.target == Target::File(p.path.clone()) {
                    it.thumb = None;
                }
            }
        }
    }

    fn zoom_by(&mut self, win: &Window, area: Rect, k: f32) {
        let z = (self.scale(win, area) * k).clamp(0.05, 16.0);
        self.zoom = Some(z);
    }

    fn pick(&mut self, i: usize) {
        let Some(it) = self.items.get(i) else { return };
        match it.target.clone() {
            Target::Page(n) => self.goto(n),
            Target::File(f) => self.open(&f),
        }
    }

    fn thumb_for(&self, it: &Item, w: i32, h: i32) -> Option<Screen> {
        let p = self.pic.as_ref()?;
        let shot = match &it.target {
            Target::Page(n) => {
                let d = p.doc.as_ref()?;
                if *n == d.page {
                    return Some(fit_into(&p.shot, w, h));
                }
                let (pw, _) = d.pdf.pages().get(*n)?.render_dimensions();
                let (shot, _) = render_page(&d.pdf, *n, (w as f32 / pw.max(1.0)).clamp(0.05, 1.0)).ok()?;
                turn(&shot, self.turns)
            }
            Target::File(f) => {
                if *f == p.path {
                    return Some(fit_into(&p.shot, w, h));
                }
                let data = read(f).ok()?;
                decode(f, &data, (w.max(h) * 2) as u32).ok()?.0
            }
        };
        Some(fit_into(&shot, w, h))
    }

    fn missing_thumb(&self, win: &Window) -> Option<usize> {
        if !self.sidebar {
            return None;
        }
        let cell = win.px(CELL);
        let top = self.side_scroll / cell;
        let rows = (win.screen.h - win.px(TOOLBAR)) / cell + 2;
        (top.max(0) as usize..(top + rows).max(0) as usize).find(|&i| self.items.get(i).is_some_and(|it| it.thumb.is_none() && !it.failed))
    }

    fn make_thumb(&mut self, win: &Window, i: usize) {
        let (w, h) = (win.px(THUMB), win.px(THUMB));
        let made = self.items.get(i).and_then(|it| self.thumb_for(it, w, h));
        if let Some(it) = self.items.get_mut(i) {
            match made {
                Some(t) => it.thumb = Some(t),
                None => it.failed = true,
            }
        }
    }
}

fn areas(win: &Window, v: &Viewer) -> (Rect, Rect, Rect, Rect) {
    let (w, h) = (win.screen.w, win.screen.h);
    let tb = win.px(TOOLBAR);
    let sw = if v.sidebar && !v.items.is_empty() { win.px(SIDEBAR) } else { 0 };
    let iw = if v.inspector { win.px(INSPECTOR) } else { 0 };
    let bar = Rect::new(0, 0, w, tb);
    let side = Rect::new(0, tb, sw, h - tb);
    let info = Rect::new(w - iw, tb, iw, h - tb);
    let content = Rect::new(sw, tb, w - sw - iw, h - tb);
    (bar, side, content, info)
}

fn controls(win: &Window) -> Vec<(Ctl, Rect)> {
    let w = win.screen.w;
    let b = win.px(30.0);
    let y = (win.px(TOOLBAR) - b) / 2;
    let mut x = w - win.px(12.0) - b;
    let mut v = Vec::new();
    for c in [Ctl::Inspector, Ctl::Rotate, Ctl::ZoomIn, Ctl::ZoomOut] {
        v.push((c, Rect::new(x, y, b, b)));
        x -= b + win.px(if c == Ctl::Rotate || c == Ctl::Inspector { 10.0 } else { 2.0 });
    }
    v.push((Ctl::Sidebar, Rect::new(win.px(10.0), y, b, b)));
    v
}

fn glyph(s: &mut Screen, c: Ctl, r: Rect, u: f32, ink: u32, bg: u32, fonts: &mut Fonts) {
    let (cx, cy) = r.center();
    let (cx, cy) = (cx as f32, cy as f32);
    match c {
        Ctl::Sidebar => {
            let b = Rect::new((cx - 9.0 * u) as i32, (cy - 7.0 * u) as i32, (18.0 * u) as i32, (14.0 * u) as i32);
            rounded(s, b, 3.0 * u, ink);
            let t = (1.4 * u).max(1.0) as i32;
            rounded(s, Rect::new(b.x + t, b.y + t, b.w - 2 * t, b.h - 2 * t), 2.0 * u, bg);
            s.fill(b.x + (6.0 * u) as i32, b.y, t, b.h, ink);
        }
        Ctl::ZoomOut | Ctl::ZoomIn => {
            ui::circle(s, cx - 1.5 * u, cy - 1.5 * u, 6.5 * u, ink);
            ui::circle(s, cx - 1.5 * u, cy - 1.5 * u, 5.0 * u, bg);
            ui::line(s, cx + 3.0 * u, cy + 3.0 * u, cx + 8.0 * u, cy + 8.0 * u, 2.2 * u, ink);
            ui::line(s, cx - 4.5 * u, cy - 1.5 * u, cx + 1.5 * u, cy - 1.5 * u, 1.5 * u, ink);
            if c == Ctl::ZoomIn {
                ui::line(s, cx - 1.5 * u, cy - 4.5 * u, cx - 1.5 * u, cy + 1.5 * u, 1.5 * u, ink);
            }
        }
        Ctl::Rotate => {
            ui::circle(s, cx, cy + 1.0 * u, 7.0 * u, ink);
            ui::circle(s, cx, cy + 1.0 * u, 5.5 * u, bg);
            s.fill((cx - 9.0 * u) as i32, (cy - 8.0 * u) as i32, (9.0 * u) as i32, (8.5 * u) as i32, bg);
            ui::line(s, cx - 7.0 * u, cy - 6.0 * u, cx - 1.0 * u, cy - 6.0 * u, 1.6 * u, ink);
            ui::line(s, cx - 7.0 * u, cy - 6.0 * u, cx - 7.0 * u, cy, 1.6 * u, ink);
            ui::line(s, cx - 7.0 * u, cy - 6.0 * u, cx - 1.0 * u, cy, 1.6 * u, ink);
        }
        Ctl::Inspector => {
            ui::circle(s, cx, cy, 8.0 * u, ink);
            ui::circle(s, cx, cy, 6.6 * u, bg);
            text_centered(s, &mut fonts.bold, r, 11.0 * u, "i", ink);
        }
    }
}

fn draw_shot(s: &mut Screen, shot: &Screen, x: i32, y: i32, k: f32, clip: Rect) {
    let dw = (shot.w as f32 * k).max(1.0) as i32;
    let dh = (shot.h as f32 * k).max(1.0) as i32;
    let (x0, y0) = (x.max(clip.x), y.max(clip.y));
    let (x1, y1) = ((x + dw).min(clip.x + clip.w), (y + dh).min(clip.y + clip.h));
    let w = s.w;
    for yy in y0..y1 {
        let sy = ((((yy - y) as f32 + 0.5) / k) as i32).clamp(0, shot.h - 1);
        let src = &shot.px[(sy * shot.w) as usize..((sy + 1) * shot.w) as usize];
        let row = &mut s.px[(yy * w) as usize..((yy + 1) * w) as usize];
        if k >= 0.999 {
            for xx in x0..x1 {
                let sx = ((((xx - x) as f32 + 0.5) / k) as i32).clamp(0, shot.w - 1);
                row[xx as usize] = src[sx as usize];
            }
        } else {
            let span = (1.0 / k).ceil() as i32;
            for xx in x0..x1 {
                let sx = ((((xx - x) as f32) / k) as i32).clamp(0, shot.w - 1);
                let (mut acc, mut n, mut q) = ([0u32; 3], 0, sx);
                while q < (sx + span).min(shot.w) {
                    let c = src[q as usize];
                    acc[0] += c >> 16 & 0xFF;
                    acc[1] += c >> 8 & 0xFF;
                    acc[2] += c & 0xFF;
                    n += 1;
                    q += 2.max(span / 4);
                }
                let n = n.max(1);
                row[xx as usize] = 0xFF00_0000 | (acc[0] / n) << 16 | (acc[1] / n) << 8 | (acc[2] / n);
            }
        }
    }
}

fn draw(win: &mut Window, fonts: &mut Fonts, v: &Viewer) {
    let u = win.scale;
    let px = |p: f32| (p * u + 0.5) as i32;
    let (bar, side, content, info) = areas(win, v);
    let ctl = controls(win);
    let k = v.scale(win, content);
    let t = ui::theme();
    let s = &mut win.screen;
    let is_doc = v.pic.as_ref().is_some_and(|p| p.doc.is_some());
    s.fill(content.x, content.y, content.w, content.h, if is_doc { pal().backdrop } else if ui::dark() { rgb(30, 30, 32) } else { rgb(236, 236, 238) });
    match &v.pic {
        Some(p) => {
            let dw = (p.shot.w as f32 * k).max(1.0) as i32;
            let dh = (p.shot.h as f32 * k).max(1.0) as i32;
            let x = content.x + (content.w - dw) / 2 + v.pan.0 as i32;
            let y = content.y + (content.h - dh) / 2 + v.pan.1 as i32;
            if is_doc || dw < content.w || dh < content.h {
                let (x0, y0) = ((x - 1).max(content.x), (y - 1).max(content.y));
                let (x1, y1) = ((x + dw + 1).min(content.x + content.w), (y + dh + 2).min(content.y + content.h));
                if x1 > x0 && y1 > y0 {
                    s.fill(x0, y0, x1 - x0, y1 - y0, pal().shadow);
                }
            }
            draw_shot(s, &p.shot, x, y, k, content);
        }
        None => {
            let msg = if v.error.is_empty() { "Open a picture or PDF from Files, or put one in your Pictures folder" } else { &v.error };
            text_centered(s, &mut fonts.regular, content, 13.0 * u, msg, t.dim);
        }
    }
    if !v.error.is_empty() && v.pic.is_some() {
        let small = 11.0 * u;
        let tw = fonts.regular.measure(small, &v.error) + px(18.0);
        let r = Rect::new(content.x + (content.w - tw) / 2, content.y + content.h - px(32.0), tw, px(22.0));
        rounded(s, r, r.h as f32 / 2.0, 0xC000_0000);
        text_centered(s, &mut fonts.regular, r, small, &v.error, rgb(240, 240, 240));
    }
    if let Some(z) = v.zoom {
        let label = format!("{:.0}%", z / v.actual() * 100.0);
        let small = 11.0 * u;
        let tw = fonts.regular.measure(small, &label) + px(16.0);
        let r = Rect::new(content.x + content.w - tw - px(10.0), content.y + content.h - px(30.0), tw, px(20.0));
        rounded(s, r, r.h as f32 / 2.0, 0xB000_0000);
        text_centered(s, &mut fonts.regular, r, small, &label, rgb(240, 240, 240));
    }

    if side.w > 0 {
        s.fill(side.x, side.y, side.w, side.h, pal().side_bg);
        s.fill(side.x + side.w - 1, side.y, 1, side.h, t.line);
        let cell = px(CELL);
        let tb = px(THUMB);
        let cur = v.current();
        let small = 10.5 * u;
        for (i, it) in v.items.iter().enumerate() {
            let y = side.y + i as i32 * cell - v.side_scroll + px(10.0);
            if y + cell < side.y || y > side.y + side.h {
                continue;
            }
            let box_ = Rect::new(side.x + (side.w - tb) / 2, y, tb, tb);
            let on = cur.as_ref() == Some(&it.target);
            if on {
                let hl = Rect::new(box_.x - px(8.0), box_.y - px(6.0), box_.w + px(16.0), box_.h + px(12.0));
                if hl.y >= side.y {
                    rounded(s, hl, 8.0 * u, pal().picked);
                }
            }
            match &it.thumb {
                Some(th) => {
                    let (tx, ty) = (box_.x + (tb - th.w) / 2, box_.y + (tb - th.h) / 2);
                    if ty >= side.y {
                        s.fill(tx - 1, ty - 1, th.w + 2, th.h + 2, pal().shadow);
                        s.blit(th, tx, ty);
                    }
                }
                None if box_.y >= side.y => {
                    let r = Rect::new(box_.x + tb / 5, box_.y + tb / 8, tb * 3 / 5, tb * 3 / 4);
                    s.fill(r.x, r.y, r.w, r.h, rgb(255, 255, 255));
                }
                None => {}
            }
            let label_y = box_.y + tb + px(8.0);
            if label_y >= side.y {
                let label = ui::wrap(&fonts.regular, small, &it.label, side.w - px(16.0)).into_iter().next().unwrap_or_default();
                let lw = fonts.regular.measure(small, &label) + px(12.0);
                let lr = Rect::new(side.x + (side.w - lw) / 2, label_y, lw, px(17.0));
                if on {
                    rounded(s, lr, lr.h as f32 / 2.0, t.accent);
                }
                text_centered(s, &mut fonts.regular, lr, small, &label, if on { t.accent_text } else { t.text });
            }
        }
    }

    if info.w > 0 {
        s.fill(info.x, info.y, info.w, info.h, pal().side_bg);
        s.fill(info.x, info.y, 1, info.h, t.line);
        let mut y = info.y + px(14.0);
        let small = 11.0 * u;
        s.text(&mut fonts.bold, info.x + px(14.0), y + px(11.0), 12.0 * u, "General Info", t.text);
        y += px(28.0);
        if let Some(p) = &v.pic {
            let name = p.path.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
            let folder = p.path.parent().map_or_else(String::new, |d| d.display().to_string());
            let mut rows = vec![("Name", name), ("Kind", String::from(p.format)), ("Size", human(p.bytes)), ("Where", folder)];
            match &p.doc {
                Some(d) => {
                    rows.push(("Pages", format!("{}", d.pages)));
                    rows.push(("Page size", format!("{} × {} pt", p.source.0, p.source.1)));
                }
                None => rows.push(("Dimensions", format!("{} × {}", p.source.0, p.source.1))),
            }
            let lx = info.x + px(84.0);
            for (label, value) in rows {
                let lw = fonts.regular.measure(small, label);
                s.text(&mut fonts.regular, lx - px(8.0) - lw, y + px(11.0), small, label, t.dim);
                for line in ui::wrap(&fonts.regular, small, &value, info.w - (lx - info.x) - px(12.0)).into_iter().take(3) {
                    s.text(&mut fonts.regular, lx, y + px(11.0), small, &line, t.text);
                    y += px(16.0);
                }
                y += px(6.0);
            }
        }
    }

    s.fill(bar.x, bar.y, bar.w, bar.h, t.window);
    s.fill(bar.x, bar.y + bar.h - 1, bar.w, 1, t.line);
    for (c, r) in &ctl {
        let on = (*c == Ctl::Sidebar && v.sidebar && !v.items.is_empty()) || (*c == Ctl::Inspector && v.inspector);
        let bg = if on { pal().picked } else { t.window };
        if on {
            rounded(s, *r, 6.0 * u, bg);
        }
        let ink = if *c == Ctl::Sidebar && v.items.is_empty() { t.line } else { t.text };
        glyph(s, *c, *r, u, ink, bg, fonts);
    }
    let left = ctl.iter().find(|(c, _)| *c == Ctl::Sidebar).map_or(0, |(_, r)| r.x + r.w) + px(12.0);
    let right = ctl.iter().filter(|(c, _)| *c != Ctl::Sidebar).map(|(_, r)| r.x).min().unwrap_or(bar.w) - px(12.0);
    if let Some(p) = &v.pic {
        let name = p.path.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
        let name = ui::wrap(&fonts.bold, 12.5 * u, &name, right - left).into_iter().next().unwrap_or_default();
        s.text(&mut fonts.bold, left, px(19.0), 12.5 * u, &name, t.text);
        s.text(&mut fonts.regular, left, px(35.0), 10.5 * u, &v.subtitle(), t.dim);
    }
}

fn main() {
    let mut v = Viewer { pic: None, error: String::new(), zoom: None, pan: (0.0, 0.0), drag: None, turns: 0, sidebar: false, inspector: false, items: Vec::new(), side_scroll: 0 };
    let start = std::env::args().nth(1).map(PathBuf::from).or_else(first_picture);
    if let Some(p) = &start {
        v.open(p);
    }
    let extra = if v.sidebar { SIDEBAR as i32 } else { 0 };
    let (iw, ih) = v.pic.as_ref().map_or((640, 440), |p| {
        let (w, h) = if p.doc.is_some() { (p.shot.w / 2, p.shot.h / 2) } else { (p.shot.w, p.shot.h) };
        ((w + 40 + extra).clamp(360, 900), (h + 40 + TOOLBAR as i32).clamp(260, 640))
    });
    let mut win = match Window::open(&v.title(), iw, ih) {
        Ok(w) => w,
        Err(e) => {
            eprintln!("preview: cannot open a window ({e}); run it from the desktop");
            std::process::exit(1);
        }
    };
    let Some(mut fonts) = Fonts::system() else {
        eprintln!("preview: cannot load the system fonts");
        std::process::exit(1);
    };
    let mut title = v.title();
    win.accept_drops();
    win.set_style(SEAMLESS);
    ui::sync_appearance();
    let mut side_drag: Option<(usize, i32, i32)> = None;
    while win.open {
        let wait = if v.missing_thumb(&win).is_some() { 0 } else { -1 };
        win.set_menus(&menus(&v));
        let Some(e) = win.next(wait).map(Event::shortcut) else {
            if let Some(i) = v.missing_thumb(&win) {
                v.make_thumb(&win, i);
                draw(&mut win, &mut fonts, &v);
                win.present();
            }
            continue;
        };
        let (_, side, content, _) = areas(&win, &v);
        match e {
            Event::Resize { .. } => {}
            Event::Close => break,
            Event::Open | Event::Drop { .. } => {
                let mut got = None;
                while let Some(p) = bramble_gui::window::opened() {
                    got = Some(p);
                }
                if let Some(p) = got {
                    v.open(Path::new(&p));
                }
            }
            Event::Key { key, mods } => {
                let cmd = mods & CMD != 0;
                match key {
                    Key::Char('=' | '+') if cmd => v.zoom_by(&win, content, 1.25),
                    Key::Char('-') if cmd => v.zoom_by(&win, content, 0.8),
                    Key::Char('0') if cmd => {
                        v.zoom = Some(v.actual());
                        v.pan = (0.0, 0.0);
                    }
                    Key::Char('9') if cmd => {
                        v.zoom = None;
                        v.pan = (0.0, 0.0);
                    }
                    Key::Char('r') if cmd => v.rotate(1),
                    Key::Char('l') if cmd => v.rotate(3),
                    Key::Char('i') if cmd => v.inspector = !v.inspector,
                    Key::Char('1') if cmd && mods & ALT != 0 => v.sidebar = false,
                    Key::Char('2') if cmd && mods & ALT != 0 => v.sidebar = !v.items.is_empty(),
                    Key::Right | Key::Char(' ') | Key::PageDown | Key::Down => v.page(1),
                    Key::Left | Key::PageUp | Key::Up => v.page(-1),
                    Key::Home => v.goto(0),
                    Key::End => v.goto(usize::MAX),
                    Key::Char('+' | '=') => v.zoom_by(&win, content, 1.25),
                    Key::Char('-') => v.zoom_by(&win, content, 0.8),
                    Key::Char('0') | Key::Esc => {
                        v.zoom = None;
                        v.pan = (0.0, 0.0);
                    }
                    Key::Char('1') => {
                        v.zoom = Some(v.actual());
                        v.pan = (0.0, 0.0);
                    }
                    _ => continue,
                }
            }
            Event::Wheel { x, y, dy } => {
                if side.w > 0 && x < side.x + side.w && y >= side.y {
                    let max = (v.items.len() as i32 * win.px(CELL) + win.px(20.0) - side.h).max(0);
                    v.side_scroll = (v.side_scroll - dy * win.px(40.0)).clamp(0, max);
                } else {
                    let k = v.scale(&win, content);
                    let tall = v.pic.as_ref().is_some_and(|p| p.shot.h as f32 * k > content.h as f32);
                    if tall {
                        v.pan.1 += dy as f32 * win.px(40.0) as f32;
                    } else if v.pic.as_ref().is_some_and(|p| p.doc.is_some()) {
                        v.page(if dy < 0 { 1 } else { -1 });
                    } else {
                        continue;
                    }
                }
            }
            Event::Down { x, y, clicks, .. } => {
                if y < win.px(TOOLBAR) {
                    match controls(&win).into_iter().find(|(_, r)| r.contains(x, y)).map(|(c, _)| c) {
                        Some(Ctl::Sidebar) => v.sidebar = !v.sidebar && !v.items.is_empty(),
                        Some(Ctl::ZoomOut) => v.zoom_by(&win, content, 0.8),
                        Some(Ctl::ZoomIn) => v.zoom_by(&win, content, 1.25),
                        Some(Ctl::Rotate) => v.rotate(3),
                        Some(Ctl::Inspector) => v.inspector = !v.inspector,
                        None => continue,
                    }
                } else if side.contains(x, y) {
                    let i = (y - side.y + v.side_scroll - win.px(4.0)) / win.px(CELL);
                    if i < 0 {
                        continue;
                    }
                    v.pick(i as usize);
                    side_drag = Some((i as usize, x, y));
                } else if content.contains(x, y) {
                    if clicks >= 2 {
                        v.zoom = if v.zoom.is_some() { None } else { Some(v.actual()) };
                        v.pan = (0.0, 0.0);
                    } else {
                        v.drag = Some((x, y, v.pan.0, v.pan.1));
                        continue;
                    }
                } else {
                    continue;
                }
            }
            Event::Move { x, y, held: true } => {
                if let Some((i, sx, sy)) = side_drag
                    && (x - sx).abs() + (y - sy).abs() > win.px(6.0)
                {
                    side_drag = None;
                    if let Some(Target::File(p)) = v.items.get(i).map(|it| &it.target) {
                        win.drag_files(&[&p.to_string_lossy()]);
                    }
                    continue;
                }
                let Some((sx, sy, px, py)) = v.drag else { continue };
                v.pan = (px + (x - sx) as f32, py + (y - sy) as f32);
            }
            Event::Up { .. } => {
                v.drag = None;
                side_drag = None;
                continue;
            }
            _ => continue,
        }
        if v.title() != title {
            title = v.title();
            win.set_title(&title);
        }
        draw(&mut win, &mut fonts, &v);
        win.present();
    }
}

fn menus(v: &Viewer) -> Vec<Menu> {
    let open = v.pic.is_some();
    vec![
        Menu::new(
            "View",
            vec![
                MenuItem::key("Zoom In", '=').enabled(open),
                MenuItem::key("Zoom Out", '-').enabled(open),
                MenuItem::key("Actual Size", '0').enabled(open),
                MenuItem::key("Zoom to Fit", '9').enabled(open),
                MenuItem::separator(),
                MenuItem::key("Show Inspector", 'i').checked(v.inspector),
            ],
        ),
        Menu::new("Tools", vec![MenuItem::key("Rotate Right", 'r').enabled(open), MenuItem::key("Rotate Left", 'l').enabled(open)]),
    ]
}
