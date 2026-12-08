use std::fs;
use std::path::{Path, PathBuf};

use bramble_gui::ui::{Fonts, Rect, text_centered};
use bramble_gui::window::{CMD, Event, Key, Window};
use bramble_gui::{Screen, image, rgb};
use hayro::hayro_interpret::InterpreterSettings;
use hayro::hayro_syntax::Pdf;
use hayro::vello_cpu::color::palette::css::WHITE;
use hayro::{PixmapSettings, RenderCache, RenderSettings};

const MAX_FILE: u64 = 64 << 20;
const MAX_SIDE: u32 = 4096;
const BACK: u32 = rgb(30, 30, 32);
const IMAGES: [&str; 7] = ["png", "jpg", "jpeg", "bmp", "gif", "jpe", "pdf"];
const PDF_SCALE: f32 = 2.0;

struct Picture {
    path: PathBuf,
    shot: Screen,
    source: (u32, u32),
    format: &'static str,
    doc: Option<Doc>,
}

struct Doc {
    pdf: Pdf,
    page: usize,
    pages: usize,
}

fn render_page(pdf: &Pdf, index: usize) -> Result<(Screen, (u32, u32)), String> {
    let pages = pdf.pages();
    let page = pages.get(index).ok_or("the page is missing")?;
    let (w, h) = page.render_dimensions();
    if !(w.is_finite() && h.is_finite()) || w < 1.0 || h < 1.0 {
        return Err(String::from("the page has no size"));
    }
    let k = PDF_SCALE.min(MAX_SIDE as f32 / w.max(h));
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
    let pdf = Pdf::new(data).map_err(|e| format!("{} is not a readable PDF ({e:?})", path.display()))?;
    let pages = pdf.pages().len();
    if pages == 0 {
        return Err(format!("{} has no pages", path.display()));
    }
    let (shot, source) = render_page(&pdf, 0).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(Picture { path: path.to_path_buf(), shot, source, format: "PDF", doc: Some(Doc { pdf, page: 0, pages }) })
}

struct Viewer {
    pic: Option<Picture>,
    error: String,
    zoom: Option<f32>,
    pan: (f32, f32),
    drag: Option<(i32, i32, f32, f32)>,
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

fn load(path: &Path) -> Result<Picture, String> {
    let meta = fs::metadata(path).map_err(|e| format!("{}: {e}", path.display()))?;
    if meta.len() > MAX_FILE {
        return Err(format!("{} is larger than 64 MB", path.display()));
    }
    let data = fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    if data.starts_with(b"%PDF") || path.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("pdf")) {
        return load_pdf(path, data);
    }
    let (format, w, h) = image::probe(&data).ok_or_else(|| format!("{} is not a PNG, JPEG, BMP or GIF picture", path.display()))?;
    let (ww, wh) = if w > MAX_SIDE || h > MAX_SIDE {
        let k = (w.max(h) as f32 / MAX_SIDE as f32).ceil() as u32;
        (w / k, h / k)
    } else {
        (0, 0)
    };
    let decoded = image::decode(&data, ww, wh).map_err(|e| format!("{}: {e}", path.display()))?;
    let shot = Screen::from_image(&decoded, rgb(255, 255, 255));
    Ok(Picture { path: path.to_path_buf(), shot, source: (w, h), format: format.name(), doc: None })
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

impl Viewer {
    fn open(&mut self, path: &Path) {
        match load(path) {
            Ok(p) => {
                self.pic = Some(p);
                self.error.clear();
            }
            Err(e) => {
                self.error = e;
            }
        }
        self.zoom = None;
        self.pan = (0.0, 0.0);
    }

    fn title(&self) -> String {
        match &self.pic {
            Some(p) => {
                let name = p.path.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
                match &p.doc {
                    Some(d) => format!("{name} — page {} of {}", d.page + 1, d.pages),
                    None => format!("{name} — {}×{} {}", p.source.0, p.source.1, p.format),
                }
            }
            None => String::from("Preview"),
        }
    }

    fn fit(&self, w: i32, h: i32) -> f32 {
        let Some(p) = &self.pic else { return 1.0 };
        (w as f32 / p.shot.w as f32).min(h as f32 / p.shot.h as f32).min(1.0)
    }

    fn scale(&self, w: i32, h: i32) -> f32 {
        self.zoom.unwrap_or_else(|| self.fit(w, h))
    }

    fn next(&mut self, step: i32) {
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
            self.next(step);
            return;
        };
        let want = d.page as i32 + step;
        if want < 0 || want >= d.pages as i32 {
            self.next(step.signum());
            return;
        }
        self.goto(want as usize);
    }

    fn goto(&mut self, index: usize) {
        let Some(p) = &mut self.pic else { return };
        let Some(d) = &mut p.doc else { return };
        let index = index.min(d.pages - 1);
        if index == d.page {
            return;
        }
        match render_page(&d.pdf, index) {
            Ok((shot, source)) => {
                d.page = index;
                p.shot = shot;
                p.source = source;
                self.error.clear();
            }
            Err(e) => self.error = format!("page {}: {e}", index + 1),
        }
        self.zoom = None;
        self.pan = (0.0, 0.0);
    }

    fn zoom_by(&mut self, k: f32, w: i32, h: i32) {
        let z = (self.scale(w, h) * k).clamp(0.05, 16.0);
        self.zoom = Some(z);
    }
}

