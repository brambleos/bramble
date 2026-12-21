use alloc::string::String;
use alloc::format;
use alloc::vec;
use alloc::vec::Vec;

use super::launchpad::Launch;
use super::planes::Layer;
use super::{DOCK, Desktop, Drag, Ghost, Kind, M, Mode, PINNED, SEPARATOR, Slot, art, assoc, dock_icons, faded, files, kind_name, magnified_size, prefs, slot_key, theme, veil};
use crate::gfx::font::{self, Face};
use crate::gfx::{self, Rect, Surface, rgba};
use crate::{app, timer};

const SLIDE_US: f32 = 60_000.0;
const FLY_US: f32 = 240_000.0;
const PUFF_US: f32 = 380_000.0;
const REMOVE_AFTER_US: u64 = 450_000;
const ITEMS_MAX: usize = 32;
pub(super) const OWN: i32 = -77_777;

#[derive(Clone, PartialEq, Debug)]
pub(super) enum Carried {
    App { path: String, title: String },
    Paths(Vec<String>),
    Slot(usize),
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Offer {
    Nothing,
    Gap(usize),
    Onto(usize),
}

struct Fly {
    key: String,
    from: Rect,
    icon: Surface,
    start: u64,
    ticks: u32,
}

struct Puff {
    icon: Surface,
    start: u64,
    ticks: u32,
}

#[derive(Default)]
pub(super) struct Edit {
    room: Vec<f32>,
    room_to: Vec<f32>,
    vis: Vec<f32>,
    vis_to: Vec<f32>,
    last: u64,
    gap: Option<usize>,
    lifted: Option<String>,
    lift_icon: Option<Surface>,
    lift_at: (i32, i32),
    off_since: Option<u64>,
    hint: bool,
    fly: Option<Fly>,
    puff: Option<Puff>,
    resync: bool,
    names: String,
    frames: Vec<u32>,
}

impl Edit {
    fn fit(&mut self, n: usize) {
        if self.vis.len() != n || self.room.len() != n + 1 {
            self.room = vec![0.0; n + 1];
            self.room_to = vec![0.0; n + 1];
            self.vis = vec![1.0; n];
            self.vis_to = vec![1.0; n];
            self.gap = None;
        }
    }

    pub(super) fn reset(&mut self) {
        self.room.clear();
        self.room_to.clear();
        self.vis.clear();
        self.vis_to.clear();
        self.gap = None;
    }

    fn at_rest(&self) -> bool {
        self.room.iter().chain(&self.room_to).all(|&r| r == 0.0) && self.vis.iter().chain(&self.vis_to).all(|&v| v == 1.0)
    }

    fn busy(&self) -> bool {
        self.gap.is_some() || self.lifted.is_some() || self.fly.is_some() || self.puff.is_some() || !self.at_rest()
    }

    fn still(&self) -> bool {
        self.room == self.room_to && self.vis == self.vis_to && self.fly.is_none() && self.puff.is_none() && !(self.lifted.is_some() && self.off_since.is_some() && !self.hint)
    }
}

fn is_app(s: &Slot) -> bool {
    matches!(s, Slot::Kind(_) | Slot::App { .. })
}

fn file_name(path: &str) -> String {
    let t = path.trim_end_matches('/');
    String::from(t.rsplit('/').next().filter(|n| !n.is_empty()).unwrap_or("/"))
}

fn window_app(path: &str) -> bool {
    app::manifest_head(path).and_then(|h| app::manifest_value(&h, "permissions")).is_some_and(|p| p.split(',').any(|x| x.trim() == "window"))
}

fn doc_slot(path: &str) -> Option<Slot> {
    let md = std::fs::metadata(path).ok()?;
    Some(Slot::Doc { path: String::from(path), name: file_name(path), folder: md.is_dir() })
}

fn app_slot(path: &str) -> Option<Slot> {
    let head = app::manifest_head(path)?;
    Some(Slot::App { path: String::from(path), title: app::display_name(&head, path) })
}

fn same(a: &str, b: &str) -> bool {
    a.eq_ignore_ascii_case(b)
}

fn label(m: &M, text: &str) -> Surface {
    let t = theme::get();
    let tw = font::measure(Face::Regular, m.font, text);
    let (w, h) = (tw + m.p(20.0), m.p(24.0));
    let mut s = Surface::new(w, h, 0);
    s.rounded(s.bounds(), m.f(6.0), t.tooltip);
    s.rounded_border(s.bounds(), m.f(6.0), 1.0, t.menu_border);
    let (asc, desc) = font::metrics(Face::Regular, m.font);
    let clip = s.bounds();
    font::draw(&mut s, m.f(10.0), (h + asc - desc) / 2, Face::Regular, m.font, text, t.text, clip);
    s
}

fn lifted_ghost(m: &M, icon: &Surface, hint: bool) -> (Surface, i32, i32) {
    let tag = label(m, "Remove");
    let space = m.p(6.0);
    let w = icon.w.max(tag.w);
    let h = tag.h + space + icon.h;
    let mut s = Surface::new(w, h, 0);
    let clip = s.bounds();
    let ix = (w - icon.w) / 2;
    s.blit(&faded(icon, 235), ix, tag.h + space, clip);
    if hint {
        s.blit(&tag, (w - tag.w) / 2, 0, clip);
    }
    (s, ix, tag.h + space)
}

fn puff_frame(m: &M, icon: &Surface, w: i32, h: i32, t: f32) -> Surface {
    let mut s = Surface::new(w, h, 0);
    let clip = s.bounds();
    let (cx, cy) = (w as f32 / 2.0, (h - icon.h / 2) as f32);
    let k = 1.0 - veil::ease(t);
    let size = ((icon.w as f32) * (0.25 + 0.75 * k)) as i32;
    if size > 0 {
        let small = art::scale(icon, size, size);
        s.blit(&faded(&small, (255.0 * k) as u32), (cx - size as f32 / 2.0) as i32, (cy - size as f32 / 2.0) as i32, clip);
    }
    let reach = icon.w as f32 * (0.2 + 0.55 * veil::ease(t));
    let fade = (1.0 - t).clamp(0.0, 1.0);
    for i in 0..7 {
        let a = i as f32 * core::f32::consts::TAU / 7.0 + 0.4;
        let r = m.f(4.0) + icon.w as f32 * 0.16 * veil::ease(t) + (i % 2) as f32 * m.f(2.0);
        let (px, py) = (cx + gfx::cos(a) * reach, cy + gfx::sin(a) * reach * 0.8);
        s.circle(px, py, r, rgba(235, 235, 240, (190.0 * fade) as u8));
    }
    s
}

impl Desktop {
    pub(super) fn dock_moving(&self) -> bool {
        !self.dock_edit.still() || self.pad.as_ref().is_some_and(|p| p.animating()) || self.pad_out.is_some()
    }

