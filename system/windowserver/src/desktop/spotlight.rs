use alloc::collections::BTreeMap;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use super::art;
use super::files::{self, EntryKind};
use super::settings::PANES;
use super::ui::Key;
use super::{Kind, M, prefs, theme};
use crate::gfx::font::{self, Face};
use crate::gfx::{Mask, Rect, Surface};

const MAX_FILES: usize = 4000;
const MAX_DEPTH: usize = 8;
const SHOWN: usize = 8;
const WHITE: u32 = 0xFFFF_FFFF;

#[derive(Clone)]
pub enum Target {
    App(Kind),
    Installed(String),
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
    heads: Vec<(i32, usize)>,
    icons: BTreeMap<usize, Surface>,
}

const APPS: [(&str, Kind); 2] = [
    ("Launchpad", Kind::Launchpad),
    ("Disk Utility", Kind::Disks),
];

fn found(name: &str, what: &str, target: Target) -> Found {
    Found { name: name.to_string(), lower: name.to_lowercase(), what: what.to_string(), target }
}

fn walk(dir: &str, depth: usize, out: &mut Vec<Found>) {
    let mut entries: Vec<(String, bool)> = std::fs::read_dir(dir)
        .map(|d| d.filter_map(Result::ok).map(|e| (e.file_name().to_string_lossy().into_owned(), e.file_type().is_ok_and(|t| t.is_dir()))).collect())
        .unwrap_or_default();
    entries.sort();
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

fn icon_for(f: &Found, size: i32) -> Surface {
    match &f.target {
        Target::App(Kind::Launchpad) => art::launchpad_icon(size),
        Target::App(_) => art::disks_icon(size),
        Target::Installed(path) => art::app_icon_for(size, path, &f.name),
        Target::Pane(_) => art::settings_icon(size),
        Target::Folder(_) => art::folder_icon(size),
        Target::File(..) => bramble_draw::fileicons::file_icon(size, &f.name),
    }
}

impl Spotlight {
    pub fn new(m: &M, screen: Rect, home: Option<&str>) -> Self {
        let mut index: Vec<Found> = APPS.iter().map(|(n, k)| found(n, "Application", Target::App(*k))).collect();
        index.extend(super::assoc::apps(home).into_iter().filter(|a| a.window).map(|a| found(&a.title, "Application", Target::Installed(a.path))));
        index.extend(PANES.iter().enumerate().map(|(i, n)| found(n, "System Settings", Target::Pane(i))));
        if let Some(h) = home {
            walk(h, 0, &mut index);
        }
        let mut s = Self { rect: Rect::default(), surface: Surface::new(1, 1, 0), shadow: Mask::shadow(1, 1, 1.0, 1, 0), query: String::new(), index, shown: Vec::new(), sel: 0, rows: Vec::new(), heads: Vec::new(), icons: BTreeMap::new() };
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
        let top: Vec<usize> = hits.into_iter().take(SHOWN).map(|(_, i)| i).collect();
        let mut kinds: Vec<&str> = Vec::new();
        for &i in &top {
            if !kinds.contains(&self.index[i].what.as_str()) {
                kinds.push(self.index[i].what.as_str());
            }
        }
        let mut shown = Vec::new();
        for k in kinds {
            shown.extend(top.iter().copied().filter(|&i| self.index[i].what == k));
        }
        self.shown = shown;
    }

    fn layout(&mut self, m: &M, screen: Rect) {
        let w = m.p(620.0).min(screen.w - m.p(40.0));
        let field = m.p(52.0);
        let row = m.p(30.0);
        let head = m.p(24.0);
        let pad = m.p(8.0);
        self.rows.clear();
        self.heads.clear();
        let mut y = field + pad / 2;
        let mut last: Option<&str> = None;
        for &i in &self.shown {
            let what = self.index[i].what.as_str();
            if last != Some(what) {
                self.heads.push((y, i));
                y += head;
                last = Some(what);
            }
            self.rows.push(Rect::new(pad, y, w - 2 * pad, row));
            y += row;
        }
        let h = if self.shown.is_empty() { field } else { y + pad };
        let x = screen.x + (screen.w - w) / 2;
        let y = screen.y + screen.h / 5;
        let old = (self.rect.w, self.rect.h);
        self.rect = Rect::new(x, y, w, h);
        let size = m.p(24.0);
        self.icons.retain(|i, _| self.shown.contains(i));
        for &i in &self.shown {
            if !self.icons.contains_key(&i) {
                self.icons.insert(i, icon_for(&self.index[i], size));
            }
        }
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
        if t.dark {
            s.rounded_border(b.grow(-1), m.f(11.0), 1.0, 0x1A1A_1A1A);
        }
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
        let (hasc, hdesc) = font::metrics(Face::Bold, m.small);
        for &(y, i) in &self.heads {
            let label = &self.index[i].what;
            let base = y + (m.p(24.0) + hasc - hdesc) / 2 + m.p(1.0);
            font::draw(s, m.f(18.0), base, Face::Bold, m.small, label, t.dim, clip);
        }
        for (n, (&i, r)) in self.shown.iter().zip(&self.rows).enumerate() {
            let f = &self.index[i];
            let on = n == self.sel;
            if on {
                s.rounded(*r, m.f(6.0), accent);
            }
            let ink = if on { WHITE } else { t.text };
            let dim = if on { 0xD9D9_D9D9 } else { t.dim };
            if let Some(icon) = self.icons.get(&i) {
                s.blit(icon, r.x + m.p(6.0), r.y + (r.h - icon.h) / 2, clip);
            }
            let base = r.y + (r.h + asc - desc) / 2;
            let ww = font::measure(Face::Regular, m.font, &f.what).min(r.w / 2);
            let lx = r.x + m.p(38.0);
            let right = r.right() - m.p(10.0);
            font::draw(s, lx as f32, base, Face::Regular, m.font, &f.name, ink, Rect::new(lx, r.y, right - ww - m.p(16.0) - lx, r.h));
            if on {
                let wx = right - ww;
                font::draw(s, wx as f32, base, Face::Regular, m.font, &f.what, dim, Rect::new(wx, r.y, ww, r.h));
            }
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
