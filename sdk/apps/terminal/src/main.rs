mod vt;

use std::fs;
use std::time::Instant;

use bramble_gui::sys::{close, read, syscall, write};
use bramble_gui::ui::{self, Fonts};
use bramble_gui::window::{self, ALT, CMD, CTRL, Event, Key, Menu, MenuItem, SHIFT, Wake, Window};
use bramble_gui::{Face, Screen, rgb};
use vt::{FONTS, Layout, Rect, SCHEMES, Term};

const TERM_SHELL: u64 = 1036;
#[cfg(target_arch = "aarch64")]
const SYS_FCNTL: u64 = 25;
#[cfg(target_arch = "x86_64")]
const SYS_FCNTL: u64 = 72;
#[cfg(target_arch = "aarch64")]
const SYS_IOCTL: u64 = 29;
#[cfg(target_arch = "x86_64")]
const SYS_IOCTL: u64 = 16;
const F_SETFL: u64 = 4;
const O_NONBLOCK: u64 = 0o4000;
const TIOCSWINSZ: u64 = 0x5414;
const EAGAIN: i64 = -11;
const SIZE_MIN: f32 = 9.0;
const SIZE_MAX: f32 = 24.0;
const OPACITY_MIN: f32 = 0.3;
const TABS_MAX: usize = 9;
const SHELLS_MAX: usize = 16;
const READ_MAX: usize = 1 << 20;
const FONT_DIR: &str = "/System/Library/Fonts/";
const PREFS: &str = "Library/Preferences/Terminal.conf";
const APPEARANCE_MS: u128 = 2000;

#[derive(Clone, Copy)]
struct Chrome {
    bar: u32,
    tab_on: u32,
    sep: u32,
    edge: u32,
    text: u32,
    dim: u32,
    window: u32,
    card: u32,
    line: u32,
    track: u32,
    accent: u32,
}

const LIGHT: Chrome = Chrome {
    bar: rgb(222, 222, 224),
    tab_on: rgb(246, 246, 246),
    sep: rgb(196, 196, 200),
    edge: rgb(196, 196, 200),
    text: rgb(29, 29, 31),
    dim: rgb(110, 110, 115),
    window: rgb(246, 246, 247),
    card: rgb(255, 255, 255),
    line: rgb(214, 214, 218),
    track: rgb(206, 206, 210),
    accent: rgb(10, 122, 255),
};

const DARK: Chrome = Chrome {
    bar: rgb(30, 30, 32),
    tab_on: rgb(56, 56, 60),
    sep: rgb(72, 72, 76),
    edge: rgb(12, 12, 14),
    text: rgb(236, 236, 238),
    dim: rgb(152, 152, 158),
    window: rgb(36, 36, 38),
    card: rgb(58, 58, 62),
    line: rgb(72, 72, 76),
    track: rgb(78, 78, 84),
    accent: rgb(10, 132, 255),
};

fn chrome() -> Chrome {
    Chrome { accent: ui::accent(), ..if ui::dark() { DARK } else { LIGHT } }
}

fn shown(scheme: usize) -> usize {
    if scheme == 0 && ui::dark() { 1 } else { scheme }
}

#[derive(Clone, Copy, PartialEq)]
struct Prefs {
    scheme: usize,
    font: usize,
    size: f32,
    opacity: f32,
}

fn home() -> String {
    std::env::var("HOME").unwrap_or_else(|_| String::from("/"))
}

fn user() -> String {
    std::env::var("USER").unwrap_or_else(|_| String::from("user"))
}

fn shell_name() -> String {
    let me = user();
    let listed = fs::read_to_string("/etc/passwd").ok().and_then(|text| {
        text.lines().find_map(|l| {
            let f: Vec<&str> = l.split(':').collect();
            (f.len() == 7 && f[0] == me).then(|| String::from(f[6].rsplit('/').next().unwrap_or("sh")))
        })
    });
    match listed {
        Some(name) if fs::metadata("/usr/bin/zsh").is_ok() => name,
        _ => String::from("sh"),
    }
}

impl Prefs {
    fn path() -> String {
        format!("{}/{PREFS}", home().trim_end_matches('/'))
    }

    fn load() -> Prefs {
        let mut p = Prefs { scheme: 0, font: 0, size: 12.0, opacity: 1.0 };
        let Ok(text) = fs::read_to_string(Self::path()) else { return p };
        for line in text.lines() {
            let Some((k, v)) = line.split_once('=') else { continue };
            let v = v.trim();
            match k.trim() {
                "scheme" => p.scheme = v.parse::<usize>().unwrap_or(0).min(SCHEMES.len() - 1),
                "font" => p.font = v.parse::<usize>().unwrap_or(0).min(FONTS.len() - 1),
                "size" => p.size = v.parse::<f32>().unwrap_or(12.0).clamp(SIZE_MIN, SIZE_MAX),
                "opacity" => p.opacity = v.parse::<f32>().unwrap_or(1.0).clamp(OPACITY_MIN, 1.0),
                _ => {}
            }
        }
        p
    }

    fn save(&self) {
        let path = Self::path();
        if let Some((dir, _)) = path.rsplit_once('/') {
            let _ = fs::create_dir_all(dir);
        }
        let _ = fs::write(&path, format!("scheme={}\nfont={}\nsize={}\nopacity={:.2}\n", self.scheme, self.font, self.size, self.opacity));
    }