    pub(super) fn dock_edit_active(&self) -> bool {
        let e = &self.dock_edit;
        e.vis.len() == self.slots.len() && !e.at_rest()
    }

    pub(super) fn dock_hold_sync(&mut self) -> bool {
        if self.dock_edit.busy() {
            self.dock_edit.resync = true;
            return true;
        }
        self.dock_edit.reset();
        false
    }

    pub(super) fn divider(&self) -> usize {
        self.slots.iter().position(|s| !is_app(s)).unwrap_or(self.slots.len())
    }

    fn unit(&self) -> i32 {
        self.dock_size + self.m.p(4.0)
    }

    pub(super) fn dock_xs(&self, sizes: &[i32]) -> (Vec<i32>, i32, i32) {
        let (pad, gap, sep) = (self.m.p(6.0), self.m.p(4.0), self.m.p(SEPARATOR));
        let n = sizes.len();
        let e = &self.dock_edit;
        let fitted = e.vis.len() == n && e.room.len() == n + 1;
        let unit = self.unit() as f32;
        let div = self.divider();
        let mut x = pad as f32;
        let mut sep_x = 0;
        let mut xs = Vec::with_capacity(n);
        for (i, &size) in sizes.iter().enumerate() {
            if i == div {
                if fitted {
                    x += e.room[n] * unit;
                }
                sep_x = gfx::round(x) - gap / 2 + sep / 2;
                x += sep as f32;
            }
            if fitted {
                x += e.room[i] * unit;
            }
            xs.push(gfx::round(x));
            let foot = (size + gap) as f32;
            x += if fitted { foot * e.vis[i] } else { foot };
        }
        (xs, sep_x, gfx::round(x) - gap + pad)
    }

    pub(super) fn dock_left(&self, left: i32, w: i32) -> i32 {
        if self.dock_edit_active() { (self.screen.w - w) / 2 } else { left }
    }

    pub(super) fn dock_shows(&self, i: usize) -> bool {
        let e = &self.dock_edit;
        let Some(s) = self.slots.get(i) else { return true };
        let key = slot_key(s);
        let grown = e.vis.len() != self.slots.len() || e.vis.get(i).is_none_or(|&v| v >= 0.5);
        grown && e.lifted.as_ref() != Some(&key) && e.fly.as_ref().is_none_or(|f| f.key != key)
    }

    pub(super) fn log_dock_names(&mut self) {
        if self.dock_edit.busy() {
            return;
        }
        let names: Vec<String> = (0..self.slots.len()).map(|i| self.slot_name(i)).collect();
        let names = names.join("|");
        if names != self.dock_edit.names {
            crate::println!("desktop: dock has {names}");
            self.dock_edit.names = names;
        }
    }

    pub(super) fn kept_extras(&self, v: &mut Vec<Slot>) {
        let hidden = |n: &str| self.prefs.dock_hidden.iter().any(|h| same(h, n));
        // Kept from when Disk Utility was a part of the desktop.
        if self.prefs.dock_keep.iter().any(|k| same(k, "Disk Utility")) && !hidden("Disk Utility") {
            v.extend(app_slot("/System/Applications/diskutil.app"));
        }
        for path in self.prefs.dock_items.iter().filter(|p| p.ends_with(".app")) {
            if v.iter().any(|s| matches!(s, Slot::App { path: q, .. } if q == path)) {
                continue;
            }
            if let Some(s) = app_slot(path).filter(|s| matches!(s, Slot::App { title, .. } if !hidden(title))) {
                v.push(s);
            }
        }
    }

    pub(super) fn add_docs(&self, v: &mut Vec<Slot>) {
        let at = v.iter().position(|s| matches!(s, Slot::Bin)).unwrap_or(v.len());
        let docs: Vec<Slot> = self.prefs.dock_items.iter().filter(|p| !p.ends_with(".app")).filter_map(|p| doc_slot(p)).collect();
        v.splice(at..at, docs);
    }

