use alloc::format;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;

use super::shelf::Shelf;
use super::ui::Key;
use super::{Kind, M, art, prefs, veil};
use crate::app;
use crate::gfx::font::{self, Face};
use crate::gfx::{Rect, Surface, rgba};
use crate::sync::SpinLock;
use crate::vfs;

const WHITE: u32 = 0xFFFF_FFFF;
const FOLDER_COLS: usize = 4;
const FOLDER_ROWS: usize = 3;
const NAME_MAX: usize = 32;
const OPEN_US: f32 = 250_000.0;
const CLOSE_US: f32 = 200_000.0;
const ZOOM: f32 = 0.1;
/// The most an animation moves on in one step: a frame and a half. The first
/// frame takes longer than the rest, and the curve is steepest at the start:
/// on the plain clock the second frame was already half way there.
const STEP_US: u64 = 25_000;
const DIM: u8 = 70;

#[derive(Clone, PartialEq, Debug)]
pub enum Launch {
    Builtin(Kind),
    App { path: String, window: bool },
}

pub enum Action {
    None,
    Close,
    Open(Launch),
}

pub struct Installed {
    pub title: String,
    pub path: String,
    pub window: bool,
    pub hidden: bool,
    pub group: Option<String>,
    pub stamp: (u64, u64, u64),
}

struct Item {
    name: String,
    lower: String,
    launch: Launch,
    icon: Arc<Surface>,
    mini: Arc<Surface>,
    group: Option<String>,
    own: bool,
}

struct Folder {
    name: String,
    apps: Vec<usize>,
    icon: Surface,
}

enum Entry {
    App(usize),
    Folder(Folder),
}

#[derive(Clone, Copy, PartialEq)]
enum Tile {
    Entry(usize),
    Item(usize),
}

#[derive(Clone, Copy, PartialEq)]
enum Target {
    None,
    Into(usize),
    Before(usize),
    End,
}

#[derive(Clone, Copy, PartialEq)]
enum Src {
    Top(usize),
    Folder(usize, usize),
    Loose(usize),
}

struct Drag {
    src: Src,
    target: Target,
    home: Option<(String, usize, usize)>,
}

struct Fold {
    blurred: Surface,
    panel: Surface,
    at: Rect,
    from: Rect,
    opening: bool,
    start: u64,
    last: u64,
    start_pos: f32,
    pos: f32,
    shown: f32,
    made_us: u64,
    frames: Vec<u32>,
}

struct Show {
    opening: bool,
    start: u64,
    last: u64,
    from: f32,
    pos: f32,
    shown: f32,
    frames: Vec<u32>,
    done: bool,
    under: Under,
}

enum Under {
    Live,
    Desk,
    Cover(Surface),
}

struct Open {
    entry: usize,
    page: usize,
    pages: usize,
    panel: Rect,
    title: Rect,
    cells: Vec<Rect>,
    dots: Vec<Rect>,
    hover: Option<usize>,
    pressed: Option<usize>,
    sel: usize,
    rename: Option<String>,
    outside: bool,
}

pub struct Launchpad {
    grid: Surface,
    still: Surface,
    backdrop: Arc<Surface>,
    items: Vec<Item>,
    entries: Vec<Entry>,
    query: String,
    shown: Vec<Tile>,
    cells: Vec<Rect>,
    dots: Vec<Rect>,
    page: usize,
    pages: usize,
    sel: usize,
    hover: Option<usize>,
    pressed: Option<usize>,
    press_at: (i32, i32),
    icon: i32,
    folder: Option<Open>,
    drag: Option<Drag>,
    drag_start: Option<(Surface, i32, i32)>,
    fold: Option<Fold>,
    frost_spare: Surface,
    damage: Option<Rect>,
    show: Show,
    spans: Vec<(i32, i32)>,
    serial: u64,
    stocked: Option<(usize, usize)>,
    spec: String,
    size: (i32, i32),
    pub whole: bool,
    faded: bool,
}

struct Head {
    path: String,
    stamp: (u64, u64, u64),
    head: Option<Arc<Vec<u8>>>,
}

static HEADS: SpinLock<Vec<Head>> = SpinLock::new(Vec::new());

fn stamp(path: &str) -> Option<(u64, u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    let m = std::fs::metadata(path).ok().filter(|m| !m.is_dir())?;
    Some(((m.mtime().max(0) as u64) * 1_000_000_000 + m.mtime_nsec().max(0) as u64, m.len(), m.ino()))
}

pub fn head(path: &str) -> Option<Arc<Vec<u8>>> {
    head_at(path, stamp(path)?)
}

fn head_at(path: &str, stamp: (u64, u64, u64)) -> Option<Arc<Vec<u8>>> {
    if let Some(h) = HEADS.lock().iter().find(|h| h.path == path && h.stamp == stamp) {
        return h.head.clone();
    }
    let head = app::manifest_head(path).map(Arc::new);
    let mut heads = HEADS.lock();
    heads.retain(|h| h.path != path);
    heads.push(Head { path: String::from(path), stamp, head: head.clone() });
    head
}

fn peek(path: &str, stamp: (u64, u64, u64)) -> Option<Installed> {
    let head = head_at(path, stamp)?;
    let perms = app::manifest_value(&head, "permissions").unwrap_or_default();
    Some(Installed {
        title: app::display_name(&head, path),
        path: String::from(path),
        window: perms.split(',').any(|p| p.trim() == "window"),
        hidden: app::manifest_value(&head, "launchpad").is_some_and(|v| v == "no"),
        group: app::manifest_value(&head, "group").filter(|g| app::group_name(g)),
        stamp,
    })
}

pub fn folders(home: Option<&str>) -> Vec<String> {
    let mut dirs: Vec<String> = alloc::vec![String::from("/System/Applications"), String::from("/Applications"), String::from(vfs::PACKAGES)];
    if let Some(h) = home {
        dirs.push(format!("{}/Applications", h.trim_end_matches('/')));
    }
    dirs
}

pub fn apps(home: Option<&str>) -> Vec<Installed> {
    let mut found: Vec<Installed> = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    for dir in folders(home) {
        let mut names: Vec<String> = std::fs::read_dir(&dir)
            .map(|d| d.filter_map(Result::ok).filter(|e| e.file_type().is_ok_and(|t| !t.is_dir())).map(|e| e.file_name().to_string_lossy().into_owned()).filter(|n| n.ends_with(".app")).collect())
            .unwrap_or_default();
        names.sort();
        for name in names {
            let path = format!("{}/{}", dir.trim_end_matches('/'), name);
            let Some(a) = stamp(&path).and_then(|st| peek(&path, st)) else { continue };
            seen.push(path);
            if found.iter().any(|f| f.title == a.title) {
                continue;
            }
            found.push(a);
        }
    }
    HEADS.lock().retain(|h| seen.contains(&h.path));
    found.sort_by_key(|f| f.title.to_lowercase());
    found
}

pub fn installed(home: Option<&str>) -> Vec<(String, String, bool)> {
    apps(home).into_iter().map(|a| (a.title, a.path, a.window)).collect()
}

pub fn sizes(m: &M) -> (i32, i32) {
    let icon = m.p(76.0);
    let inner = icon - 2 * (icon / 12);
    (icon, (inner - 2 * (inner * 14 / 100) - 2 * (inner * 5 / 100)) / 3)
}

pub fn backdrop(soft: &bramble_draw::art::Soft, w: i32, h: i32) -> Surface {
    let mut b = Surface::new(w, h, 0xFF00_0000);
    let bands = super::bands(&[b.bounds()], crate::pool::online());
    let out = super::Shared(&mut b as *mut Surface as *const Surface);
    crate::pool::parallel(bands.len(), &|i| {
        let s = unsafe { &mut *(out.get() as *mut Surface) };
        soft.paint(s, 0, 0, bands[i], bramble_draw::art::FROSTED);
        s.blend_fill(bands[i], rgba(0, 0, 0, DIM));
    });
    b
}

