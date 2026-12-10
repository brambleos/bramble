use std::format;
use std::string::String;
use std::vec::Vec;

use crate::settings::TOOLBAR;
use crate::ui::{Group, button, ellipsize, human, row};
use crate::{M, art, prefs, theme};
use crate::gfx::{Face, Rect, Surface, font, rgb};
use crate::{block, timer, vfs};

const SIDE: f32 = 210.0;
const ROW: f32 = 26.0;
const HEAD: f32 = 24.0;
const GREEN: u32 = rgb(52, 199, 89);
const AMBER: u32 = rgb(255, 159, 10);
const RED: u32 = rgb(255, 69, 58);

#[derive(Clone)]
enum Row {
    Heading(&'static str),
    Disk(block::Info),
    Volume(vfs::Volume),
}

#[derive(Clone, PartialEq)]
enum Key {
    Disk(String),
    Volume(String, String),
}

#[derive(Clone, Copy, PartialEq)]
enum Hit {
    Row(usize),
    FirstAid,
    Eject,
    Open,
}

pub enum Action {
    None,
    Redraw,
    FirstAid(vfs::Id, String),
    Eject(vfs::Id),
    Open(String),
}

pub struct Disks {
    rows: Vec<Row>,
    sel: Option<Key>,
    seen: u64,
    last: u64,
    hits: Vec<(Rect, Hit)>,
    pub status: String,
}

fn key(r: &Row) -> Option<Key> {
    match r {
        Row::Heading(_) => None,
        Row::Disk(d) => Some(Key::Disk(d.name.clone())),
        Row::Volume(v) => Some(Key::Volume(v.device.clone(), v.name.clone())),
    }
}

fn load() -> Vec<Row> {
    let disks = block::list();
    let vols = vfs::with(|fs| fs.volumes()).unwrap_or_default();
    let mut rows = Vec::new();
    for (title, external) in [("Internal", false), ("External", true)] {
        let mine: Vec<&block::Info> = disks.iter().filter(|d| (d.removable && !d.system) == external).collect();
        if mine.is_empty() {
            continue;
        }
        rows.push(Row::Heading(title));
        for d in mine {
            rows.push(Row::Disk(d.clone()));
            let mut list: Vec<&vfs::Volume> = vols.iter().filter(|v| v.device == d.name).collect();
            list.sort_by_key(|v| (!v.system, v.path.clone()));
            for v in list {
                rows.push(Row::Volume(v.clone()));
            }
        }
    }
    rows
}

fn kind_name(v: &vfs::Volume) -> String {
    match v.kind.as_str() {
        "bramblefs" => String::from("BrambleFS"),
        "vfat" => String::from("FAT"),
        "exfat" => String::from("exFAT"),
        k @ ("ext2" | "ext3" | "ext4") => String::from(k),
        k => k.to_uppercase(),
    }
}

fn shown_name(v: &vfs::Volume) -> String {
    if v.system && (v.path == "/" || v.path.is_empty()) { String::from("Bramble") } else { v.name.clone() }
}

impl Disks {
    pub fn new() -> Self {
        let rows = load();
        let sel = rows.iter().find(|r| matches!(r, Row::Volume(_))).and_then(key);
        Self { rows, sel, seen: vfs::generation(), last: timer::now(), hits: Vec::new(), status: String::new() }
    }

    fn selected(&self) -> Option<&Row> {
        let k = self.sel.as_ref()?;
        self.rows.iter().find(|r| key(r).as_ref() == Some(k))
    }

    fn checking(&self) -> bool {
        self.rows.iter().any(|r| matches!(r, Row::Volume(v) if v.health.as_deref().is_some_and(|h| h.starts_with("checking"))))
    }