    fn alpha(&self) -> u8 {
        (self.opacity * 255.0 + 0.5) as u8
    }

    fn describe(&self) -> String {
        format!("{}, {}, {} pt, {}% opaque", SCHEMES[self.scheme].name, FONTS[self.font].0, self.size as i32, (self.opacity * 100.0 + 0.5) as i32)
    }
}

fn load_face(name: &str) -> Option<Face> {
    let data = fs::read(format!("{FONT_DIR}{name}")).ok()?;
    Face::new(Box::leak(data.into_boxed_slice()))
}

struct Faces {
    sets: Vec<Option<[Face; 2]>>,
}

impl Faces {
    fn ensure(&mut self, i: usize) -> usize {
        if self.sets[i].is_none() {
            let (_, regular, bold) = FONTS[i];
            if let Some(r) = load_face(regular)
                && let Some(b) = load_face(bold).or_else(|| load_face(regular))
            {
                self.sets[i] = Some([r, b]);
            }
        }
        if self.sets[i].is_some() { i } else { 0 }
    }

    fn set(&mut self, i: usize) -> &mut [Face; 2] {
        let k = self.ensure(i);
        self.sets[k].as_mut().expect("terminal font")
    }
}

struct Tab {
    id: u32,
    term: Term,
    fd: i32,
}

impl Drop for Tab {
    fn drop(&mut self) {
        close(self.fd);
    }
}

struct TermWin {
    win: Window,
    tabs: Vec<Tab>,
    active: usize,
    zoom: f32,
    lay: Layout,
    anchor: Option<(usize, usize)>,
    full: bool,
    focused: bool,
    title: String,
    grid: (i32, i32, i32, i32),
    /// The folder and the command of the first tab, until the desktop has said
    /// how big the window is.
    start: Option<(Option<String>, Option<String>)>,
}

impl TermWin {
    fn tab_h(&self) -> i32 {
        if self.tabs.len() > 1 { (28.0 * self.win.scale) as i32 } else { 0 }
    }

    fn term(&mut self) -> &mut Term {
        &mut self.tabs[self.active].term
    }

    fn write(&self, bytes: &[u8]) {
        if let Some(t) = self.tabs.get(self.active) {
            write(t.fd, bytes);
        }
    }
}

#[derive(Clone, Copy)]
enum Hit {
    Scheme(usize),
    Font(usize),
    Smaller,
    Larger,
    Slider(Rect),
}

struct SettingsWin {
    win: Window,
    hits: Vec<(Rect, Hit)>,
    logged: bool,
    sliding: Option<Rect>,
    dirty: bool,
}

struct App {
    wins: Vec<TermWin>,
    settings: Option<SettingsWin>,
    prefs: Prefs,
    faces: Faces,
    ui: Fonts,
    next_tab: u32,
    shell: String,
    checked: Instant,
    buf: Vec<u8>,
}

fn set_size(fd: i32, cols: usize, rows: usize) {
    let mut ws = [0u8; 8];
    ws[..2].copy_from_slice(&(rows as u16).to_le_bytes());
    ws[2..4].copy_from_slice(&(cols as u16).to_le_bytes());
    syscall(SYS_IOCTL, fd as u64, TIOCSWINSZ, ws.as_ptr() as u64, 0);
}

fn key_bytes(key: Key, mods: u32, app_cursor: bool) -> Vec<u8> {
    let arrow = |c: u8| if app_cursor { vec![0x1B, b'O', c] } else { vec![0x1B, b'[', c] };
    match key {
        Key::Char(c) if mods & CTRL != 0 => match c.to_ascii_lowercase() {
            l @ 'a'..='z' => vec![l as u8 - b'a' + 1],
            '@' | ' ' | '2' => vec![0],
            '[' | '3' => vec![0x1B],
            '\\' | '4' => vec![0x1C],
            ']' | '5' => vec![0x1D],
            '^' | '6' => vec![0x1E],
            '_' | '-' | '7' => vec![0x1F],
            '?' | '8' => vec![0x7F],
            _ => Vec::new(),
        },
        Key::Char(c) => {
            let mut out = Vec::new();
            if mods & ALT != 0 {
                out.push(0x1B);
            }
            let mut buf = [0u8; 4];
            out.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
            out
        }
        Key::Enter => vec![b'\r'],
        Key::Back if mods & ALT != 0 => vec![0x1B, 0x7F],
        Key::Back => vec![0x7F],
        Key::Tab if mods & SHIFT != 0 => b"\x1b[Z".to_vec(),
        Key::Tab => vec![b'\t'],
        Key::Esc => vec![0x1B],
        Key::Up => arrow(b'A'),
        Key::Down => arrow(b'B'),
        Key::Right if mods & ALT != 0 => b"\x1bf".to_vec(),
        Key::Left if mods & ALT != 0 => b"\x1bb".to_vec(),
        Key::Right if mods & CTRL != 0 => b"\x1b[1;5C".to_vec(),
        Key::Left if mods & CTRL != 0 => b"\x1b[1;5D".to_vec(),
        Key::Right => arrow(b'C'),
        Key::Left => arrow(b'D'),
        Key::Home => arrow(b'H'),
        Key::End => arrow(b'F'),
        Key::PageUp => b"\x1b[5~".to_vec(),
        Key::PageDown => b"\x1b[6~".to_vec(),
        Key::Delete => b"\x1b[3~".to_vec(),
        Key::F(n @ 1..=4) => vec![0x1B, b'O', b'P' + n - 1],
        Key::F(n) => {
            // xterm's numbers: 15, 17 to 21, 23 and 24.
            let code = match n {
                5 => 15,
                6..=10 => n + 11,
                _ => n + 12,
            };
            format!("\x1b[{code}~").into_bytes()
        }
    }
}