    pub(super) fn dock_kept(&self, s: &Slot) -> bool {
        let hidden = |n: &str| self.prefs.dock_hidden.iter().any(|h| same(h, n));
        match s {
            Slot::Kind(k) if DOCK.contains(k) => !hidden(kind_name(*k)),
            Slot::Kind(k) => self.prefs.dock_keep.iter().any(|n| same(n, kind_name(*k))) && !hidden(kind_name(*k)),
            Slot::App { path, title } => (self.pinned.iter().any(|(t, _)| same(t, title)) && !hidden(title)) || self.prefs.dock_items.contains(path),
            Slot::Doc { .. } => true,
            Slot::Bin => true,
        }
    }

    pub(super) fn dock_removable(&self, i: usize) -> bool {
        match self.slots.get(i) {
            Some(Slot::Kind(Kind::Launchpad)) | Some(Slot::Bin) | None => false,
            Some(Slot::App { path, .. }) if path == art::FILES_APP => false,
            Some(_) => !self.slot_running(i),
        }
    }

    fn dock_prefs(&mut self, f: impl Fn(&mut prefs::Prefs)) {
        prefs::update(|p| f(p));
        f(&mut self.prefs);
    }

    pub(super) fn dock_keep_slot(&mut self, s: &Slot) {
        match s {
            Slot::Kind(k) => {
                let (name, builtin) = (kind_name(*k), DOCK.contains(k));
                self.dock_prefs(|p| {
                    p.dock_hidden.retain(|h| !same(h, name));
                    if !builtin && !p.dock_keep.iter().any(|n| same(n, name)) && p.dock_keep.len() < ITEMS_MAX {
                        p.dock_keep.push(String::from(name));
                    }
                });
            }
            Slot::App { path, title } => {
                let home = self.user.map(|u| u.home);
                let listed = assoc::apps(home).iter().any(|a| a.path == *path && a.window && a.title == *title);
                let fixed = PINNED.contains(&title.as_str());
                let by_name = listed && title.len() <= 40 && !title.contains(',');
                self.dock_prefs(|p| {
                    p.dock_hidden.retain(|h| !same(h, title));
                    if fixed {
                        return;
                    }
                    if by_name {
                        if !p.dock_keep.iter().any(|n| same(n, title)) && p.dock_keep.len() < ITEMS_MAX {
                            p.dock_keep.push(title.clone());
                        }
                    } else if prefs::dock_item_ok(path) && !p.dock_items.contains(path) && p.dock_items.len() < ITEMS_MAX {
                        p.dock_items.push(path.clone());
                    }
                });
            }
            Slot::Doc { path, .. } => self.dock_prefs(|p| {
                if !p.dock_items.contains(path) && p.dock_items.len() < ITEMS_MAX {
                    p.dock_items.push(path.clone());
                }
            }),
            Slot::Bin => {}
        }
        self.refresh_pinned();
    }

    pub(super) fn dock_unkeep(&mut self, s: &Slot) {
        match s {
            Slot::Kind(k) => {
                let (name, builtin) = (kind_name(*k), DOCK.contains(k));
                self.dock_prefs(|p| {
                    p.dock_keep.retain(|n| !same(n, name));
                    if builtin && !p.dock_hidden.iter().any(|h| same(h, name)) {
                        p.dock_hidden.push(String::from(name));
                    }
                });
            }
            Slot::App { path, title } => {
                let fixed = PINNED.contains(&title.as_str());
                self.dock_prefs(|p| {
                    p.dock_keep.retain(|n| !same(n, title));
                    p.dock_items.retain(|q| q != path);
                    if fixed && !p.dock_hidden.iter().any(|h| same(h, title)) {
                        p.dock_hidden.push(title.clone());
                    }
                });
            }
            Slot::Doc { path, .. } => self.dock_prefs(|p| p.dock_items.retain(|q| q != path)),
            Slot::Bin => {}
        }
        self.refresh_pinned();
    }

    fn dock_persist(&mut self) {
        let names: Vec<String> = self.slots.iter().filter(|s| is_app(s)).map(slot_key).collect();
        let docs: Vec<String> = self
            .slots
            .iter()
            .filter_map(|s| match s {
                Slot::Doc { path, .. } => Some(path.clone()),
                _ => None,
            })
            .collect();
        self.dock_prefs(|p| {
            p.dock_order = names.clone();
            let mut items: Vec<String> = p.dock_items.iter().filter(|q| q.ends_with(".app")).cloned().collect();
            items.extend(docs.iter().cloned());
            items.extend(p.dock_items.iter().filter(|q| !q.ends_with(".app") && !docs.contains(q)).cloned());
            items.truncate(ITEMS_MAX);
            p.dock_items = items;
        });
    }

    pub(super) fn slot_icon(&self, s: &Slot, size: i32) -> Surface {
        dock_icons(core::slice::from_ref(s), size).into_iter().next().unwrap_or_else(|| art::bin_icon(size, self.bin_full))
    }

    fn rest_centres(&self, skip: Option<usize>) -> Vec<(usize, i32)> {
        let (pad, gap, sep) = (self.m.p(6.0), self.m.p(4.0), self.m.p(SEPARATOR));
        let base = self.dock_size;
        let kept: Vec<usize> = (0..self.slots.len()).filter(|&i| Some(i) != skip).collect();
        let k = kept.len() as i32;
        let w = k * base + (k - 1).max(0) * gap + 2 * pad + sep;
        let mut x = (self.screen.w - w) / 2 + pad;
        let mut sep_done = false;
        let mut out = Vec::with_capacity(kept.len());
        for i in kept {
            if !sep_done && !is_app(&self.slots[i]) {
                x += sep;
                sep_done = true;
            }
            out.push((i, x + base / 2));
            x += base + gap;
        }
        out
    }

