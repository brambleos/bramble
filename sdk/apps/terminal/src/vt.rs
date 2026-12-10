use std::collections::VecDeque;

use bramble_gui::font::with_alpha;
use bramble_gui::{Face, Screen, rgb};

#[derive(Clone, Copy, Default, PartialEq, Debug)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Rect {
    pub const fn new(x: i32, y: i32, w: i32, h: i32) -> Rect {
        Rect { x, y, w, h }
    }

    pub fn right(&self) -> i32 {
        self.x + self.w
    }

    pub fn bottom(&self) -> i32 {
        self.y + self.h
    }

    pub fn is_empty(&self) -> bool {
        self.w <= 0 || self.h <= 0
    }

    pub fn contains(&self, x: i32, y: i32) -> bool {
        x >= self.x && y >= self.y && x < self.right() && y < self.bottom()
    }

    pub fn intersect(&self, o: &Rect) -> Rect {
        let (x, y) = (self.x.max(o.x), self.y.max(o.y));
        let (r, b) = (self.right().min(o.right()), self.bottom().min(o.bottom()));
        Rect::new(x, y, (r - x).max(0), (b - y).max(0))
    }

    pub fn union(&self, o: &Rect) -> Rect {
        if self.is_empty() {
            return *o;
        }
        if o.is_empty() {
            return *self;
        }
        let (x, y) = (self.x.min(o.x), self.y.min(o.y));
        Rect::new(x, y, self.right().max(o.right()) - x, self.bottom().max(o.bottom()) - y)
    }
}

fn fill(s: &mut Screen, r: Rect, color: u32) {
    s.clear(r.x, r.y, r.w, r.h, color);
}

fn lerp(a: u32, b: u32, t: u32) -> u32 {
    let mix = |sh: u32| {
        let (x, y) = ((a >> sh) & 0xFF, (b >> sh) & 0xFF);
        ((x * (255 - t) + y * t) / 255) & 0xFF
    };
    0xFF00_0000 | mix(16) << 16 | mix(8) << 8 | mix(0)
}

fn draw_char(s: &mut Screen, face: &mut Face, x: i32, baseline: i32, size: f32, c: char, color: u32) {
    let mut buf = [0u8; 4];
    let (w, h) = (s.w, s.h);
    face.draw(&mut s.px, w, h, x as f32, baseline, size, c.encode_utf8(&mut buf), color);
}

const SCROLLBACK: usize = 2000;
const PARAMS: usize = 16;
const TITLE_MAX: usize = 128;

pub struct Scheme {
    pub name: &'static str,
    pub bg: u32,
    pub fg: u32,
    pub cursor: u32,
    pub selection: u32,
    pub palette: &'static [u32; 16],
}

const LIGHT: [u32; 16] = [
    rgb(0, 0, 0),
    rgb(194, 54, 33),
    rgb(37, 160, 36),
    rgb(160, 140, 20),
    rgb(73, 46, 225),
    rgb(190, 56, 190),
    rgb(30, 150, 170),
    rgb(160, 160, 164),
    rgb(110, 110, 112),
    rgb(240, 70, 50),
    rgb(40, 200, 40),
    rgb(200, 190, 30),
    rgb(88, 70, 255),
    rgb(230, 70, 230),
    rgb(20, 190, 210),
    rgb(230, 230, 232),
];

const DARK: [u32; 16] = [
    rgb(46, 52, 54),
    rgb(230, 80, 70),
    rgb(78, 190, 80),
    rgb(220, 190, 60),
    rgb(90, 140, 240),
    rgb(200, 110, 220),
    rgb(60, 190, 200),
    rgb(211, 215, 207),
    rgb(110, 115, 120),
    rgb(255, 110, 100),
    rgb(130, 230, 110),
    rgb(250, 230, 100),
    rgb(130, 170, 255),
    rgb(240, 140, 240),
    rgb(100, 230, 240),
    rgb(255, 255, 255),
];

const SOLARIZED: [u32; 16] = [
    rgb(7, 54, 66),
    rgb(220, 50, 47),
    rgb(133, 153, 0),
    rgb(181, 137, 0),
    rgb(38, 139, 210),
    rgb(211, 54, 130),
    rgb(42, 161, 152),
    rgb(238, 232, 213),
    rgb(0, 43, 54),
    rgb(203, 75, 22),
    rgb(88, 110, 117),
    rgb(101, 123, 131),
    rgb(131, 148, 150),
    rgb(108, 113, 196),
    rgb(147, 161, 161),
    rgb(253, 246, 227),
];

