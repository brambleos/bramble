use alloc::string::String;
use alloc::vec::Vec;

use crate::screen::Screen;
use crate::sys::{syscall, syscall6};

const WIN_OPEN: u64 = 1025;
const WIN_PRESENT: u64 = 1026;
const WIN_EVENT: u64 = 1027;
const WIN_CLOSE: u64 = 1028;
const WIN_TITLE: u64 = 1029;
const WIN_MENUS: u64 = 1033;
const WIN_DRAG: u64 = 1034;
const WIN_ACCEPT: u64 = 1035;
const WIN_STYLE: u64 = 1037;
const CLIP_SET: u64 = 1030;
const CLIP_GET: u64 = 1031;
const WIN_SURFACE: u64 = 1047;
const WIN_SWAP: u64 = 1048;
#[cfg(target_arch = "aarch64")]
const SYS_MUNMAP: u64 = 215;
#[cfg(target_arch = "x86_64")]
const SYS_MUNMAP: u64 = 11;
const ENOSYS: i64 = -38;
const BUFFERS: usize = 2;
const PAGE: usize = 4096;
pub const BATCH_MAX: u32 = 64;

pub const SEAMLESS: u32 = 2;
pub const NO_TITLE: u32 = 4;
pub const FULL: u32 = 8;
/// The desktop keeps the window in front of the other windows of its program.
pub const DIALOG: u32 = 16;
const MOVE: u32 = 0x100;
const ZOOM: u32 = 0x200;
const SIZE: u32 = 0x400;

pub const SHIFT: u32 = 1;
pub const CTRL: u32 = 2;
pub const ALT: u32 = 4;
pub const CMD: u32 = 8;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Key {
    Char(char),
    Enter,
    Back,
    Tab,
    Esc,
    Left,
    Right,
    Up,
    Down,
    Home,
    End,
    PageUp,
    PageDown,
    Delete,
    /// F1 is `F(1)`.
    F(u8),
}

/// What the mouse pointer looks like over a window's content.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Pointer {
    #[default]
    Arrow,
    Text,
    Hand,
    LeftRight,
    UpDown,
    /// Along the line from left top to right bottom.
    Falling,
    Rising,
}

/// The numbers the desktop gives the mouse buttons in `Event::Down` and `Event::Up`.
pub const LEFT: u8 = 1;
pub const RIGHT: u8 = 2;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Event {
    Resize { w: i32, h: i32, scale: f32 },
    Close,
    /// -1, -1 with nothing held: the mouse has left the content.
    Move { x: i32, y: i32, held: bool },
    Down { x: i32, y: i32, button: u8, clicks: u8, mods: u32 },
    Up { x: i32, y: i32, button: u8, mods: u32 },
    /// `wheel_mods` has the modifier keys held for the wheel event read last.
    Wheel { x: i32, y: i32, dy: i32 },
    Key { key: Key, mods: u32 },
    Focus(bool),
    /// Whether the window can be seen at all: 0 when it is minimised, hidden, in a
    /// closed tab or concealed, 1 when it is on the screen, even behind another window.
    /// An app that draws on a timer should stop on 0 and draw again on 1. Focus says
    /// only which window is in front, which is not this question.
    Shown(bool),
    Open,
    Menu(u32),
    Drop { x: i32, y: i32, count: u32 },
}

impl Event {
    pub fn shortcut(self) -> Event {
        match self {
            Event::Menu(id) => match char::from_u32(id).filter(|c| c.is_ascii_graphic()) {
                Some(c) => Event::Key { key: Key::Char(c), mods: if c.is_uppercase() { CMD | SHIFT } else { CMD } },
                None => self,
            },
            e => e,
        }
    }
}

pub struct MenuItem {
    label: String,
    keys: String,
    id: u32,
    enabled: bool,
    checked: bool,
}

impl MenuItem {
    pub fn new(label: &str, id: u32) -> Self {
        MenuItem { label: String::from(label), keys: String::new(), id, enabled: true, checked: false }
    }