    fn offer_for(&self, c: &Carried, x: i32, y: i32) -> Offer {
        let rest = self.dock_rect();
        let base = self.dock_size;
        let unit = self.unit();
        let reach = if matches!(c, Carried::Slot(_)) { base } else { base / 2 };
        if y < rest.y - reach || x < rest.x - unit || x >= rest.right() + unit {
            return Offer::Nothing;
        }
        let skip = match c {
            Carried::Slot(i) => Some(*i),
            _ => None,
        };
        let cs = self.rest_centres(skip);
        let n = self.slots.len();
        let div = self.divider();
        let bin = self.bin_slot();
        let app_gap = || cs.iter().filter(|(i, _)| *i < div).find(|&&(_, cx)| cx >= x).map_or(n, |&(i, _)| i);
        let doc_gap = || cs.iter().filter(|(i, _)| *i >= div).find(|&&(_, cx)| cx >= x).map_or(bin, |&(i, _)| i);
        let live = |i: usize, part: i32| self.dock_slots.get(i).is_some_and(|r| (x - (r.x + r.w / 2)).abs() <= part);
        match c {
            Carried::App { .. } => Offer::Gap(app_gap()),
            Carried::Slot(i) if *i < div => Offer::Gap(app_gap()),
            Carried::Slot(i) if *i < bin => Offer::Gap(doc_gap()),
            Carried::Slot(_) => Offer::Nothing,
            Carried::Paths(p) => {
                if live(bin, base / 2) {
                    return Offer::Onto(bin);
                }
                if p.iter().all(|q| q.ends_with(".app")) {
                    return Offer::Gap(app_gap());
                }
                if let Some(i) = (0..div).find(|&i| live(i, base / 2)) {
                    return if matches!(self.slots[i], Slot::App { .. }) { Offer::Onto(i) } else { Offer::Nothing };
                }
                let apps_end = cs.iter().filter(|(i, _)| *i < div).map(|&(_, cx)| cx + base / 2).next_back().unwrap_or(i32::MIN);
                if x < apps_end {
                    return Offer::Nothing;
                }
                let into = self.slots.iter().enumerate().take(bin).skip(div).find(|(i, s)| matches!(s, Slot::Doc { path, folder: true, .. } if !p.contains(path)) && live(*i, base * 3 / 10));
                if let Some((i, _)) = into {
                    return Offer::Onto(i);
                }
                Offer::Gap(doc_gap())
            }
        }
    }

    fn apply_offer(&mut self, o: Offer) {
        let n = self.slots.len();
        let was_still = self.dock_edit.still();
        self.dock_edit.fit(n);
        let gap = match o {
            Offer::Gap(g) => Some(g),
            _ => None,
        };
        if gap != self.dock_edit.gap {
            if let Some(g) = gap {
                crate::println!("desktop: dock gap at place {}", g + 1);
            }
            let e = &mut self.dock_edit;
            e.gap = gap;
            for (k, r) in e.room_to.iter_mut().enumerate() {
                *r = if Some(k) == gap { 1.0 } else { 0.0 };
            }
            if was_still {
                e.last = timer::now();
            }
            self.dock_dirty = true;
        }
        let press = match o {
            Offer::Onto(i) => Some(i),
            _ => None,
        };
        if press != self.dock_pressed {
            self.dock_pressed = press;
            self.dock_dirty = true;
        }
    }

    pub(super) fn dock_carried(&self) -> Option<Carried> {
        match self.drag {
            Some(Drag::Dock { moved: true, .. }) => {
                let key = self.dock_edit.lifted.as_ref()?;
                self.slots.iter().position(|s| slot_key(s) == *key).map(Carried::Slot)
            }
            Some(Drag::Desk { moving: true, .. }) => self.desk_sel.clone().map(|p| Carried::Paths(vec![p])),
            Some(Drag::Content(id)) => {
                let pid = self.windows.iter().find(|w| w.id == id).and_then(|w| match &w.app {
                    super::App::Client(c) => Some(c.proc),
                    _ => None,
                })?;
                let p = self.procs.iter().find(|p| p.id == pid)?;
                p.dragging.as_ref().filter(|(w, paths)| *w == id && !paths.is_empty()).map(|(_, paths)| Carried::Paths(paths.clone()))
            }
            None => {
                let (title, launch) = self.pad.as_ref()?.drag_launch()?;
                Some(match launch {
                    Launch::App { path, .. } => Carried::App { path, title },
                })
            }
            _ => None,
        }
    }

    pub(super) fn dock_offer(&mut self, x: i32, y: i32) {
        let Some(c) = self.dock_carried() else { return };
        let o = self.offer_for(&c, x, y);
        if let Carried::Slot(i) = c {
            let off = o == Offer::Nothing;
            let removable = self.dock_removable(i);
            let e = &mut self.dock_edit;
            if off && removable && e.off_since.is_none() {
                e.off_since = Some(timer::now());
            } else if !off {
                e.off_since = None;
                if core::mem::take(&mut e.hint) {
                    self.lift_ghost_hint(false);
                }
            }
        }
        self.apply_offer(o);
    }

    fn lift_ghost_hint(&mut self, hint: bool) {
        let m = self.m;
        let Some(icon) = self.dock_edit.lift_icon.as_ref() else { return };
        let (s, _, _) = lifted_ghost(&m, icon, hint);
        let Some(g) = self.ghost.as_mut() else { return };
        g.surface = s;
        let r = g.rect;
        self.layer_damage(Layer::Ghost, r);
    }