pub const SCHEMES: [Scheme; 8] = [
    Scheme { name: "Light", bg: rgb(255, 255, 255), fg: rgb(28, 28, 30), cursor: rgb(122, 122, 128), selection: rgb(179, 215, 255), palette: &LIGHT },
    Scheme { name: "Dark", bg: rgb(30, 30, 32), fg: rgb(225, 225, 228), cursor: rgb(200, 200, 205), selection: rgb(70, 90, 130), palette: &DARK },
    Scheme { name: "Midnight", bg: rgb(14, 18, 36), fg: rgb(205, 214, 240), cursor: rgb(110, 170, 255), selection: rgb(50, 70, 120), palette: &DARK },
    Scheme { name: "Ocean", bg: rgb(20, 60, 115), fg: rgb(235, 240, 250), cursor: rgb(255, 255, 255), selection: rgb(60, 110, 170), palette: &DARK },
    Scheme { name: "Green Screen", bg: rgb(5, 12, 5), fg: rgb(60, 255, 90), cursor: rgb(60, 255, 90), selection: rgb(30, 90, 40), palette: &DARK },
    Scheme { name: "Amber", bg: rgb(20, 12, 0), fg: rgb(255, 176, 0), cursor: rgb(255, 176, 0), selection: rgb(90, 60, 10), palette: &DARK },
    Scheme { name: "Solarized Dark", bg: rgb(0, 43, 54), fg: rgb(131, 148, 150), cursor: rgb(147, 161, 161), selection: rgb(20, 80, 96), palette: &SOLARIZED },
    Scheme { name: "Solarized Light", bg: rgb(253, 246, 227), fg: rgb(101, 123, 131), cursor: rgb(88, 110, 117), selection: rgb(238, 232, 213), palette: &SOLARIZED },
];

pub const FONTS: [(&str, &str, &str); 4] = [
    ("DejaVu Sans Mono", "Mono-Regular.ttf", "Mono-Bold.ttf"),
    ("JetBrains Mono", "JetBrainsMono-Regular.ttf", "JetBrainsMono-Bold.ttf"),
    ("Fira Mono", "FiraMono-Regular.ttf", "FiraMono-Bold.ttf"),
    ("Courier Prime", "CourierPrime-Regular.ttf", "CourierPrime-Bold.ttf"),
];

const INDEXED: u32 = 0x0100_0000;

fn resolve(c: u32, default: u32, sc: &Scheme) -> u32 {
    if c == 0 {
        default
    } else if c >> 24 == 1 {
        sc.palette[(c & 15) as usize]
    } else {
        c
    }
}

const BOLD: u8 = 1;
const REVERSE: u8 = 2;
const UNDERLINE: u8 = 4;
const DIM: u8 = 8;
const ITALIC: u8 = 16;

#[derive(Clone, Copy, PartialEq)]
pub struct Cell {
    ch: char,
    fg: u32,
    bg: u32,
    flags: u8,
}

const BLANK: Cell = Cell { ch: ' ', fg: 0, bg: 0, flags: 0 };

#[derive(Clone, Copy, PartialEq)]
enum State {
    Ground,
    Esc,
    Csi,
    Osc,
    OscEsc,
    Charset,
}

pub struct Term {
    pub cols: usize,
    pub rows: usize,
    lines: VecDeque<Vec<Cell>>,
    cx: usize,
    cy: usize,
    wrap: bool,
    pen: Cell,
    saved: (usize, usize, Cell),
    state: State,
    params: [u16; PARAMS],
    count: usize,
    private: bool,
    utf8: u32,
    utf8_left: u8,
    cursor_on: bool,
    pub view: usize,
    dirty: Vec<bool>,
    drawn_cursor: Option<(usize, usize, bool)>,
    pub selection: Option<((usize, usize), (usize, usize))>,
    pub title: String,
    osc: String,
    pub bell: bool,
    pub changed: bool,
    scrolled: usize,
    alt: Option<Main>,
    mtop: usize,
    mbot: usize,
    app_cursor: bool,
    insert: bool,
    last: char,
}

struct Main {
    lines: VecDeque<Vec<Cell>>,
    cols: usize,
    rows: usize,
    cx: usize,
    cy: usize,
    pen: Cell,
}

pub struct Layout {
    pub area: Rect,
    pub cell_w: i32,
    pub cell_h: i32,
    pub ascent: i32,
    pub size: f32,
    pub scheme: usize,
    pub alpha: u8,
}

impl Layout {
    pub fn new(size: f32, regular: &Face, scheme: usize, alpha: u8) -> Self {
        let (ascent, descent) = regular.metrics(size);
        let adv = regular.advance(size, 'M').max(1.0);
        let cell_w = if adv - (adv as i32) as f32 > 0.5 { adv as i32 + 1 } else { adv as i32 };
        let cell_h = ascent + descent + (size * 0.12) as i32;
        Self { area: Rect::default(), cell_w, cell_h, ascent: ascent + (size * 0.06) as i32, size, scheme: scheme.min(SCHEMES.len() - 1), alpha }
    }