    pub fn key(label: &str, c: char) -> Self {
        let mut keys = String::from(if c.is_uppercase() { "⇧⌘" } else { "⌘" });
        keys.extend(c.to_uppercase());
        MenuItem { keys, ..MenuItem::new(label, c as u32) }
    }

    pub fn separator() -> Self {
        MenuItem::new("-", 0)
    }

    pub fn enabled(mut self, on: bool) -> Self {
        self.enabled = on;
        self
    }

    pub fn checked(mut self, on: bool) -> Self {
        self.checked = on;
        self
    }

    pub fn keys(mut self, keys: &str) -> Self {
        self.keys = String::from(keys);
        self
    }
}

pub struct Menu {
    pub title: String,
    pub items: Vec<MenuItem>,
}

impl Menu {
    pub fn new(title: &str, items: Vec<MenuItem>) -> Self {
        Menu { title: String::from(title), items }
    }
}

fn clean(s: &str) -> String {
    s.chars().map(|c| if c.is_control() { ' ' } else { c }).collect()
}

fn menu_spec(menus: &[Menu]) -> String {
    let mut s = String::new();
    for m in menus {
        s.push_str(&clean(&m.title));
        s.push('\n');
        for it in &m.items {
            if it.label == "-" {
                s.push_str("\t-\n");
                continue;
            }
            let flags = match (it.enabled, it.checked) {
                (true, false) => "",
                (true, true) => "c",
                (false, false) => "d",
                (false, true) => "dc",
            };
            s.push_str(&alloc::format!("\t{}\t{}\t{}\t{flags}\n", clean(&it.label), clean(&it.keys), it.id));
        }
    }
    s
}

type Area = (i32, i32, i32, i32);

/// One of the areas has all of `old` in it.
fn covered(mut areas: impl Iterator<Item = Area>, old: Area) -> bool {
    areas.any(|r| r.0 <= old.0 && r.1 <= old.1 && r.2 >= old.2 && r.3 >= old.3)
}

fn join(a: Option<Area>, b: Area) -> Area {
    a.map_or(b, |a| (a.0.min(b.0), a.1.min(b.1), a.2.max(b.2), a.3.max(b.3)))
}

struct Shm {
    base: *mut u32,
    w: i32,
    h: i32,
    bytes: usize,
    back: usize,
    stale: [Option<Area>; BUFFERS],
    shown: bool,
}

impl Shm {
    fn buffer(&mut self, index: usize) -> &mut [u32] {
        self.shown = true;
        let at = unsafe { self.base.byte_add(index * self.bytes) };
        unsafe { core::slice::from_raw_parts_mut(at, self.w as usize * self.h as usize) }
    }

    /// Copies what the other buffer got last into the one about to be drawn.
    fn catch_up(&mut self, r: Area) {
        let w = self.w as usize;
        let (x0, x1) = (r.0 as usize, r.2 as usize);
        let front = unsafe { self.base.byte_add((self.back + 1) % BUFFERS * self.bytes) };
        let back = unsafe { self.base.byte_add(self.back * self.bytes) };
        for y in r.1 as usize..r.3 as usize {
            unsafe { core::ptr::copy_nonoverlapping(front.add(y * w + x0), back.add(y * w + x0), x1 - x0) };
        }
    }

    fn open(id: u32, w: i32, h: i32) -> Result<Shm, i64> {
        let at = syscall6(WIN_SURFACE, id as u64, w as u64, h as u64, w as u64, 0, 0);
        if at < 0 {
            return Err(at);
        }
        let bytes = (w as usize * h as usize * 4).next_multiple_of(PAGE);
        Ok(Shm { base: at as *mut u32, w, h, bytes, back: 0, stale: [Some((0, 0, w, h)); BUFFERS], shown: false })
    }

    fn fill(&mut self, from: &Screen, r: Area) {
        let at = unsafe { self.base.byte_add(self.back * self.bytes) };
        let buffer = unsafe { core::slice::from_raw_parts_mut(at, self.w as usize * self.h as usize) };
        let (x0, x1) = (r.0 as usize, r.2 as usize);
        for y in r.1..r.3 {
            let row = y as usize * self.w as usize;
            buffer[row + x0..row + x1].copy_from_slice(&from.px[row + x0..row + x1]);
        }
    }
}