    pub fn refresh(&mut self, now: u64) -> bool {
        let now_gen = vfs::generation();
        let due = now.saturating_sub(self.last) >= timer::us_to_ticks(if self.checking() { 500_000 } else { 2_000_000 });
        if now_gen == self.seen && !due {
            return false;
        }
        self.seen = now_gen;
        self.last = now;
        let rows = load();
        let changed = rows.len() != self.rows.len()
            || rows.iter().zip(&self.rows).any(|(a, b)| match (a, b) {
                (Row::Volume(x), Row::Volume(y)) => x.free != y.free || x.health != y.health || x.checked != y.checked || x.read_only != y.read_only || x.name != y.name,
                (Row::Disk(x), Row::Disk(y)) => x.name != y.name || x.blocks != y.blocks,
                (Row::Heading(x), Row::Heading(y)) => x != y,
                _ => true,
            });
        self.rows = rows;
        if self.selected().is_none() {
            self.sel = self.rows.iter().find(|r| matches!(r, Row::Volume(_) | Row::Disk(_))).and_then(key);
        }
        changed
    }

    pub fn key(&mut self, k: crate::ui::Key) -> Action {
        let keys: Vec<Key> = self.rows.iter().filter_map(key).collect();
        if keys.is_empty() {
            return Action::None;
        }
        let at = self.sel.as_ref().and_then(|s| keys.iter().position(|k| k == s));
        let next = match (k, at) {
            (crate::ui::Key::Down, Some(i)) => (i + 1).min(keys.len() - 1),
            (crate::ui::Key::Up, Some(i)) => i.saturating_sub(1),
            (crate::ui::Key::Down | crate::ui::Key::Up, None) => 0,
            _ => return Action::None,
        };
        self.sel = Some(keys[next].clone());
        Action::Redraw
    }

    pub fn in_band(&self, m: &M, x: i32, y: i32) -> bool {
        y < m.p(TOOLBAR) && !self.hits.iter().any(|(r, _)| r.contains(x, y))
    }

    pub fn click(&mut self, x: i32, y: i32) -> Action {
        let Some(&(_, hit)) = self.hits.iter().find(|(r, _)| r.contains(x, y)) else { return Action::None };
        match hit {
            Hit::Row(i) => {
                self.sel = self.rows.get(i).and_then(key);
                Action::Redraw
            }
            Hit::FirstAid => match self.selected() {
                Some(Row::Volume(v)) => Action::FirstAid(v.id, shown_name(v)),
                _ => Action::None,
            },
            Hit::Eject => match self.selected() {
                Some(Row::Volume(v)) if !v.system => Action::Eject(v.id),
                Some(Row::Disk(d)) if !d.system => {
                    let name = d.name.clone();
                    match self.rows.iter().find(|r| matches!(r, Row::Volume(v) if v.device == name)) {
                        Some(Row::Volume(v)) => Action::Eject(v.id),
                        _ => Action::None,
                    }
                }
                _ => Action::None,
            },
            Hit::Open => match self.selected() {
                Some(Row::Volume(v)) => Action::Open(if v.path.is_empty() { String::from("/") } else { v.path.clone() }),
                _ => Action::None,
            },
        }
    }

    pub fn draw(&mut self, s: &mut Surface, m: &M, active: bool) {
        self.hits.clear();
        let b = s.bounds();
        let t = theme::get();
        let side = m.p(SIDE);
        let tb = m.p(TOOLBAR);
        let clip = s.bounds();
        s.fill(b, t.window);
        s.fill(Rect::new(side, 0, b.w - side, tb), t.window);
        s.fill(Rect::new(side, tb - 1, b.w - side, 1), t.line);
        let (tasc, tdesc) = font::metrics(Face::Bold, m.f(15.0));
        font::draw(s, (side + m.p(18.0)) as f32, (tb + tasc - tdesc) / 2, Face::Bold, m.f(15.0), "Disk Utility", if active { t.text } else { t.dim }, clip);
        s.fill(Rect::new(0, 0, side, b.h), if active { t.sidebar } else { t.sidebar_off });
        s.fill(Rect::new(side - 1, 0, 1, b.h), t.divider);
        self.draw_sidebar(s, m, active);
        let pane = Rect::new(side, tb, b.w - side, b.h - tb);
        match self.selected().cloned() {
            Some(Row::Volume(v)) => self.draw_volume(s, m, pane, &v),
            Some(Row::Disk(d)) => self.draw_disk(s, m, pane, &d),
            _ => {
                let msg = "No disks found";
                let tw = font::measure(Face::Regular, m.font, msg);
                font::draw(s, (pane.x + (pane.w - tw) / 2) as f32, pane.y + pane.h / 2, Face::Regular, m.font, msg, t.dim, clip);
            }
        }
    }