    pub fn colors(&self) -> &'static Scheme {
        &SCHEMES[self.scheme.min(SCHEMES.len() - 1)]
    }

    pub fn base(&self) -> u32 {
        with_alpha(self.colors().bg, self.alpha as u32)
    }
}

fn color256(n: u16) -> u32 {
    match n {
        0..=15 => INDEXED | n as u32,
        16..=231 => {
            let n = n - 16;
            let level = |v: u16| if v == 0 { 0 } else { (55 + v * 40) as u8 };
            rgb(level(n / 36), level(n / 6 % 6), level(n % 6))
        }
        _ => {
            let v = (8 + (n.min(255) - 232) * 10) as u8;
            rgb(v, v, v)
        }
    }
}

impl Term {
    pub fn new(cols: usize, rows: usize) -> Self {
        let (cols, rows) = (cols.max(2), rows.max(2));
        let mut lines = VecDeque::with_capacity(rows + 64);
        for _ in 0..rows {
            lines.push_back(vec![BLANK; cols]);
        }
        Self {
            cols,
            rows,
            lines,
            cx: 0,
            cy: 0,
            wrap: false,
            pen: BLANK,
            saved: (0, 0, BLANK),
            state: State::Ground,
            params: [0; PARAMS],
            count: 0,
            private: false,
            utf8: 0,
            utf8_left: 0,
            cursor_on: true,
            view: 0,
            dirty: vec![true; rows],
            drawn_cursor: None,
            selection: None,
            title: String::new(),
            osc: String::new(),
            bell: false,
            changed: true,
            scrolled: 0,
            alt: None,
            mtop: 0,
            mbot: rows - 1,
            app_cursor: false,
            insert: false,
            last: ' ',
        }
    }

    pub fn app_cursor(&self) -> bool {
        self.app_cursor
    }

    fn full_margins(&mut self) {
        self.mtop = 0;
        self.mbot = self.rows - 1;
    }

    fn region_up(&mut self, n: usize) {
        if self.mtop == 0 && self.mbot + 1 == self.rows {
            for _ in 0..n.min(self.rows) {
                self.scroll_up();
            }
            return;
        }
        let (top, cols, blank) = (self.top(), self.cols, self.pen_blank());
        for _ in 0..n.min(self.mbot + 1 - self.mtop) {
            self.lines.remove(top + self.mtop);
            self.lines.insert(top + self.mbot, vec![blank; cols]);
        }
        for y in self.mtop..=self.mbot {
            self.touch(y);
        }
    }

    fn region_down(&mut self, n: usize) {
        let (top, cols, blank) = (self.top(), self.cols, self.pen_blank());
        for _ in 0..n.min(self.mbot + 1 - self.mtop) {
            self.lines.remove(top + self.mbot);
            self.lines.insert(top + self.mtop, vec![blank; cols]);
        }
        for y in self.mtop..=self.mbot {
            self.touch(y);
        }
    }

    fn enter_alt(&mut self) {
        if self.alt.is_some() {
            return;
        }
        let mut fresh = VecDeque::with_capacity(self.rows);
        for _ in 0..self.rows {
            fresh.push_back(vec![BLANK; self.cols]);
        }
        let lines = core::mem::replace(&mut self.lines, fresh);
        self.alt = Some(Main { lines, cols: self.cols, rows: self.rows, cx: self.cx, cy: self.cy, pen: self.pen });
        self.full_margins();
        self.wrap = false;
        self.view = 0;
        self.selection = None;
        self.scrolled = 0;
        self.drawn_cursor = None;
        self.touch_all();
    }

    fn leave_alt(&mut self) {
        let Some(main) = self.alt.take() else { return };
        let (cols, rows) = (self.cols, self.rows);
        self.lines = main.lines;
        self.cols = main.cols;
        self.rows = main.rows;
        self.cx = main.cx.min(self.cols - 1);
        self.cy = main.cy.min(self.rows - 1);
        self.pen = main.pen;
        self.dirty = vec![true; self.rows];
        self.resize(cols, rows);
        self.full_margins();
        self.wrap = false;
        self.view = 0;
        self.selection = None;
        self.scrolled = 0;
        self.drawn_cursor = None;
        self.touch_all();
    }

    fn top(&self) -> usize {
        self.lines.len() - self.rows
    }

    fn line(&mut self, y: usize) -> &mut Vec<Cell> {
        let i = self.top() + y;
        let cols = self.cols;
        let l = &mut self.lines[i];
        if l.len() < cols {
            l.resize(cols, BLANK);
        }
        l
    }

