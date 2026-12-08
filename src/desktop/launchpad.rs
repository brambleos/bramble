use alloc::string::{String, ToString};
use alloc::vec::Vec;

use super::ui::Key;
use super::{Kind, M, art, prefs};
use crate::app;
use crate::gfx::font::{self, Face};
use crate::gfx::{Rect, Surface, rgba};
use crate::vfs;

const WHITE: u32 = 0xFFFF_FFFF;
const BUILTIN: [(&str, Kind); 6] = [("Files", Kind::Files), ("Terminal", Kind::Terminal), ("Calendar", Kind::Calendar), ("Monitor", Kind::Monitor), ("Disk Utility", Kind::Disks), ("System Settings", Kind::Settings)];
const PEEK: usize = 4096;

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

struct Item {
    name: String,
    lower: String,
    launch: Launch,
    icon: Surface,
}

pub struct Launchpad {
    pub surface: Surface,
    backdrop: Surface,
    items: Vec<Item>,
    query: String,
    shown: Vec<usize>,
    cells: Vec<Rect>,
    dots: Vec<Rect>,
    page: usize,
    pages: usize,
    sel: usize,
    hover: Option<usize>,
    pressed: Option<usize>,
    icon: i32,
}

fn peek(path: &str) -> Option<(String, bool)> {
    let mut head = alloc::vec![0u8; PEEK];
    let n = vfs::with(|fs| {
        let id = fs.resolve(vfs::ROOT, path).ok()?;
        fs.read_at(id, 0, &mut head).ok()
    })??;
    head.truncate(n);
    let perms = app::manifest_value(&head, "permissions").unwrap_or_default();
    let window = perms.split(',').any(|p| p.trim() == "window");
    Some((app::display_name(&head, path), window))
}

pub fn installed(home: Option<&str>) -> Vec<(String, String, bool)> {
    let mut dirs: Vec<String> = alloc::vec![String::from("/Applications"), String::from(vfs::PACKAGES)];
    if let Some(h) = home {
        dirs.push(alloc::format!("{}/Applications", h.trim_end_matches('/')));
    }
    let mut found: Vec<(String, String, bool)> = Vec::new();
    for dir in dirs {
        let names = vfs::with(|fs| {
            let id = fs.resolve(vfs::ROOT, &dir).ok()?;
            let kids = fs.children(id).ok()?;
            Some(kids.into_iter().filter_map(|k| fs.node(k)).filter(|n| !n.is_dir() && n.name.ends_with(".app")).map(|n| n.name).collect::<Vec<_>>())
        })
        .flatten()
        .unwrap_or_default();
        for name in names {
            let path = alloc::format!("{}/{}", dir.trim_end_matches('/'), name);
            let Some((title, window)) = peek(&path) else { continue };
            if found.iter().any(|(t, _, _)| *t == title) {
                continue;
            }
            found.push((title, path, window));
        }
    }
    found.sort_by_key(|f| f.0.to_lowercase());
    found
}

