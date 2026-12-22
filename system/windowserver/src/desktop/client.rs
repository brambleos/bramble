use alloc::string::String;

use super::{M, theme};
use crate::gfx::{Rect, Surface};

pub const SEAMLESS: u32 = 2;
/// A dialog: it stays in front of the other windows of its program, which wait for its answer.
const DIALOG: u32 = 16;
const STYLES: u32 = SEAMLESS | NO_TITLE | FULL | DIALOG;
pub const NO_TITLE: u32 = 4;
pub const FULL: u32 = 8;
const MOVE: u32 = 0x100;
const ZOOM: u32 = 0x200;
const POINTER_SHIFT: u32 = 16;

pub struct Client {
    pub proc: u32,
    /// The program this window is *of*, when the process that opened it only carried it: the
    /// Wayland bridge answers the events (`proc`), the package owns the tile and the name.
    pub owner: Option<u32>,
    pub app: String,
    pub title: String,
    pub closing: Option<u64>,
    pub translucent: bool,
    pub style: u32,
    pub hover: Option<(i32, i32)>,
    pub damage: Option<Rect>,
    pub shared: super::surface::Surfaces,
    pub bare: bool,
    /// The pointer the app wants over its content: 0 the arrow, then as `client_cursor` says.
    pub pointer: u8,
}

impl Client {
    pub fn new(proc: u32, owner: u32, app: &str, title: &str) -> Self {
        Client { proc, owner: (owner != proc).then_some(owner), app: String::from(app), title: String::from(title), closing: None, hover: None, damage: None, translucent: false, style: 0, shared: Default::default(), bare: false, pointer: 0 }
    }

    /// The program to show this window under: the claim if there was one.
    pub fn owner(&self) -> u32 {
        self.owner.unwrap_or(self.proc)
    }

    pub fn full(&self) -> bool {
        self.style & FULL != 0 || self.bare
    }

    pub fn top(&self, m: &M) -> i32 {
        if self.full() { 0 } else { m.title_h }
    }

    pub fn seamless(&self) -> bool {
        self.style & (SEAMLESS | FULL) != 0
    }

    pub fn titled(&self) -> bool {
        self.style & (NO_TITLE | FULL) == 0
    }

    pub fn swap(&mut self, surface: u32, index: u32, size: (u32, u32), damage: (u32, u32, u32, u32)) -> Option<bool> {
        let resized = self.shared.swap(surface, index, size)?;
        let (x, y, w, h) = if resized { (0, 0, size.0, size.1) } else { damage };
        if w > 0 && h > 0 {
            let r = Rect::new(x as i32, y as i32, w as i32, h as i32);
            self.damage = Some(self.damage.map_or(r, |d| d.union(&r)));
        }
        Some(resized)
    }

    pub fn paint(&self, s: &mut Surface, top: i32, clip: Rect) {
        self.shared.copy_to(s, 0, top, clip, !self.translucent);
    }

    pub fn draw(&self, s: &mut Surface, m: &M) {
        let b = s.bounds();
        s.fill(b, if self.translucent { 0 } else { theme::get().window });
        let top = self.top(m);
        let area = Rect::new(0, top, b.w, b.h - top);
        self.paint(s, top, area);
        let width = self.shared.size().map_or(0, |(w, _)| w);
        if self.style & SEAMLESS != 0 && !self.full() && width > 0 {
            let th = m.title_h.min(b.h);
            let n = width.min(b.w) as usize;
            let first = self.shared.first_row(n, !self.translucent);
            for y in 0..th {
                let row = (y * b.w) as usize;
                s.px[row..row + n].copy_from_slice(&first);
            }
        }
    }
}

use alloc::boxed::Box;
use alloc::vec::Vec;

use super::ui::Key;
use super::{App, Desktop, Mode, Window};
use crate::accounts::Account;
use crate::input;
use crate::shell::proc::{self as procs, Event, Menu, MenuItem};
use crate::{sys, timer};

/// A second click on the close button within this time is the same request.
const CLOSE_AGAIN_US: u64 = 1_000_000;