    fn touch(&mut self, y: usize) {
        if y < self.rows {
            self.dirty[y] = true;
        }
        self.changed = true;
    }

    fn touch_all(&mut self) {
        self.dirty.fill(true);
        self.changed = true;
    }

    pub fn resize(&mut self, cols: usize, rows: usize) {
        let (cols, rows) = (cols.max(2), rows.max(2));
        if cols == self.cols && rows == self.rows {
            return;
        }
        if rows > self.rows {
            let need = rows - self.rows;
            let extra = need.min(self.top());
            for _ in 0..need - extra {
                self.lines.push_back(vec![BLANK; cols]);
            }
            self.cy += extra;
        } else {
            let remove = self.rows - rows;
            let below = self.rows - 1 - self.cy;
            let drop_below = remove.min(below);
            for _ in 0..drop_below {
                self.lines.pop_back();
            }
            self.cy -= remove - drop_below;
        }
        self.cols = cols;
        self.rows = rows;
        while self.lines.len() < rows {
            self.lines.push_front(vec![BLANK; cols]);
        }
        self.cx = self.cx.min(cols - 1);
        self.cy = self.cy.min(rows - 1);
        self.full_margins();
        self.wrap = false;
        self.view = 0;
        self.selection = None;
        self.dirty = vec![true; rows];
        self.drawn_cursor = None;
        self.scrolled = 0;
        self.changed = true;
    }

    pub fn clear_scrollback(&mut self) {
        let top = self.top();
        self.lines.drain(..top);
        self.view = 0;
        self.selection = None;
        self.touch_all();
    }

    fn scroll_up(&mut self) {
        let recycled = if self.lines.len() >= SCROLLBACK + self.rows {
            if let Some(((a, _), (b, _))) = &mut self.selection {
                if *a == 0 {
                    self.selection = None;
                } else {
                    *a -= 1;
                    *b = b.saturating_sub(1);
                }
            }
            self.lines.pop_front()
        } else {
            None
        };
        let mut l = recycled.unwrap_or_default();
        l.clear();
        l.resize(self.cols, Cell { ch: ' ', ..self.pen_blank() });
        self.lines.push_back(l);
        if self.view > 0 {
            self.view = (self.view + 1).min(self.top());
            self.touch_all();
        } else {
            self.dirty.rotate_left(1);
            self.dirty[self.rows - 1] = true;
            self.scrolled += 1;
            self.changed = true;
        }
    }

    fn pen_blank(&self) -> Cell {
        Cell { ch: ' ', fg: self.pen.fg, bg: self.pen.bg, flags: self.pen.flags & REVERSE }
    }

    fn linefeed(&mut self) {
        if self.cy == self.mbot {
            self.region_up(1);
        } else if self.cy + 1 < self.rows {
            self.cy += 1;
        }
    }

    fn put(&mut self, ch: char) {
        if self.wrap {
            self.wrap = false;
            self.cx = 0;
            self.linefeed();
        }
        let (cx, cy, cols) = (self.cx, self.cy, self.cols);
        let cell = Cell { ch, ..self.pen };
        self.last = ch;
        if self.insert {
            self.line(cy).copy_within(cx..cols - 1, cx + 1);
        }
        self.line(cy)[cx] = cell;
        self.touch(cy);
        if cx + 1 >= self.cols {
            self.wrap = true;
        } else {
            self.cx += 1;
        }
    }

    pub fn feed(&mut self, data: &[u8]) {
        for &b in data {
            self.byte(b);
        }
    }

    fn byte(&mut self, b: u8) {
        match self.state {
            State::Ground => self.ground(b),
            State::Esc => self.escape(b),
            State::Csi => self.csi(b),
            State::Osc => match b {
                0x07 => self.end_osc(),
                0x1B => self.state = State::OscEsc,
                _ if self.osc.len() < TITLE_MAX && b >= 0x20 => self.osc.push(b as char),
                _ => {}
            },
            State::OscEsc => {
                self.end_osc();
                if b != b'\\' {
                    self.byte(b);
                }
            }
            State::Charset => self.state = State::Ground,
        }
    }

    fn end_osc(&mut self) {
        self.state = State::Ground;
        let osc = core::mem::take(&mut self.osc);
        if let Some((kind, text)) = osc.split_once(';')
            && (kind == "0" || kind == "2")
        {
            self.title = text.into();
            self.changed = true;
        }
    }