fn quote(path: &str) -> String {
    if path.chars().all(|c| c.is_ascii_alphanumeric() || "/._-+,@%".contains(c)) {
        return String::from(path);
    }
    format!("'{}'", path.replace('\'', "'\\''"))
}

fn fit(face: &Face, size: f32, text: &str, width: i32) -> String {
    if face.measure(size, text) <= width {
        return String::from(text);
    }
    let mut s: String = text.chars().collect();
    while !s.is_empty() && face.measure(size, &format!("{s}…")) > width {
        s.pop();
    }
    format!("{s}…")
}

fn menus() -> Vec<Menu> {
    vec![
        Menu::new("Terminal", vec![MenuItem::key("Settings…", ',')]),
        Menu::new("Shell", vec![MenuItem::key("New Window", 'n'), MenuItem::key("New Tab", 't'), MenuItem::separator(), MenuItem::key("Close Tab", 'w'), MenuItem::key("Close Window", 'W')]),
        Menu::new("Edit", vec![MenuItem::key("Copy", 'c'), MenuItem::key("Paste", 'v'), MenuItem::key("Select All", 'a'), MenuItem::separator(), MenuItem::key("Clear Scrollback", 'k')]),
        Menu::new("View", vec![MenuItem::key("Bigger", '+'), MenuItem::key("Smaller", '-'), MenuItem::key("Default Size", '0')]),
        Menu::new("Window", vec![MenuItem::key("Show Previous Tab", '{'), MenuItem::key("Show Next Tab", '}')]),
    ]
}

impl App {
    fn shells(&self) -> usize {
        self.wins.iter().map(|w| w.tabs.len()).sum()
    }

    /// The layout of window `k` at its present size, and the columns and rows
    /// in it. None before the desktop has given the window a size.
    fn measure(&mut self, k: usize) -> Option<(Layout, usize, usize)> {
        let fi = self.faces.ensure(self.prefs.font);
        let (scheme, alpha, size) = (shown(self.prefs.scheme), self.prefs.alpha(), self.prefs.size);
        let regular = &self.faces.sets[fi].as_ref().expect("terminal font")[0];
        let w = &self.wins[k];
        if w.win.screen.w <= 1 {
            return None;
        }
        let scale = w.win.scale;
        let mut lay = Layout::new((size + w.zoom).clamp(6.0, 48.0) * scale, regular, scheme, alpha);
        let pad = (6.0 * scale) as i32;
        let top = w.tab_h();
        let (sw, sh) = (w.win.screen.w, w.win.screen.h);
        lay.area = Rect::new(pad, top + pad, (sw - 2 * pad).max(1), (sh - top - 2 * pad).max(1));
        let cols = (lay.area.w / lay.cell_w).max(2) as usize;
        let rows = (lay.area.h / lay.cell_h).max(2) as usize;
        Some((lay, cols, rows))
    }

    fn layout(&mut self, k: usize) {
        if self.wins[k].tabs.is_empty() {
            return;
        }
        let Some((lay, cols, rows)) = self.measure(k) else { return };
        let w = &mut self.wins[k];
        for t in &mut w.tabs {
            if t.term.cols != cols || t.term.rows != rows {
                t.term.resize(cols, rows);
            }
            set_size(t.fd, cols, rows);
        }
        let grid = (lay.area.x, lay.area.y, lay.cell_w, lay.cell_h);
        if grid != w.grid {
            w.grid = grid;
            println!("terminal: window {} grid {} {} {} {} {}x{} in {}x{}", w.win.id, grid.0, grid.1, grid.2, grid.3, cols, rows, w.win.screen.w, w.win.screen.h);
        }
        w.lay = lay;
        w.full = true;
    }

    fn new_window(&mut self, dir: Option<&str>, run: Option<&str>) {
        if self.shells() >= SHELLS_MAX {
            return;
        }
        let fi = self.faces.ensure(self.prefs.font);
        let regular = &self.faces.sets[fi].as_ref().expect("terminal font")[0];
        let lay = Layout::new(self.prefs.size, regular, shown(self.prefs.scheme), self.prefs.alpha());
        // The width is asked for in points, and a cell is a whole number of
        // pixels: the true width of a letter, not the one rounded for a screen
        // of scale 1, is what makes 80 columns on the others.
        let (w, h) = ((regular.advance(self.prefs.size, 'M').max(1.0) * 80.5) as i32 + 12, lay.cell_h * 24 + lay.cell_h / 2 + 12);
        let Ok(win) = Window::open("Terminal", w, h) else { return };
        win.accept_drops();
        if self.prefs.opacity < 1.0 {
            win.set_translucent(true);
        }
        println!("terminal: window {} opened", win.id);
        self.wins.push(TermWin { win, tabs: Vec::new(), active: 0, zoom: 0.0, lay, anchor: None, full: true, focused: true, title: String::new(), grid: (0, 0, 0, 0), start: Some((dir.map(String::from), run.map(String::from))) });
    }

