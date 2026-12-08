use alloc::string::String;

use super::{M, theme};
use crate::gfx::{Rect, Surface};

pub struct Client {
    pub proc: u32,
    pub app: String,
    pub title: String,
    pub image: Surface,
    pub closing: Option<u64>,
    pub hover: Option<(i32, i32)>,
}

impl Client {
    pub fn new(proc: u32, app: &str, title: &str) -> Self {
        Client { proc, app: String::from(app), title: String::from(title), image: Surface::new(1, 1, 0), closing: None, hover: None }
    }

    pub fn present(&mut self, px: &[u8], w: u32, h: u32) {
        let (w, h) = (w as i32, h as i32);
        if self.image.w != w || self.image.h != h {
            self.image = Surface::new(w, h, 0);
        }
        for (d, s) in self.image.px.iter_mut().zip(px.as_chunks::<4>().0) {
            *d = u32::from_le_bytes(*s) | 0xFF00_0000;
        }
    }

    pub fn draw(&self, s: &mut Surface, m: &M) {
        let b = s.bounds();
        s.fill(b, theme::get().window);
        let area = Rect::new(0, m.title_h, b.w, b.h - m.title_h);
        s.copy_from(&self.image, 0, m.title_h, area);
    }
}

use alloc::boxed::Box;
use alloc::vec::Vec;

use super::ui::Key;
use super::{App, Desktop, Mode, Window};
use crate::accounts::Account;
use crate::input;
use crate::shell::proc::{self as procs, Event, Opened, Proc};
use crate::{println, timer};

const SLICE_US: u64 = 4_000;
const CLOSE_GRACE_US: u64 = 2_000_000;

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
    Event { kind: procs::EV_KEY, window, a, b: mods(), c, ..Event::default() }
}

fn client_of(w: &Window) -> Option<u32> {
    match &w.app {
        App::Client(c) => Some(c.proc),
        _ => None,
    }
}

impl Desktop {
    pub(super) fn send(&mut self, pid: u32, e: Event) {
        if let Some(p) = self.procs.iter_mut().find(|p| p.id == pid) {
            p.push(e);
        }
    }