pub struct Proc {
    pub id: u32,
    pub name: String,
    pub display: String,
    pub path: String,
    pub exited: Option<i32>,
    pub windows: Vec<u32>,
    pub menus: Vec<Menu>,
    pub drops: bool,
    pub dragging: Option<(u32, Vec<String>)>,
    /// The last moment the app was put in front: the switcher's row is the
    /// order of use, and a launch is the first use of its app.
    pub used: u64,
}

impl Proc {
    pub fn push(&self, e: Event) -> bool {
        let raw: [u32; 8] = [e.kind, e.window, e.x as u32, e.y as u32, e.a, e.b, e.c, e.d as u32];
        sys::call(sys::WS_RELAY, [sys::R_EVENT, self.id as u64, raw.as_ptr() as u64, 0, 0, 0]) == 0
    }

    pub fn open_file(&self, path: &str) {
        sys::call(sys::WS_RELAY, [sys::R_OPEN_FILE, self.id as u64, path.as_ptr() as u64, path.len() as u64, 0, 0]);
    }

    pub fn kill(&self, status: i32) {
        sys::call(sys::WS_RELAY, [sys::R_QUIT, self.id as u64, u64::from(status != 0), 0, 0, 0]);
    }

    pub fn drop_in(&self, window: u32, x: i32, y: i32, paths: &[String]) {
        let text = paths.join("\n");
        let at = ((x as u32 as u64) << 32) | y as u32 as u64;
        sys::call(sys::WS_RELAY, [sys::R_DROP, self.id as u64, window as u64, at, text.as_ptr() as u64, text.len() as u64]);
    }

    pub fn take_dragging(&mut self) -> Option<(u32, Vec<String>)> {
        let d = self.dragging.take();
        if d.is_some() {
            sys::call(sys::WS_RELAY, [sys::R_DRAG_DONE, self.id as u64, 0, 0, 0, 0]);
        }
        d
    }
}

pub fn parse_menus(text: &str) -> Vec<Menu> {
    let mut out: Vec<Menu> = Vec::new();
    for line in text.lines() {
        if let Some(item) = line.strip_prefix('\t') {
            let Some(m) = out.last_mut() else { continue };
            let f: Vec<&str> = item.split('\t').collect();
            if f.first() == Some(&"-") && f.len() == 1 {
                m.items.push(MenuItem { label: String::new(), keys: String::new(), id: 0, enabled: false, check: false });
                continue;
            }
            let flags = f.get(3).copied().unwrap_or("");
            m.items.push(MenuItem {
                label: String::from(f.first().copied().unwrap_or("")),
                keys: String::from(f.get(1).copied().unwrap_or("")),
                id: f.get(2).and_then(|v| v.parse().ok()).unwrap_or(0),
                enabled: !flags.contains('d'),
                check: flags.contains('c'),
            });
        } else if !line.is_empty() {
            out.push(Menu { title: String::from(line), items: Vec::new() });
        }
    }
    out
}

pub fn mods() -> u32 {
    let m = input::modifiers();
    (m & 0x22 != 0) as u32 | ((m & 0x11 != 0) as u32) << 1 | ((m & 0x44 != 0) as u32) << 2 | ((m & 0x88 != 0) as u32) << 3
}

pub fn key_event(window: u32, k: Key) -> Event {
    let (a, c) = match k {
        Key::Char(ch) => (0, ch as u32),
        Key::Enter => (1, '\r' as u32),
        Key::Back => (2, 0),
        Key::Tab => (3, '\t' as u32),
        Key::Esc => (4, 0),
        Key::Left => (5, 0),
        Key::Right => (6, 0),
        Key::Up => (7, 0),
        Key::Down => (8, 0),
        Key::Home => (9, 0),
        Key::End => (10, 0),
        Key::PageUp => (11, 0),
        Key::PageDown => (12, 0),
        Key::Delete => (13, 0),
    };
    let held = if matches!(k, Key::Char(ch) if ch != ' ') { mods() & !4 } else { mods() };
    Event { kind: procs::EV_KEY, window, a, b: held, c, ..Event::default() }
}

/// Which program a window is of: the one named at the open, falling back to the process that
/// opened it. Events still go to `client_of`, which is the process that can answer them.
fn owned_by(w: &Window) -> Option<u32> {
    match &w.app {
        App::Client(c) => Some(c.owner()),
        _ => None,
    }
}

