use alloc::string::{String, ToString};
use alloc::vec::Vec;

use super::art::{self, Glyph};
use super::files::{self, EntryKind};
use super::settings::PANES;
use super::ui::Key;
use super::{Kind, M, prefs, theme};
use crate::gfx::font::{self, Face};
use crate::gfx::{Mask, Rect, Surface};
use crate::vfs;

const MAX_FILES: usize = 4000;
const MAX_DEPTH: usize = 8;
const SHOWN: usize = 8;
const WHITE: u32 = 0xFFFF_FFFF;

#[derive(Clone)]
pub enum Target {
    App(Kind),
    Pane(usize),
    Folder(String),
    File(String, EntryKind),
}

struct Found {
    name: String,
    lower: String,
    what: String,
    target: Target,
}

pub enum Action {
    None,
    Close,
    Open(Target),
}

pub struct Spotlight {
    pub rect: Rect,
    pub surface: Surface,
    pub shadow: Mask,
    query: String,
    index: Vec<Found>,
    shown: Vec<usize>,
    sel: usize,
    rows: Vec<Rect>,
}

const APPS: [(&str, Kind); 8] = [
    ("Files", Kind::Files),
    ("Launchpad", Kind::Launchpad),
    ("Terminal", Kind::Terminal),
    ("Calendar", Kind::Calendar),
    ("Monitor", Kind::Monitor),
    ("Disk Utility", Kind::Disks),
    ("System Settings", Kind::Settings),
    ("About This Bramble", Kind::About),
];

fn found(name: &str, what: &str, target: Target) -> Found {
    Found { name: name.to_string(), lower: name.to_lowercase(), what: what.to_string(), target }
}

fn walk(dir: &str, depth: usize, out: &mut Vec<Found>) {
    let entries = vfs::with(|fs| {
        let id = fs.resolve(vfs::ROOT, dir).ok()?;
        let kids = fs.children(id).ok()?;
        Some(kids.into_iter().filter_map(|c| fs.node(c)).map(|n| (n.name.clone(), n.is_dir())).collect::<Vec<_>>())
    })
    .flatten()
    .unwrap_or_default();
    for (name, is_dir) in entries {
        if out.len() >= MAX_FILES {
            return;
        }
        if name.starts_with('.') {
            continue;
        }
        let path = if dir == "/" { alloc::format!("/{name}") } else { alloc::format!("{dir}/{name}") };
        if is_dir {
            out.push(found(&name, &path, Target::Folder(path.clone())));
            if depth < MAX_DEPTH {
                walk(&path, depth + 1, out);
            }
        } else {
            let kind = files::kind_of(&name);
            out.push(found(&name, &path, Target::File(path.clone(), kind)));
        }
    }
}

fn score(f: &Found, q: &str) -> Option<usize> {
    let at = f.lower.find(q)?;
    let word = at == 0 || !f.lower.as_bytes()[at - 1].is_ascii_alphanumeric();
    Some(if at == 0 { 0 } else if word { 1 } else { 2 })
}

fn glyph_for(t: &Target) -> Glyph {
    match t {
        Target::App(Kind::Files) => Glyph::Home,
        Target::App(Kind::Calendar) => Glyph::Clock,
        Target::App(Kind::Settings) => Glyph::Appearance,
        Target::App(_) => Glyph::Computer,
        Target::Pane(i) => match i {
            0 | 1 => Glyph::Globe,
            2 => Glyph::Computer,
            3 => Glyph::Drive,
            4 => Glyph::Clock,
            5 => Glyph::Appearance,
            6 => Glyph::Dock,
            7 => Glyph::Display,
            8 => Glyph::Picture,
            9 => Glyph::Keyboard,
            10 => Glyph::Mouse,
            _ => Glyph::Person,
        },
        Target::Folder(_) => Glyph::Home,
        Target::File(_, EntryKind::Image) => Glyph::Picture,
        Target::File(..) => Glyph::Doc,
    }
}

impl Spotlight {
    pub fn new(m: &M, screen: Rect, home: Option<&str>) -> Self {
        let mut index: Vec<Found> = APPS.iter().map(|(n, k)| found(n, "Application", Target::App(*k))).collect();
        index.extend(PANES.iter().enumerate().map(|(i, n)| found(n, "System Settings", Target::Pane(i))));
        if let Some(h) = home {
            walk(h, 0, &mut index);
        }
        let mut s = Self { rect: Rect::default(), surface: Surface::new(1, 1, 0), shadow: Mask::shadow(1, 1, 1.0, 1, 0), query: String::new(), index, shown: Vec::new(), sel: 0, rows: Vec::new() };
        s.layout(m, screen);
        s
    }

    fn search(&mut self) {
        let q = self.query.trim().to_lowercase();
        self.shown.clear();
        self.sel = 0;
        if q.is_empty() {
            return;
        }
        let mut hits: Vec<(usize, usize)> = self.index.iter().enumerate().filter_map(|(i, f)| score(f, &q).map(|s| (s, i))).collect();
        hits.sort_by_key(|&(s, i)| (s, i));
        self.shown = hits.into_iter().take(SHOWN).map(|(_, i)| i).collect();
    }