/// Move `start` on by whatever the step since `last` ran over [`STEP_US`].
fn steady(start: &mut u64, last: &mut u64, now: u64) {
    if *last != 0 {
        *start += now.saturating_sub(*last).saturating_sub(STEP_US);
    }
    *last = now;
}

fn copy(s: &Surface) -> Surface {
    Surface { w: s.w, h: s.h, px: s.px.clone() }
}

fn storable(name: &str) -> bool {
    !name.is_empty() && !name.contains(['|', ';', '\n', '\r'])
}

fn fit(name: &str, size: f32, width: i32) -> String {
    let mut shown = String::from(name);
    while font::measure(Face::Regular, size, &shown) > width && shown.chars().count() > 2 {
        shown.pop();
        while shown.ends_with(' ') {
            shown.pop();
        }
        shown.truncate(shown.trim_end_matches('…').len());
        shown.push('…');
    }
    shown
}

impl Launchpad {
    pub fn new(m: &M, backdrop: Arc<Surface>, shelf: Option<&Shelf>) -> Self {
        let (w, h) = (backdrop.w, backdrop.h);
        let mut l = Self {
            grid: Surface::new(w, h, 0),
            still: Surface::new(w, h, 0xFF00_0000),
            backdrop,
            items: Vec::new(),
            entries: Vec::new(),
            query: String::new(),
            shown: Vec::new(),
            cells: Vec::new(),
            dots: Vec::new(),
            page: 0,
            pages: 1,
            sel: 0,
            hover: None,
            pressed: None,
            press_at: (0, 0),
            icon: sizes(m).0,
            folder: None,
            drag: None,
            drag_start: None,
            fold: None,
            frost_spare: Surface::new(1, 1, 0),
            damage: None,
            show: Show { opening: false, start: 0, last: 0, from: 0.0, pos: 0.0, shown: 0.0, frames: Vec::new(), done: true, under: Under::Live },
            spans: Vec::new(),
            serial: 0,
            stocked: None,
            spec: String::new(),
            size: (w, h),
            whole: false,
            faded: false,
        };
        l.stock(m, shelf);
        l.spans = veil::spans(&l.grid);
        l
    }

    fn stock(&mut self, m: &M, shelf: Option<&Shelf>) {
        self.items = shelf
            .map(|s| s.cards.iter().map(|c| Item { name: c.name.clone(), lower: c.name.to_lowercase(), launch: c.launch.clone(), icon: c.icon.clone(), mini: c.mini.clone(), group: c.group.clone(), own: c.own }).collect())
            .unwrap_or_default();
        self.serial = shelf.map_or(0, |s| s.serial);
        self.stocked = shelf.map(|s| (s.builtin, s.hidden));
        self.spec = prefs::get().launchpad;
        self.entries = self.layout(&self.spec);
        for i in 0..self.entries.len() {
            self.refresh_folder(i);
        }
        self.filter();
        self.draw(m);
    }

    fn log_open(&self, m: &M) {
        let Some((builtin, hidden)) = self.stocked else { return };
        let icons = self.items.iter().filter(|i| i.own).count();
        let folders = self.entries.iter().filter(|e| matches!(e, Entry::Folder(_))).count();
        crate::println!("launchpad: {} apps, {} installed, {icons} with their own icons, {folders} folders, {hidden} hidden", self.items.len(), self.items.len() - builtin);
        self.log_tiles(m);
    }

    pub fn serial(&self) -> u64 {
        self.serial
    }

    pub fn stocked(&self) -> bool {
        self.stocked.is_some()
    }

    pub fn fits(&self, m: &M, serial: u64, w: i32, h: i32) -> bool {
        self.icon == sizes(m).0 && self.size == (w, h) && self.serial == serial && self.stocked.is_some() && self.spec == prefs::get().launchpad
    }

    pub fn restock(&mut self, m: &M, shelf: &Shelf) -> bool {
        if self.folder.is_some() || self.fold.is_some() || self.drag.is_some() || self.pressed.is_some() {
            return false;
        }
        self.hover = None;
        self.stock(m, Some(shelf));
        if self.show.opening {
            self.log_open(m);
        } else {
            self.spans = veil::spans(&self.grid);
        }
        true
    }

    fn fresh(&self) -> bool {
        self.query.is_empty() && self.page == 0 && self.sel == 0 && self.hover.is_none() && self.pressed.is_none() && self.folder.is_none() && self.fold.is_none() && self.drag.is_none() && self.drag_start.is_none()
    }

    pub fn shed(&mut self) {
        self.still = Surface::new(1, 1, 0xFF00_0000);
        self.frost_spare = Surface::new(1, 1, 0);
    }

    pub fn reset(&mut self, m: &M) {
        if self.fresh() {
            return;
        }
        self.query.clear();
        self.hover = None;
        self.pressed = None;
        self.folder = None;
        self.drop_fold();
        self.drag = None;
        self.drag_start = None;
        self.filter();
        self.draw(m);
        self.spans = veil::spans(&self.grid);
    }

    pub fn open(&mut self, m: &M, backdrop: Arc<Surface>, level: f32, desk: Option<&Surface>) {
        self.backdrop = backdrop;
        self.reset(m);
        if self.spans.is_empty() {
            self.spans = veil::spans(&self.grid);
        }
        let level = level.clamp(0.0, 1.0);
        let from = 1.0 - (1.0 - level).cbrt();
        let under = match desk.filter(|d| level <= 0.0 && (d.w, d.h) == self.size) {
            Some(d) => {
                if (self.still.w, self.still.h) != (d.w, d.h) {
                    self.still = Surface::new(d.w, d.h, 0);
                }
                self.still.copy_from(d, 0, 0, d.bounds());
                Under::Desk
            }
            None => Under::Live,
        };
        self.show = Show { opening: true, start: 0, last: 0, from, pos: from, shown: level, frames: Vec::new(), done: false, under };
        self.damage = Some(self.grid.bounds());
        self.log_open(m);
    }

    fn log_tiles(&self, m: &M) {
        let tiles: Vec<String> = self
            .cells
            .iter()
            .zip(&self.shown)
            .map(|(r, &t)| format!("{}@{},{}", self.tile_name(t), r.x + m.p(8.0) + self.icon / 2, r.y + m.p(6.0) + self.icon / 2))
            .collect();
        crate::println!("launchpad: tiles {}", tiles.join("; "));
    }

    fn layout(&self, spec: &str) -> Vec<Entry> {
        let mut used = alloc::vec![false; self.items.len()];
        let take = |name: &str, used: &mut Vec<bool>| -> Option<usize> {
            let i = self.items.iter().enumerate().position(|(i, it)| !used[i] && it.name == name)?;
            used[i] = true;
            Some(i)
        };
        let mut entries = Vec::new();
        for part in spec.split(';').map(str::trim).filter(|p| !p.is_empty()) {
            if let Some((name, rest)) = part.split_once('|') {
                let apps: Vec<usize> = rest.split('|').filter_map(|n| take(n.trim(), &mut used)).collect();
                if !apps.is_empty() && storable(name.trim()) {
                    entries.push(Entry::Folder(Folder { name: String::from(name.trim()), apps, icon: Surface::new(0, 0, 0) }));
                }
            } else if let Some(i) = take(part, &mut used) {
                entries.push(Entry::App(i));
            }
        }
        for i in 0..self.items.len() {
            if used[i] {
                continue;
            }
            match &self.items[i].group {
                Some(g) => match entries.iter_mut().find_map(|e| match e {
                    Entry::Folder(f) if f.name == *g => Some(f),
                    _ => None,
                }) {
                    Some(f) => f.apps.push(i),
                    None => entries.push(Entry::Folder(Folder { name: g.clone(), apps: alloc::vec![i], icon: Surface::new(0, 0, 0) })),
                },
                None => entries.push(Entry::App(i)),
            }
        }
        entries
    }