impl Drop for Shm {
    fn drop(&mut self) {
        syscall(SYS_MUNMAP, self.base as u64, (self.bytes * BUFFERS) as u64, 0, 0);
    }
}

pub struct Window {
    pub id: u32,
    pub screen: Screen,
    pub scale: f32,
    pub open: bool,
    menus: String,
    closed: bool,
    style: core::cell::Cell<u32>,
    shm: core::cell::RefCell<Option<Shm>>,
    shared: core::cell::Cell<bool>,
    failed: core::cell::Cell<Option<(i32, i32)>>,
    held: Option<Event>,
    batched: u32,
    direct: bool,
    size: (i32, i32),
}

static WHEEL_MODS: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

/// The modifier keys that were held for the `Wheel` event read last.
pub fn wheel_mods() -> u32 {
    WHEEL_MODS.load(core::sync::atomic::Ordering::Relaxed)
}

fn decode(raw: &[u8; 32]) -> Option<Event> {
    let w = |i: usize| u32::from_le_bytes([raw[i * 4], raw[i * 4 + 1], raw[i * 4 + 2], raw[i * 4 + 3]]);
    let (kind, x, y, a, b, c, d) = (w(0), w(2) as i32, w(3) as i32, w(4), w(5), w(6), w(7) as i32);
    Some(match kind {
        1 => Event::Resize { w: a as i32, h: b as i32, scale: if c == 0 { 1.0 } else { c as f32 / 100.0 } },
        2 => Event::Close,
        3 => Event::Move { x, y, held: a != 0 },
        4 => Event::Down { x, y, button: a as u8, clicks: c as u8, mods: b },
        5 => Event::Up { x, y, button: a as u8, mods: b },
        6 => {
            WHEEL_MODS.store(b, core::sync::atomic::Ordering::Relaxed);
            Event::Wheel { x, y, dy: d }
        }
        7 => {
            let key = match a {
                0 => Key::Char(char::from_u32(c)?),
                1 => Key::Enter,
                2 => Key::Back,
                3 => Key::Tab,
                4 => Key::Esc,
                5 => Key::Left,
                6 => Key::Right,
                7 => Key::Up,
                8 => Key::Down,
                9 => Key::Home,
                10 => Key::End,
                11 => Key::PageUp,
                12 => Key::PageDown,
                13 => Key::Delete,
                14..=25 => Key::F(a as u8 - 13),
                _ => return None,
            };
            Event::Key { key, mods: b }
        }
        8 => Event::Focus(a != 0),
        9 => Event::Open,
        10 => Event::Menu(a),
        11 => Event::Drop { x, y, count: a },
        12 => Event::Shown(a != 0),
        _ => return None,
    })
}

impl Window {
    pub fn open(title: &str, w: i32, h: i32) -> Result<Window, i64> {
        let id = syscall6(WIN_OPEN, title.as_ptr() as u64, title.len() as u64, w.max(1) as u64, h.max(1) as u64, 1, 0);
        if id < 0 {
            return Err(id);
        }
        Ok(Window {
            id: id as u32,
            screen: Screen::new(1, 1, 0),
            scale: 1.0,
            open: true,
            menus: String::new(),
            closed: false,
            style: core::cell::Cell::new(0),
            shm: core::cell::RefCell::new(None),
            shared: core::cell::Cell::new(true),
            failed: core::cell::Cell::new(None),
            held: None,
            batched: 0,
            direct: false,
            size: (1, 1),
        })
    }

    pub fn px(&self, points: f32) -> i32 {
        (points * self.scale + 0.5) as i32
    }

    pub fn next(&mut self, timeout_ms: i64) -> Option<Event> {
        let e = match self.held.take() {
            Some(e) => e,
            None => {
                let mut raw = [0u8; 32];
                let r = syscall(WIN_EVENT, raw.as_mut_ptr() as u64, timeout_ms as u64, 0, 0);
                if r <= 0 {
                    return None;
                }
                decode(&raw)?
            }
        };
        self.apply(&e);
        Some(e)
    }