fn draw(win: &mut Window, fonts: &mut Fonts, v: &Viewer) {
    let scale = win.scale;
    let px = |p: f32| (p * scale + 0.5) as i32;
    let (w, h) = (win.screen.w, win.screen.h);
    let s = &mut win.screen;
    s.fill(0, 0, w, h, BACK);
    let Some(p) = &v.pic else {
        let msg = if v.error.is_empty() { "Open a picture from Files, or put one in your Pictures folder" } else { &v.error };
        text_centered(s, &mut fonts.regular, Rect::new(0, 0, w, h), 13.0 * win.scale, msg, rgb(200, 200, 204));
        return;
    };
    let k = v.scale(w, h);
    let dw = (p.shot.w as f32 * k).max(1.0) as i32;
    let dh = (p.shot.h as f32 * k).max(1.0) as i32;
    let x = (w - dw) / 2 + v.pan.0 as i32;
    let y = (h - dh) / 2 + v.pan.1 as i32;
    let x0 = x.max(0);
    let y0 = y.max(0);
    let x1 = (x + dw).min(w);
    let y1 = (y + dh).min(h);
    for yy in y0..y1 {
        let sy = (((yy - y) as f32 + 0.5) / k) as i32;
        let sy = sy.clamp(0, p.shot.h - 1);
        let src = &p.shot.px[(sy * p.shot.w) as usize..((sy + 1) * p.shot.w) as usize];
        let row = &mut s.px[(yy * w) as usize..((yy + 1) * w) as usize];
        if k >= 1.0 || (k - 1.0).abs() < 0.001 {
            for xx in x0..x1 {
                let sx = ((((xx - x) as f32 + 0.5) / k) as i32).clamp(0, p.shot.w - 1);
                row[xx as usize] = src[sx as usize];
            }
        } else {
            let span = (1.0 / k).ceil() as i32;
            for xx in x0..x1 {
                let sx = ((((xx - x) as f32) / k) as i32).clamp(0, p.shot.w - 1);
                let mut acc = [0u32; 3];
                let mut n = 0;
                let mut q = sx;
                while q < (sx + span).min(p.shot.w) {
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
    if let Some(d) = &p.doc {
        let small = 11.0 * win.scale;
        let label = if v.error.is_empty() { format!("{} / {}", d.page + 1, d.pages) } else { v.error.clone() };
        let tw = fonts.regular.measure(small, &label) + px(18.0);
        let r = Rect::new((w - tw) / 2, h - px(30.0), tw, px(20.0));
        bramble_gui::ui::rounded(s, r, r.h as f32 / 2.0, 0xB000_0000);
        text_centered(s, &mut fonts.regular, r, small, &label, rgb(240, 240, 240));
    }
    if v.zoom.is_some() {
        let label = format!("{:.0}%", k * 100.0);
        let small = 11.0 * win.scale;
        let tw = fonts.regular.measure(small, &label) + px(14.0);
        let r = Rect::new(w - tw - px(10.0), h - px(30.0), tw, px(20.0));
        bramble_gui::ui::rounded(s, r, r.h as f32 / 2.0, 0xB000_0000);
        text_centered(s, &mut fonts.regular, r, small, &label, rgb(240, 240, 240));
    }
}

fn main() {
    let mut v = Viewer { pic: None, error: String::new(), zoom: None, pan: (0.0, 0.0), drag: None };
    let start = std::env::args().nth(1).map(PathBuf::from).or_else(first_picture);
    if let Some(p) = &start {
        v.open(p);
    }
    let (iw, ih) = v.pic.as_ref().map_or((640, 440), |p| ((p.shot.w + 40).clamp(320, 900), (p.shot.h + 40).clamp(240, 640)));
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
    while win.open {
        let Some(e) = win.next(-1) else { continue };
        let (w, h) = (win.screen.w, win.screen.h);
        match e {
            Event::Resize { .. } => {}
            Event::Close => break,
            Event::Key { key, mods } => match key {
                Key::Right | Key::Char(' ') | Key::PageDown | Key::Down => v.page(1),
                Key::Left | Key::PageUp | Key::Up => v.page(-1),
                Key::Home => v.goto(0),
                Key::End => v.goto(usize::MAX),
                Key::Char('+') | Key::Char('=') => v.zoom_by(1.25, w, h),
                Key::Char('-') => v.zoom_by(0.8, w, h),
                Key::Char('0') if mods & CMD != 0 => {
                    v.zoom = None;
                    v.pan = (0.0, 0.0);
                }
                Key::Char('1') => {
                    v.zoom = Some(1.0);
                    v.pan = (0.0, 0.0);
                }
                Key::Char('0') | Key::Esc => {
                    v.zoom = None;
                    v.pan = (0.0, 0.0);
                }
                _ => continue,
            },
            Event::Wheel { dy, .. } => v.zoom_by(if dy < 0 { 1.1 } else { 1.0 / 1.1 }, w, h),
            Event::Down { x, y, clicks, .. } => {
                if clicks >= 2 {
                    v.zoom = if v.zoom.is_some() { None } else { Some(1.0) };
                    v.pan = (0.0, 0.0);
                } else {
                    v.drag = Some((x, y, v.pan.0, v.pan.1));
                    continue;
                }
            }
            Event::Move { x, y, held: true } => {
                let Some((sx, sy, px, py)) = v.drag else { continue };
                v.pan = (px + (x - sx) as f32, py + (y - sy) as f32);
            }
            Event::Up { .. } => {
                v.drag = None;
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