    fn ground(&mut self, b: u8) {
        if self.utf8_left > 0 {
            if b & 0xC0 == 0x80 {
                self.utf8 = (self.utf8 << 6) | (b & 0x3F) as u32;
                self.utf8_left -= 1;
                if self.utf8_left == 0 {
                    self.put(char::from_u32(self.utf8).unwrap_or('\u{FFFD}'));
                }
                return;
            }
            self.utf8_left = 0;
            self.put('\u{FFFD}');
        }
        match b {
            0x1B => {
                self.state = State::Esc;
            }
            b'\n' | 0x0B | 0x0C => {
                self.cx = 0;
                self.wrap = false;
                self.linefeed();
            }
            b'\r' => {
                self.cx = 0;
                self.wrap = false;
            }
            0x08 => {
                if self.wrap {
                    self.wrap = false;
                } else if self.cx > 0 {
                    self.cx -= 1;
                }
            }
            b'\t' => {
                self.cx = ((self.cx / 8 + 1) * 8).min(self.cols - 1);
            }
            0x07 => self.bell = true,
            0x20..=0x7E => self.put(b as char),
            0xC2..=0xDF => {
                self.utf8 = (b & 0x1F) as u32;
                self.utf8_left = 1;
            }
            0xE0..=0xEF => {
                self.utf8 = (b & 0x0F) as u32;
                self.utf8_left = 2;
            }
            0xF0..=0xF4 => {
                self.utf8 = (b & 0x07) as u32;
                self.utf8_left = 3;
            }
            0x80..=0xFF => self.put('\u{FFFD}'),
            _ => {}
        }
    }

    fn escape(&mut self, b: u8) {
        self.state = State::Ground;
        match b {
            b'[' => {
                self.state = State::Csi;
                self.params = [0; PARAMS];
                self.count = 0;
                self.private = false;
            }
            b']' => {
                self.state = State::Osc;
                self.osc.clear();
            }
            b'(' | b')' | b'*' | b'+' => self.state = State::Charset,
            b'7' => self.saved = (self.cx, self.cy, self.pen),
            b'8' => {
                (self.cx, self.cy, self.pen) = self.saved;
                self.cx = self.cx.min(self.cols - 1);
                self.cy = self.cy.min(self.rows - 1);
                self.wrap = false;
            }
            b'D' => self.linefeed(),
            b'E' => {
                self.cx = 0;
                self.linefeed();
            }
            b'M' => {
                if self.cy == self.mtop {
                    self.region_down(1);
                } else if self.cy > 0 {
                    self.cy -= 1;
                }
            }
            b'c' => self.reset(),
            _ => {}
        }
    }

    fn reset(&mut self) {
        self.leave_alt();
        self.pen = BLANK;
        self.cx = 0;
        self.cy = 0;
        self.wrap = false;
        self.cursor_on = true;
        self.full_margins();
        self.app_cursor = false;
        self.insert = false;
        for y in 0..self.rows {
            self.line(y).fill(BLANK);
        }
        self.touch_all();
    }

    fn param(&self, i: usize, default: u16) -> u16 {
        if i < self.count && self.params[i] != 0 { self.params[i] } else { default }
    }

    fn csi(&mut self, b: u8) {
        match b {
            b'0'..=b'9' => {
                if self.count == 0 {
                    self.count = 1;
                }
                let p = &mut self.params[self.count - 1];
                *p = p.saturating_mul(10).saturating_add((b - b'0') as u16);
            }
            b';' | b':' => {
                if self.count == 0 {
                    self.count = 1;
                }
                if self.count < PARAMS {
                    self.count += 1;
                }
            }
            b'?' | b'>' | b'=' => self.private = true,
            0x20..=0x2F => {}
            0x40..=0x7E => {
                self.state = State::Ground;
                self.dispatch(b);
            }
            0x18 | 0x1A => self.state = State::Ground,
            _ => {}
        }
    }