    pub fn more(&mut self) -> bool {
        while self.held.is_none() {
            let mut raw = [0u8; 32];
            if syscall(WIN_EVENT, raw.as_mut_ptr() as u64, 0, 0, 0) <= 0 {
                break;
            }
            self.held = decode(&raw);
        }
        if self.held.is_some() && self.batched < BATCH_MAX {
            self.batched += 1;
            return true;
        }
        self.batched = 0;
        false
    }

    pub fn apply(&mut self, e: &Event) {
        match *e {
            Event::Resize { w, h, scale } => {
                self.scale = scale;
                self.size = (w.max(1), h.max(1));
                if self.direct {
                    return;
                }
                if self.screen.w != w || self.screen.h != h {
                    self.screen.resize(w, h, 0xFFFF_FFFF);
                }
            }
            Event::Close => self.open = false,
            _ => {}
        }
    }

    pub fn set_translucent(&self, on: bool) {
        self.style.set((self.style.get() & !1) | u32::from(on));
        syscall(WIN_STYLE, self.id as u64, self.style.get() as u64, 0, 0);
    }

    pub fn set_style(&self, flags: u32) {
        self.style.set((self.style.get() & 0xF_0001) | (flags & (SEAMLESS | NO_TITLE | FULL | DIALOG)));
        syscall(WIN_STYLE, self.id as u64, self.style.get() as u64, 0, 0);
    }

    /// Changes the mouse pointer over the content. The desktop is told only when it changes.
    pub fn set_pointer(&self, p: Pointer) {
        let style = (self.style.get() & 0xFFFF) | (p as u32) << 16;
        if style != self.style.replace(style) {
            syscall(WIN_STYLE, self.id as u64, style as u64, 0, 0);
        }
    }

    pub fn full(&self) -> bool {
        self.style.get() & FULL != 0
    }

    pub fn title_h(&self) -> i32 {
        (28.0 * self.scale + 0.5) as i32
    }

    pub fn begin_move(&self) {
        syscall(WIN_STYLE, self.id as u64, MOVE as u64, 0, 0);
    }

    pub fn zoom(&self) {
        syscall(WIN_STYLE, self.id as u64, ZOOM as u64, 0, 0);
    }

    pub fn present(&self) -> bool {
        let s = &self.screen;
        if let Some(ok) = self.swap(None) {
            return ok;
        }
        syscall6(WIN_PRESENT, self.id as u64, s.px.as_ptr() as u64, s.w as u64, s.h as u64, s.w as u64, 0) == 0
    }

    pub fn set_shared(&self, on: bool) {
        self.shared.set(on);
        if !on {
            self.shm.borrow_mut().take();
        }
    }

    pub fn shared(&self) -> bool {
        self.shm.borrow().is_some()
    }

    fn swap(&self, rect: Option<Area>) -> Option<bool> {
        let s = &self.screen;
        if !self.shared.get() || s.px.len() != (s.w * s.h) as usize || self.failed.get() == Some((s.w, s.h)) {
            return None;
        }
        let mut slot = self.shm.borrow_mut();
        if slot.as_ref().is_none_or(|m| (m.w, m.h) != (s.w, s.h)) {
            *slot = None;
            match Shm::open(self.id, s.w, s.h) {
                Ok(m) => *slot = Some(m),
                Err(e) => {
                    self.shared.set(e != ENOSYS);
                    self.failed.set(Some((s.w, s.h)));
                    return None;
                }
            }
        }
        let m = slot.as_mut()?;
        let r = rect.unwrap_or((0, 0, s.w, s.h));
        let back = m.back;
        m.fill(s, join(m.stale[back], r));
        m.stale[back] = None;
        for (i, st) in m.stale.iter_mut().enumerate() {
            if i != back {
                *st = Some(join(*st, r));
            }
        }
        let wire = [r.0 as u32, r.1 as u32, (r.2 - r.0) as u32, (r.3 - r.1) as u32];
        let at = if rect.is_some() { wire.as_ptr() as u64 } else { 0 };
        let next = syscall6(WIN_SWAP, self.id as u64, back as u64, s.w as u64, s.h as u64, at, 0);
        if next < 0 {
            *slot = None;
            self.failed.set(Some((s.w, s.h)));
            return None;
        }
        m.back = next as usize % BUFFERS;
        Some(true)
    }