    fn save(&mut self) {
        let spec: Vec<String> = self
            .entries
            .iter()
            .filter_map(|e| match e {
                Entry::App(i) => Some(self.items[*i].name.clone()).filter(|n| storable(n)),
                Entry::Folder(f) => {
                    let names: Vec<&str> = f.apps.iter().map(|&i| self.items[i].name.as_str()).filter(|n| storable(n)).collect();
                    (!names.is_empty()).then(|| format!("{}|{}", f.name, names.join("|")))
                }
            })
            .collect();
        let spec = spec.join(";");
        self.spec.clone_from(&spec);
        prefs::update(|p| p.launchpad = spec);
    }

    fn refresh_folder(&mut self, e: usize) {
        let n = self.icon;
        let Some(Entry::Folder(f)) = self.entries.get(e) else { return };
        let mut s = Surface::new(n, n, 0);
        let r = Rect::new(0, 0, n, n).grow(-(n / 12));
        s.rounded(r, art::squircle_radius(r.w as f32), rgba(255, 255, 255, 70));
        s.rounded_border(r, art::squircle_radius(r.w as f32), 1.0, rgba(255, 255, 255, 60));
        let pad = r.w * 14 / 100;
        let gap = r.w * 5 / 100;
        let bounds = s.bounds();
        for (k, &i) in f.apps.iter().take(9).enumerate() {
            let mini = &self.items[i].mini;
            let (c, row) = ((k % 3) as i32, (k / 3) as i32);
            s.blit(mini, r.x + pad + c * (mini.w + gap), r.y + pad + row * (mini.h + gap), bounds);
        }
        if let Some(Entry::Folder(f)) = self.entries.get_mut(e) {
            f.icon = s;
        }
    }

    pub fn erase(&mut self, all: bool) {
        super::spotlight::erase(&mut self.query, all);
        self.filter();
    }

    fn filter(&mut self) {
        let q = self.query.trim().to_lowercase();
        if q.is_empty() {
            self.shown = (0..self.entries.len()).map(Tile::Entry).collect();
        } else {
            let mut hits: Vec<usize> = (0..self.items.len()).filter(|&i| self.items[i].lower.contains(&q)).collect();
            hits.sort_by_key(|&i| (!self.items[i].lower.starts_with(&q), i));
            self.shown = hits.into_iter().map(Tile::Item).collect();
        }
        self.sel = 0;
        self.page = 0;
    }

    fn tile_icon(&self, t: Tile) -> &Surface {
        match t {
            Tile::Item(i) => &self.items[i].icon,
            Tile::Entry(e) => match &self.entries[e] {
                Entry::App(i) => &self.items[*i].icon,
                Entry::Folder(f) => &f.icon,
            },
        }
    }

    fn tile_name(&self, t: Tile) -> &str {
        match t {
            Tile::Item(i) => &self.items[i].name,
            Tile::Entry(e) => match &self.entries[e] {
                Entry::App(i) => &self.items[*i].name,
                Entry::Folder(f) => &f.name,
            },
        }
    }

    fn grid(&self, m: &M) -> (Rect, i32, i32, i32, i32) {
        let b = self.grid.bounds();
        let top = m.p(110.0);
        let bottom = m.p(120.0);
        let cw = m.p(150.0);
        let ch = m.p(132.0);
        let cols = ((b.w - m.p(120.0)) / cw).clamp(1, 7);
        let rows = ((b.h - top - bottom) / ch).clamp(1, 5);
        let gw = cols * cw;
        let area = Rect::new((b.w - gw) / 2, top, gw, rows * ch);
        (area, cols, rows, cw, ch)
    }

    fn per_page(&self, m: &M) -> usize {
        let (_, cols, rows, _, _) = self.grid(m);
        (cols * rows) as usize
    }

    fn draw_tile(&self, s: &mut Surface, m: &M, cell: Rect, t: Tile, (lit, pressed, into): (bool, bool, bool)) -> Rect {
        let b = s.bounds();
        let ix = cell.x + (cell.w - self.icon) / 2;
        let iy = cell.y + m.p(8.0);
        let label = m.font * 0.95;
        let (lasc, _) = font::metrics(Face::Regular, label);
        if into {
            let r = Rect::new(ix, iy, self.icon, self.icon).grow(m.p(6.0) - self.icon / 12);
            s.rounded(r, art::squircle_radius(r.w as f32), rgba(255, 255, 255, 90));
        } else if lit {
            s.rounded(Rect::new(ix - m.p(8.0), iy - m.p(6.0), self.icon + m.p(16.0), self.icon + m.p(12.0)), m.f(16.0), rgba(255, 255, 255, 40));
        }
        s.blit(self.tile_icon(t), ix, iy, b);
        if pressed {
            let r = Rect::new(ix, iy, self.icon, self.icon).grow(-(self.icon / 12));
            s.rounded(r, art::squircle_radius(r.w as f32), rgba(0, 0, 0, 80));
        }
        let shown = fit(self.tile_name(t), label, cell.w - m.p(12.0));
        let tw = font::measure(Face::Regular, label, &shown);
        let ly = iy + self.icon + m.p(8.0) + lasc;
        font::draw(s, (cell.x + (cell.w - tw) / 2) as f32 + m.f(0.5), ly + m.p(1.0), Face::Regular, label, &shown, rgba(0, 0, 0, 120), b);
        font::draw(s, (cell.x + (cell.w - tw) / 2) as f32, ly, Face::Regular, label, &shown, WHITE, b);
        Rect::new(ix - m.p(8.0), iy - m.p(6.0), self.icon + m.p(16.0), self.icon + m.p(16.0) + lasc * 2)
    }

    fn dragged(&self) -> Option<Src> {
        self.drag.as_ref().map(|d| d.src)
    }

