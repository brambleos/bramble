use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;

use bramble_gui::ui::{self, Fonts, Rect, rounded};
use bramble_gui::window::{CMD, Event, FULL, Key, Window};
use bramble_gui::{Screen, rgb};

use crate::look::{self, button, fit};

pub const VIDEO: [&str; 10] = ["mp4", "m4v", "mov", "mkv", "webm", "avi", "mpg", "mpeg", "ts", "ogv"];
pub const AUDIO: [&str; 10] = ["mp3", "m4a", "aac", "flac", "ogg", "oga", "opus", "wav", "aif", "aiff"];

const W: f32 = 640.0;
const H: f32 = 420.0;
const SIDE: f32 = 184.0;
const ROW: f32 = 26.0;
const SIDE_ROW: f32 = 28.0;
const BAND: f32 = 52.0;
const FOOT: f32 = 56.0;

pub fn kind(p: &Path) -> Option<bool> {
    let e = p.extension()?.to_str()?.to_lowercase();
    if VIDEO.contains(&e.as_str()) {
        Some(true)
    } else if AUDIO.contains(&e.as_str()) {
        Some(false)
    } else {
        None
    }
}

struct Entry {
    name: String,
    path: PathBuf,
    dir: bool,
    video: Option<bool>,
    size: u64,
}

pub enum Action {
    Nothing,
    Redraw,
    Open(PathBuf),
    Cancel,
}

#[derive(Clone, Copy, PartialEq)]
enum Press {
    Open,
    Cancel,
    Up,
}

pub struct Panel {
    pub win: Window,
    places: Vec<(String, Option<PathBuf>)>,
    place: usize,
    dir: Option<PathBuf>,
    entries: Vec<Entry>,
    sel: Option<usize>,
    scroll: i32,
    click: Option<(usize, Instant)>,
    press: Option<Press>,
    recent: Vec<PathBuf>,
}

fn home() -> PathBuf {
    PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| String::from("/")))
}

impl Panel {
    pub fn open(recent: &[PathBuf]) -> Result<Panel, i64> {
        let win = Window::open("Open", W as i32, H as i32 - 28)?;
        win.set_style(FULL);
        win.accept_drops();
        let h = home();
        let mut places: Vec<(String, Option<PathBuf>)> = Vec::new();
        let recent: Vec<PathBuf> = recent.iter().filter(|p| p.is_file()).cloned().collect();
        if !recent.is_empty() {
            places.push((String::from("Recents"), None));
        }
        for (label, sub) in [("Movies", "Movies"), ("Music", "Music"), ("Downloads", "Downloads"), ("Desktop", "Desktop"), ("Documents", "Documents")] {
            let p = h.join(sub);
            if p.is_dir() {
                places.push((String::from(label), Some(p)));
            }
        }
        places.push((String::from("Home"), Some(h.clone())));
        let docs = PathBuf::from("/System/Library/Documents");
        if docs.is_dir() {
            places.push((String::from("Bramble documents"), Some(docs)));
        }
        let mut p = Panel { win, places, place: 0, dir: None, entries: Vec::new(), sel: None, scroll: 0, click: None, press: None, recent };
        let first = p.places.iter().position(|(_, d)| d.as_ref().is_some_and(|d| fs::read_dir(d).map(|r| r.filter_map(|e| e.ok()).any(|e| kind(&e.path()).is_some())).unwrap_or(false))).unwrap_or(0);
        p.choose(first);
        Ok(p)
    }

    fn choose(&mut self, i: usize) {
        self.place = i.min(self.places.len().saturating_sub(1));
        let dir = self.places.get(self.place).and_then(|p| p.1.clone());
        self.show(dir);
    }