fn client_of(w: &Window) -> Option<u32> {
    match &w.app {
        App::Client(c) => Some(c.proc),
        _ => None,
    }
}

struct Message {
    kind: u32,
    words: Vec<u32>,
    texts: Vec<String>,
}

fn fixed(kind: u32) -> usize {
    match kind {
        procs::M_PROC => 3,
        procs::M_EXIT => 2,
        // Fourteen since the open carries the program the window is of (da-ffapp): read the
        // word count here and not in the handler, or the app name lands where a text starts.
        procs::M_OPEN => 14,
        procs::M_CLOSE | procs::M_TITLE | procs::M_APP | procs::M_MENUS | procs::M_URL => 1,
        procs::M_STYLE | procs::M_ACCEPT | procs::M_DRAG => 2,
        procs::M_SIZE => 3,
        procs::M_SURFACE => 7,
        procs::M_SWAP => 9,
        _ => 0,
    }
}

fn parse(buf: &[u8]) -> Vec<Message> {
    let mut out = Vec::new();
    let mut at = 0;
    while at + 8 <= buf.len() {
        let (kind, len) = (sys::words(buf, at), sys::words(buf, at + 4) as usize);
        let body = &buf[at + 8..(at + 8 + len).min(buf.len())];
        at += 8 + len;
        let n = fixed(kind).min(body.len() / 4);
        let words: Vec<u32> = (0..n).map(|i| sys::words(body, i * 4)).collect();
        let mut texts = Vec::new();
        let mut p = n * 4;
        while p + 4 <= body.len() {
            let k = sys::words(body, p) as usize;
            p += 4;
            if p + k > body.len() {
                break;
            }
            texts.push(String::from_utf8_lossy(&body[p..p + k]).into_owned());
            p += k;
        }
        out.push(Message { kind, words, texts });
    }
    out
}

impl Desktop {
    pub(super) fn send(&mut self, pid: u32, e: Event) {
        if let Some(p) = self.procs.iter().find(|p| p.id == pid) {
            p.push(e);
        } else if e.kind == procs::EV_RESIZE && self.held.len() < 64 {
            self.held.push((pid, e));
        }
    }

    pub(super) fn open_file(&mut self, path: &str, kind: super::files::EntryKind) {
        let Some(user) = self.user else { return };
        if path.ends_with(".app") {
            let all = super::assoc::apps(Some(user.home));
            match all.iter().find(|a| a.path == path) {
                Some(a) if a.window => {
                    crate::println!("desktop: opening {path}");
                    self.launch(path, &[], user);
                }
                _ => self.open_with_app(super::art::FILES_APP, &alloc::format!("view:{path}")),
            }
            return;
        }
        let all = super::assoc::apps(Some(user.home));
        let e = super::assoc::ext(path);
        match super::assoc::default_for(&all, &e) {
            Some(a) => {
                let app = a.path.clone();
                self.open_with_app(&app, path);
            }
            None if matches!(kind, super::files::EntryKind::Image | super::files::EntryKind::Text) => self.open_with_app(super::art::FILES_APP, &alloc::format!("view:{path}")),
            None => self.open_with_app(super::art::FILES_APP, path),
        }
    }

    pub(super) fn open_with_app(&mut self, app: &str, path: &str) {
        let Some(user) = self.user else { return };
        let all = super::assoc::apps(Some(user.home));
        let single = all.iter().any(|a| a.path == app && a.single);
        if single
            && let Some(p) = self.procs.iter().find(|p| p.path == app && p.exited.is_none() && !p.windows.is_empty())
        {
            p.open_file(path);
            let win = p.windows.first().copied();
            crate::println!("desktop: sent {path} to {} (process {})", p.name, p.id);
            if let Some(w) = win {
                if let Some(i) = self.index(w) {
                    self.windows[i].minimized = false;
                }
                self.raise(w);
            }
            return;
        }
        crate::println!("desktop: opening {path} with {app}");
        self.launch(app, &[String::from(path)], user);
    }