    /// Start the first shell of window `k`. A shell that is told its width only
    /// after it has begun prints its first line for the wrong one, so it starts
    /// when the desktop has answered with the size.
    fn first_tab(&mut self, k: usize) {
        let Some((dir, run)) = self.wins[k].start.take() else { return };
        if !self.add_tab(k, dir.as_deref(), run.as_deref()) {
            let mut w = self.wins.remove(k);
            w.win.close();
        }
    }

    fn add_tab(&mut self, k: usize, dir: Option<&str>, run: Option<&str>) -> bool {
        if self.wins[k].tabs.len() >= TABS_MAX || self.shells() >= SHELLS_MAX {
            return false;
        }
        let (cols, rows) = self.measure(k).map_or((80, 24), |(_, cols, rows)| (cols, rows));
        let d = dir.unwrap_or("");
        let fd = syscall(TERM_SHELL, cols as u64, rows as u64, d.as_ptr() as u64, d.len() as u64);
        if fd < 0 {
            println!("terminal: could not start a shell (error {})", -fd);
            return false;
        }
        let fd = fd as i32;
        syscall(SYS_FCNTL, fd as u64, F_SETFL, O_NONBLOCK, 0);
        if let Some(cmd) = run {
            write(fd, format!("{cmd}\r").as_bytes());
        }
        let id = self.next_tab;
        self.next_tab += 1;
        let w = &mut self.wins[k];
        let at = if w.tabs.is_empty() { 0 } else { w.active + 1 };
        w.tabs.insert(at, Tab { id, term: Term::new(cols, rows), fd });
        w.active = at;
        w.anchor = None;
        println!("terminal: tab {id} opened");
        if w.tabs.len() > 1 {
            println!("terminal: tab {id} shown");
        }
        self.layout(k);
        true
    }

    fn show_tab(&mut self, k: usize, i: usize) {
        let w = &mut self.wins[k];
        if i >= w.tabs.len() || i == w.active {
            return;
        }
        w.active = i;
        w.anchor = None;
        w.full = true;
        println!("terminal: tab {} shown", w.tabs[i].id);
    }

    fn step_tab(&mut self, k: usize, forward: bool) {
        let n = self.wins[k].tabs.len();
        if n > 1 {
            let a = self.wins[k].active;
            self.show_tab(k, if forward { (a + 1) % n } else { (a + n - 1) % n });
        }
    }

    fn close_tab(&mut self, k: usize, i: usize) {
        let w = &mut self.wins[k];
        let tab = w.tabs.remove(i);
        println!("terminal: tab {} closed", tab.id);
        drop(tab);
        if w.tabs.is_empty() {
            self.close_window(k);
            return;
        }
        let was = w.active;
        if i < w.active || w.active >= w.tabs.len() {
            w.active = w.active.saturating_sub(1).min(w.tabs.len() - 1);
        }
        if i == was {
            println!("terminal: tab {} shown", w.tabs[w.active].id);
        }
        w.anchor = None;
        self.layout(k);
    }

    fn close_window(&mut self, k: usize) {
        let mut w = self.wins.remove(k);
        for t in w.tabs.drain(..) {
            println!("terminal: tab {} closed", t.id);
        }
        println!("terminal: window {} closed", w.win.id);
        w.win.close();
    }

    fn front(&self) -> Option<usize> {
        self.wins.iter().position(|w| w.focused).or(if self.wins.is_empty() { None } else { Some(self.wins.len() - 1) })
    }

    fn open_path(&mut self, path: &str) {
        let is_dir = fs::metadata(path).map(|m| m.is_dir()).unwrap_or(false);
        let (dir, run) = if is_dir { (Some(path), None) } else { (None, Some(quote(path))) };
        match self.front() {
            Some(k) if self.wins[k].tabs.len() < TABS_MAX => {
                self.add_tab(k, dir, run.as_deref());
            }
            _ => self.new_window(dir, run.as_deref()),
        }
    }

    fn pump(&mut self) {
        let mut buf = std::mem::take(&mut self.buf);
        let mut dead = Vec::new();
        for w in &mut self.wins {
            for t in &mut w.tabs {
                let mut total = 0;
                loop {
                    let n = read(t.fd, &mut buf);
                    if n > 0 {
                        t.term.feed(&buf[..n as usize]);
                        total += n as usize;
                        if total >= READ_MAX {
                            break;
                        }
                    } else {
                        if n != EAGAIN {
                            println!("terminal: tab {} shell ended (read returned {n})", t.id);
                            dead.push(t.id);
                        }
                        break;
                    }
                }
                t.term.bell = false;
            }
        }
        self.buf = buf;
        for id in dead {
            let found = self.wins.iter().enumerate().find_map(|(k, w)| w.tabs.iter().position(|t| t.id == id).map(|i| (k, i)));
            if let Some((k, i)) = found {
                self.close_tab(k, i);
            }
        }
    }