    pub(super) fn dock_drag_move(&mut self, at: usize, x0: i32, y0: i32, moved: bool, x: i32, y: i32) {
        if !moved {
            let far = self.m.p(8.0);
            if (x - x0).abs() <= far && (y - y0).abs() <= far {
                return;
            }
            self.drag = Some(Drag::Dock { at, x0, y0, moved: true });
            if at >= self.bin_slot() {
                return;
            }
            self.dock_lift(at, x0, y0);
        }
        if self.dock_edit.lifted.is_some() {
            self.move_ghost(x, y);
        }
    }

    fn dock_lift(&mut self, at: usize, px: i32, py: i32) {
        let n = self.slots.len();
        let m = self.m;
        self.end_dock_flight();
        self.dock_edit.fit(n);
        let key = slot_key(&self.slots[at]);
        let icon = self.icons.get(at).map(|s| Surface { w: s.w, h: s.h, px: s.px.clone() }).unwrap_or_else(|| self.slot_icon(&self.slots[at], self.dock_size));
        let r = self.dock_slots.get(at).copied().unwrap_or_default();
        let (s, ix, iy) = lifted_ghost(&m, &icon, false);
        let icon_w = icon.w;
        let e = &mut self.dock_edit;
        e.lifted = Some(key);
        e.lift_icon = Some(icon);
        e.lift_at = (ix, iy);
        e.off_since = None;
        e.hint = false;
        e.vis_to[at] = 0.0;
        e.last = timer::now();
        self.dock_pressed = None;
        self.dock_bounce = None;
        if self.dock_hover.take().is_some() {
            self.update_tooltip();
        }
        let (gx, gy) = ((px - r.x).clamp(0, r.w) * icon_w / r.w.max(1), (py - r.y).clamp(0, r.h) * icon_w / r.h.max(1));
        self.ghost = Some(Ghost { surface: s, dx: ix + gx, dy: iy + gy, rect: Rect::default() });
        self.dock_dirty = true;
        crate::println!("desktop: dragging {} in the Dock", self.slot_name(at));
        self.move_ghost(px, py);
    }

    pub(super) fn dock_drag_end(&mut self, x: i32, y: i32) {
        let Some(key) = self.dock_edit.lifted.take() else { return };
        let hint = core::mem::take(&mut self.dock_edit.hint);
        self.dock_edit.off_since = None;
        self.dock_edit.lift_icon = None;
        let Some(d) = self.slots.iter().position(|s| slot_key(s) == key) else {
            self.clear_ghost();
            self.dock_edit.reset();
            return;
        };
        let name = self.slot_name(d);
        let base = self.dock_size;
        let (ix, iy) = self.dock_edit.lift_at;
        let from = self.ghost.as_ref().map(|g| g.rect).unwrap_or_else(|| Rect::new(x - base / 2, y - base / 2, base, base));
        let icon_at = Rect::new(from.x + ix, from.y + iy, base, base);
        if hint && self.dock_removable(d) {
            let icon = self.icons.get(d).map(|s| Surface { w: s.w, h: s.h, px: s.px.clone() }).unwrap_or_else(|| self.slot_icon(&self.slots[d], self.dock_size));
            let slot = self.take_slot(d);
            self.dock_unkeep(&slot);
            self.dock_edit.gap = None;
            self.dock_edit.room_to.iter_mut().for_each(|r| *r = 0.0);
            self.dock_persist();
            self.start_puff(icon, from);
            crate::println!("desktop: removed {name} from the Dock");
            return;
        }
        match self.dock_edit.gap {
            Some(g) => {
                let to = self.move_slot(d, g);
                self.dock_persist();
                crate::println!("desktop: moved {name} to place {} in the Dock", to + 1);
            }
            None => {
                self.dock_edit.vis_to[d] = 1.0;
                if self.slot_running(d) {
                    crate::println!("desktop: {name} is open, so it stays in the Dock");
                } else {
                    crate::println!("desktop: {name} went back to its place in the Dock");
                }
            }
        }
        self.dock_edit.gap = None;
        self.dock_edit.room_to.iter_mut().for_each(|r| *r = 0.0);
        self.clear_ghost();
        self.start_fly(key, icon_at);
    }

    fn take_slot(&mut self, d: usize) -> Slot {
        let slot = self.slots.remove(d);
        if d < self.icons.len() {
            self.icons.remove(d);
        }
        if d < self.dock_big.len() && !self.dock_big.is_empty() {
            self.dock_big.remove(d);
        }
        self.dock_scaled.clear();
        let e = &mut self.dock_edit;
        if d < e.vis.len() {
            let left = e.room[d] + e.vis[d];
            e.room.remove(d);
            e.room_to.remove(d);
            e.vis.remove(d);
            e.vis_to.remove(d);
            let tail = e.room.len() - 1;
            let div = self.slots.iter().position(|s| !is_app(s)).unwrap_or(self.slots.len());
            let into = if is_app(&slot) && d == div { tail } else { d };
            e.room[into] += left;
        }
        self.dock_pressed = None;
        self.dock_hover = None;
        self.dock_bounce = None;
        self.dock_dirty = true;
        slot
    }

