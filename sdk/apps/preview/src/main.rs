mod pages;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use bramble_gui::ui::{self, Fonts, Rect, rounded, text_centered};
use bramble_gui::window::{ALT, CMD, Event, Key, Menu, MenuItem, SEAMLESS, Window};
use bramble_gui::{Face, Screen, image, rgb};
use hayro::hayro_syntax::Pdf;
use pages::{Job, Kind};

const MAX_FILE: u64 = 64 << 20;
const MAX_SIDE: u32 = 4096;
const IMAGES: [&str; 7] = ["png", "jpg", "jpeg", "bmp", "gif", "jpe", "pdf"];
const PDF_SCALE: f32 = 2.0;
const TOOLBAR: f32 = 44.0;
const SIDEBAR: f32 = 150.0;
const INSPECTOR: f32 = 240.0;
const THUMB: f32 = 104.0;
const CELL: f32 = 150.0;
const FULL_PIXELS: f32 = 4_200_000.0;
const POLL: i64 = 15;
const SETTLE_MS: u128 = 200;
const WHITE_PAGE: u32 = 0;
const THUMB_PAGE: u32 = 1;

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
    /// A GIF with more than one frame: the reader, and when the next frame is
    /// owed. Nothing else has one, and a picture that stops playing gives it up.
    motion: Option<Motion>,
}

/// An animated GIF on screen. One canvas, one frame at a time: the reader keeps
/// the file and decodes into the canvas when a frame comes due, so a hundred
/// frames cost the same heap as one.
struct Motion {
    gif: image::Player,
    /// When the frame after the one on screen is owed. Not a deadline to hold to
    /// precisely: a window that stops asking for it simply picks the picture up
    /// where it left off when it starts asking again.
    due: Instant,
}

