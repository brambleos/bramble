use alloc::string::String;
use alloc::vec::Vec;

use crate::screen::Screen;
use crate::sys::{syscall, syscall6};

const WIN_OPEN: u64 = 1025;
const WIN_PRESENT: u64 = 1026;
const WIN_EVENT: u64 = 1027;
const WIN_CLOSE: u64 = 1028;
const WIN_TITLE: u64 = 1029;
const CLIP_SET: u64 = 1030;
const CLIP_GET: u64 = 1031;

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
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Event {
    Resize { w: i32, h: i32, scale: f32 },
    Close,
    Move { x: i32, y: i32, held: bool },
    Down { x: i32, y: i32, button: u8, clicks: u8, mods: u32 },
    Up { x: i32, y: i32, button: u8, mods: u32 },
    Wheel { x: i32, y: i32, dy: i32 },
    Key { key: Key, mods: u32 },
    Focus(bool),
    Open,
}

pub struct Window {
    pub id: u32,
    pub screen: Screen,
    pub scale: f32,
    pub open: bool,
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
        6 => Event::Wheel { x, y, dy: d },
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
                _ => return None,
            };
            Event::Key { key, mods: b }
        }
        8 => Event::Focus(a != 0),
        9 => Event::Open,
        _ => return None,
    })
}

impl Window {
    pub fn open(title: &str, w: i32, h: i32) -> Result<Window, i64> {
        let id = syscall6(WIN_OPEN, title.as_ptr() as u64, title.len() as u64, w.max(1) as u64, h.max(1) as u64, 1, 0);
        if id < 0 {
            return Err(id);
        }
        Ok(Window { id: id as u32, screen: Screen::new(1, 1, 0), scale: 1.0, open: true })
    }

    pub fn px(&self, points: f32) -> i32 {
        (points * self.scale + 0.5) as i32
    }

    pub fn next(&mut self, timeout_ms: i64) -> Option<Event> {
        let mut raw = [0u8; 32];
        let r = syscall(WIN_EVENT, raw.as_mut_ptr() as u64, timeout_ms as u64, 0, 0);
        if r <= 0 {
            return None;
        }
        let e = decode(&raw)?;
        match e {
            Event::Resize { w, h, scale } => {
                self.scale = scale;
                if self.screen.w != w || self.screen.h != h {
                    self.screen = Screen::new(w, h, 0xFFFF_FFFF);
                }
            }
            Event::Close => self.open = false,
            _ => {}
        }
        Some(e)
    }

    pub fn present(&self) -> bool {
        let s = &self.screen;
        syscall6(WIN_PRESENT, self.id as u64, s.px.as_ptr() as u64, s.w as u64, s.h as u64, s.w as u64, 0) == 0
    }

    pub fn set_title(&self, title: &str) {
        syscall(WIN_TITLE, self.id as u64, title.as_ptr() as u64, title.len() as u64, 0);
    }

    pub fn close(&mut self) {
        if self.open {
            syscall(WIN_CLOSE, self.id as u64, 0, 0, 0);
            self.open = false;
        }
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        self.close();
    }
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