    fn put_slot(&mut self, g: usize, slot: Slot) -> usize {
        let n = self.slots.len();
        self.dock_edit.fit(n);
        let tail = self.dock_edit.room.len() - 1;
        let div = self.divider();
        let bin = self.bin_slot();
        let at = if is_app(&slot) { if g >= tail || g > div { div } else { g } } else { g.clamp(div, bin) };
        let take = if is_app(&slot) && at == div && g >= tail { self.dock_edit.room[tail] } else { self.dock_edit.room[at] };
        let e = &mut self.dock_edit;
        if is_app(&slot) && at == div && g >= tail {
            e.room[tail] = 0.0;
        } else {
            e.room[at] = 0.0;
        }
        e.room.insert(at, 0.0);
        e.room_to.insert(at, 0.0);
        e.vis.insert(at, take.max(0.0));
        e.vis_to.insert(at, 1.0);
        e.room_to.iter_mut().for_each(|r| *r = 0.0);
        e.gap = None;
        e.last = timer::now();
        let icon = self.slot_icon(&slot, self.dock_size);
        let big = (!self.dock_big.is_empty()).then(|| self.slot_icon(&slot, magnified_size(&self.m, &self.prefs, self.dock_size)));
        self.slots.insert(at, slot);
        self.icons.insert(at.min(self.icons.len()), icon);
        if let Some(b) = big {
            self.dock_big.insert(at.min(self.dock_big.len()), b);
        }
        self.dock_scaled.clear();
        self.dock_pressed = None;
        self.dock_hover = None;
        self.dock_bounce = None;
        self.dock_dirty = true;
        at
    }

    fn move_slot(&mut self, d: usize, g: usize) -> usize {
        let n = self.slots.len();
        let slot = self.take_slot(d);
        let g = if g >= n {
            self.dock_edit.room.len() - 1
        } else if g > d {
            g - 1
        } else {
            g
        };
        self.put_slot(g, slot)
    }

    fn dock_add(&mut self, slot: Slot, g: usize, from: Rect) -> usize {
        let key = slot_key(&slot);
        self.dock_keep_slot(&slot);
        let at = match self.slots.iter().position(|s| slot_key(s) == key) {
            Some(d) => self.move_slot(d, g),
            None => self.put_slot(g, slot),
        };
        self.dock_persist();
        self.start_fly(key, from);
        at
    }

    pub(super) fn dock_take_launch(&mut self, x: i32, y: i32) -> bool {
        let Some(c) = self.dock_carried().filter(|c| matches!(c, Carried::App { .. })) else { return false };
        let Offer::Gap(g) = self.offer_for(&c, x, y) else { return false };
        let from = self.ghost.as_ref().map(|g| g.rect).unwrap_or_else(|| Rect::new(x - self.dock_size / 2, y - self.dock_size / 2, self.dock_size, self.dock_size));
        let m = self.m;
        if let Some(lp) = &mut self.pad {
            lp.cancel_drag(&m);
        }
        self.pad_damage();
        self.clear_ghost();
        let slot = match c {
            Carried::App { path, title } => Slot::App { path, title },
            _ => return false,
        };
        let name = slot_key(&slot);
        let at = self.dock_add(slot, g, from);
        crate::println!("desktop: added {name} to the Dock at place {}", at + 1);
        true
    }

    pub(super) fn dock_take_paths(&mut self, paths: &[String], x: i32, y: i32) -> bool {
        let c = Carried::Paths(paths.to_vec());
        match self.offer_for(&c, x, y) {
            Offer::Gap(g) => {
                let mut g = g;
                let mut first = true;
                let size = self.dock_size;
                for p in paths {
                    let slot = if p.ends_with(".app") { app_slot(p) } else { doc_slot(p) };
                    let Some(slot) = slot.filter(|_| prefs::dock_item_ok(p)) else {
                        crate::println!("desktop: {p} can't be kept in the Dock");
                        continue;
                    };
                    let from = if first { Rect::new(x - size / 2, y - size / 2, size, size) } else { Rect::default() };
                    let name = slot_key(&slot);
                    let at = self.dock_add(slot, g, from);
                    crate::println!("desktop: added {name} to the Dock at place {}", at + 1);
                    g = at + 1;
                    first = false;
                }
                true
            }
            Offer::Onto(i) => match self.slots.get(i).cloned() {
                Some(Slot::Doc { path, folder: true, .. }) => {
                    if let Some(d) = &mut self.desk {
                        d.drop_into(paths, &path);
                    }
                    self.drives_gen = u64::MAX;
                    crate::println!("desktop: dropped {} item(s) on {path} in the Dock", paths.len());
                    true
                }
                _ => false,
            },
            Offer::Nothing => false,
        }
    }

    pub(super) fn dock_remove_now(&mut self, i: usize) {
        if !self.dock_removable(i) {
            return;
        }
        self.dock_edit.fit(self.slots.len());
        self.dock_edit.last = timer::now();
        let slot = self.take_slot(i);
        self.dock_unkeep(&slot);
        self.dock_persist();
        crate::println!("desktop: removed {} from the Dock", slot_key(&slot));
    }

    fn end_dock_flight(&mut self) {
        let own = self.ghost.as_ref().is_some_and(|g| g.dx == OWN);
        let e = &mut self.dock_edit;
        if e.fly.take().is_some() || e.puff.take().is_some() {
            self.dock_dirty = true;
            if own {
                self.clear_ghost();
            }
        }
    }