    pub(super) fn launch(&mut self, path: &str, args: &[String], _user: Account) {
        let joined = args.join("\n");
        let r = sys::call(sys::WS_RELAY, [sys::R_LAUNCH, path.as_ptr() as u64, path.len() as u64, joined.as_ptr() as u64, if args.is_empty() { 0 } else { joined.len() as u64 }, 0]);
        if r < 0 {
            crate::println!("desktop: {path} could not start ({r})");
            self.show_banner("The app could not open", path);
        }
    }

    pub(super) fn run_procs(&mut self) {
        let mut buf = core::mem::take(&mut self.relay_buf);
        if buf.is_empty() {
            buf = alloc::vec![0u8; 256 << 10];
        }
        loop {
            let n = sys::call(sys::WS_RELAY, [sys::R_TAKE, buf.as_mut_ptr() as u64, buf.len() as u64, 0, 0, 0]);
            if n <= 0 {
                break;
            }
            for m in parse(&buf[..n as usize]) {
                self.message(m);
            }
        }
        self.relay_buf = buf;
        for (pid, e) in core::mem::take(&mut self.held) {
            if let Some(p) = self.procs.iter().find(|p| p.id == pid) {
                p.push(e);
            }
        }
        for pane in core::mem::take(&mut self.panes) {
            self.open_settings(pane);
        }
        if core::mem::take(&mut self.dock_sync) {
            self.sync_dock();
        }
        self.send_focus();
        self.send_shown();
    }

    /// Say to each app whether any of its windows can be seen, once each time the
    /// answer changes and never twice the same. One pass over the windows, here where
    /// `send_focus` already runs, so the cost is nothing per frame and nothing per
    /// mouse move: this runs once a pass of the desktop's loop, at the end of it, and
    /// every way a window becomes unseen or visible again — the Dock's minimise, its
    /// tile restoring a window, Hide, Hide Others, Show All, a tab closing or opening,
    /// an app that died, and the relay going round again — happens earlier in the same
    /// pass or in the one before. `Desktop::kiosk_tick` and `handle_requests` run
    /// after this in a pass, so what they hide or show is answered on the next one,
    /// which is at worst the loop's own second-long wake.
    fn send_shown(&mut self) {
        let mut rows = core::mem::take(&mut self.shown_rows);
        rows.clear();
        rows.extend(self.windows.iter().filter_map(|w| Some((w.id, client_of(w)?, !w.hidden()))));
        let mut out: Vec<(u32, u32, u32)> = Vec::new();
        super::shown::changes(&rows, &mut self.shown_sent, &mut out);
        self.shown_rows = rows;
        for (window, pid, on) in out {
            self.send(pid, Event { kind: procs::EV_SHOWN, window, a: on, ..Event::default() });
        }
    }