    fn dispatch(&mut self, b: u8) {
        let n = self.param(0, 1) as usize;
        if self.private {
            if b == b'h' || b == b'l' {
                for i in 0..self.count.max(1) {
                    match self.params[i] {
                        1 => self.app_cursor = b == b'h',
                        25 => {
                            self.cursor_on = b == b'h';
                            self.changed = true;
                        }
                        47 | 1047 | 1049 if b == b'h' => self.enter_alt(),
                        47 | 1047 | 1049 => self.leave_alt(),
                        _ => {}
                    }
                }
            }
            return;
        }
        self.wrap = false;
        match b {
            b'A' => self.cy = self.cy.saturating_sub(n).max(if self.cy >= self.mtop { self.mtop } else { 0 }),
            b'B' | b'e' => self.cy = (self.cy + n).min(if self.cy <= self.mbot { self.mbot } else { self.rows - 1 }),
            b'C' | b'a' => self.cx = (self.cx + n).min(self.cols - 1),
            b'D' => self.cx = self.cx.saturating_sub(n),
            b'E' => {
                self.cy = (self.cy + n).min(self.rows - 1);
                self.cx = 0;
            }
            b'F' => {
                self.cy = self.cy.saturating_sub(n);
                self.cx = 0;
            }
            b'G' | b'`' => self.cx = (n - 1).min(self.cols - 1),
            b'd' => self.cy = (n - 1).min(self.rows - 1),
            b'H' | b'f' => {
                self.cy = (self.param(0, 1) as usize - 1).min(self.rows - 1);
                self.cx = (self.param(1, 1) as usize - 1).min(self.cols - 1);
            }
            b'J' => self.erase_display(self.param(0, 0)),
            b'K' => self.erase_line(self.param(0, 0)),
            b'X' => {
                let (cx, cy, blank) = (self.cx, self.cy, self.pen_blank());
                let end = (cx + n).min(self.cols);
                self.line(cy)[cx..end].fill(blank);
                self.touch(cy);
            }
            b'P' => {
                let (cx, cy, cols, blank) = (self.cx, self.cy, self.cols, self.pen_blank());
                let l = self.line(cy);
                let n = n.min(cols - cx);
                l.copy_within(cx + n..cols, cx);
                l[cols - n..cols].fill(blank);
                self.touch(cy);
            }
            b'@' => {
                let (cx, cy, cols, blank) = (self.cx, self.cy, self.cols, self.pen_blank());
                let l = self.line(cy);
                let n = n.min(cols - cx);
                l.copy_within(cx..cols - n, cx + n);
                l[cx..cx + n].fill(blank);
                self.touch(cy);
            }
            b'L' => self.insert_lines(n),
            b'M' => self.delete_lines(n),
            b'S' => self.region_up(n),
            b'T' if self.count <= 1 => self.region_down(n),
            b'r' => {
                let (t, bot) = (self.param(0, 1) as usize - 1, (self.param(1, self.rows as u16) as usize).min(self.rows) - 1);
                if t < bot {
                    self.mtop = t;
                    self.mbot = bot;
                } else {
                    self.full_margins();
                }
                self.cx = 0;
                self.cy = 0;
            }
            b'b' => {
                let ch = self.last;
                for _ in 0..n.min(self.cols * self.rows) {
                    self.put(ch);
                }
            }
            b'Z' => self.cx = (self.cx.saturating_sub(1) / 8 * 8).saturating_sub(8 * (n - 1)),
            b'I' => self.cx = ((self.cx / 8 + n) * 8).min(self.cols - 1),
            b'h' | b'l' => {
                if (0..self.count.max(1)).any(|i| self.params[i] == 4) {
                    self.insert = b == b'h';
                }
            }
            b'm' => self.sgr(),
            b's' => self.saved = (self.cx, self.cy, self.pen),
            b'u' => {
                (self.cx, self.cy, self.pen) = self.saved;
                self.cx = self.cx.min(self.cols - 1);
                self.cy = self.cy.min(self.rows - 1);
            }
            _ => {}
        }
        self.changed = true;
    }

    fn insert_lines(&mut self, n: usize) {
        if self.cy < self.mtop || self.cy > self.mbot {
            return;
        }
        let n = n.min(self.mbot + 1 - self.cy);
        let (top, cols, blank) = (self.top(), self.cols, self.pen_blank());
        for _ in 0..n {
            self.lines.remove(top + self.mbot);
            self.lines.insert(top + self.cy, vec![blank; cols]);
        }
        for y in self.cy..=self.mbot {
            self.touch(y);
        }
        self.cx = 0;
    }

    fn delete_lines(&mut self, n: usize) {
        if self.cy < self.mtop || self.cy > self.mbot {
            return;
        }
        let n = n.min(self.mbot + 1 - self.cy);
        let (top, cols, blank) = (self.top(), self.cols, self.pen_blank());
        for _ in 0..n {
            self.lines.remove(top + self.cy);
            self.lines.insert(top + self.mbot, vec![blank; cols]);
        }
        for y in self.cy..=self.mbot {
            self.touch(y);
        }
        self.cx = 0;
    }

    fn erase_line(&mut self, mode: u16) {
        let (cx, cy, cols, blank) = (self.cx, self.cy, self.cols, self.pen_blank());
        let l = self.line(cy);
        match mode {
            0 => l[cx..cols].fill(blank),
            1 => l[..=cx.min(cols - 1)].fill(blank),
            _ => l[..cols].fill(blank),
        }
        self.touch(cy);
    }