    pub fn draw(&mut self, m: &M) {
        if self.folder.is_some() && self.fold.is_some() {
            self.draw_panel(m);
            return;
        }
        let (area, cols, _, cw, ch) = self.grid(m);
        let per = self.per_page(m);
        self.pages = self.shown.len().div_ceil(per).max(1);
        self.page = self.page.min(self.pages - 1);
        let b = self.grid.bounds();
        let mut s = core::mem::replace(&mut self.grid, Surface::new(0, 0, 0));
        s.fill(b, 0);
        let fw = m.p(240.0);
        let fh = m.p(30.0);
        let field = Rect::new((b.w - fw) / 2, m.p(44.0), fw, fh);
        s.rounded(field, fh as f32 / 2.0, rgba(255, 255, 255, 46));
        s.rounded_border(field, fh as f32 / 2.0, 1.0, rgba(255, 255, 255, 70));
        let (cx, cy, r) = (field.x as f32 + m.f(16.0), field.y as f32 + fh as f32 / 2.0 - m.f(1.0), m.f(5.5));
        super::ui::search_glass(&mut s, cx, cy, r, m.f(1.6), rgba(255, 255, 255, 200));
        let (asc, desc) = font::metrics(Face::Regular, m.font);
        let base = field.y + (fh + asc - desc) / 2;
        let tx = field.x + m.p(30.0);
        let clip = Rect::new(tx, field.y, field.w - m.p(40.0), fh);
        if self.query.is_empty() {
            font::draw(&mut s, tx as f32, base, Face::Regular, m.font, "Search", rgba(255, 255, 255, 170), clip);
        } else {
            let end = font::draw(&mut s, tx as f32, base, Face::Regular, m.font, &self.query, WHITE, clip);
            s.fill(Rect::new(end as i32 + 1, base - asc, m.p(1.5).max(1), asc + desc.max(0)), WHITE);
        }
        self.cells.clear();
        let start = self.page * per;
        let end = (start + per).min(self.shown.len());
        let target = self.drag.as_ref().map_or(Target::None, |d| d.target);
        let dragged = self.dragged();
        let folder_open = self.folder.is_some();
        for (n, &t) in self.shown[start..end].iter().enumerate() {
            let (col, row) = (n as i32 % cols, n as i32 / cols);
            let cell = Rect::new(area.x + col * cw, area.y + row * ch, cw, ch);
            let at = start + n;
            let hidden = matches!((dragged, t), (Some(Src::Top(e)), Tile::Entry(f)) if e == f);
            if hidden {
                let ix = cell.x + (cw - self.icon) / 2;
                let iy = cell.y + m.p(8.0);
                self.cells.push(Rect::new(ix - m.p(8.0), iy - m.p(6.0), self.icon + m.p(16.0), self.icon + m.p(30.0)));
                continue;
            }
            let lit = !folder_open && self.drag.is_none() && (self.hover == Some(at) || (!self.query.is_empty() && at == self.sel));
            let into = target == Target::Into(at);
            if target == Target::Before(at) {
                s.rounded(Rect::new(cell.x - m.p(2.0), cell.y + m.p(10.0), m.p(4.0), self.icon), m.f(2.0), rgba(255, 255, 255, 200));
            }
            let rect = self.draw_tile(&mut s, m, cell, t, (lit, !folder_open && self.pressed == Some(at) && self.drag.is_none(), into));
            self.cells.push(rect);
        }
        if target == Target::End && end == self.shown.len() {
            let n = (end - start) as i32;
            let cell = Rect::new(area.x + (n % cols) * cw, area.y + (n / cols) * ch, cw, ch);
            s.rounded(Rect::new(cell.x - m.p(2.0), cell.y + m.p(10.0), m.p(4.0), self.icon), m.f(2.0), rgba(255, 255, 255, 200));
        }
        if self.shown.is_empty() {
            let msg = "No Results";
            let big = m.font * 1.6;
            let tw = font::measure(Face::Regular, big, msg);
            font::draw(&mut s, ((b.w - tw) / 2) as f32, area.y + area.h / 3, Face::Regular, big, msg, rgba(255, 255, 255, 190), b);
        }
        self.dots.clear();
        if self.pages > 1 {
            let d = m.p(8.0);
            let gap = m.p(10.0);
            let total = self.pages as i32 * d + (self.pages as i32 - 1) * gap;
            let y = b.h - m.p(110.0);
            for p in 0..self.pages {
                let x = (b.w - total) / 2 + p as i32 * (d + gap);
                s.circle(x as f32 + d as f32 / 2.0, y as f32, d as f32 / 2.0, if p == self.page { WHITE } else { rgba(255, 255, 255, 90) });
                self.dots.push(Rect::new(x - gap / 2, y - d, d + gap, 2 * d));
            }
        }
        self.grid = s;
        self.damage = Some(b);
        self.spans = if self.show.done { Vec::new() } else { veil::spans(&self.grid) };
    }

    fn draw_panel(&mut self, m: &M) {
        let b = self.grid.bounds();
        let (_, _, _, cw, ch) = self.grid(m);
        let Some(o) = &self.folder else { return };
        let Some(Entry::Folder(f)) = self.entries.get(o.entry) else { return };
        let apps = f.apps.clone();
        let name = f.name.clone();
        let per = FOLDER_COLS * FOLDER_ROWS;
        let pages = apps.len().div_ceil(per).max(1);
        let rows = apps.len().div_ceil(FOLDER_COLS).clamp(1, FOLDER_ROWS) as i32;
        let pad = m.p(28.0);
        let title_h = m.p(64.0);
        let dots_h = if pages > 1 { m.p(28.0) } else { m.p(8.0) };
        let pw = FOLDER_COLS as i32 * cw + 2 * pad;
        let ph = title_h + rows * ch + dots_h + pad / 2;
        let panel = Rect::new((b.w - pw) / 2, (b.h - ph) / 2, pw, ph);
        let at = panel.grow(m.p(2.0));
        let (ox, oy) = (at.x, at.y);
        let mut canvas = Surface::new(at.w, at.h, 0);
        let s = &mut canvas;
        let b = s.bounds();
        let radius = m.f(30.0);
        s.rounded(panel.offset(-ox, -oy), radius, rgba(255, 255, 255, 46));
        s.rounded_border(panel.offset(-ox, -oy), radius, 1.0, rgba(255, 255, 255, 110));
        let big = m.font * 1.75;
        let (basc, bdesc) = font::metrics(Face::Bold, big);
        let o = self.folder.as_mut().expect("open folder");
        o.pages = pages;
        o.page = o.page.min(pages - 1);
        o.panel = panel;
        let text = o.rename.clone().unwrap_or(name);
        let tw = font::measure(Face::Bold, big, &text).max(m.p(40.0));
        let title = Rect::new(panel.x + (panel.w - tw) / 2 - m.p(12.0), panel.y + m.p(14.0), tw + m.p(24.0), basc + bdesc + m.p(12.0));
        o.title = title;
        let lt = title.offset(-ox, -oy);
        let base = lt.y + m.p(6.0) + basc;
        if o.rename.is_some() {
            s.rounded(lt, m.f(10.0), rgba(255, 255, 255, 50));
            s.rounded_border(lt, m.f(10.0), 1.0, rgba(255, 255, 255, 120));
        }
        font::draw(s, (lt.x + m.p(12.0)) as f32 + m.f(0.8), base + m.p(1.0), Face::Bold, big, &text, rgba(0, 0, 0, 90), b);
        let end = font::draw(s, (lt.x + m.p(12.0)) as f32, base, Face::Bold, big, &text, WHITE, b);
        if o.rename.is_some() {
            s.fill(Rect::new(end as i32 + 1, base - basc, m.p(2.0).max(1), basc + bdesc.max(0)), WHITE);
        }
        let (page, hover, pressed, sel) = (o.page, o.hover, o.pressed, o.sel);
        let dragging = match self.drag.as_ref().map(|d| (d.src, d.target)) {
            Some((Src::Folder(_, p), t)) => Some((p, t)),
            _ => None,
        };
        let start = page * per;
        let mut cells = Vec::new();
        for (n, &i) in apps.iter().enumerate().skip(start).take(per) {
            let k = (n - start) as i32;
            let cell = Rect::new(panel.x + pad + (k % FOLDER_COLS as i32) * cw, panel.y + title_h + (k / FOLDER_COLS as i32) * ch, cw, ch);
            if dragging.is_some_and(|(p, _)| p == n) {
                cells.push(Rect::new(cell.x + (cw - self.icon) / 2 - m.p(8.0), cell.y + m.p(2.0), self.icon + m.p(16.0), self.icon + m.p(30.0)));
                continue;
            }
            let cell = cell.offset(-ox, -oy);
            if dragging.is_some_and(|(_, t)| t == Target::Before(n)) {
                s.rounded(Rect::new(cell.x - m.p(2.0), cell.y + m.p(10.0), m.p(4.0), self.icon), m.f(2.0), rgba(255, 255, 255, 200));
            }
            let lit = dragging.is_none() && (hover == Some(n) || sel == n && hover.is_none());
            cells.push(self.draw_tile(s, m, cell, Tile::Item(i), (lit, dragging.is_none() && pressed == Some(n), false)).offset(ox, oy));
        }
        let mut dots = Vec::new();
        if pages > 1 {
            let d = m.p(7.0);
            let gap = m.p(10.0);
            let total = pages as i32 * d + (pages as i32 - 1) * gap;
            let y = panel.bottom() - m.p(18.0);
            for p in 0..pages {
                let x = panel.x + (panel.w - total) / 2 + p as i32 * (d + gap);
                s.circle((x - ox) as f32 + d as f32 / 2.0, (y - oy) as f32, d as f32 / 2.0, if p == page { WHITE } else { rgba(255, 255, 255, 90) });
                dots.push(Rect::new(x - gap / 2, y - d, d + gap, 2 * d));
            }
        }
        let o = self.folder.as_mut().expect("open folder");
        o.cells = cells;
        o.dots = dots;
        if let Some(f) = &mut self.fold {
            let old = f.at;
            f.panel = canvas;
            f.at = at;
            let r = if old.is_empty() { at } else { old.union(&at) };
            self.damage = Some(self.damage.map_or(r, |d| d.union(&r)));
        }
    }