    fn show(&mut self, dir: Option<PathBuf>) {
        self.entries.clear();
        self.sel = None;
        self.scroll = 0;
        match &dir {
            None => {
                for p in &self.recent {
                    let size = fs::metadata(p).map(|m| m.len()).unwrap_or(0);
                    let name = p.file_name().map_or_else(|| p.display().to_string(), |n| n.to_string_lossy().into_owned());
                    self.entries.push(Entry { name, path: p.clone(), dir: false, video: kind(p), size });
                }
            }
            Some(d) => {
                let mut v: Vec<Entry> = fs::read_dir(d)
                    .map(|r| {
                        r.filter_map(|e| e.ok())
                            .filter(|e| !e.file_name().to_string_lossy().starts_with('.'))
                            .map(|e| {
                                let path = e.path();
                                let meta = fs::metadata(&path).ok();
                                let dir = meta.as_ref().is_some_and(|m| m.is_dir());
                                Entry { name: e.file_name().to_string_lossy().into_owned(), video: kind(&path), path, dir, size: meta.map_or(0, |m| m.len()) }
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                v.sort_by_key(|e| (!e.dir, e.name.to_lowercase()));
                self.entries = v;
            }
        }
        self.dir = dir;
        self.sel = self.entries.iter().position(|e| e.video.is_some());
    }

    fn u(&self) -> f32 {
        self.win.scale
    }

    fn p(&self, v: f32) -> i32 {
        (v * self.u()).round() as i32
    }

    fn list(&self) -> Rect {
        let s = &self.win.screen;
        Rect::new(self.p(SIDE), self.p(BAND), s.w - self.p(SIDE), s.h - self.p(BAND) - self.p(FOOT))
    }

    fn buttons(&self) -> (Rect, Rect, Rect) {
        let s = &self.win.screen;
        let (bw, bh) = (self.p(84.0), self.p(26.0));
        let y = s.h - self.p(FOOT) + (self.p(FOOT) - bh) / 2;
        let open = Rect::new(s.w - self.p(16.0) - bw, y, bw, bh);
        let cancel = Rect::new(open.x - self.p(10.0) - bw, y, bw, bh);
        let up = Rect::new(self.p(SIDE) + self.p(12.0), self.p(12.0), self.p(28.0), self.p(28.0));
        (open, cancel, up)
    }

    fn openable(&self) -> bool {
        self.sel.and_then(|i| self.entries.get(i)).is_some_and(|e| e.dir || e.video.is_some())
    }

    fn activate(&mut self) -> Action {
        let Some(e) = self.sel.and_then(|i| self.entries.get(i)) else { return Action::Nothing };
        if e.dir {
            let p = e.path.clone();
            self.show(Some(p));
            return Action::Redraw;
        }
        if e.video.is_some() { Action::Open(e.path.clone()) } else { Action::Nothing }
    }

    fn up(&mut self) -> Action {
        let Some(d) = self.dir.clone() else { return Action::Nothing };
        let Some(parent) = d.parent() else { return Action::Nothing };
        let name = d.file_name().map(|n| n.to_string_lossy().into_owned());
        self.show(Some(parent.to_path_buf()));
        if let Some(n) = name {
            self.sel = self.entries.iter().position(|e| e.name == n).or(self.sel);
        }
        Action::Redraw
    }

    fn reveal(&mut self) {
        let Some(i) = self.sel else { return };
        let row = self.p(ROW);
        let view = self.list().h;
        let top = i as i32 * row;
        if top < self.scroll {
            self.scroll = top;
        } else if top + row > self.scroll + view {
            self.scroll = top + row - view;
        }
    }

    pub fn event(&mut self, e: Event) -> Action {
        match e {
            Event::Close => Action::Cancel,
            Event::Resize { .. } | Event::Focus(_) => Action::Redraw,
            Event::Key { key, mods } => match key {
                Key::Esc => Action::Cancel,
                Key::Char('.') if mods & CMD != 0 => Action::Cancel,
                Key::Enter => self.activate(),
                Key::Back => self.up(),
                Key::Up if mods & CMD != 0 => self.up(),
                Key::Down if mods & CMD != 0 => self.activate(),
                Key::Up | Key::Down => {
                    let n = self.entries.len();
                    if n == 0 {
                        return Action::Nothing;
                    }
                    self.sel = Some(match (self.sel, key) {
                        (None, _) => 0,
                        (Some(i), Key::Up) => i.saturating_sub(1),
                        (Some(i), _) => (i + 1).min(n - 1),
                    });
                    self.reveal();
                    Action::Redraw
                }
                _ => Action::Nothing,
            },
            Event::Wheel { dy, .. } => {
                let max = (self.entries.len() as i32 * self.p(ROW) - self.list().h).max(0);
                self.scroll = (self.scroll - dy * self.p(ROW)).clamp(0, max);
                Action::Redraw
            }
            Event::Down { x, y, clicks, .. } => {
                let (open, cancel, up) = self.buttons();
                if open.contains(x, y) && self.openable() {
                    self.press = Some(Press::Open);
                    return Action::Redraw;
                }
                if cancel.contains(x, y) {
                    self.press = Some(Press::Cancel);
                    return Action::Redraw;
                }
                if up.contains(x, y) && self.dir.is_some() {
                    self.press = Some(Press::Up);
                    return Action::Redraw;
                }
                if x < self.p(SIDE) {
                    let top = self.p(BAND) + self.p(26.0);
                    if y >= top {
                        let i = ((y - top) / self.p(SIDE_ROW)) as usize;
                        if i < self.places.len() {
                            self.choose(i);
                            return Action::Redraw;
                        }
                    }
                    if y < self.p(BAND) {
                        self.win.begin_move();
                    }
                    return Action::Nothing;
                }
                let list = self.list();
                if list.contains(x, y) {
                    let i = ((y - list.y + self.scroll) / self.p(ROW)) as usize;
                    if i >= self.entries.len() {
                        self.sel = None;
                        return Action::Redraw;
                    }
                    let again = clicks >= 2 || self.click.is_some_and(|(j, t)| j == i && t.elapsed().as_millis() < 450);
                    self.sel = Some(i);
                    self.click = Some((i, Instant::now()));
                    if again {
                        self.click = None;
                        return self.activate();
                    }
                    return Action::Redraw;
                }
                if y < self.p(BAND) {
                    self.win.begin_move();
                }
                Action::Nothing
            }
            Event::Up { x, y, .. } => {
                let Some(p) = self.press.take() else { return Action::Nothing };
                let (open, cancel, up) = self.buttons();
                match p {
                    Press::Open if open.contains(x, y) => self.activate(),
                    Press::Cancel if cancel.contains(x, y) => Action::Cancel,
                    Press::Up if up.contains(x, y) => self.up(),
                    _ => Action::Redraw,
                }
            }
            _ => Action::Nothing,
        }
    }

    pub fn draw(&mut self, fonts: &mut Fonts) {
        let u = self.u();
        let p = |v: f32| (v * u).round() as i32;
        let dark = ui::dark();
        let t = *ui::theme();
        let side_bg = if dark { rgb(46, 46, 49) } else { rgb(236, 236, 239) };
        let main_bg = if dark { rgb(32, 32, 34) } else { rgb(255, 255, 255) };
        let list = self.list();
        let (open, cancel, upr) = self.buttons();
        let openable = self.openable();
        let s = &mut self.win.screen;
        let (w, h) = (s.w, s.h);
        s.clear(0, 0, w, h, main_bg);
        s.clear(0, 0, p(SIDE), h, side_bg);
        s.clear(p(SIDE), 0, 1, h, t.line);
        let head = 11.0 * u;
        ui::text(s, &mut fonts.bold, p(18.0), p(BAND) + p(6.0), head, "Places", t.dim);
        for (i, (label, dir)) in self.places.iter().enumerate() {
            let r = Rect::new(p(10.0), p(BAND) + p(26.0) + i as i32 * p(SIDE_ROW), p(SIDE) - p(20.0), p(SIDE_ROW) - p(2.0));
            if i == self.place {
                rounded(s, r, 6.0 * u, if dark { rgb(70, 70, 74) } else { rgb(214, 214, 219) });
            }
            let cy = r.y as f32 + r.h as f32 / 2.0;
            if dir.is_none() {
                clock_glyph(s, r.x as f32 + p(16.0) as f32, cy, 14.0 * u, ui::accent());
            } else {
                folder_glyph(s, r.x as f32 + p(16.0) as f32, cy, 15.0 * u, ui::accent());
            }
            let text = fit(&fonts.regular, 13.0 * u, label, r.w - p(40.0));
            let (asc, desc) = fonts.regular.metrics(13.0 * u);
            s.text(&mut fonts.regular, r.x + p(32.0), r.y + (r.h + asc - desc.abs()) / 2, 13.0 * u, &text, t.text);
        }
        let title = match &self.dir {
            None => String::from("Recents"),
            Some(d) => d.file_name().map_or_else(|| d.display().to_string(), |n| n.to_string_lossy().into_owned()),
        };
        let can_up = self.dir.as_ref().is_some_and(|d| d.parent().is_some());
        let ink = if can_up { t.text } else { t.line };
        if self.press == Some(Press::Up) {
            rounded(s, upr, 6.0 * u, if dark { rgb(60, 60, 64) } else { rgb(228, 228, 232) });
        }
        let (ux, uy) = upr.center();
        let k = 5.0 * u;
        ui::line(s, ux as f32 + k * 0.4, uy as f32 - k, ux as f32 - k * 0.6, uy as f32, 2.0 * u, ink);
        ui::line(s, ux as f32 - k * 0.6, uy as f32, ux as f32 + k * 0.4, uy as f32 + k, 2.0 * u, ink);
        let size = 15.0 * u;
        let title = fit(&fonts.bold, size, &title, w - upr.x - upr.w - p(24.0));
        let (asc, desc) = fonts.bold.metrics(size);
        s.text(&mut fonts.bold, upr.x + upr.w + p(10.0), p(26.0) + (asc - desc.abs()) / 2, size, &title, t.text);
        s.clear(p(SIDE) + 1, p(BAND) - 1, w - p(SIDE) - 1, 1, t.line);
        let row = p(ROW);
        let (asc, desc) = fonts.regular.metrics(13.0 * u);
        let first = (self.scroll / row.max(1)) as usize;
        let rows = (list.h / row.max(1)) as usize + 2;
        if self.entries.is_empty() {
            let msg = if self.dir.is_none() { "No recent files" } else { "This folder is empty" };
            ui::text_centered(s, &mut fonts.regular, list, 13.0 * u, msg, t.dim);
        }
        for i in first..(first + rows).min(self.entries.len()) {
            let e = &self.entries[i];
            let y = list.y + i as i32 * row - self.scroll;
            if y + row <= list.y || y >= list.y + list.h {
                continue;
            }
            let r = Rect::new(list.x + p(8.0), y, list.w - p(16.0), row);
            let picked = self.sel == Some(i);
            if picked {
                rounded(s, r, 5.0 * u, ui::accent());
            } else if i % 2 == 1 {
                rounded(s, r, 5.0 * u, if dark { rgb(38, 38, 41) } else { rgb(245, 245, 247) });
            }
            let usable = e.dir || e.video.is_some();
            let fg = if picked { look::WHITE } else if usable { t.text } else { t.dim };
            let cy = y as f32 + row as f32 / 2.0;
            let gx = r.x as f32 + p(14.0) as f32;
            match (e.dir, e.video) {
                (true, _) => folder_glyph(s, gx, cy, 15.0 * u, if picked { look::WHITE } else { ui::accent() }),
                (_, Some(true)) => film_glyph(s, gx, cy, 14.0 * u, if picked { look::WHITE } else { rgb(236, 96, 120) }),
                (_, Some(false)) => look::note_glyph(s, gx, cy, 14.0 * u, if picked { look::WHITE } else { rgb(150, 100, 230) }),
                _ => doc_glyph(s, gx, cy, 14.0 * u, fg),
            }
            let size_text = if e.dir { String::new() } else { human(e.size) };
            let sw = fonts.regular.measure(12.0 * u, &size_text);
            let name = fit(&fonts.regular, 13.0 * u, &e.name, r.w - p(40.0) - sw - p(24.0));
            let base = y + (row + asc - desc.abs()) / 2;
            let clip_top = list.y;
            if base - asc >= clip_top - 2 {
                s.text(&mut fonts.regular, r.x + p(30.0), base, 13.0 * u, &name, fg);
                s.text(&mut fonts.regular, r.x + r.w - p(10.0) - sw, base, 12.0 * u, &size_text, if picked { look::WHITE } else { t.dim });
            }
        }
        let foot = h - p(FOOT);
        s.clear(0, foot, w, p(FOOT), side_bg);
        s.clear(0, foot, w, 1, t.line);
        let hint = "Choose a movie or sound file";
        let (asc, desc) = fonts.regular.metrics(12.0 * u);
        s.text(&mut fonts.regular, p(18.0), foot + (p(FOOT) + asc - desc.abs()) / 2, 12.0 * u, hint, t.dim);
        button(s, fonts, cancel, "Cancel", false, u);
        if self.press == Some(Press::Cancel) {
            rounded(s, cancel, 6.0 * u, 0x22000000);
        }
        if openable {
            button(s, fonts, open, "Open", true, u);
            if self.press == Some(Press::Open) {
                rounded(s, open, 6.0 * u, 0x30000000);
            }
        } else {
            rounded(s, open, 6.0 * u, if dark { rgb(70, 70, 74) } else { rgb(226, 226, 230) });
            ui::text_centered(s, &mut fonts.regular, open, 13.0 * u, "Open", t.dim);
        }
        self.win.present();
    }
}

fn human(n: u64) -> String {
    if n >= 1 << 30 {
        format!("{:.1} GB", n as f64 / (1u64 << 30) as f64)
    } else if n >= 1 << 20 {
        format!("{:.1} MB", n as f64 / (1u64 << 20) as f64)
    } else if n >= 1 << 10 {
        format!("{} KB", n >> 10)
    } else {
        format!("{n} bytes")
    }
}

fn folder_glyph(s: &mut Screen, cx: f32, cy: f32, size: f32, color: u32) {
    let (w, h) = (size, size * 0.74);
    let (x, y) = (cx - w / 2.0, cy - h / 2.0);
    rounded(s, Rect::new(x as i32, y as i32, (w * 0.45) as i32, (h * 0.4) as i32), size * 0.1, color);
    rounded(s, Rect::new(x as i32, (y + h * 0.18) as i32, w as i32, (h * 0.82) as i32), size * 0.12, color);
    rounded(s, Rect::new(x as i32, (y + h * 0.36) as i32, w as i32, (h * 0.64) as i32), size * 0.12, ui::alpha(look::WHITE, 60));
}

fn film_glyph(s: &mut Screen, cx: f32, cy: f32, size: f32, color: u32) {
    let (w, h) = (size * 0.86, size);
    let r = Rect::new((cx - w / 2.0) as i32, (cy - h / 2.0) as i32, w as i32, h as i32);
    rounded(s, r, size * 0.14, color);
    let hole = (size * 0.12).max(1.0) as i32;
    for i in 0..4 {
        let y = r.y + (size * 0.12) as i32 + i * (r.h - (size * 0.24) as i32) / 3;
        s.clear(r.x + hole / 2, y, hole, hole, look::WHITE);
        s.clear(r.x + r.w - hole - hole / 2, y, hole, hole, look::WHITE);
    }
}

fn doc_glyph(s: &mut Screen, cx: f32, cy: f32, size: f32, color: u32) {
    let (w, h) = (size * 0.74, size);
    let r = Rect::new((cx - w / 2.0) as i32, (cy - h / 2.0) as i32, w as i32, h as i32);
    rounded(s, r, size * 0.1, ui::alpha(color, 70));
}

fn clock_glyph(s: &mut Screen, cx: f32, cy: f32, size: f32, color: u32) {
    let r = size / 2.0;
    ui::circle(s, cx, cy, r, color);
    ui::circle(s, cx, cy, r - (size * 0.12).max(1.2), ui::theme().window);
    let w = (size * 0.1).max(1.2);
    ui::line(s, cx, cy, cx, cy - r * 0.55, w, color);
    ui::line(s, cx, cy, cx + r * 0.42, cy + r * 0.2, w, color);
}