    /// Turns drawing with `draw` on. The window then keeps no copy of its pixels in
    /// `screen`: a full-screen window at 1920 by 1080 needs 8 MB less, and nothing is
    /// copied from one buffer to another except what the last frame changed.
    pub fn set_direct(&mut self) {
        self.direct = true;
        self.screen = Screen::new(1, 1, 0);
    }

    /// The size of the content in pixels, kept whether or not `screen` is used.
    pub fn size(&self) -> (i32, i32) {
        self.size
    }

    /// Asks the desktop for another content size, in pixels. The answer is a `Resize` event.
    pub fn request_size(&self, w: i32, h: i32) {
        syscall6(WIN_STYLE, self.id as u64, SIZE as u64, w.max(1) as u64, h.max(1) as u64, 0, 0);
    }

    /// Draws one frame straight into the surface the window server reads, and shows it.
    /// `f` gets the whole buffer, one `u32` 0xAARRGGBB a pixel and `size().0` pixels a row.
    /// It holds the last frame's pixels, and `f` must write every pixel of the areas
    /// (left, top, right, bottom) and none outside them. The call waits until the server took the frame, so
    /// only the calling thread is held. Where the desktop has no shared surfaces the frame
    /// goes through `screen` and the copying call instead.
    pub fn draw(&mut self, areas: &[(i32, i32, i32, i32)], f: impl FnOnce(&mut [u32])) -> bool {
        let (w, h) = self.size;
        let cut = |a: &Area| (a.0.clamp(0, w), a.1.clamp(0, h), a.2.clamp(0, w), a.3.clamp(0, h));
        let areas = || areas.iter().map(cut).filter(|r| r.0 < r.2 && r.1 < r.3);
        let Some(r) = areas().fold(None, |all, r| Some(join(all, r))) else { return true };
        let mut slot = self.shm.borrow_mut();
        if self.shared.get() && self.failed.get() != Some((w, h)) && slot.as_ref().is_none_or(|m| (m.w, m.h) != (w, h)) {
            *slot = None;
            match Shm::open(self.id, w, h) {
                Ok(m) => *slot = Some(m),
                Err(e) => {
                    self.shared.set(e != ENOSYS);
                    self.failed.set(Some((w, h)));
                }
            }
        }
        if let Some(m) = slot.as_mut() {
            let back = m.back;
            if let Some(old) = m.stale[back].take()
                && !covered(areas(), old)
            {
                m.catch_up(old);
            }
            f(m.buffer(back));
            for (i, st) in m.stale.iter_mut().enumerate() {
                if i != back {
                    *st = Some(join(*st, r));
                }
            }
            let wire = [r.0 as u32, r.1 as u32, (r.2 - r.0) as u32, (r.3 - r.1) as u32];
            let next = syscall6(WIN_SWAP, self.id as u64, back as u64, w as u64, h as u64, wire.as_ptr() as u64, 0);
            if next >= 0 {
                m.back = next as usize % BUFFERS;
                return true;
            }
            *slot = None;
            self.failed.set(Some((w, h)));
            return false;
        }
        drop(slot);
        let fresh = self.screen.w != w || self.screen.h != h;
        if fresh {
            self.screen.resize(w, h, 0xFFFF_FFFF);
        }
        f(&mut self.screen.px);
        let wire = [r.0 as u32, r.1 as u32, (r.2 - r.0) as u32, (r.3 - r.1) as u32];
        syscall6(WIN_PRESENT, self.id as u64, self.screen.px.as_ptr() as u64, w as u64, h as u64, w as u64, wire.as_ptr() as u64) == 0
    }

    /// True when the next `draw` starts from a buffer that holds nothing yet, so the
    /// whole window has to be drawn: at the start and after each change of size.
    pub fn needs_all(&self) -> bool {
        let (w, h) = self.size;
        match self.shm.borrow().as_ref() {
            Some(m) => (m.w, m.h) != (w, h) || !m.shown,
            None => self.screen.w != w || self.screen.h != h,
        }
    }