    fn start_fly(&mut self, key: String, from: Rect) {
        let Some(i) = self.slots.iter().position(|s| slot_key(s) == key) else { return };
        if from.is_empty() {
            return;
        }
        self.end_dock_flight();
        let start = from.w.max(1);
        let size = start.max(self.dock_size);
        let icon = self.slot_icon(&self.slots[i], size);
        let rect = Rect::new(from.x, from.y, size, size);
        let mut surface = Surface::new(size, size, 0);
        let clip = surface.bounds();
        surface.blit(&art::scale(&icon, start, start), 0, 0, clip);
        self.ghost = Some(Ghost { surface, dx: OWN, dy: OWN, rect });
        self.layer_damage(Layer::Ghost, rect);
        self.dock_edit.fly = Some(Fly { key, from: Rect::new(from.x, from.y, start, start), icon, start: timer::now(), ticks: 0 });
        self.dock_dirty = true;
    }

    fn start_puff(&mut self, icon: Surface, from: Rect) {
        self.end_dock_flight();
        let m = self.m;
        let (w, h) = (from.w.max(icon.w), from.h.max(icon.h));
        let rect = Rect::new(from.x, from.y, w, h);
        self.ghost = Some(Ghost { surface: puff_frame(&m, &icon, w, h, 0.0), dx: OWN, dy: OWN, rect });
        self.layer_damage(Layer::Ghost, rect);
        self.dock_edit.puff = Some(Puff { icon, start: timer::now(), ticks: 0 });
    }

    pub(super) fn tick_dock_edit(&mut self, now: u64) {
        if let Some(lp) = &mut self.pad
            && lp.animating()
        {
            lp.tick(now);
            self.pad_damage();
        }
        self.tick_pad_out(now);
        let slot_drag = matches!(self.drag, Some(Drag::Dock { .. }));
        let live = slot_drag || (self.ghost.as_ref().is_some_and(|g| g.dx != OWN) && self.dock_carried().is_some());
        let e = &mut self.dock_edit;
        if !live && (e.gap.is_some() || e.lifted.is_some()) {
            e.gap = None;
            e.room_to.iter_mut().for_each(|r| *r = 0.0);
            if e.lifted.take().is_some() {
                e.vis_to.iter_mut().for_each(|v| *v = 1.0);
            }
            if self.dock_pressed.take().is_some() {
                self.dock_dirty = true;
            }
        }
        let e = &mut self.dock_edit;
        let dt = now.saturating_sub(e.last).min(50_000) as f32;
        e.last = now;
        let k = 1.0 - (-dt / SLIDE_US).exp();
        let mut moved = false;
        for (v, &t) in e.room.iter_mut().zip(&e.room_to).chain(e.vis.iter_mut().zip(&e.vis_to)) {
            if *v != t {
                *v += (t - *v) * k;
                if (t - *v).abs() < 0.01 {
                    *v = t;
                }
                moved = true;
            }
        }
        if moved {
            self.dock_dirty = true;
        }
        let e = &self.dock_edit;
        if e.lifted.is_some() && !e.hint && e.off_since.is_some_and(|t| now.saturating_sub(t) >= REMOVE_AFTER_US) {
            let removable = e.lifted.as_ref().and_then(|k| self.slots.iter().position(|s| slot_key(s) == *k)).is_some_and(|i| self.dock_removable(i));
            if removable {
                self.dock_edit.hint = true;
                self.lift_ghost_hint(true);
                crate::println!("desktop: Remove shown for the dragged Dock icon");
            }
        }
        self.tick_fly(now);
        self.tick_puff(now);
        if self.dock_edit.resync && !self.dock_edit.busy() {
            self.dock_edit.resync = false;
            self.sync_dock();
        }
        if self.dock_edit.still() && !self.dock_edit.frames.is_empty() {
            self.log_dock_names();
            let mut v = core::mem::take(&mut self.dock_edit.frames);
            v.sort_unstable();
            let (med, worst) = (v[v.len() / 2], v[v.len() - 1]);
            crate::println!("desktop: dock animation {} frames, frame time median {}.{} ms, worst {}.{} ms", v.len(), med / 1000, med % 1000 / 100, worst / 1000, worst % 1000 / 100);
        }
    }

    pub(super) fn dock_note_frame(&mut self, us: u64) {
        let e = &mut self.dock_edit;
        if !e.still() && e.frames.len() < 1024 {
            e.frames.push(us.min(u32::MAX as u64) as u32);
        }
    }

    /// The frame times of a magnification run - the pointer crossing the Dock,
    /// where every move redraws the panel and, in glass, the plate underneath
    /// may be old when a window has moved since the last look. One line when
    /// the Dock settles back to its rest size, and silence otherwise: a still
    /// desktop and a pointer elsewhere note nothing.
    pub(super) fn note_magnify_frame(&mut self, us: u64) {
        let on = self.prefs.magnify && matches!(self.mode, Mode::Desktop) && (self.dock_mag > 0.0 || self.dock_mag_goal > 0.0);
        if on {
            if self.dock_mag_frames.len() < 1024 {
                self.dock_mag_frames.push(us.min(u32::MAX as u64) as u32);
            }
            return;
        }
        if self.dock_mag_frames.is_empty() || self.dock_mag > 0.0 {
            return;
        }
        let mut v = core::mem::take(&mut self.dock_mag_frames);
        v.sort_unstable();
        let (med, worst) = (v[v.len() / 2], v[v.len() - 1]);
        crate::println!("desktop: dock magnification {} frames, frame time median {}.{} ms, worst {}.{} ms", v.len(), med / 1000, med % 1000 / 100, worst / 1000, worst % 1000 / 100);
    }