    fn layout(&mut self, m: &M, screen: Rect) {
        let w = m.p(620.0).min(screen.w - m.p(40.0));
        let field = m.p(52.0);
        let row = m.p(34.0);
        let pad = m.p(8.0);
        let list = if self.shown.is_empty() { 0 } else { pad + self.shown.len() as i32 * row + pad };
        let h = field + list;
        let x = screen.x + (screen.w - w) / 2;
        let y = screen.y + screen.h / 5;
        let old = (self.rect.w, self.rect.h);
        self.rect = Rect::new(x, y, w, h);
        self.rows = (0..self.shown.len()).map(|i| Rect::new(pad, field + pad + i as i32 * row, w - 2 * pad, row)).collect();
        if old != (w, h) {
            self.surface = Surface::new(w, h, 0);
            self.shadow = Mask::shadow(w, h, m.f(12.0), m.p(16.0), 90);
        }
        self.draw(m);
    }

    fn draw(&mut self, m: &M) {
        let t = theme::get();
        let accent = prefs::accent();
        let s = &mut self.surface;
        s.px.fill(0);
        let b = s.bounds();
        let clip = b;
        s.rounded(b, m.f(12.0), t.menu);
        s.rounded_border(b, m.f(12.0), 1.0, t.menu_border);
        let field = m.p(52.0);
        let (cx, cy, r) = (m.f(26.0), field as f32 / 2.0 - m.f(1.5), m.f(8.0));
        s.rounded_border(Rect::new((cx - r) as i32, (cy - r) as i32, (2.0 * r) as i32, (2.0 * r) as i32), r, m.f(2.0), t.dim);
        s.line(cx + r * 0.7, cy + r * 0.7, cx + r * 1.6, cy + r * 1.6, m.f(2.2), t.dim);
        let big = m.font * 1.55;
        let (asc, desc) = font::metrics(Face::Regular, big);
        let base = (field + asc - desc) / 2;
        let tx = m.f(48.0);
        let end = if self.query.is_empty() {
            font::draw(s, tx, base, Face::Regular, big, "Spotlight Search", t.faint, clip);
            tx
        } else {
            font::draw(s, tx, base, Face::Regular, big, &self.query, t.text, clip)
        };
        s.fill(Rect::new(end as i32 + m.p(1.0), base - asc, m.p(2.0).max(1), asc + desc.max(0) + m.p(2.0)), accent);
        if self.shown.is_empty() {
            return;
        }
        s.fill(Rect::new(0, field, b.w, 1), t.menu_sep);
        let (asc, desc) = font::metrics(Face::Regular, m.font);
        for (n, (&i, r)) in self.shown.iter().zip(&self.rows).enumerate() {
            let f = &self.index[i];
            let on = n == self.sel;
            if on {
                s.rounded(*r, m.f(6.0), accent);
            }
            let ink = if on { WHITE } else { t.text };
            let dim = if on { WHITE } else { t.dim };
            let size = m.f(18.0);
            let ic = Rect::new(r.x + m.p(6.0), r.y + (r.h - size as i32) / 2, size as i32, size as i32);
            let (tile, mark) = if on { (WHITE, accent) } else { (accent, WHITE) };
            s.rounded(ic, m.f(4.5), tile);
            art::glyph(s, glyph_for(&f.target), ic.x as f32 + size / 2.0, ic.y as f32 + size / 2.0, size * 0.62, mark, tile);
            let base = r.y + (r.h + asc - desc) / 2;
            let ww = font::measure(Face::Regular, m.font, &f.what).min(r.w / 2);
            let lx = r.x + m.p(34.0);
            let right = r.right() - m.p(10.0);
            font::draw(s, lx as f32, base, Face::Regular, m.font, &f.name, ink, Rect::new(lx, r.y, right - ww - m.p(16.0) - lx, r.h));
            let wx = right - ww;
            font::draw(s, wx as f32, base, Face::Regular, m.font, &f.what, dim, Rect::new(wx, r.y, ww, r.h));
        }
    }

    pub fn key(&mut self, m: &M, screen: Rect, k: Key) -> Action {
        match k {
            Key::Esc => return Action::Close,
            Key::Enter => return self.shown.get(self.sel).map_or(Action::None, |&i| Action::Open(self.index[i].target.clone())),
            Key::Up if !self.shown.is_empty() => self.sel = (self.sel + self.shown.len() - 1) % self.shown.len(),
            Key::Down | Key::Tab if !self.shown.is_empty() => self.sel = (self.sel + 1) % self.shown.len(),
            Key::Back => {
                self.query.pop();
                self.search();
            }
            Key::Char(c) if !c.is_control() && self.query.chars().count() < 64 => {
                self.query.push(c);
                self.search();
            }
            _ => return Action::None,
        }
        self.layout(m, screen);
        Action::None
    }

    pub fn row_at(&self, x: i32, y: i32) -> Option<usize> {
        self.rows.iter().position(|r| r.offset(self.rect.x, self.rect.y).contains(x, y))
    }

    pub fn hover(&mut self, m: &M, x: i32, y: i32) -> bool {
        match self.row_at(x, y) {
            Some(n) if n != self.sel => {
                self.sel = n;
                self.draw(m);
                true
            }
            _ => false,
        }
    }

    pub fn target(&self, n: usize) -> Option<Target> {
        self.shown.get(n).map(|&i| self.index[i].target.clone())
    }
}