    pub fn present_rect(&self, x: i32, y: i32, w: i32, h: i32) -> bool {
        let s = &self.screen;
        let (x0, y0) = (x.clamp(0, s.w), y.clamp(0, s.h));
        let (x1, y1) = (x.saturating_add(w).clamp(x0, s.w), y.saturating_add(h).clamp(y0, s.h));
        if x1 == x0 || y1 == y0 {
            return true;
        }
        if let Some(ok) = self.swap(Some((x0, y0, x1, y1))) {
            return ok;
        }
        let r = [x0 as u32, y0 as u32, (x1 - x0) as u32, (y1 - y0) as u32];
        syscall6(WIN_PRESENT, self.id as u64, s.px.as_ptr() as u64, s.w as u64, s.h as u64, s.w as u64, r.as_ptr() as u64) == 0
    }

    pub fn set_menus(&mut self, menus: &[Menu]) {
        let spec = menu_spec(menus);
        if spec != self.menus {
            syscall(WIN_MENUS, spec.as_ptr() as u64, spec.len() as u64, 0, 0);
            self.menus = spec;
        }
    }

    pub fn accept_drops(&self) {
        syscall(WIN_ACCEPT, 1, 0, 0, 0);
    }

    pub fn drag_files(&self, paths: &[&str]) -> bool {
        let text = paths.join("\n");
        syscall(WIN_DRAG, self.id as u64, text.as_ptr() as u64, text.len() as u64, 0) == 0
    }

    pub fn set_title(&self, title: &str) {
        syscall(WIN_TITLE, self.id as u64, title.as_ptr() as u64, title.len() as u64, 0);
    }

    pub fn close(&mut self) {
        if !self.closed {
            syscall(WIN_CLOSE, self.id as u64, 0, 0, 0);
            self.closed = true;
        }
        self.shm.borrow_mut().take();
        self.open = false;
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        self.close();
    }
}

pub enum Wake {
    Event(u32, Event),
    Ready,
    Idle,
}

pub fn wait(timeout_ms: i64, watch: &[i32]) -> Wake {
    let mut raw = [0u8; 32];
    match syscall(WIN_EVENT, raw.as_mut_ptr() as u64, timeout_ms as u64, watch.as_ptr() as u64, watch.len() as u64) {
        1 => match decode(&raw) {
            Some(e) => Wake::Event(u32::from_le_bytes([raw[4], raw[5], raw[6], raw[7]]), e),
            None => Wake::Idle,
        },
        2 => Wake::Ready,
        _ => Wake::Idle,
    }
}

pub fn set_app_menus(menus: &[Menu]) {
    let spec = menu_spec(menus);
    syscall(WIN_MENUS, spec.as_ptr() as u64, spec.len() as u64, 0, 0);
}

pub fn set_clipboard(text: &str) {
    syscall(CLIP_SET, text.as_ptr() as u64, text.len() as u64, 0, 0);
}

pub fn clipboard() -> String {
    let n = syscall(CLIP_GET, 0, 0, 0, 0);
    if n <= 0 {
        return String::new();
    }
    let mut buf: Vec<u8> = alloc::vec![0; n as usize];
    let got = syscall(CLIP_GET, buf.as_mut_ptr() as u64, buf.len() as u64, 0, 0);
    buf.truncate(got.clamp(0, n) as usize);
    String::from_utf8_lossy(&buf).into_owned()
}

pub fn opened() -> Option<String> {
    let mut buf = alloc::vec![0u8; 4096];
    let n = syscall(1032, buf.as_mut_ptr() as u64, buf.len() as u64, 0, 0);
    if n <= 0 {
        return None;
    }
    buf.truncate(n as usize);
    String::from_utf8(buf).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn two_areas_do_not_cover_what_lies_between_them() {
        let two = [(0, 0, 100, 20), (0, 45, 100, 90)];
        assert!(!covered(two.iter().copied(), (0, 0, 100, 90)));
        assert!(covered(two.iter().copied(), (10, 50, 90, 90)));
        assert_eq!(two.iter().fold(None, |a, r| Some(join(a, *r))), Some((0, 0, 100, 90)));
    }
}