impl Launchpad {
    pub fn new(m: &M, w: i32, h: i32, frosted: &Surface, home: Option<&str>) -> Self {
        let icon = m.p(76.0);
        let mut items: Vec<Item> = BUILTIN
            .iter()
            .map(|&(name, k)| {
                let icon = match k {
                    Kind::Files => art::files_icon(icon),
                    Kind::Terminal => art::terminal_icon(icon),
                    Kind::Calendar => {
                        let c = crate::clock::civil(prefs::local(crate::clock::now()));
                        art::calendar_icon(icon, c.day, crate::clock::DAYS[c.weekday])
                    }
                    Kind::Monitor => art::monitor_icon(icon),
                    Kind::Disks => art::disks_icon(icon),
                    _ => art::settings_icon(icon),
                };
                Item { name: name.to_string(), lower: name.to_lowercase(), launch: Launch::Builtin(k), icon }
            })
            .collect();
        for (title, path, window) in installed(home) {
            let icon = art::app_icon_for(icon, &path, &title);
            items.push(Item { lower: title.to_lowercase(), name: title, launch: Launch::App { path, window }, icon });
        }
        let mut backdrop = Surface::new(w, h, 0xFF00_0000);
        backdrop.copy_from(frosted, 0, 0, backdrop.bounds());
        backdrop.blend_fill(backdrop.bounds(), rgba(0, 0, 0, 70));
        let mut l = Self {
            surface: Surface::new(w, h, 0),
            backdrop,
            items,
            query: String::new(),
            shown: Vec::new(),
            cells: Vec::new(),
            dots: Vec::new(),
            page: 0,
            pages: 1,
            sel: 0,
            hover: None,
            pressed: None,
            icon,
        };
        l.filter();
        l.draw(m);
        let icons = l.items.iter().filter(|i| matches!(&i.launch, Launch::App { path, .. } if art::has_app_icon(path))).count();
        crate::println!("launchpad: {} apps, {} installed, {icons} with their own icons", l.items.len(), l.items.len() - BUILTIN.len());
        l
    }


    fn filter(&mut self) {
        let q = self.query.trim().to_lowercase();
        self.shown = (0..self.items.len()).filter(|&i| q.is_empty() || self.items[i].lower.contains(&q)).collect();
        if !q.is_empty() {
            self.shown.sort_by_key(|&i| (!self.items[i].lower.starts_with(&q), i));
        }
        self.sel = 0;
        self.page = 0;
    }