    fn draw_sidebar(&mut self, s: &mut Surface, m: &M, active: bool) {
        let t = theme::get();
        let clip = s.bounds();
        let side = m.p(SIDE);
        let (asc, desc) = font::metrics(Face::Regular, m.font);
        let mut y = m.p(TOOLBAR) + m.p(4.0);
        let icon = m.p(18.0);
        let rows = self.rows.clone();
        for (i, r) in rows.iter().enumerate() {
            match r {
                Row::Heading(h) => {
                    font::draw(s, (m.p(14.0)) as f32, y + m.p(16.0), Face::Bold, m.small, h, t.dim, clip);
                    y += m.p(HEAD);
                }
                Row::Disk(_) | Row::Volume(_) => {
                    let rr = Rect::new(m.p(8.0), y, side - m.p(16.0), m.p(ROW));
                    let selected = key(r) == self.sel;
                    if selected {
                        s.rounded(rr, m.f(6.0), if active { prefs::accent() } else { t.selection_off });
                    }
                    let (indent, label, external) = match r {
                        Row::Disk(d) => (0, if d.model.is_empty() { d.name.clone() } else { d.model.clone() }, d.removable && !d.system),
                        Row::Volume(v) => (m.p(16.0), shown_name(v), !v.system),
                        _ => unreachable!(),
                    };
                    let ix = rr.x + m.p(6.0) + indent;
                    let ic = art::drive_icon(icon, external);
                    s.blit(&ic, ix, rr.y + (rr.h - icon) / 2, clip);
                    let color = if selected && active { rgb(255, 255, 255) } else { t.text };
                    let tx = ix + icon + m.p(7.0);
                    let label = ellipsize(Face::Regular, m.font, &label, rr.right() - tx - m.p(6.0));
                    font::draw(s, tx as f32, rr.y + (rr.h + asc - desc) / 2, Face::Regular, m.font, &label, color, clip);
                    if let Row::Volume(v) = r
                        && let Some(c) = dot(v)
                    {
                        s.circle((rr.right() - m.p(10.0)) as f32, (rr.y + rr.h / 2) as f32, m.f(3.5), c);
                    }
                    self.hits.push((rr, Hit::Row(i)));
                    y += m.p(ROW);
                }
            }
        }
    }

    fn header(&mut self, s: &mut Surface, m: &M, pane: Rect, title: &str, sub: &str, external: bool) -> i32 {
        let t = theme::get();
        let clip = s.bounds();
        let icon = m.p(52.0);
        let x = pane.x + m.p(20.0);
        let y = pane.y + m.p(16.0);
        let ic = art::drive_icon(icon, external);
        s.blit(&ic, x, y, clip);
        let tx = x + icon + m.p(14.0);
        let width = pane.right() - tx - m.p(16.0);
        font::draw(s, tx as f32, y + m.p(22.0), Face::Bold, m.f(17.0), &ellipsize(Face::Bold, m.f(17.0), title, width), t.text, clip);
        font::draw(s, tx as f32, y + m.p(42.0), Face::Regular, m.small, &ellipsize(Face::Regular, m.small, sub, width), t.dim, clip);
        y + icon + m.p(14.0)
    }

    fn buttons(&mut self, s: &mut Surface, m: &M, pane: Rect, list: &[(&str, Hit, bool)]) {
        let h = m.p(24.0);
        let w = m.p(96.0);
        let mut x = pane.x + m.p(20.0);
        let y = pane.bottom() - m.p(20.0) - h;
        for (label, hit, enabled) in list.iter() {
            let r = Rect::new(x, y, w, h);
            button(s, m, r, label, false);
            if !enabled {
                s.rounded(r, m.f(6.0), crate::gfx::with_alpha(theme::get().window, 150));
            } else {
                self.hits.push((r, *hit));
            }
            x += w + m.p(8.0);
        }
        if !self.status.is_empty() {
            let clip = s.bounds();
            let width = pane.right() - x - m.p(20.0);
            let text = ellipsize(Face::Regular, m.small, &self.status, width);
            font::draw(s, (x + m.p(6.0)) as f32, y + h / 2 + m.p(4.0), Face::Regular, m.small, &text, theme::get().dim, clip);
        }
    }