    fn message(&mut self, m: Message) {
        let w = |i: usize| m.words.get(i).copied().unwrap_or(0);
        let t = |i: usize| m.texts.get(i).cloned().unwrap_or_default();
        match m.kind {
            procs::M_RESET => self.relay_reset(),
            procs::M_PROC => {
                self.procs.retain(|p| p.id != w(0));
                self.procs.push(Proc { id: w(0), name: t(0), display: t(1), path: t(2), exited: None, windows: Vec::new(), menus: Vec::new(), drops: false, dragging: None, used: timer::now() });
                self.dock_sync = true;
            }
            procs::M_EXIT => {
                let Some(i) = self.procs.iter().position(|p| p.id == w(0)) else { return };
                let p = self.procs.remove(i);
                self.dock_sync = true;
                // A window goes with the program it is of and with the process that holds its connection:
                // a browser's windows are opened by its Wayland relay under the browser's name.
                let ids: Vec<u32> = self.windows.iter().filter(|x| owned_by(x) == Some(p.id) || client_of(x) == Some(p.id)).map(|x| x.id).collect();
                for id in ids {
                    self.remove_window(id);
                }
                self.kiosk_ended(p.id, w(1) as i32);
                self.wayland_ended(&p.path, w(1) as i32);
            }
            procs::M_OPEN => self.client_opened(&m.words, &t(0), &t(1)),
            procs::M_CLOSE => {
                for p in &mut self.procs {
                    p.windows.retain(|x| *x != w(0));
                }
                if self.index(w(0)).is_some() {
                    self.remove_window(w(0));
                }
            }
            procs::M_TITLE => {
                let Some(i) = self.index(w(0)) else { return };
                if let App::Client(c) = &mut self.windows[i].app {
                    c.title = t(0);
                }
                self.windows[i].redraw = true;
                self.menubar_dirty = true;
            }
            procs::M_APP => {
                let Some(i) = self.index(w(0)) else { return };
                if let App::Client(c) = &mut self.windows[i].app {
                    c.app = t(0);
                }
                self.menubar_dirty = true;
            }
            procs::M_STYLE => self.client_style(w(0), w(1)),
            procs::M_SIZE => self.client_resize(w(0), w(1), w(2)),
            procs::M_SURFACE => {
                let Some(i) = self.index(w(0)) else { return };
                if let App::Client(c) = &mut self.windows[i].app
                    && let Some(map) = super::surface::Mapping::new(w(0), w(1), w(2), w(3), w(4), w(5), w(6))
                {
                    c.shared.add(map);
                }
            }
            procs::M_SWAP => {
                let start = timer::now();
                let Some(i) = self.index(w(0)) else { return };
                let mut resized = false;
                if let App::Client(c) = &mut self.windows[i].app {
                    resized = c.swap(w(1), w(2), (w(3), w(4)), (w(5), w(6), w(7), w(8))).unwrap_or(false);
                }
                self.windows[i].redraw |= resized;
                let _ = start;
            }
            procs::M_MENUS => {
                if let Some(p) = self.procs.iter_mut().find(|p| p.id == w(0)) {
                    p.menus = parse_menus(&t(0));
                }
                self.menubar_dirty = true;
            }
            procs::M_ACCEPT => {
                if let Some(p) = self.procs.iter_mut().find(|p| p.id == w(0)) {
                    p.drops = w(1) != 0;
                }
            }
            procs::M_DRAG => {
                if let Some(p) = self.procs.iter_mut().find(|p| p.id == w(0)) {
                    let paths: Vec<String> = t(0).split('\n').filter(|x| !x.is_empty()).map(String::from).collect();
                    p.dragging = if paths.is_empty() { None } else { Some((w(1), paths)) };
                }
                self.late_drag(w(0));
            }
            procs::M_URL => {
                let url = t(0);
                self.open_url(&url);
            }
            procs::M_FAILED => {
                let why = t(1);
                self.show_banner("The app could not open", &why);
            }
            _ => {}
        }
    }

    fn relay_reset(&mut self) {
        let ids: Vec<u32> = self.windows.iter().filter(|x| client_of(x).is_some()).map(|x| x.id).collect();
        for id in ids {
            self.remove_window(id);
        }
        self.procs.clear();
        self.held.clear();
        self.focus_sent = None;
        self.shown_sent.clear();
        self.dock_sync = true;
    }

    fn client_opened(&mut self, v: &[u32], app: &str, title: &str) {
        if v.len() < 13 {
            return;
        }
        let (id, proc) = (v[0], v[1]);
        // Word 13 names the program the window is *of* when the process that opened it only
        // carried it: the Wayland bridge keeps the events, this one owns the tile and the name.
        let owner = v.get(13).copied().filter(|o| *o != 0).unwrap_or(proc);
        let (fw, fh) = (v[5] as i32, v[6] as i32);
        let hinted = v[7] != 0;
        let m = self.m;
        let open = self.windows.iter().any(|w| matches!(&w.app, App::Client(c) if c.app == app));
        let kept = self.last_frames.iter().find(|(a, _)| a == app).map(|(_, f)| *f).filter(|_| !open);
        let frame = if hinted && v[10] as i32 > 0 && v[11] as i32 > 0 {
            Rect::new(v[8] as i32, v[9] as i32, v[10] as i32, v[11] as i32)
        } else if let Some(f) = kept {
            let area = self.visible_area();
            let (w, h) = (fw.min(area.w - self.m.p(20.0)).max(1), fh.min(area.h - self.m.p(20.0)).max(1));
            Rect::new(f.x.clamp(area.x - w / 2, area.right() - w / 2), f.y.clamp(area.y, (area.bottom() - h).max(area.y)), w, h)
        } else {
            self.place(fw, fh)
        };
        let client = Box::new(super::client::Client::new(proc, owner, app, title));
        self.add_window_with(id, App::Client(client), frame);
        if let Some(p) = self.procs.iter_mut().find(|p| p.id == owner) {
            p.windows.push(id);
        }
        if hinted
            && v[12] as i32 == 1
            && let Some(i) = self.index(id)
        {
            self.windows[i].minimized = true;
        }
        crate::println!("desktop: {app} opened window {id} at {} {} {}x{}", frame.x, frame.y, frame.w, frame.h);
        if (frame.w, frame.h) != (fw, fh) {
            let e = Event { kind: procs::EV_RESIZE, window: id, a: frame.w as u32, b: (frame.h - m.title_h).max(1) as u32, c: (m.s * 100.0) as u32, ..Event::default() };
            self.send(proc, e);
        }
        self.dock_sync = true;
    }