    fn draw(&mut self, k: usize) {
        let fi = self.faces.ensure(self.prefs.font);
        let App { wins, faces, ui, shell, .. } = self;
        let faces = faces.sets[fi].as_mut().expect("terminal font");
        let w = &mut wins[k];
        if w.win.screen.w <= 1 || w.tabs.is_empty() {
            return;
        }
        let t = &w.tabs[w.active].term;
        let title = if t.title.is_empty() { format!("{} — {shell} — {}×{}", user(), t.cols, t.rows) } else { t.title.clone() };
        if title != w.title {
            w.win.set_title(&title);
            w.title = title;
        }
        let focused = w.focused;
        if w.full {
            w.full = false;
            let base = w.lay.base();
            let tab_h = w.tab_h();
            let scale = w.win.scale;
            let s = &mut w.win.screen;
            s.clear(0, 0, s.w, s.h, base);
            if tab_h > 0 {
                let titles: Vec<String> = w.tabs.iter().map(|t| if t.term.title.is_empty() { shell.clone() } else { t.term.title.clone() }).collect();
                draw_tabs(s, &mut ui.regular, &titles, w.active, tab_h, scale);
            }
            w.tabs[w.active].term.render(s, &w.lay, faces, focused, true);
            w.win.present();
        } else if w.tabs[w.active].term.needs_render()
            && let Some(r) = w.tabs[w.active].term.render(&mut w.win.screen, &w.lay, faces, focused, false)
        {
            w.win.present_rect(r.x, r.y, r.w, r.h);
        }
    }

    fn event(&mut self, wid: u32, e: Event) {
        if self.settings.as_ref().is_some_and(|s| s.win.id == wid) {
            self.settings_event(e);
            return;
        }
        let Some(k) = self.wins.iter().position(|w| w.win.id == wid) else { return };
        self.wins[k].win.apply(&e);
        if self.wins[k].tabs.is_empty() && !matches!(e, Event::Resize { .. } | Event::Close | Event::Focus(_) | Event::Open) {
            return; // there is no shell to type into yet
        }
        match e.shortcut() {
            Event::Resize { .. } if self.wins[k].start.is_some() => self.first_tab(k),
            Event::Resize { .. } => self.layout(k),
            Event::Close => self.close_window(k),
            Event::Focus(on) => {
                self.appearance();
                for (j, w) in self.wins.iter_mut().enumerate() {
                    if j == k {
                        w.focused = on;
                    } else if on {
                        w.focused = false;
                    }
                }
                self.wins[k].full = true;
            }
            Event::Key { key, mods } => self.key(k, key, mods),
            Event::Down { x, y, clicks, .. } => self.down(k, x, y, clicks),
            Event::Move { x, y, held: true } => {
                let w = &mut self.wins[k];
                if let Some(a) = w.anchor {
                    let t = &mut w.tabs[w.active].term;
                    let b = t.cell_at(&w.lay, x, y);
                    t.select(a, b);
                }
            }
            Event::Up { .. } => self.wins[k].anchor = None,
            Event::Wheel { dy, .. } => self.wins[k].term().scroll_view(dy * 3),
            Event::Open => {
                while let Some(p) = window::opened() {
                    self.open_path(&p);
                }
            }
            Event::Drop { count, .. } => {
                let mut paths = Vec::new();
                for _ in 0..count {
                    if let Some(p) = window::opened() {
                        paths.push(quote(&p));
                    }
                }
                if !paths.is_empty() {
                    self.wins[k].write(format!("{} ", paths.join(" ")).as_bytes());
                }
            }
            _ => {}
        }
    }

    fn down(&mut self, k: usize, x: i32, y: i32, clicks: u8) {
        let w = &mut self.wins[k];
        let tab_h = w.tab_h();
        if y < tab_h {
            let n = w.tabs.len() as i32;
            let tw = (w.win.screen.w / n).max(1);
            let i = (x / tw).clamp(0, n - 1) as usize;
            if x - i as i32 * tw < (24.0 * w.win.scale) as i32 {
                self.close_tab(k, i);
            } else {
                self.show_tab(k, i);
            }
            return;
        }
        let t = &mut w.tabs[w.active].term;
        let at = t.cell_at(&w.lay, x, y);
        match clicks {
            2 => {
                let (a, b) = t.word_at(at);
                t.select(a, b);
                w.anchor = None;
            }
            3 => {
                let (a, b) = t.line_at(at.0);
                t.select(a, b);
                w.anchor = None;
            }
            _ => {
                t.select(at, at);
                w.anchor = Some(at);
            }
        }
    }

    fn key(&mut self, k: usize, key: Key, mods: u32) {
        if mods & CMD != 0 {
            // Cmd-Left / Cmd-Right / Cmd-Backspace move the text cursor to the
            // line ends and clear the line: the terminal hands the shell's
            // own line-editing bytes (Ctrl-A / Ctrl-E / Ctrl-U + Ctrl-K), so
            // it works with any line editor the user has.
            let seq = match key {
                Key::Left => Some(&[0x01][..]),
                Key::Right => Some(&[0x05][..]),
                Key::Back => Some(&[0x15, 0x0B][..]),
                _ => None,
            };
            if let Some(bytes) = seq {
                let w = &mut self.wins[k];
                w.term().scroll_to_bottom();
                w.write(bytes);
                return;
            }
            if let Key::Char(c) = key {
                self.command(k, c);
            }
            return;
        }
        if key == Key::Tab && mods & CTRL != 0 {
            self.step_tab(k, mods & SHIFT == 0);
            return;
        }
        let w = &mut self.wins[k];
        let bytes = key_bytes(key, mods, w.tabs[w.active].term.app_cursor());
        if !bytes.is_empty() {
            w.term().scroll_to_bottom();
            w.write(&bytes);
        }
    }