struct Doc {
    page: usize,
    pages: usize,
    sizes: Vec<(f32, f32)>,
    work: pages::Renderer,
    store: pages::Store,
    tile: Option<(Job, Screen)>,
    asked_tile: Option<Job>,
    shown: Option<(usize, u32)>,
    told: usize,
    opened: Option<Instant>,
    settle: (u32, Instant),
    holding: bool,
    broken: Vec<(usize, String)>,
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

fn full_scale((w, h): (f32, f32), s: f32) -> f32 {
    s.min((FULL_PIXELS / (w * h)).sqrt()).min((pages::MAX_SIDE - 2) as f32 / w.max(h))
}

fn page_px((w, h): (f32, f32), s: f32) -> (i32, i32) {
    (((w * s).round() as i32).max(1), ((h * s).round() as i32).max(1))
}

fn load_pdf(path: &Path, data: Vec<u8>) -> Result<Picture, String> {
    let bytes = data.len() as u64;
    let pdf = Pdf::new(data).map_err(|e| format!("{} is not a readable PDF ({e:?})", path.display()))?;
    let pages = pdf.pages().len();
    if pages == 0 {
        return Err(format!("{} has no pages", path.display()));
    }
    let first = pages::size(pdf.pages(), 0).map_err(|e| format!("{}: {e}", path.display()))?;
    let sizes = (0..pages).map(|i| pages::size(pdf.pages(), i).unwrap_or(first)).collect();
    let doc = Doc { page: 0, pages, sizes, work: pages::Renderer::new(Arc::new(pdf)), store: pages::Store::default(), tile: None, asked_tile: None, shown: None, told: usize::MAX, opened: Some(Instant::now()), settle: (0, Instant::now()), holding: false, broken: Vec::new() };
    let source = (first.0.round() as u32, first.1.round() as u32);
    Ok(Picture { path: path.to_path_buf(), shot: Screen::new(1, 1, 0xFFFF_FFFF), source, format: "PDF document", bytes, doc: Some(doc), motion: None })
}

fn memory() -> String {
    fs::read_to_string("/proc/self/status").ok().and_then(|s| s.lines().find_map(|l| l.strip_prefix("VmRSS:").map(|m| format!(", {} in use", m.trim())))).unwrap_or_default()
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

/// The picture in a file, and the means to play it if it moves. A GIF is read
/// frame by frame rather than decoded whole, which is the only way a long one
/// fits; a GIF that turns out to hold a single frame is decoded as any other
/// still is, which is what makes it cost nothing new.
fn load(path: &Path) -> Result<Picture, String> {
    let data = read(path)?;
    if data.starts_with(b"%PDF") || path.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("pdf")) {
        return load_pdf(path, data);
    }
    if let Some(mut gif) = image::animate(&data, rgb(255, 255, 255), MAX_SIDE) {
        if let Some(step) = gif.play()
            && !gif.one()
        {
            let (w, h) = gif.size();
            let shot = Screen { w: w as i32, h: h as i32, px: gif.canvas().to_vec() };
            let motion = Motion { gif, due: Instant::now() + Duration::from_millis(u64::from(step.ms)) };
            return Ok(Picture { path: path.to_path_buf(), shot, source: (w, h), format: image::Format::Gif.name(), bytes: data.len() as u64, doc: None, motion: Some(motion) });
        }
    }
    let (shot, format, source) = decode(path, &data, MAX_SIDE)?;
    Ok(Picture { path: path.to_path_buf(), shot, source, format, bytes: data.len() as u64, doc: None, motion: None })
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
    /// Whether the window can be seen at all, which is not whether it is the one in
    /// front: a GIF behind another window is still a picture somebody might look at,
    /// and one that is minimised or hidden is not. From `Event::Shown`, and the answer
    /// to the second part is what the animation is there for: out of sight it stops
    /// dead, with no timer left to run.
    shown: bool,
    /// What the notice and the zoom pill covered last time the window was drawn,
    /// so a partial redraw knows to set them right underneath as well.
    mark: Option<Rect>,
}

impl Viewer {
    fn open(&mut self, path: &Path) {
        let asked = Instant::now();
        match load(path) {
            Ok(mut p) => {
                if let Some(d) = &mut p.doc {
                    d.opened = Some(asked);
                }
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

    fn size(&self) -> (f32, f32) {
        let Some(p) = &self.pic else { return (1.0, 1.0) };
        let Some(d) = &p.doc else { return (p.shot.w as f32, p.shot.h as f32) };
        self.logical(d.sizes[d.page])
    }

    fn logical(&self, (w, h): (f32, f32)) -> (f32, f32) {
        if self.turns % 2 == 1 { (h * PDF_SCALE, w * PDF_SCALE) } else { (w * PDF_SCALE, h * PDF_SCALE) }
    }

    fn fit_to(&self, win: &Window, area: Rect, (w, h): (f32, f32), doc: bool) -> f32 {
        let m = 2 * self.margin(win);
        ((area.w - m).max(16) as f32 / w).min((area.h - m).max(16) as f32 / h).min(if doc { 4.0 } else { 1.0 })
    }

    fn fit(&self, win: &Window, area: Rect) -> f32 {
        let Some(p) = &self.pic else { return 1.0 };
        self.fit_to(win, area, self.size(), p.doc.is_some())
    }

    fn targets(&self, win: &Window, area: Rect, size: (f32, f32)) -> (f32, f32) {
        let s = PDF_SCALE * self.scale(win, area);
        let full = full_scale(size, s);
        if full < s { (full_scale(size, PDF_SCALE * self.fit(win, area)), s) } else { (s, s) }
    }

    fn place(&self, win: &Window, area: Rect) -> Rect {
        let k = self.scale(win, area);
        let (w, h) = self.size();
        let dw = (w * k).max(1.0) as i32;
        let dh = (h * k).max(1.0) as i32;
        Rect::new(area.x + (area.w - dw) / 2 + self.pan.0 as i32, area.y + (area.h - dh) / 2 + self.pan.1 as i32, dw, dh)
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
        let Some(p) = &mut self.pic else { return };
        let Some(d) = &mut p.doc else { return };
        let index = index.min(d.pages - 1);
        if index == d.page {
            return;
        }
        d.page = index;
        d.tile = None;
        d.asked_tile = None;
        p.source = (d.sizes[index].0.round() as u32, d.sizes[index].1.round() as u32);
        self.error = d.broken.iter().find(|b| b.0 == index).map_or_else(String::new, |b| format!("page {}: {}", index + 1, b.1));
        self.zoom = None;
        self.pan = (0.0, 0.0);
    }

    fn rotate(&mut self, quarters: u8) {
        if let Some(p) = &mut self.pic {
            p.shot = turn(&p.shot, quarters);
            if let Some((_, t)) = p.doc.as_mut().and_then(|d| d.tile.as_mut()) {
                *t = turn(t, quarters);
            }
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
        let Target::File(f) = &it.target else { return None };
        if *f == p.path {
            return Some(fit_into(&p.shot, w, h));
        }
        let data = read(f).ok()?;
        Some(fit_into(&decode(f, &data, (w.max(h) * 2) as u32).ok()?.0, w, h))
    }

    fn visible(&self, win: &Window) -> std::ops::Range<usize> {
        let cell = win.px(CELL);
        let top = self.side_scroll / cell;
        let rows = (win.screen.h - win.px(TOOLBAR)) / cell + 2;
        top.max(0) as usize..(top + rows).max(0) as usize
    }

    fn missing_thumb(&self, win: &Window) -> Option<usize> {
        if !self.sidebar {
            return None;
        }
        self.visible(win).find(|&i| self.items.get(i).is_some_and(|it| matches!(it.target, Target::File(_)) && it.thumb.is_none() && !it.failed))
    }

    fn rendering(&self) -> bool {
        self.pic.as_ref().and_then(|p| p.doc.as_ref()).is_some_and(|d| d.holding || d.work.busy())
    }

    /// Whether there is a frame waiting to be shown, and the window to show it in.
    /// A picture turned sideways is held where it is: the canvas underneath it is
    /// not turned, and starting the spin again from the front is not worth the
    /// frames it would burn while nobody looks at it straight.
    fn playing(&self) -> bool {
        self.shown && self.turns == 0 && self.pic.as_ref().is_some_and(|p| p.motion.is_some())
    }

    /// The milliseconds until the next frame is owed, or None when nothing is
    /// moving and the loop can sleep until it is told otherwise.
    fn wake_ms(&self) -> Option<i64> {
        if !self.playing() {
            return None;
        }
        let due = self.pic.as_ref()?.motion.as_ref()?.due;
        Some(due.saturating_duration_since(Instant::now()).as_millis().max(1) as i64)
    }

    /// Show the frame that is due, and say which part of the picture moved, in
    /// picture pixels. None when nothing moved.
    fn play_next(&mut self) -> Option<image::Step> {
        if !self.playing() {
            return None;
        }
        let now = Instant::now();
        let p = self.pic.as_mut()?;
        let m = p.motion.as_mut()?;
        if now < m.due {
            return None;
        }
        let step = m.gif.play();
        let Some(step) = step else {
            // The last frame of the last pass, or the end of a damaged file: the
            // picture stands still and the reader, and the file with it, is gone.
            p.motion = None;
            return None;
        };
        m.due = now + Duration::from_millis(u64::from(step.ms));
        let (cw, ch) = (p.shot.w as usize, p.shot.h as usize);
        let (x0, y0) = (step.x as usize, step.y as usize);
        let (x1, y1) = ((step.x + step.w) as usize, (step.y + step.h) as usize);
        if x1 > cw || y1 > ch {
            return Some(step);
        }
        let canvas = m.gif.canvas();
        let px = &mut p.shot.px;
        for y in y0..y1 {
            let at = y * cw + x0;
            px[at..at + x1 - x0].copy_from_slice(&canvas[at..at + x1 - x0]);
        }
        Some(step)
    }

    fn sync(&mut self, win: &Window) -> bool {
        if self.pic.as_ref().is_none_or(|p| p.doc.is_none()) || win.screen.w < 16 || win.screen.h < 16 {
            return false;
        }
        let mut changed = self.collect(win);
        changed |= self.thumbs_from_store(win);
        let jobs = self.ask(win);
        if let Some(d) = self.pic.as_ref().and_then(|p| p.doc.as_ref()) {
            d.work.want(jobs);
        }
        self.show(win) || changed
    }

    fn collect(&mut self, win: &Window) -> bool {
        let tb = win.px(THUMB);
        let turns = self.turns;
        let Some(d) = self.pic.as_mut().and_then(|p| p.doc.as_mut()) else { return false };
        let mut changed = false;
        for done in d.work.take() {
            let j = done.job;
            let item = self.items.get_mut(j.page).filter(|it| it.target == Target::Page(j.page));
            let shot = match done.shot {
                Ok(s) => s,
                Err(e) => {
                    if j.kind == Kind::Thumb {
                        if let Some(it) = item {
                            it.failed = true;
                        }
                    } else {
                        println!("preview: page {} could not be drawn: {e}", j.page + 1);
                        if j.page == d.page {
                            self.error = format!("page {}: {e}", j.page + 1);
                        }
                        if !d.broken.iter().any(|b| b.0 == j.page) {
                            d.broken.push((j.page, e));
                        }
                    }
                    changed = true;
                    continue;
                }
            };
            match j.kind {
                Kind::Page => {
                    println!("preview: page {} drawn in {} ms at {}x{}{}{}", j.page + 1, done.ms, shot.w, shot.h, if j.page == d.page { "" } else { " ahead" }, memory());
                    if let Some(it) = item.filter(|it| it.thumb.is_none()) {
                        it.thumb = Some(turn(&fit_into(&shot, tb, tb), turns));
                        changed |= self.sidebar;
                    }
                    changed |= j.page == d.page;
                    d.store.put(j.page, j.scale, shot, d.page);
                }
                Kind::Thumb => {
                    if let Some(it) = item {
                        it.thumb = Some(turn(&fit_into(&shot, tb, tb), turns));
                        changed |= self.sidebar;
                    }
                }
                Kind::Area(_) => {
                    println!("preview: page {} detail drawn in {} ms at {}x{}{}", j.page + 1, done.ms, shot.w, shot.h, memory());
                    if j.page == d.page {
                        d.tile = Some((j, turn(&shot, turns)));
                        changed = true;
                    }
                }
            }
        }
        changed
    }

    fn thumbs_from_store(&mut self, win: &Window) -> bool {
        if !self.sidebar {
            return false;
        }
        let tb = win.px(THUMB);
        let turns = self.turns;
        let range = self.visible(win);
        let Some(d) = self.pic.as_mut().and_then(|p| p.doc.as_mut()) else { return false };
        let mut changed = false;
        for i in range {
            let Some(it) = self.items.get_mut(i) else { break };
            let Target::Page(n) = it.target else { continue };
            if it.thumb.is_none()
                && let Some(k) = d.store.best(n, 0.0)
            {
                it.thumb = Some(turn(&fit_into(&k.shot, tb, tb), turns));
                changed = true;
            }
        }
        changed
    }

    fn ask(&mut self, win: &Window) -> Vec<Job> {
        let (_, _, content, _) = areas(win, self);
        let Some(size) = self.pic.as_ref().and_then(|p| p.doc.as_ref()).map(|d| d.sizes[d.page]) else { return Vec::new() };
        let (full, s) = self.targets(win, content, size);
        let place = self.place(win, content);
        let tb = win.px(THUMB) as f32;
        let turns = self.turns;
        let range = if self.sidebar { self.visible(win) } else { 0..0 };
        let Some(d) = self.pic.as_mut().and_then(|p| p.doc.as_mut()) else { return Vec::new() };
        if d.settle.0 != s.to_bits() {
            d.settle = (s.to_bits(), Instant::now());
        }
        d.holding = d.settle.1.elapsed().as_millis() < SETTLE_MS && d.store.any(d.page);
        let hold = d.holding;
        let Some(d) = self.pic.as_ref().and_then(|p| p.doc.as_ref()) else { return Vec::new() };
        let mut jobs = Vec::new();
        let broken = |n: usize| d.broken.iter().any(|b| b.0 == n);
        if !hold && !broken(d.page) && !d.store.has(d.page, full) {
            jobs.push(Job { page: d.page, scale: full, kind: Kind::Page, urgent: true });
        }
        let mut tile = None;
        if !hold && !broken(d.page) && full < s {
            let (pw, ph) = page_px(size, s);
            let dims = if turns % 2 == 1 { (ph, pw) } else { (pw, ph) };
            let (x0, y0) = ((content.x - place.x).clamp(0, dims.0), (content.y - place.y).clamp(0, dims.1));
            let (x1, y1) = ((content.x + content.w - place.x).clamp(0, dims.0), (content.y + content.h - place.y).clamp(0, dims.1));
            let covers = |j: &Job| {
                let Kind::Area(a) = j.kind else { return false };
                let r = pages::turn_rect(a, (pw, ph), turns);
                j.page == d.page && j.scale.to_bits() == s.to_bits() && r[0] <= x0 && r[1] <= y0 && r[0] + r[2] >= x1 && r[1] + r[3] >= y1
            };
            if x1 > x0 && y1 > y0 && !d.tile.as_ref().is_some_and(|(j, _)| covers(j)) {
                let j = match d.asked_tile.filter(|j| covers(j)) {
                    Some(j) => j,
                    None => {
                        let (mx, my) = (content.w / 4, content.h / 4);
                        let (ax, ay) = ((x0 - mx).max(0), (y0 - my).max(0));
                        let (aw, ah) = ((x1 + mx).min(dims.0) - ax, (y1 + my).min(dims.1) - ay);
                        let area = pages::unturn([ax, ay, aw.min(pages::MAX_SIDE), ah.min(pages::MAX_SIDE)], dims, turns);
                        Job { page: d.page, scale: s, kind: Kind::Area(area), urgent: true }
                    }
                };
                jobs.push(j);
                tile = Some(j);
            }
        }
        for n in [d.page + 1, d.page.wrapping_sub(1)] {
            let Some(&sz) = d.sizes.get(n).filter(|_| !hold && !broken(n)) else { continue };
            let f = full_scale(sz, PDF_SCALE * self.fit_to(win, content, self.logical(sz), true));
            if !d.store.has(n, f) {
                jobs.push(Job { page: n, scale: f, kind: Kind::Page, urgent: false });
            }
        }
        for i in range {
            let Some(it) = self.items.get(i) else { break };
            if let Target::Page(n) = it.target
                && it.thumb.is_none()
                && !it.failed
            {
                let (w, h) = d.sizes[n];
                jobs.push(Job { page: n, scale: (tb / w).min(tb / h), kind: Kind::Thumb, urgent: false });
            }
        }
        if let Some(d) = self.pic.as_mut().and_then(|p| p.doc.as_mut())
            && tile.is_some()
        {
            d.asked_tile = tile;
        }
        jobs
    }

    fn show(&mut self, win: &Window) -> bool {
        let (_, _, content, _) = areas(win, self);
        let Some(size) = self.pic.as_ref().and_then(|p| p.doc.as_ref()).map(|d| d.sizes[d.page]) else { return false };
        let (full, _) = self.targets(win, content, size);
        let turns = self.turns;
        let Some(p) = self.pic.as_mut() else { return false };
        let Some(d) = p.doc.as_mut() else { return false };
        if d.told != d.page {
            println!("preview: page {} of {}{}", d.page + 1, d.pages, if d.store.has(d.page, full) { " (ready)" } else { "" });
            d.told = d.page;
        }
        let key = match d.store.best(d.page, full) {
            Some(k) => {
                let key = (d.page, k.scale.to_bits());
                if d.shown == Some(key) {
                    return false;
                }
                p.shot = turn(&k.shot, turns);
                key
            }
            None => {
                let thumb = self.items.get(d.page).filter(|it| it.target == Target::Page(d.page)).and_then(|it| it.thumb.as_ref());
                let key = (d.page, if thumb.is_some() { THUMB_PAGE } else { WHITE_PAGE });
                if d.shown == Some(key) {
                    return false;
                }
                p.shot = thumb.map_or_else(|| Screen::new(1, 1, 0xFFFF_FFFF), |t| Screen { w: t.w, h: t.h, px: t.px.clone() });
                key
            }
        };
        d.shown = Some(key);
        if key.1 > THUMB_PAGE
            && let Some(t) = d.opened.take()
        {
            let name = p.path.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
            println!("preview: opened {name} ({} pages) and showed page {} in {} ms", d.pages, d.page + 1, t.elapsed().as_millis());
        }
        true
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
    let b = win.px(if ui::glass() { 34.0 } else { 30.0 });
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

fn fit(face: &Face, size: f32, text: &str, width: i32) -> String {
    if face.measure(size, text) <= width {
        return text.to_string();
    }
    let mut chars: Vec<char> = text.chars().collect();
    while !chars.is_empty() {
        chars.pop();
        let t = format!("{}…", chars.iter().collect::<String>().trim_end());
        if face.measure(size, &t) <= width {
            return t;
        }
    }
    String::new()
}

fn draw(win: &mut Window, fonts: &mut Fonts, v: &Viewer) -> Option<Rect> {
    let u = win.scale;
    let px = |p: f32| (p * u + 0.5) as i32;
    let (bar, side, content, info) = areas(win, v);
    let ctl = controls(win);
    let k = v.scale(win, content);
    let place = v.place(win, content);
    let t = ui::theme();
    let s = &mut win.screen;
    let is_doc = v.pic.as_ref().is_some_and(|p| p.doc.is_some());
    let mark;
    s.fill(content.x, content.y, content.w, content.h, if is_doc { pal().backdrop } else { around() });
    match &v.pic {
        Some(p) => {
            let (x, y, dw, dh) = (place.x, place.y, place.w, place.h);
            if is_doc || dw < content.w || dh < content.h {
                let (x0, y0) = ((x - 1).max(content.x), (y - 1).max(content.y));
                let (x1, y1) = ((x + dw + 1).min(content.x + content.w), (y + dh + 2).min(content.y + content.h));
                if x1 > x0 && y1 > y0 {
                    s.fill(x0, y0, x1 - x0, y1 - y0, pal().shadow);
                }
            }
            if p.shot.w <= 1 && is_doc {
                let (x0, y0) = (x.max(content.x), y.max(content.y));
                let (x1, y1) = ((x + dw).min(content.x + content.w), (y + dh).min(content.y + content.h));
                if x1 > x0 && y1 > y0 {
                    s.fill(x0, y0, x1 - x0, y1 - y0, rgb(255, 255, 255));
                }
            } else {
                let kb = if !is_doc {
                    k
                } else if (p.shot.w - dw).abs() <= 1 && (p.shot.h - dh).abs() <= 1 {
                    1.0
                } else {
                    dw as f32 / p.shot.w as f32
                };
                draw_shot(s, &p.shot, x, y, kb, content);
            }
            if let Some(d) = &p.doc
                && let Some((j, tile)) = &d.tile
                && let Kind::Area(a) = j.kind
                && j.page == d.page
                && j.scale.to_bits() == (PDF_SCALE * k).to_bits()
            {
                let r = pages::turn_rect(a, page_px(d.sizes[d.page], j.scale), v.turns);
                draw_shot(s, tile, x + r[0], y + r[1], 1.0, content);
            }
        }
        None => {
            let msg = if v.error.is_empty() { "Open a picture or PDF from Files, or put one in your Pictures folder" } else { &v.error };
            text_centered(s, &mut fonts.regular, content, 13.0 * u, msg, t.dim);
        }
    }
    mark = overlays(s, fonts, v, content, u);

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
                let label = fit(&fonts.regular, small, &it.label, side.w - px(28.0));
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
    let glass = ui::glass();
    if glass {
        // The zoom pair shares a capsule; every other button has a round one.
        let of = |k: Ctl| ctl.iter().find(|(c, _)| *c == k).map(|(_, r)| *r);
        if let (Some(a), Some(b)) = (of(Ctl::ZoomOut), of(Ctl::ZoomIn)) {
            ui::capsule(s, cover(a, b), u);
        }
        for r in [Ctl::Rotate, Ctl::Inspector, Ctl::Sidebar].into_iter().filter_map(of) {
            ui::capsule(s, r, u);
        }
    }
    for (c, r) in &ctl {
        let on = (*c == Ctl::Sidebar && v.sidebar && !v.items.is_empty()) || (*c == Ctl::Inspector && v.inspector);
        let bg = if on { pal().picked } else if glass { ui::capsule_fill() } else { t.window };
        if on {
            rounded(s, *r, if glass { r.h as f32 / 2.0 } else { 6.0 * u }, bg);
        }
        let ink = if *c == Ctl::Sidebar && v.items.is_empty() { t.line } else { t.text };
        glyph(s, *c, *r, u, ink, bg, fonts);
    }
    let left = ctl.iter().find(|(c, _)| *c == Ctl::Sidebar).map_or(0, |(_, r)| r.x + r.w) + px(12.0);
    let right = ctl.iter().filter(|(c, _)| *c != Ctl::Sidebar).map(|(_, r)| r.x).min().unwrap_or(bar.w) - px(12.0);
    if let Some(p) = &v.pic {
        let name = p.path.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
        let name = fit(&fonts.bold, 12.5 * u, &name, right - left);
        s.text(&mut fonts.bold, left, px(19.0), 12.5 * u, &name, t.text);
        s.text(&mut fonts.regular, left, px(35.0), 10.5 * u, &v.subtitle(), t.dim);
    }
    mark
}

/// What shows around a picture that does not fill the window.
fn around() -> u32 {
    if ui::dark() { rgb(30, 30, 32) } else { rgb(236, 236, 238) }
}

/// A rectangle wide and tall enough to hold both.
fn cover(a: Rect, b: Rect) -> Rect {
    let (x0, y0) = (a.x.min(b.x), a.y.min(b.y));
    let (x1, y1) = ((a.x + a.w).max(b.x + b.w), (a.y + a.h).max(b.y + b.h));
    Rect::new(x0, y0, x1 - x0, y1 - y0)
}

/// The notice about what went wrong and the zoom pill, over the picture. What
/// they covered, so a redraw of one part of the window knows to lay that ground
/// down again rather than blend the same pill onto itself.
fn overlays(s: &mut Screen, fonts: &mut Fonts, v: &Viewer, content: Rect, u: f32) -> Option<Rect> {
    let px = |p: f32| (p * u + 0.5) as i32;
    let mut mark = None;
    if !v.error.is_empty() && v.pic.is_some() {
        let small = 11.0 * u;
        let tw = fonts.regular.measure(small, &v.error) + px(18.0);
        let r = Rect::new(content.x + (content.w - tw) / 2, content.y + content.h - px(32.0), tw, px(22.0));
        rounded(s, r, r.h as f32 / 2.0, 0xC000_0000);
        text_centered(s, &mut fonts.regular, r, small, &v.error, rgb(240, 240, 240));
        mark = Some(r);
    }
    if let Some(z) = v.zoom {
        let label = format!("{:.0}%", z / v.actual() * 100.0);
        let small = 11.0 * u;
        let tw = fonts.regular.measure(small, &label) + px(16.0);
        let r = Rect::new(content.x + content.w - tw - px(10.0), content.y + content.h - px(30.0), tw, px(20.0));
        rounded(s, r, r.h as f32 / 2.0, 0xB000_0000);
        text_centered(s, &mut fonts.regular, r, small, &label, rgb(240, 240, 240));
        mark = Some(mark.map_or(r, |m| cover(m, r)));
    }
    mark
}

/// Draw the band of the picture a GIF frame moved, and only that band: the rest
/// of the window is still what it was, and the window server is told so too.
fn repaint(win: &mut Window, fonts: &mut Fonts, v: &mut Viewer, step: image::Step) {
    let u = win.scale;
    let (_, _, content, _) = areas(win, v);
    let (place, k) = (v.place(win, content), v.scale(win, content));
    // Where the frame landed, in window pixels, grown by how far the sampling
    // can reach from it and held inside the picture's own rectangle.
    let pad = (1.0 / k).ceil() as i32 + 1;
    let (dx0, dy0) = (place.x + (step.x as f32 * k) as i32 - pad, place.y + (step.y as f32 * k) as i32 - pad);
    let (dx1, dy1) =
        (place.x + ((step.x + step.w) as f32 * k).ceil() as i32 + pad, place.y + ((step.y + step.h) as f32 * k).ceil() as i32 + pad);
    let (x0, y0) = (dx0.max(place.x).max(content.x).max(0), dy0.max(place.y).max(content.y).max(0));
    let (x1, y1) = (
        dx1.min(place.x + place.w).min(content.x + content.w).min(win.screen.w),
        dy1.min(place.y + place.h).min(content.y + content.h).min(win.screen.h),
    );
    if x1 <= x0 || y1 <= y0 {
        return;
    }
    let mut r = Rect::new(x0, y0, x1 - x0, y1 - y0);
    if let Some(m) = v.mark {
        // A picture smaller than the window does not reach under the pill, and a
        // pill blended onto itself gets darker with every frame.
        win.screen.fill(m.x, m.y, m.w, m.h, around());
        r = cover(r, m);
    }
    if let Some(p) = &v.pic {
        draw_shot(&mut win.screen, &p.shot, place.x, place.y, k, r);
    }
    let mark = overlays(&mut win.screen, fonts, v, content, u);
    v.mark = mark;
    if let Some(m) = mark {
        r = cover(r, m);
    }
    win.present_rect(r.x, r.y, r.w, r.h);
}

fn main() {
    let mut v = Viewer { pic: None, error: String::new(), zoom: None, pan: (0.0, 0.0), drag: None, turns: 0, sidebar: false, inspector: false, items: Vec::new(), side_scroll: 0, shown: true, mark: None };
    let start = std::env::args().nth(1).map(PathBuf::from).or_else(first_picture);
    if let Some(p) = &start {
        v.open(p);
    }
    let extra = if v.sidebar { SIDEBAR as i32 } else { 0 };
    let (iw, ih) = v.pic.as_ref().map_or((640, 440), |p| {
        let (w, h) = v.size();
        let (w, h) = if p.doc.is_some() { (w as i32 / 2, h as i32 / 2) } else { (w as i32, h as i32) };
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
    let mut dirty = false;
    while win.open {
        dirty |= v.sync(&win);
        if dirty && !win.more() {
            if v.title() != title {
                title = v.title();
                win.set_title(&title);
            }
            v.mark = draw(&mut win, &mut fonts, &v);
            win.present();
            dirty = false;
        }
        let wait = match (v.missing_thumb(&win).is_some(), v.rendering(), v.wake_ms()) {
            (true, _, _) => 0,
            (_, true, Some(ms)) => POLL.min(ms),
            (_, true, None) => POLL,
            (_, _, Some(ms)) => ms,
            (_, _, None) => -1,
        };
        win.set_menus(&menus(&v));
        let Some(e) = win.next(wait).map(Event::shortcut) else {
            if let Some(i) = v.missing_thumb(&win) {
                v.make_thumb(&win, i);
                dirty = true;
            }
            if let Some(step) = v.play_next() {
                repaint(&mut win, &mut fonts, &mut v, step);
            }
            continue;
        };
        let (_, side, content, _) = areas(&win, &v);
        match e {
            Event::Resize { .. } => {}
            Event::Focus(_) if ui::sync_appearance() => {}
            Event::Shown(on) => {
                v.shown = on;
                continue;
            }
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
                    let tall = v.pic.is_some() && v.size().1 * k > content.h as f32;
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
        dirty = true;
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