    /// The dialog that belongs in front of window `id`, if its program shows one.
    pub(super) fn dialog_over(&self, id: u32) -> Option<u32> {
        let App::Client(c) = &self.windows[self.index(id)?].app else { return None };
        let owner = c.owner();
        let dialog = |w: &&Window| matches!(&w.app, App::Client(d) if d.style & DIALOG != 0 && d.owner() == owner);
        self.windows.iter().rev().find(dialog).map(|w| w.id).filter(|&d| d != id && c.style & DIALOG == 0)
    }

    fn client_style(&mut self, window: u32, flags: u32) {
        let Some(i) = self.index(window) else { return };
        // The pointer an app wants over its content rides in four bits of its style. A change
        // of the pointer alone draws nothing but the pointer.
        if let App::Client(c) = &mut self.windows[i].app
            && flags & (MOVE | ZOOM) == 0
            && let pointer = (flags >> POINTER_SHIFT & 15) as u8
            && c.pointer != pointer
        {
            c.pointer = pointer;
            let same = c.translucent == (flags & 1 != 0) && c.style == flags & STYLES;
            if self.drag.is_none() || matches!(self.drag, Some(super::Drag::Content(_))) {
                self.client_pointer();
            }
            if same {
                return;
            }
        }
        let Some(proc) = client_of(&self.windows[i]) else { return };
        if flags & (MOVE | ZOOM) != 0 {
            let (id, f) = (self.windows[i].id, self.windows[i].frame);
            if flags & ZOOM != 0 {
                self.drag = None;
                self.zoom(id);
            } else if matches!(self.drag, Some(super::Drag::Content(d)) if d == id) {
                self.drag = Some(super::Drag::Move { id, dx: self.mx as i32 - f.x, dy: self.my as i32 - f.y });
            }
            return;
        }
        let m = self.m;
        let win = &mut self.windows[i];
        let mut resize = None;
        if let App::Client(c) = &mut win.app {
            c.translucent = flags & 1 != 0;
            let was = c.full();
            c.style = flags & STYLES;
            if was != c.full() {
                c.hover = None;
                resize = Some((win.id, win.frame, c.top(&m)));
            }
        }
        win.redraw = true;
        let f = win.frame;
        self.window_damage(f);
        self.planes_dirty = true;
        if let Some((id, frame, top)) = resize {
            let e = Event { kind: procs::EV_RESIZE, window: id, a: frame.w as u32, b: (frame.h - top).max(1) as u32, c: (m.s * 100.0) as u32, ..Event::default() };
            self.send(proc, e);
        }
    }

    fn client_resize(&mut self, window: u32, w: u32, h: u32) {
        let m = self.m;
        let area = self.visible_area();
        let Some(i) = self.index(window) else { return };
        let App::Client(c) = &self.windows[i].app else { return };
        let (id, f, top) = (self.windows[i].id, self.windows[i].frame, c.top(&m));
        let fw = (w as i32).clamp(m.p(120.0), area.w);
        let fh = (h as i32 + top).clamp(top + m.p(60.0), area.h);
        let x = f.x.min(area.x + area.w - fw).max(area.x);
        let y = f.y.min(area.y + area.h - fh).max(area.y);
        self.set_frame(id, Rect::new(x, y, fw, fh));
    }