    fn drop_fold(&mut self) {
        if let Some(f) = self.fold.take() {
            self.frost_spare = f.blurred;
        }
    }

    fn frost(&mut self) -> Surface {
        if matches!(self.show.under, Under::Desk) {
            self.show.under = Under::Live;
            (self.show.from, self.show.pos, self.show.shown) = (1.0, 1.0, 1.0);
        }
        let mut sharp = core::mem::replace(&mut self.still, Surface::new(1, 1, 0));
        if (sharp.w, sharp.h) != self.size {
            sharp = Surface::new(self.size.0, self.size.1, 0);
        }
        self.base(&mut sharp, self.grid.bounds());
        self.still = sharp;
        let mut small = veil::shrink(&self.still);
        veil::blur(&mut small, veil::RADIUS, veil::PASSES);
        let (w, h) = (self.grid.w, self.grid.h);
        let mut out = super::reuse(&mut self.frost_spare, w, h, 0);
        let bands = crate::pool::online().max(1) * 2;
        let rows = (h as usize).div_ceil(bands) as i32;
        let dst = super::Shared(out.px.as_mut_ptr() as *const u32);
        let src = &small;
        crate::pool::parallel(bands, &|i| {
            let (y0, y1) = ((i as i32 * rows).min(h), ((i as i32 + 1) * rows).min(h));
            if y0 < y1 {
                let rows = unsafe { core::slice::from_raw_parts_mut((dst.get() as *mut u32).add((y0 * w) as usize), ((y1 - y0) * w) as usize) };
                veil::grow_rows(src, w, h, veil::DARK, rows, y0, y1);
            }
        });
        out
    }

    fn folder_icon_rect(&self, m: &M, e: usize) -> Rect {
        let start = self.page * self.per_page(m);
        match self.shown.iter().position(|&t| t == Tile::Entry(e)).and_then(|n| n.checked_sub(start)).and_then(|n| self.cells.get(n)) {
            Some(r) => Rect::new(r.x + m.p(8.0), r.y + m.p(6.0), self.icon, self.icon),
            None => {
                let b = self.grid.bounds();
                Rect::new(b.w / 2 - self.icon / 2, b.h / 2 - self.icon / 2, self.icon, self.icon)
            }
        }
    }

    fn start_close(&mut self) {
        if let Some(f) = &mut self.fold
            && f.opening
        {
            f.opening = false;
            f.start = crate::timer::now();
            f.last = 0;
            f.start_pos = f.pos;
            f.frames.clear();
        }
        self.damage = Some(self.grid.bounds());
    }

    pub fn animating(&self) -> bool {
        !self.show.done || self.fold.as_ref().is_some_and(|f| !f.opening || f.pos < 1.0)
    }

    pub fn hide(&mut self, desk: Option<&mut Surface>) {
        let under = match &mut self.fold {
            Some(f) if f.shown >= 1.0 => {
                let mut cover = core::mem::replace(&mut f.blurred, Surface::new(1, 1, 0));
                cover.blit(&f.panel, f.at.x, f.at.y, cover.bounds());
                Under::Cover(cover)
            }
            Some(_) => {
                let mut cover = Surface::new(self.grid.w, self.grid.h, 0);
                self.paint_still(&mut cover, self.grid.bounds());
                Under::Cover(cover)
            }
            None if self.show.opening => Under::Live,
            None => core::mem::replace(&mut self.show.under, Under::Live),
        };
        let s = &mut self.show;
        let at = if s.opening { s.shown.clamp(0.0, 1.0).cbrt() } else { s.pos };
        let under = match (under, desk) {
            (Under::Desk | Under::Live, Some(d)) if (d.w, d.h) == self.size => {
                core::mem::swap(&mut self.still, d);
                Under::Desk
            }
            (Under::Desk, _) => Under::Live,
            (u, _) => u,
        };
        *s = Show { opening: false, start: 0, last: 0, from: at.clamp(0.0, 1.0), pos: at, shown: s.shown, frames: Vec::new(), done: false, under };
        if self.spans.is_empty() {
            self.spans = veil::spans(&self.grid);
        }
        self.damage = Some(self.grid.bounds());
    }

    pub fn gone(&self) -> bool {
        !self.show.opening && self.show.done
    }

    pub fn level(&self) -> f32 {
        self.show.shown
    }

    fn tick_show(&mut self, now: u64) {
        let s = &mut self.show;
        if s.done {
            return;
        }
        if s.start == 0 {
            s.start = now.saturating_sub(16_667).max(1);
        }
        steady(&mut s.start, &mut s.last, now);
        let dt = now.saturating_sub(s.start) as f32;
        if s.opening {
            s.pos = (s.from + dt / OPEN_US).min(1.0);
            s.shown = veil::ease(s.pos);
        } else {
            s.pos = (s.from - dt / CLOSE_US).max(0.0);
            s.shown = 1.0 - veil::ease(1.0 - s.pos);
        }
        if self.whole {
            self.faded = true;
        } else {
            self.damage = Some(self.grid.bounds());
        }
        if if s.opening { s.pos < 1.0 } else { s.pos > 0.0 } {
            return;
        }
        s.done = true;
        s.under = Under::Live;
        let mut v = core::mem::take(&mut s.frames);
        v.sort_unstable();
        let med = v.get(v.len() / 2).copied().unwrap_or(0);
        let worst = v.last().copied().unwrap_or(0);
        crate::println!(
            "launchpad: {} in {} frames, frame time median {}.{} ms, worst {}.{} ms",
            if s.opening { "opened" } else { "closed" },
            v.len(),
            med / 1000,
            med % 1000 / 100,
            worst / 1000,
            worst % 1000 / 100
        );
    }

    pub fn tick(&mut self, now: u64) {
        self.tick_show(now);
        let Some(f) = &mut self.fold else { return };
        if f.opening && f.pos >= 1.0 {
            return;
        }
        steady(&mut f.start, &mut f.last, now);
        let dt = now.saturating_sub(f.start) as f32;
        f.pos = if f.opening { (f.start_pos + dt / veil::OPEN_US).min(1.0) } else { (f.start_pos - dt / veil::CLOSE_US).max(0.0) };
        f.shown = veil::ease(f.pos);
        self.damage = Some(self.grid.bounds());
        let done = if f.opening { f.pos >= 1.0 } else { f.pos <= 0.0 };
        if done {
            let mut v = f.frames.clone();
            v.sort_unstable();
            let med = v.get(v.len() / 2).copied().unwrap_or(0);
            let worst = v.last().copied().unwrap_or(0);
            let what = if f.opening { "opened" } else { "closed" };
            crate::println!(
                "launchpad: folder {what} in {} frames, frame time median {}.{} ms, worst {}.{} ms, backdrop blurred in {}.{} ms",
                v.len(),
                med / 1000,
                med % 1000 / 100,
                worst / 1000,
                worst % 1000 / 100,
                f.made_us / 1000,
                f.made_us % 1000 / 100
            );
            if !f.opening {
                self.drop_fold();
            }
        }
    }

    pub fn note_frame(&mut self, us: u64) {
        let us = us.min(u32::MAX as u64) as u32;
        if !self.show.done && self.show.frames.len() < 512 {
            self.show.frames.push(us);
        }
        if let Some(f) = &mut self.fold
            && (!f.opening || f.pos < 1.0)
            && f.frames.len() < 512
        {
            f.frames.push(us);
        }
    }

    pub fn take_damage(&mut self) -> Option<Rect> {
        self.damage.take()
    }

    pub fn take_fade(&mut self) -> bool {
        core::mem::take(&mut self.faded)
    }

    fn base(&self, back: &mut Surface, r: Rect) {
        back.copy_from(&self.backdrop, 0, 0, r);
        back.blit(&self.grid, 0, 0, r);
    }