    fn grid(&self, m: &M) -> (Rect, i32, i32, i32, i32) {
        let b = self.surface.bounds();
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

    pub fn draw(&mut self, m: &M) {
        let (area, cols, _, cw, ch) = self.grid(m);
        let per = self.per_page(m);
        self.pages = self.shown.len().div_ceil(per).max(1);
        self.page = self.page.min(self.pages - 1);
        let b = self.surface.bounds();
        let s = &mut self.surface;
        s.copy_from(&self.backdrop, 0, 0, b);
        let fw = m.p(240.0);
        let fh = m.p(30.0);
        let field = Rect::new((b.w - fw) / 2, m.p(44.0), fw, fh);
        s.rounded(field, fh as f32 / 2.0, rgba(255, 255, 255, 46));
        s.rounded_border(field, fh as f32 / 2.0, 1.0, rgba(255, 255, 255, 70));
        let (cx, cy, r) = (field.x as f32 + m.f(16.0), field.y as f32 + fh as f32 / 2.0 - m.f(1.0), m.f(5.5));
        s.rounded_border(Rect::new((cx - r) as i32, (cy - r) as i32, (2.0 * r) as i32, (2.0 * r) as i32), r, m.f(1.6), rgba(255, 255, 255, 200));
        s.line(cx + r * 0.7, cy + r * 0.7, cx + r * 1.5, cy + r * 1.5, m.f(1.8), rgba(255, 255, 255, 200));
        let (asc, desc) = font::metrics(Face::Regular, m.font);
        let base = field.y + (fh + asc - desc) / 2;
        let tx = field.x + m.p(30.0);
        let clip = Rect::new(tx, field.y, field.w - m.p(40.0), fh);
        if self.query.is_empty() {
            font::draw(s, tx as f32, base, Face::Regular, m.font, "Search", rgba(255, 255, 255, 170), clip);
        } else {
            let end = font::draw(s, tx as f32, base, Face::Regular, m.font, &self.query, WHITE, clip);
            s.fill(Rect::new(end as i32 + 1, base - asc, m.p(1.5).max(1), asc + desc.max(0)), WHITE);
        }
        self.cells.clear();
        let start = self.page * per;
        let end = (start + per).min(self.shown.len());
        let label = m.font * 0.95;
        let (lasc, _) = font::metrics(Face::Regular, label);
        for (n, &i) in self.shown[start..end].iter().enumerate() {
            let (col, row) = (n as i32 % cols, n as i32 / cols);
            let cell = Rect::new(area.x + col * cw, area.y + row * ch, cw, ch);
            let ix = cell.x + (cw - self.icon) / 2;
            let iy = cell.y + m.p(8.0);
            let at = start + n;
            if self.hover == Some(at) || (!self.query.is_empty() && at == self.sel) {
                s.rounded(Rect::new(ix - m.p(8.0), iy - m.p(6.0), self.icon + m.p(16.0), self.icon + m.p(12.0)), m.f(16.0), rgba(255, 255, 255, 40));
            }
            s.blit(&self.items[i].icon, ix, iy, b);
            if self.pressed == Some(at) {
                let r = Rect::new(ix, iy, self.icon, self.icon).grow(-(self.icon / 12));
                s.rounded(r, art::squircle_radius(r.w as f32), rgba(0, 0, 0, 80));
            }
            let name = &self.items[i].name;
            let mut shown = name.clone();
            while font::measure(Face::Regular, label, &shown) > cw - m.p(12.0) && shown.chars().count() > 2 {
                shown.pop();
                while shown.ends_with(' ') {
                    shown.pop();
                }
                shown.truncate(shown.trim_end_matches('…').len());
                shown.push('…');
            }
            let tw = font::measure(Face::Regular, label, &shown);
            let ly = iy + self.icon + m.p(8.0) + lasc;
            font::draw(s, (cell.x + (cw - tw) / 2) as f32 + m.f(0.5), ly + m.p(1.0), Face::Regular, label, &shown, rgba(0, 0, 0, 120), b);
            font::draw(s, (cell.x + (cw - tw) / 2) as f32, ly, Face::Regular, label, &shown, WHITE, b);
            self.cells.push(Rect::new(ix - m.p(8.0), iy - m.p(6.0), self.icon + m.p(16.0), self.icon + m.p(16.0) + lasc * 2));
        }
        if self.shown.is_empty() {
            let msg = "No Results";
            let big = m.font * 1.6;
            let tw = font::measure(Face::Regular, big, msg);
            font::draw(s, ((b.w - tw) / 2) as f32, area.y + area.h / 3, Face::Regular, big, msg, rgba(255, 255, 255, 190), b);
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
    }

    fn at(&self, m: &M, x: i32, y: i32) -> Option<usize> {
        let start = self.page * self.per_page(m);
        self.cells.iter().position(|r| r.contains(x, y)).map(|n| start + n)
    }

    pub fn hover(&mut self, m: &M, x: i32, y: i32) -> bool {
        let h = self.at(m, x, y);
        if h != self.hover {
            self.hover = h;
            self.draw(m);
            return true;
        }
        false
    }

    pub fn press(&mut self, m: &M, x: i32, y: i32) {
        self.pressed = self.at(m, x, y);
        if self.pressed.is_some() {
            self.draw(m);
        }
    }

    pub fn release(&mut self, m: &M, x: i32, y: i32) -> Action {
        let was = self.pressed.take();
        let now = self.at(m, x, y);
        if let Some(p) = self.dots.iter().position(|r| r.contains(x, y)) {
            self.page = p;
            self.draw(m);
            return Action::None;
        }
        match (was, now) {
            (Some(a), Some(b)) if a == b => Action::Open(self.items[self.shown[a]].launch.clone()),
            (Some(_), _) => {
                self.draw(m);
                Action::None
            }
            (None, None) if y > m.p(80.0) => Action::Close,
            _ => Action::None,
        }
    }

    pub fn wheel(&mut self, m: &M, dy: i32) {
        if dy > 0 && self.page + 1 < self.pages {
            self.page += 1;
        } else if dy < 0 && self.page > 0 {
            self.page -= 1;
        } else {
            return;
        }
        self.draw(m);
    }

    pub fn key(&mut self, m: &M, k: Key) -> Action {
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
                if let Some(&i) = self.shown.get(at) {
                    return Action::Open(self.items[i].launch.clone());
                }
                return Action::None;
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