    fn open_url(&mut self, url: &str) -> bool {
        if self.kiosk_quiet(url) {
            return false;
        }
        if let Some(title) = url.strip_prefix("app:") {
            self.open_installed(title);
            return true;
        }
        if let Some(rest) = url.strip_prefix("open:") {
            let Some(user) = self.user else { return false };
            if let Some((path, app)) = rest.split_once('\t') {
                self.open_with_app(app, path);
                return true;
            }
            let all = super::assoc::apps(Some(user.home));
            if rest.ends_with(".app") && all.iter().any(|a| a.path == rest && a.window) {
                self.launch(rest, &[], user);
                return true;
            }
            let Some(app) = super::assoc::default_for(&all, &super::assoc::ext(rest)).map(|a| a.path.clone()) else { return false };
            self.open_with_app(&app, rest);
            return true;
        }
        let Some(pane) = url.strip_prefix("settings:") else { return false };
        let Some(i) = super::settings::PANE_KEYS.iter().position(|k| *k == pane) else { return false };
        self.panes.push(i);
        true
    }

    fn send_focus(&mut self) {
        let now = self.focused().filter(|id| self.windows.iter().any(|w| w.id == *id && client_of(w).is_some()));
        // Apps read the look when their focus moves. A change of look says each window's
        // focus again, once, so the ones behind follow without polling for it.
        if core::mem::take(&mut self.look_moved) {
            let all: Vec<(u32, u32)> = self.windows.iter().filter(|w| Some(w.id) != now && Some(w.id) != self.focus_sent).filter_map(|w| client_of(w).map(|p| (p, w.id))).collect();
            for (pid, id) in all {
                self.send(pid, Event { kind: procs::EV_FOCUS, window: id, a: 0, ..Event::default() });
            }
            if let Some(id) = now.filter(|_| now == self.focus_sent)
                && let Some(pid) = self.windows.iter().find(|w| w.id == id).and_then(client_of)
            {
                self.send(pid, Event { kind: procs::EV_FOCUS, window: id, a: 1, ..Event::default() });
            }
        }
        if now == self.focus_sent {
            return;
        }
        for (id, on) in [(self.focus_sent, 0), (now, 1)] {
            let Some(id) = id else { continue };
            if let Some(pid) = self.windows.iter().find(|w| w.id == id).and_then(client_of) {
                self.send(pid, Event { kind: procs::EV_FOCUS, window: id, a: on, ..Event::default() });
            }
        }
        self.focus_sent = now;
    }

    pub(super) fn focused_proc(&self) -> Option<u32> {
        let id = self.focused()?;
        self.windows.iter().find(|w| w.id == id).and_then(client_of)
    }

    pub(super) fn quit_proc(&mut self, pid: u32) {
        if let Some(p) = self.procs.iter().find(|p| p.id == pid) {
            p.kill(0);
        }
    }

    pub(super) fn close_client(&mut self, id: u32) -> bool {
        let Some(i) = self.index(id) else { return false };
        let App::Client(c) = &mut self.windows[i].app else { return false };
        if c.closing.is_none_or(|d| timer::now() >= d) {
            c.closing = Some(timer::deadline_us(CLOSE_AGAIN_US));
            sys::call(sys::WS_RELAY, [sys::R_CLOSE, id as u64, 0, 0, 0, 0]);
        }
        true
    }

    /// The pointer of the app under the mouse, over its content only.
    pub(super) fn client_pointer(&mut self) {
        let (x, y) = (self.mx as i32, self.my as i32);
        let i = match self.drag {
            Some(super::Drag::Content(id)) => self.index(id),
            None if self.menu.is_none() && self.alert.is_none() && self.pad.is_none() && matches!(self.mode, Mode::Desktop) => self.hit_window(x, y),
            _ => None,
        };
        let Some(i) = i else { return };
        if self.drag.is_none() && self.edges(&self.windows[i], x, y) != 0 {
            return;
        }
        let f = self.windows[i].frame;
        if let App::Client(c) = &self.windows[i].app
            && (self.drag.is_some() || (f.contains(x, y) && y >= f.y + c.top(&self.m)))
        {
            self.cursor = super::client_cursor(c.pointer);
        }
    }