    fn fade_base(&self, back: &mut Surface, t: u32, r: Rect) {
        let r = r.intersect(&back.bounds()).intersect(&self.grid.bounds());
        if r.is_empty() {
            return;
        }
        let mut line = Surface::new(r.w, 1, 0);
        for y in r.y..r.bottom() {
            let b = line.bounds();
            line.copy_from(&self.backdrop, -r.x, -y, b);
            line.blit(&self.grid, -r.x, -y, b);
            veil::mix_line(back, &line.px, t, r.x, y);
        }
    }

    fn paint_still(&self, back: &mut Surface, r: Rect) {
        let Some(f) = &self.fold else {
            self.base(back, r);
            return;
        };
        let t = f.shown;
        if t >= 1.0 {
            back.copy_from(&f.blurred, 0, 0, r);
            back.blit(&f.panel, f.at.x, f.at.y, r);
        } else if t <= 0.0 {
            self.base(back, r);
        } else {
            veil::mix_into(back, &self.still, &f.blurred, (t * 256.0) as u32, r);
            veil::scaled_into(back, &f.panel, veil::lerp_rect(f.from, f.at, t), ((t * 1.6).min(1.0) * 255.0) as u32, r);
        }
    }

    pub fn opaque(&self) -> bool {
        matches!(self.show.under, Under::Desk) || self.show.shown >= 1.0
    }

    pub fn split(&self) -> Option<bool> {
        match self.show.under {
            Under::Desk => None,
            _ => Some(!self.whole && (self.show.shown < 1.0 || self.fold.is_none())),
        }
    }

    pub fn alpha(&self) -> u32 {
        let t = (self.show.shown.clamp(0.0, 1.0) * 256.0) as u32;
        (t * 255 + 128) / 256
    }

    pub fn grid_shown(&self) -> bool {
        !matches!(self.show.under, Under::Cover(_)) && self.split() == Some(true)
    }

    pub fn under_key(&self) -> u64 {
        match (&self.show.under, self.split()) {
            (Under::Cover(c), _) => c.px.as_ptr() as u64,
            (_, Some(false)) => 1,
            _ => self.backdrop.px.as_ptr() as u64,
        }
    }

    pub fn paint_under(&self, back: &mut Surface, r: Rect) {
        match (&self.show.under, self.split()) {
            (Under::Cover(c), _) => back.copy_from(c, 0, 0, r),
            (_, Some(false)) => self.paint_still(back, r),
            _ => back.copy_from(&self.backdrop, 0, 0, r),
        }
    }

    pub fn paint_grid(&self, back: &mut Surface, r: Rect) {
        let v = self.show.shown.min(1.0);
        if v > 0.0 && self.grid_shown() {
            self.zoom_grid(back, v, r);
        }
    }

    fn zoom_grid(&self, back: &mut Surface, v: f32, r: Rect) {
        let g = &self.grid;
        let k = 1.0 + ZOOM * (1.0 - v);
        let (w, h) = (g.w as f32 * k, g.h as f32 * k);
        let (l, t) = ((g.w as f32 - w) / 2.0, (g.h as f32 - h) / 2.0);
        veil::zoom_into(back, g, &self.spans, (l, t, l + w, t + h), (v * 255.0) as u32, r);
    }

    pub fn paint(&self, back: &mut Surface, r: Rect) {
        let v = self.show.shown;
        if let Under::Cover(cover) = &self.show.under {
            if v > 0.0 {
                veil::mix_over(back, cover, (v.min(1.0) * 256.0) as u32, r);
            }
            return;
        }
        if v >= 1.0 {
            self.paint_still(back, r);
            return;
        }
        match &self.show.under {
            Under::Desk => veil::mix_into(back, &self.still, &self.backdrop, (v.max(0.0) * 256.0) as u32, r),
            Under::Live if v > 0.0 && self.whole => {
                self.fade_base(back, (v * 256.0) as u32, r);
                return;
            }
            Under::Live if v > 0.0 => veil::mix_over(back, &self.backdrop, (v * 256.0) as u32, r),
            _ => {}
        }
        if v > 0.0 {
            self.zoom_grid(back, v, r);
        }
    }

    fn at(&self, m: &M, x: i32, y: i32) -> Option<usize> {
        let start = self.page * self.per_page(m);
        self.cells.iter().position(|r| r.contains(x, y)).map(|n| start + n)
    }

    fn folder_at(&self, x: i32, y: i32) -> Option<usize> {
        let o = self.folder.as_ref()?;
        o.cells.iter().position(|r| r.contains(x, y)).map(|n| o.page * FOLDER_COLS * FOLDER_ROWS + n)
    }

    fn open_folder(&mut self, m: &M, e: usize) {
        if !matches!(self.entries.get(e), Some(Entry::Folder(_))) {
            return;
        }
        let from = self.folder_icon_rect(m, e);
        self.folder = Some(Open {
            entry: e,
            page: 0,
            pages: 1,
            panel: Rect::default(),
            title: Rect::default(),
            cells: Vec::new(),
            dots: Vec::new(),
            hover: None,
            pressed: None,
            sel: 0,
            rename: None,
            outside: false,
        });
        self.hover = None;
        self.pressed = None;
        self.drop_fold();
        self.draw(m);
        let started = crate::timer::now();
        let blurred = self.frost();
        let made_us = crate::timer::now().saturating_sub(started);
        self.fold = Some(Fold { blurred, panel: Surface::new(1, 1, 0), at: Rect::default(), from, opening: true, start: crate::timer::now(), last: 0, start_pos: 0.0, pos: 0.0, shown: 0.0, made_us, frames: Vec::new() });
        self.draw_panel(m);
        self.damage = Some(self.grid.bounds());
        if let Some(Entry::Folder(f)) = self.entries.get(e) {
            crate::println!("launchpad: opened folder {} with {} apps", f.name, f.apps.len());
        }
        if let Some(o) = &self.folder {
            let (t, p) = (o.title, o.panel);
            crate::println!("launchpad: folder title at {},{}", t.x + t.w / 2, t.y + t.h / 2);
            crate::println!("launchpad: folder panel at {} {} {}x{}", p.x, p.y, p.w, p.h);
        }
    }

    fn close_folder(&mut self, m: &M) {
        self.finish_rename(true);
        if self.folder.take().is_some() {
            crate::println!("launchpad: closed folder");
            self.start_close();
            self.draw(m);
            self.log_tiles(m);
        }
    }

    fn finish_rename(&mut self, keep: bool) {
        let Some(o) = &mut self.folder else { return };
        let Some(name) = o.rename.take() else { return };
        let name = String::from(name.trim());
        if keep && storable(&name) {
            let e = o.entry;
            if let Some(Entry::Folder(f)) = self.entries.get_mut(e)
                && f.name != name
            {
                crate::println!("launchpad: renamed folder {} to {name}", f.name);
                f.name = name;
                self.save();
            }
        }
    }

    pub fn dragging(&self) -> bool {
        self.drag.is_some()
    }

    pub fn drag_launch(&self) -> Option<(String, Launch)> {
        let d = self.drag.as_ref()?;
        let i = match d.src {
            Src::Top(e) => match self.entries.get(e)? {
                Entry::App(i) => *i,
                Entry::Folder(_) => return None,
            },
            Src::Folder(e, n) => match self.entries.get(e)? {
                Entry::Folder(f) => *f.apps.get(n)?,
                Entry::App(_) => return None,
            },
            Src::Loose(i) => i,
        };
        let it = self.items.get(i)?;
        Some((it.name.clone(), it.launch.clone()))
    }

