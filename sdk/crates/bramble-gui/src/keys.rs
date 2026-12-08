use crate::sys;

pub const ESC_TIMEOUT_US: u64 = 30_000;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Key {
    Char(char),
    Enter,
    Tab,
    Backspace,
    Delete,
    Escape,
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
    PageUp,
    PageDown,
    Insert,
    F(u8),
    Ctrl(char),
    Alt(char),
    BackTab,
    AltLeft,
    AltRight,
    CtrlLeft,
    CtrlRight,
    CtrlPageUp,
    CtrlPageDown,
    Unknown,
}

impl Key {
    pub fn control(&self) -> Option<u8> {
        match *self {
            Key::Ctrl(c) => {
                let c = c.to_ascii_lowercase();
                (c as u8).is_ascii_lowercase().then(|| c as u8 - b'a' + 1)
            }
            Key::Char('\r') | Key::Enter => Some(b'\r'),
            Key::Char('\t') | Key::Tab => Some(b'\t'),
            Key::Char('\x7f') | Key::Backspace => Some(0x7f),
            Key::Char(c) => {
                let b = c as u32;
                (b >= 1 && b <= 26).then_some(b as u8)
            }
            _ => None,
        }
    }
}

pub struct Keys {
    pending: [u8; 256],
    len: usize,
    pos: usize,
}

impl Default for Keys {
    fn default() -> Self {
        Self::new()
    }
}

impl Keys {
    pub fn new() -> Self {
        Self { pending: [0; 256], len: 0, pos: 0 }
    }

    pub fn fill(&mut self) -> i64 {
        self.pos = 0;
        self.len = 0;
        let n = sys::read(0, &mut self.pending);
        if n > 0 {
            self.len = n as usize;
        }
        n
    }

    fn next_byte(&mut self) -> Option<u8> {
        if self.pos < self.len {
            self.pos += 1;
            Some(self.pending[self.pos - 1])
        } else {
            None
        }
    }

    pub fn read(&mut self, timeout_us: u64) -> Option<Key> {
        loop {
            if self.pos >= self.len {
                let n = sys::read_timeout(0, &mut self.pending, timeout_us);
                if n <= 0 {
                    return None;
                }
                self.len = n as usize;
                self.pos = 0;
            }
            let b = self.next_byte()?;
            match b {
                0x1B => match self.sequence() {
                    Some(key) => return Some(key),
                    None => return Some(Key::Escape),
                },
                0x0D => return Some(Key::Enter),
                0x0A => return Some(Key::Char('\n')),
                0x09 => return Some(Key::Tab),
                0x7F | 0x08 => return Some(Key::Backspace),
                0x00 => continue,
                0x01..=0x1A => return Some(Key::Ctrl((b - 1 + b'a') as char)),
                0x20..=0x7E => return Some(Key::Char(b as char)),
                0x80..=0xFF => {
                    let extra = if b >= 0xF0 { 3 } else if b >= 0xE0 { 2 } else { 1 };
                    let mut buf = [0u8; 4];
                    buf[0] = b;
                    for i in 1..=extra {
                        match self.wait_byte() {
                            Some(c) => buf[i] = c,
                            None => return Some(Key::Char('\u{FFFD}')),
                        }
                    }
                    return Some(Key::Char(core::str::from_utf8(&buf[..=extra]).ok()?.chars().next().unwrap_or('\u{FFFD}')));
                }
                _ => continue,
            }
        }
    }

    fn sequence(&mut self) -> Option<Key> {
        let first = self.wait_byte()?;
        match first {
            b'[' => self.csi(),
            b'O' => match self.wait_byte()? {
                b'A' => Some(Key::Up),
                b'B' => Some(Key::Down),
                b'C' => Some(Key::Right),
                b'D' => Some(Key::Left),
                b'H' => Some(Key::Home),
                b'F' => Some(Key::End),
                b'P' => Some(Key::F(1)),
                b'Q' => Some(Key::F(2)),
                b'R' => Some(Key::F(3)),
                b'S' => Some(Key::F(4)),
                other => Some(Key::Char(other as char)),
            },
            other => Some(Key::Alt(other as char)),
        }
    }

    fn wait_byte(&mut self) -> Option<u8> {
        if let Some(b) = self.next_byte() {
            return Some(b);
        }
        let n = sys::read_timeout(0, &mut self.pending, ESC_TIMEOUT_US);
        if n <= 0 {
            return None;
        }
        self.len = n as usize;
        self.pos = 0;
        self.next_byte()
    }

    fn csi(&mut self) -> Option<Key> {
        let mut nums = [0u16; 4];
        let mut count = 0;
        loop {
            let b = self.wait_byte()?;
            match b {
                b'0'..=b'9' => {
                    if let Some(n) = nums.get_mut(count) {
                        *n = n.saturating_mul(10).saturating_add((b - b'0') as u16);
                    }
                }
                b';' => count += 1,
                0x40..=0x7E => {
                    let mods = if count >= 1 { nums[1].saturating_sub(1) } else { 0 };
                    let (alt, ctrl) = (mods & 2 != 0, mods & 4 != 0);
                    let base = match b {
                        b'A' => Key::Up,
                        b'B' => Key::Down,
                        b'C' => Key::Right,
                        b'D' => Key::Left,
                        b'H' => Key::Home,
                        b'F' => Key::End,
                        b'Z' => Key::BackTab,
                        b'P' => Key::F(1),
                        b'Q' => Key::F(2),
                        b'R' => Key::F(3),
                        b'S' => Key::F(4),
                        b'~' => match nums[0] {
                            1 | 7 => Key::Home,
                            2 => Key::Insert,
                            3 => Key::Delete,
                            4 | 8 => Key::End,
                            5 => Key::PageUp,
                            6 => Key::PageDown,
                            11..=15 => Key::F((nums[0] - 10) as u8),
                            17..=21 => Key::F((nums[0] - 11) as u8),
                            23 | 24 => Key::F((nums[0] - 12) as u8),
                            _ => Key::Unknown,
                        },
                        _ => Key::Unknown,
                    };
                    return Some(match (base, alt, ctrl) {
                        (Key::Left, true, _) => Key::AltLeft,
                        (Key::Right, true, _) => Key::AltRight,
                        (Key::Left, false, true) => Key::CtrlLeft,
                        (Key::Right, false, true) => Key::CtrlRight,
                        (Key::PageUp, _, true) => Key::CtrlPageUp,
                        (Key::PageDown, _, true) => Key::CtrlPageDown,
                        (k, _, _) => k,
                    });
                }
                _ => {}
            }
        }
    }
}