    pub(super) fn client_hover(&mut self) {
        if self.drag.is_some() || self.menu.is_some() || !matches!(self.mode, Mode::Desktop) {
            return;
        }
        let (x, y) = (self.mx as i32, self.my as i32);
        let over = self.hit_window(x, y).filter(|&i| {
            let w = &self.windows[i];
            matches!(&w.app, App::Client(c) if w.frame.contains(x, y) && y >= w.frame.y + c.top(&self.m))
        });
        // The app the mouse has left hears of one last place outside its content, or the button
        // under the pointer there would stay lit.
        let left = self.windows.iter().enumerate().position(|(i, w)| Some(i) != over && matches!(&w.app, App::Client(c) if c.hover.is_some()));
        if let Some(i) = left
            && let App::Client(c) = &mut self.windows[i].app
        {
            c.hover = None;
            let (pid, id) = (c.proc, self.windows[i].id);
            self.send(pid, Event { kind: procs::EV_MOVE, window: id, x: -1, y: -1, ..Event::default() });
        }
        let Some(i) = over else { return };
        let (f, id) = (self.windows[i].frame, self.windows[i].id);
        if let App::Client(c) = &mut self.windows[i].app {
            let th = c.top(&self.m);
            let at = (x - f.x, y - f.y - th);
            if c.hover != Some(at) {
                c.hover = Some(at);
                let pid = c.proc;
                self.send(pid, Event { kind: procs::EV_MOVE, window: id, x: at.0, y: at.1, ..Event::default() });
            }
        }
    }

    pub(super) fn client_right_click(&mut self, x: i32, y: i32) -> bool {
        let Some(i) = self.hit_window(x, y) else { return false };
        let (f, id) = (self.windows[i].frame, self.windows[i].id);
        let Some(pid) = client_of(&self.windows[i]) else { return false };
        let th = self.content_top(i);
        if !f.contains(x, y) || y < f.y + th {
            return false;
        }
        self.raise(id);
        let (cx, cy) = (x - f.x, y - f.y - th);
        self.send(pid, Event { kind: procs::EV_DOWN, window: id, x: cx, y: cy, a: 2, b: mods(), c: 1, ..Event::default() });
        self.send(pid, Event { kind: procs::EV_UP, window: id, x: cx, y: cy, a: 2, b: mods(), ..Event::default() });
        true
    }

    /// A shortcut the desktop has no use for goes to the app in front, always with Cmd: an
    /// app that saw the bare letter would type it.
    pub(super) fn client_shortcut(&mut self, c: u8) -> bool {
        let Some(id) = self.focused() else { return false };
        let Some(pid) = self.focused_proc() else { return false };
        if matches!(c, b'w' | b',') {
            let want = if c == b'w' { "⌘W" } else { "⌘," };
            let item = self.procs.iter().find(|p| p.id == pid).and_then(|p| p.menus.iter().flat_map(|m| m.items.iter()).find(|it| it.enabled && it.keys == want)).map(|it| it.id);
            if let Some(item) = item {
                self.send(pid, Event { kind: procs::EV_MENU, window: id, a: item, ..Event::default() });
                return true;
            }
        }
        if matches!(c, b'w' | b'q' | b'm' | b'h' | b'Q' | b'\t' | b'`' | b',' | b' ') {
            return false;
        }
        if matches!(c, input::KEY_NEXT_TAB | input::KEY_PREV_TAB) {
            let shift = u32::from(c == input::KEY_PREV_TAB);
            self.send(pid, Event { kind: procs::EV_KEY, window: id, a: 3, b: (mods() & !1) | 2 | shift, c: '\t' as u32, ..Event::default() });
            return true;
        }
        let (a, ch) = match c {
            input::KEY_UP => (7, 0),
            input::KEY_DOWN => (8, 0),
            input::KEY_RIGHT => (6, 0),
            input::KEY_LEFT => (5, 0),
            input::KEY_SHIFT_DELETE | input::KEY_ALT_DELETE | 0x7F => (2, 0),
            b'\r' | b'\n' => (1, '\r' as u32),
            _ if c < 0x80 => (0, c as u32),
            _ => return false,
        };
        self.send(pid, Event { kind: procs::EV_KEY, window: id, a, b: mods() | 8, c: ch, ..Event::default() });
        true
    }
}