    fn command(&mut self, k: usize, c: char) {
        match c {
            'n' => self.new_window(None, None),
            't' => {
                if !self.add_tab(k, None, None) {
                    println!("terminal: no more tabs in this window");
                }
            }
            'w' => {
                let a = self.wins[k].active;
                self.close_tab(k, a);
            }
            'W' => self.close_window(k),
            'c' | 'C' => {
                let text = self.wins[k].term().selected_text();
                if !text.is_empty() {
                    window::set_clipboard(&text);
                }
            }
            'v' | 'V' => {
                let text = window::clipboard().replace("\r\n", "\r").replace('\n', "\r");
                if !text.is_empty() {
                    let w = &mut self.wins[k];
                    w.term().scroll_to_bottom();
                    w.write(text.as_bytes());
                }
            }
            'a' => self.wins[k].term().select_all(),
            'k' => {
                self.wins[k].term().clear_scrollback();
                self.wins[k].full = true;
            }
            '=' | '+' | '-' | '0' => {
                let w = &mut self.wins[k];
                w.zoom = match c {
                    '0' => 0.0,
                    '-' => (w.zoom - 1.0).max(SIZE_MIN - 3.0 - self.prefs.size),
                    _ => (w.zoom + 1.0).min(SIZE_MAX + 12.0 - self.prefs.size),
                };
                self.layout(k);
            }
            '}' | ']' => self.step_tab(k, true),
            '{' | '[' => self.step_tab(k, false),
            '1'..='9' => {
                let i = c as usize - '1' as usize;
                self.show_tab(k, i);
            }
            ',' => self.open_settings(),
            _ => {}
        }
    }

    fn open_settings(&mut self) {
        if let Some(st) = &mut self.settings {
            st.dirty = true;
            return;
        }
        let Ok(win) = Window::open("Terminal Settings", 560, 470) else { return };
        println!("terminal: settings opened in window {}", win.id);
        self.settings = Some(SettingsWin { win, hits: Vec::new(), logged: false, sliding: None, dirty: true });
    }

    fn settings_event(&mut self, e: Event) {
        let Some(st) = &mut self.settings else { return };
        st.win.apply(&e);
        match e.shortcut() {
            Event::Resize { .. } => st.dirty = true,
            Event::Focus(_) => {
                st.dirty = true;
                self.appearance();
            }
            Event::Close => {
                st.win.close();
                self.settings = None;
            }
            Event::Key { key: Key::Char('w'), mods } if mods & CMD != 0 => {
                st.win.close();
                self.settings = None;
            }
            Event::Down { x, y, .. } => {
                let Some(hit) = st.hits.iter().find(|(r, _)| r.contains(x, y)).map(|(_, h)| *h) else {
                    return;
                };
                let mut p = self.prefs;
                match hit {
                    Hit::Scheme(i) => p.scheme = i,
                    Hit::Font(i) => p.font = i,
                    Hit::Smaller => p.size = (p.size - 1.0).max(SIZE_MIN),
                    Hit::Larger => p.size = (p.size + 1.0).min(SIZE_MAX),
                    Hit::Slider(r) => {
                        st.sliding = Some(r);
                        p.opacity = slider_value(r, x);
                    }
                }
                self.restyle(p);
            }
            Event::Move { x, held: true, .. } => {
                if let Some(r) = st.sliding {
                    let mut p = self.prefs;
                    p.opacity = slider_value(r, x);
                    self.restyle(p);
                }
            }
            Event::Up { .. } => st.sliding = None,
            _ => {}
        }
    }

    fn appearance(&mut self) {
        self.checked = Instant::now();
        if !ui::sync_appearance() {
            return;
        }
        println!("terminal: appearance {}", if ui::dark() { "dark" } else { "light" });
        for k in 0..self.wins.len() {
            self.layout(k);
            self.wins[k].full = true;
        }
        if let Some(st) = &mut self.settings {
            st.dirty = true;
        }
    }

    fn restyle(&mut self, p: Prefs) {
        if p == self.prefs {
            return;
        }
        let was_clear = self.prefs.opacity < 1.0;
        self.prefs = p;
        p.save();
        println!("terminal: style {}", p.describe());
        for k in 0..self.wins.len() {
            if was_clear != (p.opacity < 1.0) {
                self.wins[k].win.set_translucent(p.opacity < 1.0);
            }
            self.layout(k);
        }
        if let Some(st) = &mut self.settings {
            st.dirty = true;
        }
    }