    pub(super) fn open_file(&mut self, path: &str, kind: super::files::EntryKind) {
        let Some(user) = self.user else { return };
        if path.ends_with(".app") {
            let all = super::assoc::apps(Some(user.home));
            match all.iter().find(|a| a.path == path) {
                Some(a) if a.window => {
                    println!("desktop: opening {path}");
                    self.launch(path, &[], user);
                }
                _ => self.open_viewer(path, kind),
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
            None => self.open_viewer(path, kind),
        }
    }

    pub(super) fn open_with_app(&mut self, app: &str, path: &str) {
        let Some(user) = self.user else { return };
        let all = super::assoc::apps(Some(user.home));
        let single = all.iter().any(|a| a.path == app && a.single);
        if single
            && let Some(p) = self.procs.iter_mut().find(|p| p.path == app && p.exited.is_none() && !p.windows.is_empty())
        {
            p.open_file(path);
            let win = p.windows.first().copied();
            println!("desktop: sent {path} to {} (process {})", p.name, p.id);
            if let Some(w) = win {
                if let Some(i) = self.index(w) {
                    self.windows[i].minimized = false;
                }
                self.raise(w);
            }
            return;
        }
        println!("desktop: opening {path} with {app}");
        self.launch(app, &[alloc::string::String::from(path)], user);
    }

    pub(super) fn launch(&mut self, path: &str, args: &[alloc::string::String], user: Account) {
        let info = crate::shell::Info { board: self.info.board, ram_bytes: self.info.ram, boot: self.info.boot };
        let id = self.next_proc;
        self.next_proc += 1;
        match Proc::spawn(id, path, args, user, info) {
            Ok(p) => {
                println!("desktop: started {} as process {id}", p.name);
                self.procs.push(p);
            }
            Err(e) => {
                println!("desktop: {e}");
                self.show_banner("The app could not open", &e);
            }
        }
    }

    pub(super) fn run_procs(&mut self) {
        for l in procs::take_requests() {
            self.launch(&l.path, &l.args, l.user);
        }
        if self.procs.is_empty() {
            return;
        }
        if self.user.is_none() || !matches!(self.mode, Mode::Desktop) {
            for p in &mut self.procs {
                p.kill(137);
            }
        }
        let now = timer::now();
        let late: Vec<u32> = self
            .windows
            .iter()
            .filter_map(|w| match &w.app {
                App::Client(c) if c.closing.is_some_and(|d| now >= d) => Some(c.proc),
                _ => None,
            })
            .collect();
        for pid in late {
            if let Some(p) = self.procs.iter_mut().find(|p| p.id == pid) {
                println!("desktop: {} did not close its window; stopping it", p.name);
                p.kill(137);
            }
        }
        let mut list = core::mem::take(&mut self.procs);
        if crate::smp::runners() == 0 {
            for p in list.iter_mut() {
                if p.wake_at().is_some_and(|t| t <= now) {
                    p.step(SLICE_US, self);
                }
            }
        } else {
            self.run_on_cores(&mut list, now);
        }
        let mut i = 0;
        while i < list.len() {
            let Some(status) = list[i].exited.filter(|_| list[i].on_core.is_none()) else {
                i += 1;
                continue;
            };
            let p = list.remove(i);
            self.dock_sync = true;
            println!("desktop: {} (process {}) ended with status {status}", p.name, p.id);
            let ids: Vec<u32> = self.windows.iter().filter(|w| client_of(w) == Some(p.id)).map(|w| w.id).collect();
            for id in ids {
                self.remove_window(id);
            }
        }
        list.append(&mut self.procs);
        self.procs = list;
        if core::mem::take(&mut self.dock_sync) {
            self.sync_dock();
        }
        self.send_focus();
    }

    fn run_on_cores(&mut self, list: &mut [Proc], now: u64) {
        let until = timer::deadline_us(SLICE_US);
        let mut waiting: Vec<usize> = Vec::new();
        for (i, p) in list.iter_mut().enumerate() {
            if p.on_core.is_none() && p.wake_at().is_some_and(|t| t <= now) && p.start_slice(SLICE_US) {
                waiting.push(i);
            }
        }
        loop {
            let mut running = false;
            for (i, p) in list.iter_mut().enumerate() {
                if p.on_core.is_none() {
                    continue;
                }
                match p.collect(self) {
                    Some(true) => waiting.push(i),
                    Some(false) => {}
                    None => running = true,
                }
            }
            waiting.retain(|&i| !list[i].post());
            running |= !waiting.is_empty();
            if !running || timer::now() >= until {
                return;
            }
            crate::smp::rest(until);
        }
    }

    fn send_focus(&mut self) {
        let now = self.focused().filter(|id| self.windows.iter().any(|w| w.id == *id && client_of(w).is_some()));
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
        let ids: Vec<u32> = self.windows.iter().filter(|w| client_of(w) == Some(pid)).map(|w| w.id).collect();
        if ids.is_empty() {
            if let Some(p) = self.procs.iter_mut().find(|p| p.id == pid) {
                p.kill(0);
            }
            return;
        }
        for id in ids {
            self.close_client(id);
        }
    }

    pub(super) fn close_client(&mut self, id: u32) -> bool {
        let Some(i) = self.index(id) else { return false };
        let App::Client(c) = &mut self.windows[i].app else { return false };
        if c.closing.is_none() {
            c.closing = Some(timer::deadline_us(CLOSE_GRACE_US));
            let pid = c.proc;
            self.send(pid, Event { kind: procs::EV_CLOSE, window: id, ..Event::default() });
        }
        true
    }

    pub(super) fn client_hover(&mut self) {
        if self.drag.is_some() || self.menu.is_some() || !matches!(self.mode, Mode::Desktop) {
            return;
        }
        let (x, y) = (self.mx as i32, self.my as i32);
        let Some(i) = self.hit_window(x, y) else { return };
        let (f, id, th) = (self.windows[i].frame, self.windows[i].id, self.m.title_h);
        if let App::Client(c) = &mut self.windows[i].app
            && f.contains(x, y)
            && y >= f.y + th
        {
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
        let (f, id, th) = (self.windows[i].frame, self.windows[i].id, self.m.title_h);
        let Some(pid) = client_of(&self.windows[i]) else { return false };
        if !f.contains(x, y) || y < f.y + th {
            return false;
        }
        self.raise(id);
        let (cx, cy) = (x - f.x, y - f.y - th);
        self.send(pid, Event { kind: procs::EV_DOWN, window: id, x: cx, y: cy, a: 2, b: mods(), c: 1, ..Event::default() });
        self.send(pid, Event { kind: procs::EV_UP, window: id, x: cx, y: cy, a: 2, b: mods(), ..Event::default() });
        true
    }

    pub(super) fn client_shortcut(&mut self, c: u8) -> bool {
        let Some(id) = self.focused() else { return false };
        let Some(pid) = self.focused_proc() else { return false };
        if matches!(c, b'w' | b'q' | b'm' | b'Q' | b'\t' | b'`' | b',' | b' ') {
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
            _ if c < 0x80 => (0, c as u32),
            _ => return false,
        };
        self.send(pid, Event { kind: procs::EV_KEY, window: id, a, b: mods() | 8, c: ch, ..Event::default() });
        true
    }

    fn client_mut(&mut self, pid: u32, window: u32) -> Option<&mut Window> {
        self.windows.iter_mut().find(|w| w.id == window && client_of(w) == Some(pid))
    }
}

impl procs::Windows for Desktop {
    fn open(&mut self, proc: u32, app: &str, title: &str, w: u32, h: u32, _flags: u32) -> Option<Opened> {
        if !matches!(self.mode, Mode::Desktop) {
            return None;
        }
        let m = self.m;
        let area = self.visible_area();
        let fw = m.p(w as f32).clamp(m.p(120.0), area.w);
        let fh = (m.p(h as f32) + m.title_h).clamp(m.title_h + m.p(60.0), area.h);
        let frame = self.place(fw, fh);
        let id = self.add_window(App::Client(Box::new(Client::new(proc, app, title))), frame);
        println!("desktop: {app} opened window {id} at {} {} {}x{}", frame.x, frame.y, frame.w, frame.h);
        self.dock_sync = true;
        Some(Opened { window: id, w: frame.w as u32, h: (frame.h - m.title_h).max(1) as u32, scale: (m.s * 100.0) as u32 })
    }

    fn present(&mut self, proc: u32, window: u32, px: &[u8], w: u32, h: u32) -> bool {
        let Some(win) = self.client_mut(proc, window) else { return false };
        if let App::Client(c) = &mut win.app {
            c.present(px, w, h);
        }
        win.redraw = true;
        true
    }

    fn title(&mut self, proc: u32, window: u32, title: &str) -> bool {
        let Some(win) = self.client_mut(proc, window) else { return false };
        if let App::Client(c) = &mut win.app {
            c.title = alloc::string::String::from(title);
        }
        win.redraw = true;
        self.menubar_dirty = true;
        true
    }

    fn close(&mut self, proc: u32, window: u32) -> bool {
        if self.client_mut(proc, window).is_none() {
            return false;
        }
        self.remove_window(window);
        true
    }

    fn clip_set(&mut self, text: alloc::string::String) {
        self.clipboard = text;
    }

    fn clip_get(&mut self) -> alloc::string::String {
        self.clipboard.clone()
    }
}
