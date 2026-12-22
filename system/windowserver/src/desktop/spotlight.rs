use alloc::collections::BTreeMap;
use alloc::string::{String, ToString};
use alloc::sync::Arc;
use alloc::vec::Vec;

use super::art;
use super::files::{self, EntryKind};
use super::settings::PANES;
use super::ui::Key;
use super::{glass, Kind, M, prefs, solid, theme};
use crate::gfx::font::{self, Face};
use crate::gfx::{Mask, Rect, Surface, rgb, rgba, with_alpha};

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
    /// The blurred desktop under the capsule, gathered by the desktop proper.
    /// `draw` uses it only while it is the right size for the box, so a keystroke
    /// that grows the list still shows the opaque field until the desktop answers
    /// with a plate for the new rectangle - one frame at worst, and the plate
    /// then stays good until the query changes the size again.
    backdrop: Option<Arc<Surface>>,
}

const APPS: [(&str, Kind); 1] = [
    ("Launchpad", Kind::Launchpad),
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

fn group(t: &Target) -> &'static str {
    match t {
        Target::App(_) | Target::Installed(_) => "Applications",
        Target::Pane(_) => "System Settings",
        Target::Folder(_) => "Folders",
        Target::File(..) => "Documents",
    }
}

fn score(f: &Found, q: &str) -> Option<usize> {
    let at = f.lower.find(q)?;
    let word = at == 0 || !f.lower.as_bytes()[at - 1].is_ascii_alphanumeric();
    Some(if at == 0 { 0 } else if word { 1 } else { 2 })
}