    fn draw_settings(&mut self) {
        let App { settings, prefs, faces, ui, .. } = self;
        let Some(st) = settings else { return };
        if !st.dirty || st.win.screen.w <= 1 {
            return;
        }
        st.dirty = false;
        let c = chrome();
        let sc = st.win.scale;
        let p = |v: f32| (v * sc + 0.5) as i32;
        let s = &mut st.win.screen;
        s.clear(0, 0, s.w, s.h, c.window);
        st.hits.clear();
        let (font, small) = (13.0 * sc, 11.0 * sc);
        s.text(&mut ui.bold, p(20.0), p(26.0), font, "Profile", c.text);
        let (tw, th, gap, per) = (p(116.0), p(70.0), p(14.0), 4usize);
        let mono = &mut faces.set(0)[0];
        for i in 0..SCHEMES.len() {
            let scm = &SCHEMES[shown(i)];
            let name = SCHEMES[i].name;
            let (col, row) = ((i % per) as i32, (i / per) as i32);
            let r = Rect::new(p(20.0) + col * (tw + gap), p(40.0) + row * (th + p(30.0)), tw, th);
            ui::rounded(s, ui::Rect::new(r.x - 1, r.y - 1, r.w + 2, r.h + 2), 7.0 * sc, if prefs.scheme == i { c.accent } else { c.line });
            if prefs.scheme == i {
                ui::rounded(s, ui::Rect::new(r.x - 3, r.y - 3, r.w + 6, r.h + 6), 9.0 * sc, c.accent);
                ui::rounded(s, ui::Rect::new(r.x - 1, r.y - 1, r.w + 2, r.h + 2), 7.0 * sc, c.window);
            }
            ui::rounded(s, ui::Rect::new(r.x, r.y, r.w, r.h), 6.0 * sc, scm.bg);
            let (x0, line) = (r.x + p(8.0), p(15.0));
            s.text(mono, x0, r.y + p(18.0), small, "$ ls", scm.fg);
            let x = s.text(mono, x0, r.y + p(18.0) + line, small, "docs ", scm.palette[4]);
            s.text(mono, x, r.y + p(18.0) + line, small, "a.txt", scm.fg);
            let x = s.text(mono, x0, r.y + p(18.0) + 2 * line, small, "ok ", scm.palette[2]);
            s.clear(x, r.y + p(10.0) + 2 * line, p(6.0), p(10.0), scm.cursor);
            let lw = ui.regular.measure(small, name);
            s.text(&mut ui.regular, r.x + (r.w - lw) / 2, r.y + r.h + p(17.0), small, name, c.text);
            st.hits.push((Rect::new(r.x, r.y, r.w, r.h + p(22.0)), Hit::Scheme(i)));
        }
        let fy = p(40.0) + 2 * (th + p(30.0)) + p(14.0);
        s.text(&mut ui.bold, p(20.0), fy, font, "Font", c.text);
        let cw = (s.w - p(40.0) - gap) / 2;
        for (i, (name, _, _)) in FONTS.iter().enumerate() {
            let (col, row) = ((i % 2) as i32, (i / 2) as i32);
            let r = Rect::new(p(20.0) + col * (cw + gap), fy + p(12.0) + row * p(42.0), cw, p(34.0));
            ui::rounded(s, ui::Rect::new(r.x - 1, r.y - 1, r.w + 2, r.h + 2), 7.0 * sc, if prefs.font == i { c.accent } else { c.line });
            ui::rounded(s, ui::Rect::new(r.x, r.y, r.w, r.h), 6.0 * sc, c.card);
            let f = &mut faces.set(i)[0];
            let (asc, desc) = f.metrics(font);
            s.text(f, r.x + p(12.0), r.y + (r.h + asc - desc) / 2, font, name, c.text);
            if prefs.font == i {
                let (cx, cy, k) = ((r.x + r.w - p(16.0)) as f32, (r.y + r.h / 2) as f32, 5.0 * sc);
                ui::line(s, cx - k, cy, cx - k * 0.3, cy + k * 0.7, 2.0 * sc, c.accent);
                ui::line(s, cx - k * 0.3, cy + k * 0.7, cx + k, cy - k * 0.8, 2.0 * sc, c.accent);
            }
            st.hits.push((r, Hit::Font(i)));
        }
        let sy = fy + p(12.0) + 2 * p(42.0) + p(26.0);
        s.text(&mut ui.regular, p(20.0), sy, font, "Size", c.text);
        let (bw, bh) = (p(28.0), p(24.0));
        let minus = Rect::new(p(120.0), sy - p(17.0), bw, bh);
        let plus = Rect::new(p(220.0), sy - p(17.0), bw, bh);
        for (r, label) in [(minus, "−"), (plus, "+")] {
            ui::rounded(s, ui::Rect::new(r.x - 1, r.y - 1, r.w + 2, r.h + 2), 6.0 * sc, c.line);
            ui::rounded(s, ui::Rect::new(r.x, r.y, r.w, r.h), 5.0 * sc, c.card);
            let lw = ui.regular.measure(font, label);
            s.text(&mut ui.regular, r.x + (r.w - lw) / 2, sy, font, label, c.text);
        }
        let value = format!("{} pt", prefs.size as i32);
        let vw = ui.regular.measure(font, &value);
        s.text(&mut ui.regular, p(184.0) - vw / 2, sy, font, &value, c.text);
        st.hits.push((minus, Hit::Smaller));
        st.hits.push((plus, Hit::Larger));
        let oy = sy + p(44.0);
        s.text(&mut ui.regular, p(20.0), oy, font, "Opacity", c.text);
        let track = Rect::new(p(120.0), oy - p(7.0), s.w - p(200.0), p(4.0));
        let v = (prefs.opacity - OPACITY_MIN) / (1.0 - OPACITY_MIN);
        ui::rounded(s, ui::Rect::new(track.x, track.y, track.w, track.h), 2.0 * sc, c.track);
        ui::rounded(s, ui::Rect::new(track.x, track.y, (track.w as f32 * v) as i32, track.h), 2.0 * sc, c.accent);
        let kx = track.x as f32 + track.w as f32 * v;
        ui::circle(s, kx, (track.y + track.h / 2) as f32, 9.0 * sc, c.line);
        ui::circle(s, kx, (track.y + track.h / 2) as f32, 8.0 * sc, c.card);
        let pct = format!("{}%", (prefs.opacity * 100.0 + 0.5) as i32);
        s.text(&mut ui.regular, track.x + track.w + p(16.0), oy, font, &pct, c.text);
        st.hits.push((Rect::new(track.x - p(10.0), track.y - p(12.0), track.w + p(20.0), track.h + p(24.0)), Hit::Slider(track)));
        s.text(&mut ui.regular, p(20.0), oy + p(34.0), small, "Text stays solid when the background is see-through. ⌘+ and ⌘- change one window.", c.dim);
        st.win.present();
        if !st.logged {
            st.logged = true;
            let tiles: Vec<Rect> = st.hits.iter().filter_map(|(r, h)| matches!(h, Hit::Scheme(_)).then_some(*r)).collect();
            let fonts: Vec<Rect> = st.hits.iter().filter_map(|(r, h)| matches!(h, Hit::Font(_)).then_some(*r)).collect();
            if let (Some(a), Some(b), Some(c), Some(f)) = (tiles.first(), tiles.get(1), tiles.get(per), fonts.get(1)) {
                println!(
                    "terminal: settings tiles {} {} {} {} font {} {} opacity {} {} {}",
                    a.x + a.w / 2,
                    a.y + a.h / 3,
                    b.x - a.x,
                    c.y - a.y,
                    f.x + f.w / 2,
                    f.y + f.h / 2,
                    track.x,
                    track.x + track.w,
                    track.y + track.h / 2
                );
            }
        }
    }
}