    pub fn cancel_drag(&mut self, m: &M) {
        let Some(d) = self.drag.take() else { return };
        self.pressed = None;
        self.hover = None;
        if let Src::Loose(i) = d.src {
            let back = d.home.as_ref().and_then(|(name, _, _)| self.entries.iter().position(|e| matches!(e, Entry::Folder(f) if f.name == *name)));
            match (back, d.home) {
                (Some(e), Some((_, n, _))) => {
                    if let Some(Entry::Folder(f)) = self.entries.get_mut(e) {
                        f.apps.insert(n.min(f.apps.len()), i);
                    }
                    self.refresh_folder(e);
                }
                (None, Some((name, _, e))) => {
                    let at = e.min(self.entries.len());
                    self.entries.insert(at, Entry::Folder(Folder { name, apps: alloc::vec![i], icon: Surface::new(0, 0, 0) }));
                    self.refresh_folder(at);
                }
                _ => self.entries.push(Entry::App(i)),
            }
            self.save();
            self.filter();
        }
        self.draw(m);
    }

    pub fn take_drag_start(&mut self) -> Option<(Surface, i32, i32)> {
        self.drag_start.take()
    }

    fn start_drag(&mut self, m: &M, x: i32, y: i32) -> bool {
        let (px, py) = self.press_at;
        if (x - px).abs() < m.p(6.0) && (y - py).abs() < m.p(6.0) {
            return false;
        }
        if let Some(o) = &mut self.folder {
            let Some(n) = o.pressed.take() else { return false };
            let cell = o.cells[n - o.page * FOLDER_COLS * FOLDER_ROWS];
            let e = o.entry;
            let Some(Entry::Folder(f)) = self.entries.get(e) else { return false };
            let icon = copy(&self.items[f.apps[n]].icon);
            self.drag = Some(Drag { src: Src::Folder(e, n), target: Target::None, home: None });
            self.drag_start = Some((icon, px - cell.x - m.p(8.0), py - cell.y - m.p(6.0)));
            return true;
        }
        if !self.query.is_empty() {
            return false;
        }
        let Some(at) = self.pressed.take() else { return false };
        let Some(&Tile::Entry(e)) = self.shown.get(at) else { return false };
        let cell = self.cells[at - self.page * self.per_page(m)];
        let icon = copy(self.tile_icon(Tile::Entry(e)));
        self.drag = Some(Drag { src: Src::Top(e), target: Target::None, home: None });
        self.drag_start = Some((icon, px - cell.x - m.p(8.0), py - cell.y - m.p(6.0)));
        true
    }

    fn top_target(&self, m: &M, x: i32, y: i32, src: Src) -> Target {
        let per = self.per_page(m);
        let start = self.page * per;
        for (n, r) in self.cells.iter().enumerate() {
            if !r.contains(x, y) {
                continue;
            }
            let at = start + n;
            if src == Src::Top(at) {
                return Target::None;
            }
            let icon = Rect::new(r.x + m.p(8.0), r.y + m.p(6.0), self.icon, self.icon).grow(-(self.icon / 5));
            let folder_src = matches!(src, Src::Top(e) if matches!(self.entries.get(e), Some(Entry::Folder(_))));
            if icon.contains(x, y) && !folder_src {
                return Target::Into(at);
            }
            let after = x > r.x + r.w / 2;
            let pos = if after { at + 1 } else { at };
            if src == Src::Top(pos) || (pos > 0 && src == Src::Top(pos - 1) && after) {
                return Target::None;
            }
            return if pos >= self.entries.len() { Target::End } else { Target::Before(pos) };
        }
        let (area, _, _, _, _) = self.grid(m);
        if area.contains(x, y) { Target::End } else { Target::None }
    }

    fn folder_target(&self, m: &M, x: i32, y: i32, from: usize) -> Target {
        let Some(o) = &self.folder else { return Target::None };
        let len = match self.entries.get(o.entry) {
            Some(Entry::Folder(f)) => f.apps.len(),
            _ => return Target::None,
        };
        let start = o.page * FOLDER_COLS * FOLDER_ROWS;
        for (n, r) in o.cells.iter().enumerate() {
            if !r.contains(x, y) {
                continue;
            }
            let at = start + n;
            let pos = if x > r.x + r.w / 2 { at + 1 } else { at };
            if pos == from || pos == from + 1 {
                return Target::None;
            }
            return if pos >= len { Target::End } else { Target::Before(pos) };
        }
        let _ = m;
        Target::End
    }

    pub fn hover(&mut self, m: &M, x: i32, y: i32) -> bool {
        let started = self.drag.is_none() && (self.pressed.is_some() || self.folder.as_ref().is_some_and(|o| o.pressed.is_some())) && self.start_drag(m, x, y);
        if started {
            self.draw(m);
        }
        if let Some(d) = &self.drag {
            let src = d.src;
            if let Src::Folder(e, n) = src
                && let Some(o) = &self.folder
                && !o.panel.contains(x, y)
            {
                let (item, home) = match self.entries.get_mut(e) {
                    Some(Entry::Folder(f)) => (f.apps.remove(n), Some((f.name.clone(), n, e))),
                    _ => return false,
                };
                self.folder = None;
                self.start_close();
                if matches!(self.entries.get(e), Some(Entry::Folder(f)) if f.apps.is_empty()) {
                    self.entries.remove(e);
                } else {
                    self.refresh_folder(e);
                }
                self.filter();
                self.drag = Some(Drag { src: Src::Loose(item), target: Target::None, home });
                self.draw(m);
                return true;
            }
            let target = match src {
                Src::Folder(_, n) => self.folder_target(m, x, y, n),
                _ => self.top_target(m, x, y, src),
            };
            if self.drag.as_ref().is_some_and(|d| d.target != target) {
                if let Some(d) = &mut self.drag {
                    d.target = target;
                }
                self.draw(m);
                return true;
            }
            return started;
        }
        if let Some(o) = &self.folder {
            let h = o.cells.iter().position(|r| r.contains(x, y)).map(|n| o.page * FOLDER_COLS * FOLDER_ROWS + n);
            if h != o.hover {
                if let Some(o) = &mut self.folder {
                    o.hover = h;
                }
                self.draw(m);
                return true;
            }
            return false;
        }
        let h = self.at(m, x, y);
        if h != self.hover {
            self.hover = h;
            self.draw(m);
            return true;
        }
        false
    }

    pub fn press(&mut self, m: &M, x: i32, y: i32) {
        self.press_at = (x, y);
        if let Some(o) = &mut self.folder {
            if o.title.contains(x, y) {
                if o.rename.is_none() {
                    let e = o.entry;
                    if let Some(Entry::Folder(f)) = self.entries.get(e) {
                        let name = f.name.clone();
                        if let Some(o) = &mut self.folder {
                            o.rename = Some(name);
                        }
                    }
                    self.draw(m);
                }
                return;
            }
            if o.rename.is_some() {
                self.finish_rename(true);
                self.draw(m);
            }
            let Some(o) = &mut self.folder else { return };
            o.outside = !o.panel.contains(x, y);
            let at = o.cells.iter().position(|r| r.contains(x, y)).map(|n| o.page * FOLDER_COLS * FOLDER_ROWS + n);
            o.pressed = at;
            if at.is_some() {
                self.draw(m);
            }
            return;
        }
        self.pressed = self.at(m, x, y);
        if self.pressed.is_some() {
            self.draw(m);
        }
    }