    fn draw_volume(&mut self, s: &mut Surface, m: &M, pane: Rect, v: &vfs::Volume) {
        let t = theme::get();
        let clip = s.bounds();
        let name = shown_name(v);
        let place = if v.path.is_empty() { "/" } else { v.path.as_str() };
        let sub = format!("{} volume · {} · {place}", kind_name(v), human(v.total));
        let mut y = self.header(s, m, pane, &name, &sub, !v.system);
        let x = pane.x + m.p(20.0);
        let w = pane.w - m.p(40.0);
        let used = v.total.saturating_sub(v.free);
        let bar = Rect::new(x, y, w, m.p(14.0));
        s.rounded(bar, m.f(4.0), t.track);
        if v.total > 0 {
            let uw = ((bar.w as u128 * used as u128) / v.total as u128) as i32;
            if uw > 0 {
                let fill = Rect::new(bar.x, bar.y, uw.max(m.p(8.0)).min(bar.w), bar.h);
                s.rounded(fill, m.f(4.0), prefs::accent());
            }
        }
        y += bar.h + m.p(8.0);
        let legend = format!("{} used · {} free", human(used), human(v.free));
        font::draw(s, x as f32, y + m.p(10.0), Face::Regular, m.small, &legend, t.dim, clip);
        y += m.p(22.0);
        let status = match (&v.health, &v.checked) {
            (Some(h), _) => h.clone(),
            (None, Some(c)) => format!("checked: {c}"),
            (None, None) => String::from("OK"),
        };
        let mut rows = std::vec![
            row("Mount point", place),
            row("Format", kind_name(v)),
            row("Capacity", human(v.total)),
            row("Device", v.device.clone()),
            row("Access", if v.read_only { "read-only" } else { "read and write" }),
            (String::from("Status"), status, dot(v)),
        ];
        let max_rows = ((pane.bottom() - m.p(64.0) - y) / m.p(34.0)).max(0) as usize;
        rows.truncate(max_rows);
        let mut g = Group { s, m, x, w, y };
        g.rows(&rows);
        let eject = !v.system;
        let check = !v.read_only && v.health.as_deref().is_none_or(|h| !h.starts_with("checking"));
        self.buttons(s, m, pane, &[("First Aid", Hit::FirstAid, check), ("Eject", Hit::Eject, eject), ("Open", Hit::Open, true)]);
    }

    fn draw_disk(&mut self, s: &mut Surface, m: &M, pane: Rect, d: &block::Info) {
        let title = if d.model.is_empty() { d.name.clone() } else { d.model.clone() };
        let external = d.removable && !d.system;
        let sub = format!("{} · {}", if external { "External disk" } else { "Internal disk" }, human(d.bytes()));
        let y = self.header(s, m, pane, &title, &sub, external);
        let x = pane.x + m.p(20.0);
        let w = pane.w - m.p(40.0);
        let volumes = self.rows.iter().filter(|r| matches!(r, Row::Volume(v) if v.device == d.name)).count();
        let mut rows = std::vec![
            row("Device", d.name.clone()),
            row("Capacity", human(d.bytes())),
            row("Block size", format!("{} bytes", d.block_size)),
            row("Volumes", format!("{volumes}")),
            row("Removable", if d.removable { "yes" } else { "no" }),
            row("Access", if d.read_only { "read-only" } else { "read and write" }),
        ];
        let max_rows = ((pane.bottom() - m.p(64.0) - y) / m.p(34.0)).max(0) as usize;
        rows.truncate(max_rows);
        let mut g = Group { s, m, x, w, y };
        g.rows(&rows);
        self.buttons(s, m, pane, &[("Eject", Hit::Eject, external && volumes > 0)]);
    }
}

fn dot(v: &vfs::Volume) -> Option<u32> {
    match (&v.health, &v.checked) {
        (Some(h), _) if h.starts_with("checking") || h.starts_with("read-only") => Some(AMBER),
        (Some(_), _) => Some(RED),
        (None, Some(c)) if c.starts_with("damaged") => Some(RED),
        (None, Some(c)) if c.starts_with("repaired") => Some(AMBER),
        _ => Some(GREEN),
    }
}