fn slider_value(r: Rect, x: i32) -> f32 {
    let v = ((x - r.x) as f32 / r.w.max(1) as f32).clamp(0.0, 1.0);
    ((OPACITY_MIN + v * (1.0 - OPACITY_MIN)) * 100.0).round() / 100.0
}

fn draw_tabs(s: &mut Screen, face: &mut Face, titles: &[String], active: usize, h: i32, scale: f32) {
    let c = chrome();
    s.clear(0, 0, s.w, h, c.bar);
    let n = titles.len() as i32;
    let tw = (s.w / n).max(1);
    let size = 12.0 * scale;
    let (asc, desc) = face.metrics(size);
    let base = (h + asc - desc) / 2;
    for (i, title) in titles.iter().enumerate() {
        let x = i as i32 * tw;
        let w = if i as i32 == n - 1 { s.w - x } else { tw };
        if i == active {
            s.clear(x, 0, w, h, c.tab_on);
        }
        if i > 0 {
            s.clear(x, (4.0 * scale) as i32, 1, h - (8.0 * scale) as i32, c.sep);
        }
        let label = fit(face, size, title, w - (56.0 * scale) as i32);
        let lw = face.measure(size, &label);
        s.text(face, x + (w - lw) / 2, base, size, &label, if i == active { c.text } else { c.dim });
        s.text(face, x + (8.0 * scale) as i32, base, size, "×", c.dim);
    }
    s.clear(0, h - 1, s.w, 1, c.edge);
}

fn main() {
    let Some(ui) = Fonts::system() else {
        println!("terminal: the system fonts are missing");
        return;
    };
    ui::sync_appearance();
    let mut app = App { wins: Vec::new(), settings: None, prefs: Prefs::load(), faces: Faces { sets: (0..FONTS.len()).map(|_| None).collect() }, ui, next_tab: 1, shell: shell_name(), checked: Instant::now(), buf: vec![0u8; 64 << 10] };
    if app.faces.ensure(0) != 0 || app.faces.sets[0].is_none() {
        println!("terminal: the terminal fonts are missing");
        return;
    }
    window::set_app_menus(&menus());
    match std::env::args().nth(1) {
        Some(p) => app.open_path(&p),
        None => app.new_window(None, None),
    }
    while !app.wins.is_empty() {
        let mut since = app.checked.elapsed().as_millis();
        if since >= APPEARANCE_MS {
            app.appearance();
            since = 0;
        }
        for k in 0..app.wins.len() {
            app.draw(k);
        }
        app.draw_settings();
        let fds: Vec<i32> = app.wins.iter().flat_map(|w| w.tabs.iter().map(|t| t.fd)).collect();
        let due = (APPEARANCE_MS - since) as i64;
        if let Wake::Event(wid, e) = window::wait(due.max(1), &fds) {
            app.event(wid, e);
            while let Wake::Event(wid, e) = window::wait(0, &[]) {
                app.event(wid, e);
                if app.wins.is_empty() {
                    break;
                }
            }
        }
        app.pump();
    }
    if let Some(mut st) = app.settings.take() {
        st.win.close();
    }
}