    /// One line at the end of a drag, with the frame times of every frame the
    /// window was in motion. The state while dragging is `Drag::Move`; the
    /// release clears it and the line prints from then on. Called both from the
    /// frame (when the next frame arrives after a release) and directly from
    /// `on_up`, because a quiet desktop schedules no frame after the last one
    /// and the line would otherwise wait for the next clock tick or never come.
    pub(super) fn note_drag_frame(&mut self, us: u64) {
        if matches!(self.drag, Some(Drag::Move { .. })) {
            if self.drag_frames.len() < 4096 {
                self.drag_frames.push(us.min(u32::MAX as u64) as u32);
            }
            return;
        }
        self.flush_drag_frames();
    }

    /// Print the drag line if frames were collected and the drag is over. Cheap
    /// when nothing was dragged: one empty check.
    pub(super) fn flush_drag_frames(&mut self) {
        if self.drag_frames.is_empty() || matches!(self.drag, Some(Drag::Move { .. })) {
            return;
        }
        let mut v = core::mem::take(&mut self.drag_frames);
        v.sort_unstable();
        let (med, worst) = (v[v.len() / 2], v[v.len() - 1]);
        let at = match self.drag_rect.take() {
            Some((id, r)) => alloc::format!(", window {id} at {} {} {}x{}", r.x, r.y, r.w, r.h),
            None => String::new(),
        };
        crate::println!("desktop: window drag {} frames, frame time median {}.{} ms, worst {}.{} ms{}", v.len(), med / 1000, med % 1000 / 100, worst / 1000, worst % 1000 / 100, at);
    }

    fn tick_fly(&mut self, now: u64) {
        let Some(f) = &mut self.dock_edit.fly else { return };
        f.ticks += 1;
        let f = &*f;
        let own = self.ghost.as_ref().is_some_and(|g| g.dx == OWN);
        let target = self.slots.iter().position(|s| slot_key(s) == f.key).and_then(|i| self.dock_slots.get(i).copied());
        let p = (now.saturating_sub(f.start) as f32 / FLY_US).min(1.0);
        match target {
            Some(t) if own && p < 1.0 => {
                let e = veil::ease(p);
                let (l, top, r, _) = veil::lerp_rect(f.from, t, e);
                let size = (r - l).max(1.0) as i32;
                let icon = art::scale(&f.icon, size, size);
                let g = self.ghost.as_mut().expect("own ghost");
                let mut s = Surface::new(g.surface.w, g.surface.h, 0);
                let clip = s.bounds();
                s.blit(&icon, 0, 0, clip);
                let old = g.rect;
                g.surface = s;
                g.rect = Rect::new(l as i32, top as i32, g.rect.w, g.rect.h);
                let new = g.rect;
                self.layer_damage(Layer::Ghost, old.union(&new));
            }
            _ => {
                if let Some(f) = self.dock_edit.fly.take() {
                    crate::println!("desktop: {} settled into the Dock in {} frames", f.key, f.ticks);
                }
                if own {
                    self.clear_ghost();
                }
                self.dock_dirty = true;
            }
        }
    }

    fn tick_puff(&mut self, now: u64) {
        let Some(p) = &mut self.dock_edit.puff else { return };
        p.ticks += 1;
        let p = &*p;
        let own = self.ghost.as_ref().is_some_and(|g| g.dx == OWN);
        let t = now.saturating_sub(p.start) as f32 / PUFF_US;
        if !own || t >= 1.0 {
            if let Some(p) = self.dock_edit.puff.take() {
                crate::println!("desktop: removal puff in {} frames", p.ticks);
            }
            self.dock_dirty = true;
            if own {
                self.clear_ghost();
            }
            return;
        }
        let m = self.m;
        let g = self.ghost.as_ref().expect("own ghost");
        let s = puff_frame(&m, &p.icon, g.surface.w, g.surface.h, t);
        let g = self.ghost.as_mut().expect("own ghost");
        g.surface = s;
        let r = g.rect;
        self.layer_damage(Layer::Ghost, r);
    }

    pub(super) fn open_dock_item(&mut self, s: &Slot) {
        match s {
            Slot::App { path, title } if !window_app(path) && !self.procs.iter().any(|p| p.path == *path && p.exited.is_none()) => {
                crate::println!("desktop: opening {title} from the Dock in a terminal");
                self.open_terminal(Some(path));
            }
            Slot::App { path, .. } => self.open_path(path),
            Slot::Doc { path, folder: true, .. } => {
                crate::println!("desktop: opening {path} from the Dock");
                self.open_files(path);
            }
            Slot::Doc { path, name, .. } => {
                crate::println!("desktop: opening {path} from the Dock");
                self.open_file(path, files::kind_of(name));
            }
            _ => {}
        }
    }

    pub(super) fn dock_doc_menu(&self, path: &str) -> Vec<super::Item> {
        let parent = files::parent_of(path);
        vec![
            super::item("Open", "", super::Cmd::DockOpen(String::from(path)), true),
            super::item("Show in Files", "", super::Cmd::DockReveal(parent), true),
            super::sep(),
            super::item("Remove from Dock", "", super::Cmd::DockRemoveFromDock(String::from(path)), true),
        ]
    }

    pub(super) fn dock_command_keep(&mut self, name: &str, keep: bool) {
        let Some(i) = self.slot_at(name) else { return };
        let slot = self.slots[i].clone();
        if keep {
            self.dock_keep_slot(&slot);
            self.dock_persist();
            crate::println!("desktop: kept {} in the Dock", slot_key(&slot));
            self.sync_dock();
        } else {
            self.dock_remove_now(i);
        }
    }
}