    fn drop(&mut self, m: &M) {
        let Some(d) = self.drag.take() else { return };
        let item_of = |s: &Self, e: usize| match s.entries.get(e) {
            Some(Entry::App(i)) => Some(*i),
            _ => None,
        };
        match (d.src, d.target) {
            (Src::Folder(e, n), Target::Before(_) | Target::End) => {
                if let Some(Entry::Folder(f)) = self.entries.get_mut(e) {
                    let it = f.apps.remove(n);
                    let pos = match d.target {
                        Target::Before(p) if p > n => p - 1,
                        Target::Before(p) => p,
                        _ => f.apps.len(),
                    };
                    f.apps.insert(pos.min(f.apps.len()), it);
                    self.refresh_folder(e);
                    self.save();
                }
            }
            (Src::Folder(..), _) => {}
            (src, target) => {
                let (moving, from) = match src {
                    Src::Top(e) => (None, Some(e)),
                    Src::Loose(i) => (Some(i), None),
                    Src::Folder(..) => (None, None),
                };
                let into = match target {
                    Target::Into(t) => Some(t),
                    _ => None,
                };
                let app = moving.or_else(|| from.and_then(|e| item_of(self, e)));
                if let (Some(t), Some(it)) = (into, app) {
                    let t = match from {
                        Some(e) if e < t => {
                            self.entries.remove(e);
                            t - 1
                        }
                        Some(e) => {
                            self.entries.remove(e);
                            t
                        }
                        None => t,
                    };
                    match self.entries.get_mut(t) {
                        Some(Entry::Folder(f)) => {
                            f.apps.push(it);
                            crate::println!("launchpad: moved {} into folder {}", self.items[it].name, f.name);
                        }
                        Some(Entry::App(b)) => {
                            let b = *b;
                            let name = self.items[b].group.clone().or_else(|| self.items[it].group.clone()).unwrap_or_else(|| String::from("Folder"));
                            crate::println!("launchpad: made folder {name} from {} and {}", self.items[b].name, self.items[it].name);
                            self.entries[t] = Entry::Folder(Folder { name, apps: alloc::vec![b, it], icon: Surface::new(0, 0, 0) });
                        }
                        None => self.entries.push(Entry::App(it)),
                    }
                    self.refresh_folder(t.min(self.entries.len().saturating_sub(1)));
                } else {
                    let entry = match from {
                        Some(e) => {
                            if target == Target::None {
                                self.draw(m);
                                return;
                            }
                            self.entries.remove(e)
                        }
                        None => Entry::App(moving.expect("a loose app")),
                    };
                    let pos = match target {
                        Target::Before(p) | Target::Into(p) => match from {
                            Some(e) if e < p => p - 1,
                            _ => p,
                        },
                        _ => self.entries.len(),
                    };
                    let pos = pos.min(self.entries.len());
                    self.entries.insert(pos, entry);
                    crate::println!("launchpad: moved {} to place {}", self.tile_name(Tile::Entry(pos)), pos + 1);
                }
                self.save();
                self.filter();
            }
        }
        self.draw(m);
    }

    pub fn release(&mut self, m: &M, x: i32, y: i32) -> Action {
        if self.drag.is_some() {
            self.pressed = None;
            self.drop(m);
            return Action::None;
        }
        if let Some(o) = &mut self.folder {
            let was = o.pressed.take();
            if o.outside && !o.panel.contains(x, y) {
                self.close_folder(m);
                return Action::None;
            }
            if let Some(p) = o.dots.iter().position(|r| r.contains(x, y)) {
                o.page = p;
                self.draw(m);
                return Action::None;
            }
            let now = self.folder_at(x, y);
            let e = self.folder.as_ref().map_or(0, |o| o.entry);
            if let (Some(a), Some(b)) = (was, now)
                && a == b
                && let Some(Entry::Folder(f)) = self.entries.get(e)
                && let Some(&i) = f.apps.get(a)
            {
                return Action::Open(self.items[i].launch.clone());
            }
            if was.is_some() {
                self.draw(m);
            }
            return Action::None;
        }
        let was = self.pressed.take();
        let now = self.at(m, x, y);
        if let Some(p) = self.dots.iter().position(|r| r.contains(x, y)) {
            self.page = p;
            self.draw(m);
            return Action::None;
        }
        match (was, now) {
            (Some(a), Some(b)) if a == b => self.activate(m, a),
            (Some(_), _) => {
                self.draw(m);
                Action::None
            }
            (None, None) if y > m.p(80.0) => Action::Close,
            _ => Action::None,
        }
    }

    fn activate(&mut self, m: &M, at: usize) -> Action {
        match self.shown.get(at) {
            Some(&Tile::Item(i)) => Action::Open(self.items[i].launch.clone()),
            Some(&Tile::Entry(e)) => match &self.entries[e] {
                Entry::App(i) => Action::Open(self.items[*i].launch.clone()),
                Entry::Folder(_) => {
                    self.open_folder(m, e);
                    Action::None
                }
            },
            None => Action::None,
        }
    }

    pub fn wheel(&mut self, m: &M, dy: i32) {
        if let Some(o) = &mut self.folder {
            if dy > 0 && o.page + 1 < o.pages {
                o.page += 1;
            } else if dy < 0 && o.page > 0 {
                o.page -= 1;
            } else {
                return;
            }
            self.draw(m);
            return;
        }
        if dy > 0 && self.page + 1 < self.pages {
            self.page += 1;
        } else if dy < 0 && self.page > 0 {
            self.page -= 1;
        } else {
            return;
        }
        self.draw(m);
    }

    fn folder_key(&mut self, m: &M, k: Key) -> Option<Action> {
        let o = self.folder.as_mut()?;
        if let Some(name) = &mut o.rename {
            match k {
                Key::Enter => self.finish_rename(true),
                Key::Esc => self.finish_rename(false),
                Key::Back => {
                    name.pop();
                }
                Key::Char(c) if name.chars().count() < NAME_MAX && !matches!(c, '|' | ';') => name.push(c),
                _ => return Some(Action::None),
            }
            self.draw(m);
            return Some(Action::None);
        }
        let len = match self.entries.get(o.entry) {
            Some(Entry::Folder(f)) => f.apps.len(),
            _ => 0,
        };
        let per = FOLDER_COLS * FOLDER_ROWS;
        match k {
            Key::Esc => {
                self.close_folder(m);
                return Some(Action::None);
            }
            Key::Enter => {
                let at = o.hover.unwrap_or(o.sel);
                let e = o.entry;
                if let Some(Entry::Folder(f)) = self.entries.get(e)
                    && let Some(&i) = f.apps.get(at)
                {
                    return Some(Action::Open(self.items[i].launch.clone()));
                }
                return Some(Action::None);
            }
            Key::Right | Key::Tab => o.sel = (o.sel + 1).min(len.saturating_sub(1)),
            Key::Left => o.sel = o.sel.saturating_sub(1),
            Key::Down => o.sel = (o.sel + FOLDER_COLS).min(len.saturating_sub(1)),
            Key::Up => o.sel = o.sel.saturating_sub(FOLDER_COLS),
            Key::PageDown => o.sel = (o.sel + per).min(len.saturating_sub(1)),
            Key::PageUp => o.sel = o.sel.saturating_sub(per),
            Key::Char(_) => {
                self.folder = None;
                self.start_close();
                return None;
            }
            _ => return Some(Action::None),
        }
        o.hover = None;
        o.page = o.sel / per;
        self.draw(m);
        Some(Action::None)
    }

    pub fn key(&mut self, m: &M, k: Key) -> Action {
        if let Some(a) = self.folder_key(m, k) {
            return a;
        }
        let per = self.per_page(m);
        match k {
            Key::Esc => {
                if self.query.is_empty() {
                    return Action::Close;
                }
                self.query.clear();
                self.filter();
            }
            Key::Enter => {
                let at = if self.query.is_empty() { self.hover.unwrap_or(self.sel) } else { self.sel };
                return self.activate(m, at);
            }
            Key::Back => {
                self.query.pop();
                self.filter();
            }
            Key::Char(c) => {
                if self.query.len() < 40 {
                    self.query.push(c);
                    self.filter();
                }
            }
            Key::Right | Key::Tab => self.sel = (self.sel + 1).min(self.shown.len().saturating_sub(1)),
            Key::Left => self.sel = self.sel.saturating_sub(1),
            Key::Down => self.sel = (self.sel + 7).min(self.shown.len().saturating_sub(1)),
            Key::Up => self.sel = self.sel.saturating_sub(7),
            Key::PageDown => {
                if self.page + 1 < self.pages {
                    self.page += 1;
                }
            }
            Key::PageUp => self.page = self.page.saturating_sub(1),
            _ => return Action::None,
        }
        if per > 0 && !self.query.is_empty() {
            self.page = self.sel / per;
        }
        if self.query.is_empty() {
            self.hover = Some(self.sel);
        }
        self.draw(m);
        Action::None
    }
}