fn icon_for(f: &Found, size: i32) -> Surface {
    match &f.target {
        Target::App(_) => art::launchpad_icon(size),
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
            let start = index.len();
            walk(h, 0, &mut index);
            for f in &mut index[start..] {
                let parent = f.what.rsplit_once('/').map_or("", |(p, _)| p);
                f.what = match parent.strip_prefix(h) {
                    Some(rest) => alloc::format!("~{rest}"),
                    None => parent.to_string(),
                };
            }
        }
        let mut s = Self { rect: Rect::default(), surface: Surface::new(1, 1, 0), shadow: Mask::shadow(1, 1, 1.0, 1, 0), query: String::new(), index, shown: Vec::new(), sel: 0, rows: Vec::new(), heads: Vec::new(), icons: BTreeMap::new(), backdrop: None };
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
            if !kinds.contains(&group(&self.index[i].target)) {
                kinds.push(group(&self.index[i].target));
            }
        }
        let mut shown = Vec::new();
        for k in kinds {
            shown.extend(top.iter().copied().filter(|&i| group(&self.index[i].target) == k));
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
            let what = group(&self.index[i].target);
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

    /// The plate the desktop frosted for the current rectangle, and a redraw
    /// with it. Called by the desktop before it publishes the layer, so the
    /// capsule is never seen over the wrong backdrop.
    pub fn set_backdrop(&mut self, plate: Arc<Surface>) {
        self.backdrop = Some(plate);
    }

    pub fn redraw(&mut self, m: &M) {
        self.draw(m);
    }

    fn draw(&mut self, m: &M) {
        let t = theme::get();
        let accent = prefs::accent();
        let s = &mut self.surface;
        s.px.fill(0);
        let b = s.bounds();
        let clip = b;
        // In Liquid Glass the box is a sheet over the plate: the empty field is
        // the capsule the style asks for, and once results appear the same sheet
        // grows into a panel - the corners of a panel, deep enough to keep the
        // reading the list wants. Without a plate, or in the old style, it is
        // the opaque menu card it has always been.
        let plate = match (&self.backdrop, theme::glass()) {
            (Some(p), true) if p.w == b.w && p.h == b.h => Some(p),
            _ => None,
        };
        // The ink the text on the sheet is drawn in. On a plate the capsule
        // darkens or brightens with what is behind it, and the palette's dim and
        // faint greys (134 and 176 on a light sheet that can be as dark as the
        // window under it, 150 and 96 on a dark sheet over a white one) do not
        // hold 4.5:1 against it. So on a plate the glyphs are black at the
        // light sheet's mix and white at the dark one's: 4.5:1 or more over a
        // black window and over a white one (measured in out/glass.md).
        // The second and third ranks cannot be as translucent as the palette's
        // greys: a dark sheet over the Lagoon wallpaper comes out at about
        // (42,119,142), a luminance of 0.156, and white at 226 of 255 on it
        // reads at 4.2:1 - under the 4.5 floor. So in dark the three ranks are
        // white at 255, 250 and 240, which hold 5.1, 4.9 and 4.7 there, and in
        // light they are black at 255, 214 and 190 (measured in out/glass.md).
        let on_sheet = plate.is_some();
        let (sheet_ink, sheet_dim, sheet_faint) = if on_sheet {
            if t.dark { (rgb(255, 255, 255), with_alpha(rgb(255, 255, 255), 250), with_alpha(rgb(255, 255, 255), 240)) } else { (rgb(0, 0, 0), with_alpha(rgb(0, 0, 0), 214), with_alpha(rgb(0, 0, 0), 190)) }
        } else {
            (t.text, t.dim, t.faint)
        };
        match plate {
            Some(p) => {
                let radius = if self.shown.is_empty() { b.h as f32 / 2.0 } else { glass::panel(m) };
                glass::sheet(s, p, b, radius, m, &glass::ink());
            }
            None => {
                s.rounded(b, m.f(12.0), solid(t.menu));
                s.rounded_border(b, m.f(12.0), 1.0, t.menu_border);
                if t.dark {
                    s.rounded_border(b.grow(-1), m.f(11.0), 1.0, rgba(255, 255, 255, 24));
                }
            }
        }
        let field = m.p(52.0);
        let (cx, cy, r) = (m.f(26.0), field as f32 / 2.0 - m.f(1.5), m.f(8.0));
        super::ui::search_glass(s, cx, cy, r, m.f(2.0), sheet_dim);
        let big = m.font * 1.55;
        let (asc, desc) = font::metrics(Face::Regular, big);
        let base = (field + asc - desc) / 2;
        let tx = m.f(48.0);
        let end = if self.query.is_empty() {
            font::draw(s, tx, base, Face::Regular, big, "Spotlight Search", sheet_faint, clip);
            tx
        } else {
            font::draw(s, tx, base, Face::Regular, big, &self.query, sheet_ink, clip)
        };
        s.fill(Rect::new(end as i32 + m.p(1.0), base - asc, m.p(2.0).max(1), asc + desc.max(0) + m.p(2.0)), accent);
        if self.shown.is_empty() {
            return;
        }
        s.fill(Rect::new(0, field, b.w, 1), t.menu_sep);
        let (asc, desc) = font::metrics(Face::Regular, m.font);
        let (hasc, hdesc) = font::metrics(Face::Bold, m.small);
        for &(y, i) in &self.heads {
            let label = group(&self.index[i].target);
            let base = y + (m.p(24.0) + hasc - hdesc) / 2 + m.p(1.0);
            font::draw(s, m.f(18.0), base, Face::Bold, m.small, label, sheet_dim, clip);
        }
        for (n, (&i, r)) in self.shown.iter().zip(&self.rows).enumerate() {
            let f = &self.index[i];
            let on = n == self.sel;
            if on {
                s.rounded(*r, m.f(if theme::glass() { 10.0 } else { 6.0 }), accent);
            }
            let ink = if on { WHITE } else { sheet_ink };
            let dim = if on { 0xD9D9_D9D9 } else { sheet_dim };
            if let Some(icon) = self.icons.get(&i) {
                s.blit(icon, r.x + m.p(6.0), r.y + (r.h - icon.h) / 2, clip);
            }
            let base = r.y + (r.h + asc - desc) / 2;
            let place = on && matches!(f.target, Target::Folder(_) | Target::File(..));
            let mut what = if place { f.what.clone() } else { String::new() };
            while font::measure(Face::Regular, m.font, &what) > r.w / 2 && what.chars().count() > 2 {
                what = alloc::format!("…{}", what.chars().skip(2).collect::<String>());
            }
            let ww = font::measure(Face::Regular, m.font, &what);
            let lx = r.x + m.p(38.0);
            let right = r.right() - m.p(10.0);
            font::draw(s, lx as f32, base, Face::Regular, m.font, &f.name, ink, Rect::new(lx, r.y, right - ww - m.p(16.0) - lx, r.h));
            if place {
                let wx = right - ww;
                font::draw(s, wx as f32, base, Face::Regular, m.font, &what, dim, Rect::new(wx, r.y, ww + 1, r.h));
            }
        }
    }

    pub fn key(&mut self, m: &M, screen: Rect, k: Key) -> Action {
        match k {
            Key::Esc if self.query.is_empty() => return Action::Close,
            Key::Esc => {
                self.query.clear();
                self.search();
            }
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

    pub fn erase(&mut self, m: &M, screen: Rect, all: bool) {
        erase(&mut self.query, all);
        self.search();
        self.layout(m, screen);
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

pub fn erase(query: &mut String, all: bool) {
    if all {
        query.clear();
        return;
    }
    while query.ends_with(char::is_whitespace) {
        query.pop();
    }
    while query.chars().last().is_some_and(|c| !c.is_whitespace()) {
        query.pop();
    }
}