    fn erase_display(&mut self, mode: u16) {
        let blank = self.pen_blank();
        let cols = self.cols;
        match mode {
            0 => {
                self.erase_line(0);
                for y in self.cy + 1..self.rows {
                    self.line(y)[..cols].fill(blank);
                }
            }
            1 => {
                self.erase_line(1);
                for y in 0..self.cy {
                    self.line(y)[..cols].fill(blank);
                }
            }
            _ => {
                for y in 0..self.rows {
                    self.line(y)[..cols].fill(blank);
                }
                if mode == 3 {
                    self.clear_scrollback();
                }
            }
        }
        self.touch_all();
    }

    fn sgr(&mut self) {
        let count = self.count.max(1);
        let mut i = 0;
        while i < count {
            let p = self.params[i];
            match p {
                0 => self.pen = BLANK,
                1 => self.pen.flags |= BOLD,
                2 => self.pen.flags |= DIM,
                3 => self.pen.flags |= ITALIC,
                4 => self.pen.flags |= UNDERLINE,
                7 => self.pen.flags |= REVERSE,
                21 | 22 => self.pen.flags &= !(BOLD | DIM),
                23 => self.pen.flags &= !ITALIC,
                24 => self.pen.flags &= !UNDERLINE,
                27 => self.pen.flags &= !REVERSE,
                30..=37 => self.pen.fg = INDEXED | (p - 30) as u32,
                39 => self.pen.fg = 0,
                40..=47 => self.pen.bg = INDEXED | (p - 40) as u32,
                49 => self.pen.bg = 0,
                90..=97 => self.pen.fg = INDEXED | (p - 90 + 8) as u32,
                100..=107 => self.pen.bg = INDEXED | (p - 100 + 8) as u32,
                38 | 48 => {
                    let color = match self.params.get(i + 1) {
                        Some(5) if i + 2 < count => {
                            i += 2;
                            Some(color256(self.params[i]))
                        }
                        Some(2) if i + 4 < count => {
                            let c = rgb(self.params[i + 2] as u8, self.params[i + 3] as u8, self.params[i + 4] as u8);
                            i += 4;
                            Some(c)
                        }
                        _ => None,
                    };
                    if let Some(c) = color {
                        if p == 38 {
                            self.pen.fg = c;
                        } else {
                            self.pen.bg = c;
                        }
                    }
                }
                _ => {}
            }
            i += 1;
        }
    }

    pub fn needs_render(&self) -> bool {
        self.changed
    }

    pub fn scroll_view(&mut self, lines: i32) {
        let max = self.top() as i32;
        let v = (self.view as i32 + lines).clamp(0, max) as usize;
        if v != self.view {
            self.view = v;
            self.touch_all();
        }
    }

    pub fn scroll_to_bottom(&mut self) {
        if self.view != 0 {
            self.view = 0;
            self.touch_all();
        }
    }

    pub fn cell_at(&self, lay: &Layout, x: i32, y: i32) -> (usize, usize) {
        let col = ((x - lay.area.x).max(0) / lay.cell_w) as usize;
        let row = ((y - lay.area.y).max(0) / lay.cell_h) as usize;
        let row = row.min(self.rows - 1);
        (self.top() - self.view + row, col.min(self.cols))
    }

    pub fn select(&mut self, a: (usize, usize), b: (usize, usize)) {
        let sel = if a <= b { (a, b) } else { (b, a) };
        let new = (sel.0 != sel.1).then_some(sel);
        if new != self.selection {
            self.selection = new;
            self.touch_all();
        }
    }

    pub fn select_all(&mut self) {
        let last = self.lines.len() - 1;
        self.select((0, 0), (last, self.cols));
    }

    pub fn word_at(&self, at: (usize, usize)) -> ((usize, usize), (usize, usize)) {
        let (line, col) = at;
        let Some(l) = self.lines.get(line) else { return (at, at) };
        let word = |c: char| !c.is_whitespace();
        if col >= l.len() || !word(l[col].ch) {
            return (at, at);
        }
        let (mut a, mut b) = (col, col);
        while a > 0 && word(l[a - 1].ch) {
            a -= 1;
        }
        while b < l.len() && word(l[b].ch) {
            b += 1;
        }
        ((line, a), (line, b))
    }

    pub fn line_at(&self, line: usize) -> ((usize, usize), (usize, usize)) {
        ((line, 0), (line, self.cols))
    }

    pub fn selected_text(&self) -> String {
        let mut out = String::new();
        let Some(((l0, c0), (l1, c1))) = self.selection else { return out };
        for (l, line) in self.lines.iter().enumerate().take(l1 + 1).skip(l0) {
            let from = if l == l0 { c0 } else { 0 };
            let to = if l == l1 { c1 } else { line.len() };
            let mut text: String = line.iter().take(to).skip(from).map(|c| c.ch).collect();
            while text.ends_with(' ') {
                text.pop();
            }
            out.push_str(&text);
            if l != l1 {
                out.push('\n');
            }
        }
        out
    }

