use bramble_gui::window::{ALT, CMD, CTRL, Key, SHIFT};

use crate::model::{word_left, word_right};

#[derive(Clone, Default)]
pub struct Field {
    pub text: Vec<char>,
    pub caret: usize,
    pub anchor: usize,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Out {
    Changed,
    Moved,
    Enter,
    Esc,
    Tab(bool),
    Up,
    Down,
    Ignored,
}

impl Field {
    pub fn new(s: &str) -> Field {
        let text: Vec<char> = s.chars().collect();
        let n = text.len();
        Field { text, caret: n, anchor: 0 }
    }

    pub fn string(&self) -> String {
        self.text.iter().collect()
    }

    pub fn set(&mut self, s: &str) {
        self.text = s.chars().collect();
        self.caret = self.text.len();
        self.anchor = 0;
    }

    pub fn range(&self) -> (usize, usize) {
        (self.anchor.min(self.caret), self.anchor.max(self.caret))
    }

    pub fn select_all(&mut self) {
        self.anchor = 0;
        self.caret = self.text.len();
    }

    pub fn selected(&self) -> String {
        let (a, b) = self.range();
        self.text[a..b].iter().collect()
    }

    pub fn insert(&mut self, s: &str) {
        let (a, b) = self.range();
        let add: Vec<char> = s.chars().filter(|c| !c.is_control()).collect();
        let n = add.len();
        self.text.splice(a..b, add);
        self.caret = a + n;
        self.anchor = self.caret;
    }

    pub fn key(&mut self, key: Key, mods: u32) -> Out {
        let shift = mods & SHIFT != 0;
        let (a, b) = self.range();
        let n = self.text.len();
        let to = match key {
            Key::Enter => return Out::Enter,
            Key::Esc => return Out::Esc,
            Key::Tab => return Out::Tab(shift),
            Key::Up => return Out::Up,
            Key::Down => return Out::Down,
            Key::Char(c) if mods & (CMD | CTRL) == 0 && !c.is_control() => {
                self.insert(c.encode_utf8(&mut [0; 4]));
                return Out::Changed;
            }
            Key::Char('a') if mods & CTRL != 0 => 0,
            Key::Char('e') if mods & CTRL != 0 => n,
            Key::Back | Key::Delete => {
                if a != b {
                    self.text.drain(a..b);
                    self.caret = a;
                } else {
                    let fwd = key == Key::Delete;
                    let other = if mods & CMD != 0 {
                        if fwd { n } else { 0 }
                    } else if mods & ALT != 0 {
                        if fwd { word_right(&self.text, a) } else { word_left(&self.text, a) }
                    } else if fwd {
                        (a + 1).min(n)
                    } else {
                        a.saturating_sub(1)
                    };
                    let (x, y) = (a.min(other), a.max(other));
                    if x == y {
                        return Out::Ignored;
                    }
                    self.text.drain(x..y);
                    self.caret = x;
                }
                self.anchor = self.caret;
                return Out::Changed;
            }
            Key::Left if !shift && a != b && mods & (CMD | ALT) == 0 => a,
            Key::Right if !shift && a != b && mods & (CMD | ALT) == 0 => b,
            Key::Left if mods & CMD != 0 => 0,
            Key::Right if mods & CMD != 0 => n,
            Key::Left if mods & ALT != 0 => word_left(&self.text, self.caret),
            Key::Right if mods & ALT != 0 => word_right(&self.text, self.caret),
            Key::Left => self.caret.saturating_sub(1),
            Key::Right => (self.caret + 1).min(n),
            Key::Home => 0,
            Key::End => n,
            _ => return Out::Ignored,
        };
        self.caret = to;
        if !shift {
            self.anchor = to;
        }
        Out::Moved
    }
}