    fn selected(&self, line: usize, col: usize) -> bool {
        match self.selection {
            Some((a, b)) => (line, col) >= a && (line, col) < b,
            None => false,
        }
    }

    pub fn render(&mut self, s: &mut Screen, lay: &Layout, faces: &mut [Face; 2], focused: bool, force: bool) -> Option<Rect> {
        let mut damage: Option<Rect> = None;
        if self.scrolled > 0 {
            let shift = self.scrolled.min(self.rows);
            self.scrolled = 0;
            if !force && shift < self.rows && !self.dirty.iter().all(|&d| d) {
                let rows_rect = Rect::new(lay.area.x, lay.area.y, lay.area.w, self.rows as i32 * lay.cell_h).intersect(&Rect::new(0, 0, s.w, s.h));
                let dy = shift as i32 * lay.cell_h;
                for y in rows_rect.y..rows_rect.bottom() - dy {
                    let dst = (y * s.w + rows_rect.x) as usize;
                    let src = ((y + dy) * s.w + rows_rect.x) as usize;
                    s.px.copy_within(src..src + rows_rect.w as usize, dst);
                }
                damage = Some(rows_rect);
            } else {
                self.dirty.fill(true);
            }
            if let Some((_, y, _)) = self.drawn_cursor
                && y >= shift
            {
                self.dirty[y - shift] = true;
            }
            self.drawn_cursor = None;
        }
        let cursor = (self.view == 0 && self.cursor_on).then_some((self.cx, self.cy, focused));
        if cursor != self.drawn_cursor {
            if let Some((_, y, _)) = self.drawn_cursor {
                self.touch(y);
            }
            if let Some((_, y, _)) = cursor {
                self.touch(y);
            }
            self.drawn_cursor = cursor;
        }
        let first = self.top() - self.view;
        let clip = lay.area;
        let sc = lay.colors();
        let base = lay.base();
        for y in 0..self.rows {
            if !self.dirty[y] && !force {
                continue;
            }
            self.dirty[y] = false;
            let top = lay.area.y + y as i32 * lay.cell_h;
            let row_rect = Rect::new(lay.area.x, top, lay.area.w, lay.cell_h).intersect(&clip);
            if row_rect.is_empty() {
                continue;
            }
            fill(s, row_rect, base);
            let li = first + y;
            let len = self.lines[li].len().min(self.cols);
            for x in 0..len {
                let cell = self.lines[li][x];
                let (mut fg, mut bg) = (resolve(cell.fg, sc.fg, sc), resolve(cell.bg, sc.bg, sc));
                let mut plain = cell.bg == 0;
                if cell.flags & REVERSE != 0 {
                    core::mem::swap(&mut fg, &mut bg);
                    plain = false;
                }
                if cell.flags & DIM != 0 {
                    fg = lerp(fg, bg, 100);
                }
                if self.selected(li, x) {
                    bg = sc.selection;
                    plain = false;
                }
                let is_cursor = cursor.is_some_and(|(cx, cy, f)| f && cx == x && cy == y);
                if is_cursor {
                    fg = sc.bg;
                    bg = sc.cursor;
                    plain = false;
                }
                let left = lay.area.x + x as i32 * lay.cell_w;
                let rect = Rect::new(left, top, lay.cell_w, lay.cell_h);
                if !plain {
                    fill(s, rect.intersect(&clip), bg);
                }
                if cell.ch != ' ' {
                    let face = &mut faces[usize::from(cell.flags & BOLD != 0)];
                    draw_char(s, face, left, top + lay.ascent, lay.size, cell.ch, fg);
                }
                if cell.flags & UNDERLINE != 0 {
                    fill(s, Rect::new(left, top + lay.ascent + 2, lay.cell_w, 1).intersect(&clip), fg);
                }
            }
            if let Some((cx, cy, f)) = cursor
                && cy == y
            {
                let left = lay.area.x + cx as i32 * lay.cell_w;
                let rect = Rect::new(left, top, lay.cell_w, lay.cell_h).intersect(&clip);
                if !f {
                    fill(s, Rect::new(rect.x, rect.y, rect.w, 1), sc.cursor);
                    fill(s, Rect::new(rect.x, rect.bottom() - 1, rect.w, 1), sc.cursor);
                    fill(s, Rect::new(rect.x, rect.y, 1, rect.h), sc.cursor);
                    fill(s, Rect::new(rect.right() - 1, rect.y, 1, rect.h), sc.cursor);
                } else if cx >= len {
                    fill(s, rect, sc.cursor);
                }
            }
            damage = Some(damage.map_or(row_rect, |d| d.union(&row_rect)));
        }
        self.changed = false;
        damage
    }
}
