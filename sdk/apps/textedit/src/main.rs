mod editor;
mod field;
mod fonts;
mod layout;
mod model;
mod rtf;
mod ui;
mod view;

use std::path::{Path, PathBuf};

use bramble_draw::metrics::M;
use bramble_draw::{Rect, font, theme};
use bramble_gui::sys::{monotonic_us, syscall};
use bramble_gui::window::{self, ALT, CMD, CTRL, Event, Key, SHIFT, Wake, Window};

use editor::{Find, Tab, Unit};
use field::{Field, Out};
use fonts::FontSet;
use model::{Align, CharStyle, Doc, Frag, Kind, LINE_BREAK, LIST_INDENT, List, NAMED, PAGE_BREAK, ParaStyle, Sel, word_at};
use rtf::{FAMILIES, Names, family_of};

const N_NEW: u32 = 'n' as u32;
const N_TAB: u32 = 't' as u32;
const N_OPEN: u32 = 'o' as u32;
const N_CLOSE: u32 = 'w' as u32;
const N_SAVE: u32 = 's' as u32;
const N_SAVE_AS: u32 = 'S' as u32;
const N_REVERT: u32 = 1001;
const N_UNDO: u32 = 'z' as u32;
const N_REDO: u32 = 'Z' as u32;
const N_CUT: u32 = 'x' as u32;
const N_COPY: u32 = 'c' as u32;
const N_PASTE: u32 = 'v' as u32;
const N_PASTE_PLAIN: u32 = 1010;
const N_DELETE: u32 = 1011;
const N_ALL: u32 = 'a' as u32;
const N_LINE_BREAK: u32 = 1012;
const N_PAGE_BREAK: u32 = 1013;
const N_FIND: u32 = 'f' as u32;
const N_REPLACE: u32 = 1020;
const N_NEXT: u32 = 'g' as u32;
const N_PREV: u32 = 'G' as u32;
const N_USE_SEL: u32 = 'e' as u32;
const N_BOLD: u32 = 'b' as u32;
const N_ITALIC: u32 = 'i' as u32;
const N_UNDERLINE: u32 = 'u' as u32;
const N_STRIKE: u32 = 1030;
const N_JUSTIFY: u32 = 1031;
const N_COPY_STYLE: u32 = 1032;
const N_PASTE_STYLE: u32 = 1033;
const N_BIGGER: u32 = '+' as u32;
const N_SMALLER: u32 = '-' as u32;
const N_LEFT: u32 = '{' as u32;
const N_CENTER: u32 = '|' as u32;
const N_RIGHT: u32 = '}' as u32;
const N_RULER: u32 = 'r' as u32;
const N_PLAIN: u32 = 'T' as u32;
const N_WRAP: u32 = 'W' as u32;
const N_ACTUAL: u32 = '0' as u32;
const N_ZOOM_IN: u32 = '>' as u32;
const N_ZOOM_OUT: u32 = '<' as u32;
const N_STATUS: u32 = 1042;
const N_TABBAR: u32 = 1043;
const N_PREV_TAB: u32 = 1050;
const N_NEXT_TAB: u32 = 1051;
const N_MOVE_TAB: u32 = 1052;
const N_MERGE: u32 = 1053;
const ZOOMS: [u16; 9] = [50, 75, 100, 125, 150, 200, 250, 300, 400];
const BLINK: u64 = 530;
const MAX_WINDOWS: usize = 8;
const TEXT_EXTS: [&str; 23] = ["txt", "text", "md", "log", "csv", "json", "toml", "yaml", "yml", "ini", "conf", "cfg", "rs", "c", "h", "py", "sh", "js", "css", "html", "xml", "markdown", "tsv"];

pub fn now_ms() -> u64 {
    monotonic_us() / 1000
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PopKind {
    Style,
    Font,
    Face,
    Size,
    Color,
    Back,
    Spacing,
    List,
    FindOpts,
    Folder,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Hit {
    Text,
    Scroller,
    Ruler,
    TabStop(usize),
    Marker(u8),
    Pop(PopKind),
    SizeField,
    Toggle(u8),
    Align(u8),
    FindField,
    FindClear,
    FindPrev,
    FindNext,
    FindDone,
    ReplaceToggle,
    ReplaceField,
    ReplaceOne,
    ReplaceAll,
    Tab(usize),
    TabClose(usize),
    TabNew,
    Blocker,
    SheetName,
    Button(u8),
    File(usize),
    Item(usize),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Focus {
    Text,
    Size,
    Find,
    Replace,
}

#[derive(Clone)]
pub struct Item {
    pub label: String,
    pub family: Option<usize>,
    pub style: Option<CharStyle>,
    pub checked: bool,
    pub enabled: bool,
    pub sep: bool,
    pub color: Option<u32>,
}

impl Item {
    pub fn text(s: &str) -> Item {
        Item { label: String::from(s), family: None, style: None, checked: false, enabled: true, sep: false, color: None }
    }

    pub fn sep() -> Item {
        Item { sep: true, enabled: false, ..Item::text("") }
    }

    pub fn checked(mut self, on: bool) -> Item {
        self.checked = on;
        self
    }
}

pub struct Popup {
    pub kind: PopKind,
    pub items: Vec<Item>,
    pub anchor: Rect,
    pub rect: Rect,
    pub hover: Option<usize>,
    pub grid: bool,
    armed: Option<(i32, i32)>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Then {
    Stay,
    Close,
}

pub enum SheetKind {
    Save { then: Then },
    Open,
    Close,
    Plain,
    Replace { target: PathBuf, then: Then },
    Revert,
    Note(String, String),
}

pub struct Sheet {
    pub kind: SheetKind,
    pub name: Field,
    pub folders: Vec<(String, PathBuf)>,
    pub folder: usize,
    pub files: Vec<(String, bool)>,
    pub top: i32,
    pub pick: Option<usize>,
}

impl Sheet {
    fn new(kind: SheetKind) -> Sheet {
        let h = home();
        let me = h.file_name().map_or(String::from("Home"), |n| n.to_string_lossy().into_owned());
        let folders = vec![(String::from("Documents"), h.join("Documents")), (String::from("Desktop"), h.join("Desktop")), (me, h)];
        Sheet { kind, name: Field::default(), folders, folder: 0, files: Vec::new(), top: 0, pick: None }
    }

    fn note(title: String, msg: String) -> Sheet {
        Sheet::new(SheetKind::Note(title, msg))
    }

    fn dir(&self) -> PathBuf {
        self.folders.get(self.folder).map_or_else(|| home().join("Documents"), |f| f.1.clone())
    }

    fn select_dir(&mut self, dir: &Path) {
        if let Some(k) = self.folders.iter().position(|f| f.1 == dir) {
            self.folder = k;
        } else {
            let name = dir.file_name().map_or(String::from("/"), |n| n.to_string_lossy().into_owned());
            self.folders.push((name, dir.to_path_buf()));
            self.folder = self.folders.len() - 1;
        }
    }

    fn list(&mut self) {
        let dir = self.dir();
        let mut v: Vec<(String, bool)> = std::fs::read_dir(&dir)
            .map(|rd| rd.filter_map(|e| e.ok()).map(|e| (e.file_name().to_string_lossy().into_owned(), e.file_type().map(|t| t.is_dir()).unwrap_or(false))).filter(|(n, _)| !n.starts_with('.')).collect())
            .unwrap_or_default();
        v.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.to_lowercase().cmp(&b.0.to_lowercase())));
        self.files = v;
        self.top = 0;
        self.pick = if self.files.is_empty() { None } else { Some(0) };
    }
}

pub struct Caret {
    pub rect: Rect,
    pub under: Vec<u32>,
    pub on: bool,
}

#[derive(Clone, Copy, PartialEq)]
pub enum Drag {
    None,
    Select { unit: Unit, a: usize, b: usize },
    Marker { kind: u8, x: f32 },
    TabStop { index: usize, x: f32, gone: bool },
    Scroller,
}

pub struct Win {
    pub win: Window,
    pub tabs: Vec<Tab>,
    pub active: usize,
    pub tabbar: bool,
    pub hits: Vec<(Rect, Hit)>,
    pub caret: Option<Caret>,
    pub focus: Focus,
    pub popup: Option<Popup>,
    pub focused: bool,
    pub scrolled: Option<u64>,
    pub drag: Drag,
    pub press: Option<Hit>,
    pub size: Field,
    pub hover: Option<Hit>,
    dirty: bool,
    title: String,
}

impl Win {
    fn new(win: Window, tab: Tab) -> Win {
        Win {
            win,
            tabs: vec![tab],
            active: 0,
            tabbar: false,
            hits: Vec::new(),
            caret: None,
            focus: Focus::Text,
            popup: None,
            focused: true,
            scrolled: None,
            drag: Drag::None,
            press: None,
            size: Field::default(),
            hover: None,
            dirty: true,
            title: String::new(),
        }
    }

    fn tab(&mut self) -> &mut Tab {
        &mut self.tabs[self.active]
    }
}

struct Spec(String);

impl Spec {
    fn menu(&mut self, title: &str) {
        self.0.push_str(title);
        self.0.push('\n');
    }

    fn add(&mut self, label: &str, keys: &str, id: u32, enabled: bool, checked: bool) {
        let flags = match (enabled, checked) {
            (true, false) => "",
            (true, true) => "c",
            (false, false) => "d",
            (false, true) => "dc",
        };
        self.0.push_str(&format!("\t{label}\t{keys}\t{id}\t{flags}\n"));
    }

    fn item(&mut self, label: &str, keys: &str, id: u32, enabled: bool) {
        self.add(label, keys, id, enabled, false);
    }

    fn sep(&mut self) {
        self.0.push_str("\t-\n");
    }
}

fn home() -> PathBuf {
    PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| String::from("/")))
}

fn full(arg: &str) -> PathBuf {
    let p = PathBuf::from(arg);
    if p.is_absolute() { p } else { std::env::current_dir().unwrap_or_else(|_| home()).join(p) }
}

fn stem(p: &Path) -> String {
    let ext = p.extension().and_then(|e| e.to_str()).unwrap_or("").to_lowercase();
    if ext == "rtf" || ext == "txt" {
        p.file_stem().map_or(String::new(), |n| n.to_string_lossy().into_owned())
    } else {
        p.file_name().map_or(String::new(), |n| n.to_string_lossy().into_owned())
    }
}

fn is_rtf_path(p: &Path) -> bool {
    p.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("rtf"))
}

fn with_ext(name: &str, rich: bool) -> String {
    let ext = Path::new(name).extension().and_then(|e| e.to_str()).map(|e| e.to_lowercase());
    if rich {
        if ext.as_deref() == Some("rtf") { String::from(name) } else { format!("{name}.rtf") }
    } else if ext.is_some_and(|e| TEXT_EXTS.contains(&e.as_str())) {
        String::from(name)
    } else {
        format!("{name}.txt")
    }
}

fn load(path: &Path, names: &mut Names) -> Result<(Doc, bool, u16), String> {
    let data = std::fs::read(path).map_err(|e| e.to_string())?;
    if rtf::is_rtf(&data) {
        let r = rtf::read(&data, names);
        let mut d = Doc::new(true);
        d.load(r.frag);
        Ok((d, r.page, r.zoom.clamp(25, 400)))
    } else {
        let s = String::from_utf8_lossy(&data);
        Ok((Doc::from_plain(&clean_paste(&s), false), false, 100))
    }
}

fn contents(tab: &Tab, names: &Names) -> Vec<u8> {
    if tab.doc.rich {
        rtf::write(&tab.doc, names, &rtf::View { page: tab.page, zoom: tab.zoom }).into_bytes()
    } else {
        tab.doc.all_text().replace(LINE_BREAK, "\n").into_bytes()
    }
}

fn clean_paste(s: &str) -> String {
    s.replace("\r\n", "\n").chars().map(|c| if c == '\r' { '\n' } else { c }).filter(|&c| !c.is_control() || matches!(c, '\n' | '\t' | PAGE_BREAK)).collect()
}

fn key_command(c: char, mods: u32) -> Option<u32> {
    let alt = mods & ALT != 0;
    let shift = mods & SHIFT != 0;
    Some(match c {
        'f' | 'F' | '\u{192}' if alt => N_REPLACE,
        'c' | '\u{e7}' if alt => N_COPY_STYLE,
        'v' | '\u{221a}' if alt => N_PASTE_STYLE,
        'V' if alt => N_PASTE_PLAIN,
        '=' | '+' => N_BIGGER,
        '-' | '_' => N_SMALLER,
        '.' if shift => N_ZOOM_IN,
        ',' if shift => N_ZOOM_OUT,
        '[' if shift => N_LEFT,
        ']' if shift => N_RIGHT,
        '\\' if shift => N_CENTER,
        c => c as u32,
    })
}

struct App {
    wins: Vec<Win>,
    fonts: FontSet,
    names: Names,
    status: bool,
    counter: usize,
    clip: Option<(String, Frag)>,
    style_clip: Option<(CharStyle, ParaStyle)>,
    last_find: String,
    blink_at: u64,
    theme_at: u64,
    menus: String,
    front: Option<u32>,
}

impl App {
    fn new(fonts: FontSet) -> App {
        let names = Names::new();
        let mut fonts = fonts;
        fonts.sync(&names);
        App {
            wins: Vec::new(),
            fonts,
            names,
            status: true,
            counter: 0,
            clip: None,
            style_clip: None,
            last_find: String::new(),
            blink_at: 0,
            theme_at: 0,
            menus: String::new(),
            front: None,
        }
    }

    fn read_theme(&mut self) -> bool {
        self.theme_at = now_ms() + 3000;
        let Ok(text) = std::fs::read_to_string("/proc/bramble/desktop") else { return false };
        let mut changed = false;
        for line in text.lines() {
            let Some((k, v)) = line.split_once('=') else { continue };
            match k {
                "dark" => changed |= theme::set_dark(v == "1"),
                "style" => changed |= theme::set_style(theme::Style::of((v.trim() == "1") as u8)),
                "accent" => {
                    let c = u32::from_str_radix(v, 16).unwrap_or(0x0000_7AFF) | 0xFF00_0000;
                    changed |= theme::accent() != c;
                    theme::set_accent(c);
                }
                _ => {}
            }
        }
        if changed {
            for w in &mut self.wins {
                w.dirty = true;
            }
        }
        changed
    }

    fn untitled(&mut self) -> Tab {
        self.counter += 1;
        let title = if self.counter == 1 { String::from("Untitled") } else { format!("Untitled {}", self.counter) };
        let mut t = Tab::new(Doc::new(true), title, None);
        t.ruler = true;
        t
    }

    fn front_index(&self) -> Option<usize> {
        self.front.and_then(|id| self.wins.iter().position(|w| w.win.id == id)).or(if self.wins.is_empty() { None } else { Some(self.wins.len() - 1) })
    }

    fn new_window(&mut self, tab: Option<Tab>) -> Option<usize> {
        let tab = match tab {
            Some(t) => t,
            None => self.untitled(),
        };
        if self.wins.len() >= MAX_WINDOWS {
            let wi = self.front_index()?;
            let w = &mut self.wins[wi];
            w.tabs.push(tab);
            w.active = w.tabs.len() - 1;
            w.focus = Focus::Text;
            w.dirty = true;
            return Some(wi);
        }
        let title = tab.title.clone();
        let win = match Window::open(&title, 720, 540) {
            Ok(w) => w,
            Err(e) => {
                eprintln!("textedit: cannot open a window ({e}); run it from the desktop");
                return None;
            }
        };
        if self.wins.is_empty() {
            win.accept_drops();
        }
        println!("textedit: window {} shows {}", win.id, title);
        self.front = Some(win.id);
        self.wins.push(Win::new(win, tab));
        Some(self.wins.len() - 1)
    }

    fn new_tab(&mut self, wi: usize) {
        let tab = self.untitled();
        let w = &mut self.wins[wi];
        w.tabs.push(tab);
        w.active = w.tabs.len() - 1;
        w.focus = Focus::Text;
        w.popup = None;
        w.dirty = true;
        println!("textedit: new tab {}", w.tabs.len());
    }

    fn note(&mut self, wi: Option<usize>, title: String, msg: String) {
        let wi = match wi.or_else(|| self.front_index()) {
            Some(wi) => wi,
            None => match self.new_window(None) {
                Some(wi) => wi,
                None => return,
            },
        };
        let w = &mut self.wins[wi];
        w.dirty = true;
        w.popup = None;
        let tab = w.tab();
        if tab.sheet.is_none() {
            tab.sheet = Some(Sheet::note(title, msg));
        }
    }

    fn open_path(&mut self, path: PathBuf) {
        for w in self.wins.iter_mut() {
            if let Some(ti) = w.tabs.iter().position(|t| t.path.as_ref() == Some(&path)) {
                w.active = ti;
                w.dirty = true;
                return;
            }
        }
        match load(&path, &mut self.names) {
            Ok((doc, page, zoom)) => {
                self.fonts.sync(&self.names);
                let mut tab = Tab::new(doc, stem(&path), Some(path.clone()));
                tab.page = page;
                tab.zoom = zoom;
                tab.ruler = tab.doc.rich;
                println!("textedit: opened {} ({})", path.display(), if tab.doc.rich { "rich text" } else { "plain text" });
                if let Some(wi) = self.front_index() {
                    let w = &mut self.wins[wi];
                    if w.tabs.len() == 1 && w.tabs[0].untouched() && w.tabs[0].sheet.is_none() {
                        w.tabs[0] = tab;
                        w.focus = Focus::Text;
                        w.dirty = true;
                        return;
                    }
                }
                self.new_window(Some(tab));
            }
            Err(e) => {
                let name = path.file_name().map_or(String::new(), |n| n.to_string_lossy().into_owned());
                self.note(None, format!("The document \u{201c}{name}\u{201d} could not be opened."), e);
            }
        }
    }

    fn geometry(&self, wi: usize) -> (M, view::Geo, view::Place) {
        let w = &self.wins[wi];
        let m = M::scaled(w.win.scale);
        let tab = &w.tabs[w.active];
        let g = view::geo(&m, w.win.screen.w.max(1), w.win.screen.h.max(1), w.tabs.len() > 1 || w.tabbar, tab, self.status);
        let pl = view::place(&m, &g, tab);
        (m, g, pl)
    }

    fn prepare(&mut self, wi: usize) {
        let (_, _, pl) = self.geometry(wi);
        let w = &mut self.wins[wi];
        let ti = w.active;
        w.tabs[ti].ensure(&self.fonts, pl.vg);
    }

    fn hit_at(&self, wi: usize, x: i32, y: i32) -> Option<(Rect, Hit)> {
        self.wins[wi].hits.iter().rev().find(|(r, _)| r.contains(x, y)).copied()
    }

    fn doc_hit(&mut self, wi: usize, x: i32, y: i32) -> (usize, bool) {
        let (_, g, pl) = self.geometry(wi);
        self.prepare(wi);
        let tab = self.wins[wi].tab();
        let dx = x as f32 - pl.origin;
        let dy = (y - g.text.y) as f32 + tab.scroll;
        tab.hit(dx, dy)
    }

    fn event(&mut self, id: u32, e: Event) {
        let Some(wi) = self.wins.iter().position(|w| w.win.id == id) else { return };
        self.wins[wi].win.apply(&e);
        match e {
            Event::Resize { .. } => {
                self.read_theme();
                self.wins[wi].dirty = true;
            }
            Event::Focus(on) => {
                let w = &mut self.wins[wi];
                w.focused = on;
                w.dirty = true;
                if on {
                    self.front = Some(id);
                } else {
                    w.popup = None;
                    w.drag = Drag::None;
                    w.press = None;
                    w.hover = None;
                }
                self.read_theme();
            }
            Event::Close => self.force_close(wi),
            Event::Move { x, y, held } => self.mouse_move(wi, x, y, held),
            Event::Down { x, y, button, clicks, mods } => {
                if button != 2 {
                    self.down(wi, x, y, clicks, mods);
                }
            }
            Event::Up { x, y, .. } => self.up(wi, x, y),
            // TextEdit draws when it is told to and on no timer, so being unseen
            // costs it nothing it could save.
            Event::Shown(_) => {}
            Event::Wheel { x, y, dy } => self.wheel(wi, x, y, dy),
            Event::Key { key, mods } => self.key(wi, key, mods),
            Event::Open | Event::Drop { .. } => {
                self.front = Some(id);
                while let Some(p) = window::opened() {
                    self.open_path(full(&p));
                }
            }
            Event::Menu(item) => {
                self.front = Some(id);
                self.command(wi, item);
            }
        }
        self.blink_at = now_ms() + BLINK;
    }

    fn timeout(&self) -> i64 {
        let now = now_ms();
        let mut t: Option<u64> = None;
        if self.wins.iter().any(|w| w.focused && w.caret.is_some()) {
            t = Some(self.blink_at);
        }
        for w in &self.wins {
            if let Some(s) = w.scrolled {
                let d = s + 1250;
                t = Some(t.map_or(d, |v| v.min(d)));
            }
        }
        if self.wins.iter().any(|w| w.focused) {
            t = Some(t.map_or(self.theme_at, |v| v.min(self.theme_at)));
        }
        match t {
            Some(t) => t.saturating_sub(now).max(1) as i64,
            None => -1,
        }
    }

    fn tick(&mut self) {
        let now = now_ms();
        for w in &mut self.wins {
            if w.scrolled.is_some_and(|s| now >= s + 1200) {
                w.scrolled = None;
                w.dirty = true;
            }
        }
        if now >= self.theme_at {
            self.read_theme();
        }
        if now >= self.blink_at {
            self.blink_at = now + BLINK;
            for w in &mut self.wins {
                if w.focused && !w.dirty {
                    let on = w.caret.as_ref().is_some_and(|c| !c.on);
                    paint_caret(w, on);
                }
            }
        }
    }

    fn title_of(&self, wi: usize) -> String {
        let w = &self.wins[wi];
        let t = &w.tabs[w.active];
        if t.edited() { format!("{} \u{2014} Edited", t.title) } else { t.title.clone() }
    }

    fn flush(&mut self) {
        for wi in 0..self.wins.len() {
            let title = self.title_of(wi);
            let w = &mut self.wins[wi];
            if title != w.title {
                w.win.set_title(&title);
                w.title = title;
            }
            if w.dirty {
                w.dirty = false;
                view::draw(w, &mut self.fonts, &self.names, self.status);
            }
        }
        self.update_menus();
    }

    fn update_menus(&mut self) {
        let Some(wi) = self.front_index() else { return };
        let w = &self.wins[wi];
        let t = &w.tabs[w.active];
        let free = t.sheet.is_none();
        let rich = t.doc.rich && free;
        let sel = !t.sel.empty() && free;
        let mut s = Spec(String::new());
        s.menu("File");
        s.item("New", "\u{2318}N", N_NEW, true);
        s.item("New Tab", "\u{2318}T", N_TAB, true);
        s.item("Open\u{2026}", "\u{2318}O", N_OPEN, free);
        s.sep();
        s.item("Close", "\u{2318}W", N_CLOSE, true);
        s.item("Save\u{2026}", "\u{2318}S", N_SAVE, free);
        s.item("Save As\u{2026}", "\u{21e7}\u{2318}S", N_SAVE_AS, free);
        s.item("Revert to Saved", "", N_REVERT, free && t.path.is_some() && t.edited());
        s.menu("Edit");
        match t.hist.can_undo() {
            Some(n) => s.item(&format!("Undo {n}"), "\u{2318}Z", N_UNDO, free),
            None => s.item("Undo", "\u{2318}Z", N_UNDO, false),
        }
        match t.hist.can_redo() {
            Some(n) => s.item(&format!("Redo {n}"), "\u{21e7}\u{2318}Z", N_REDO, free),
            None => s.item("Redo", "\u{21e7}\u{2318}Z", N_REDO, false),
        }
        s.sep();
        s.item("Cut", "\u{2318}X", N_CUT, sel);
        s.item("Copy", "\u{2318}C", N_COPY, sel);
        s.item("Paste", "\u{2318}V", N_PASTE, free);
        s.item("Paste and Match Style", "\u{2325}\u{21e7}\u{2318}V", N_PASTE_PLAIN, free);
        s.item("Delete", "", N_DELETE, sel);
        s.item("Select All", "\u{2318}A", N_ALL, free);
        s.sep();
        s.item("Insert Line Break", "\u{2303}\u{21a9}", N_LINE_BREAK, free);
        s.item("Insert Page Break", "\u{2318}\u{21a9}", N_PAGE_BREAK, free);
        s.sep();
        s.item("Find\u{2026}", "\u{2318}F", N_FIND, free);
        s.item("Find and Replace\u{2026}", "\u{2325}\u{2318}F", N_REPLACE, free);
        s.item("Find Next", "\u{2318}G", N_NEXT, free);
        s.item("Find Previous", "\u{21e7}\u{2318}G", N_PREV, free);
        s.item("Use Selection for Find", "\u{2318}E", N_USE_SEL, sel);
        s.menu("Format");
        let st = t.shown_style();
        let ps = t.shown_para();
        s.add("Bold", "\u{2318}B", N_BOLD, rich, rich && st.bold);
        s.add("Italic", "\u{2318}I", N_ITALIC, rich, rich && st.italic);
        s.add("Underline", "\u{2318}U", N_UNDERLINE, rich, rich && st.underline);
        s.add("Strikethrough", "", N_STRIKE, rich, rich && st.strike);
        s.item("Bigger", "\u{2318}+", N_BIGGER, rich);
        s.item("Smaller", "\u{2318}-", N_SMALLER, rich);
        s.sep();
        s.item("Copy Style", "\u{2325}\u{2318}C", N_COPY_STYLE, rich);
        s.item("Paste Style", "\u{2325}\u{2318}V", N_PASTE_STYLE, rich && self.style_clip.is_some());
        s.sep();
        s.add("Align Left", "\u{2318}{", N_LEFT, rich, rich && ps.align == Align::Left);
        s.add("Center", "\u{2318}|", N_CENTER, rich, rich && ps.align == Align::Center);
        s.add("Align Right", "\u{2318}}", N_RIGHT, rich, rich && ps.align == Align::Right);
        s.add("Justify", "", N_JUSTIFY, rich, rich && ps.align == Align::Justify);
        s.sep();
        s.item(if t.ruler { "Hide Ruler" } else { "Show Ruler" }, "\u{2318}R", N_RULER, rich);
        s.item(if t.doc.rich { "Make Plain Text" } else { "Make Rich Text" }, "\u{21e7}\u{2318}T", N_PLAIN, free);
        s.item(if t.page { "Wrap to Window" } else { "Wrap to Page" }, "\u{21e7}\u{2318}W", N_WRAP, free);
        s.menu("View");
        s.item("Actual Size", "\u{2318}0", N_ACTUAL, free && t.zoom != 100);
        s.item("Zoom In", "\u{21e7}\u{2318}.", N_ZOOM_IN, free && t.zoom < 400);
        s.item("Zoom Out", "\u{21e7}\u{2318},", N_ZOOM_OUT, free && t.zoom > 50);
        s.sep();
        s.item(if w.tabbar || w.tabs.len() > 1 { "Hide Tab Bar" } else { "Show Tab Bar" }, "", N_TABBAR, w.tabs.len() == 1);
        s.add("Show Word Count", "", N_STATUS, true, self.status);
        s.menu("Window");
        s.item("Show Previous Tab", "\u{2303}\u{21e7}\u{21e5}", N_PREV_TAB, w.tabs.len() > 1);
        s.item("Show Next Tab", "\u{2303}\u{21e5}", N_NEXT_TAB, w.tabs.len() > 1);
        s.item("Move Tab to New Window", "", N_MOVE_TAB, w.tabs.len() > 1 && self.wins.len() < MAX_WINDOWS);
        s.item("Merge All Windows", "", N_MERGE, self.wins.len() > 1);
        if s.0 != self.menus {
            syscall(1033, s.0.as_ptr() as u64, s.0.len() as u64, 0, 0);
            self.menus = s.0;
        }
    }

    fn remove_tab(&mut self, wi: usize, ti: usize) {
        let w = &mut self.wins[wi];
        w.tabs.remove(ti);
        w.popup = None;
        w.drag = Drag::None;
        if w.tabs.is_empty() {
            let mut w = self.wins.remove(wi);
            println!("textedit: closed window {}", w.win.id);
            w.win.close();
            return;
        }
        if w.active >= ti && w.active > 0 {
            w.active -= 1;
        }
        w.active = w.active.min(w.tabs.len() - 1);
        w.focus = Focus::Text;
        w.dirty = true;
    }

    fn close_tab(&mut self, wi: usize, ti: usize) {
        let w = &mut self.wins[wi];
        w.popup = None;
        w.dirty = true;
        if w.tabs[ti].sheet.is_some() {
            w.active = ti;
            return;
        }
        if w.tabs[ti].edited() {
            w.active = ti;
            w.tabs[ti].sheet = Some(Sheet::new(SheetKind::Close));
            return;
        }
        self.remove_tab(wi, ti);
    }

    fn autosave_path(&self, tab: &Tab) -> PathBuf {
        if let Some(p) = &tab.path
            && is_rtf_path(p) == tab.doc.rich
        {
            return p.clone();
        }
        let dir = home().join("Documents");
        let ext = if tab.doc.rich { "rtf" } else { "txt" };
        let mut p = dir.join(format!("{}.{ext}", tab.title));
        let mut k = 2;
        while p.exists() && Some(&p) != tab.path.as_ref() {
            p = dir.join(format!("{} {k}.{ext}", tab.title));
            k += 1;
        }
        p
    }

    fn force_close(&mut self, wi: usize) {
        for ti in 0..self.wins[wi].tabs.len() {
            if self.wins[wi].tabs[ti].edited() {
                let p = self.autosave_path(&self.wins[wi].tabs[ti]);
                self.save_to(wi, ti, p, Then::Stay);
            }
        }
        let mut w = self.wins.remove(wi);
        println!("textedit: closed window {}", w.win.id);
        w.win.close();
    }

    fn save(&mut self, wi: usize, ti: usize, as_new: bool, then: Then) {
        let w = &mut self.wins[wi];
        w.active = ti;
        w.popup = None;
        w.dirty = true;
        let tab = &mut w.tabs[ti];
        let ok = tab.path.as_ref().is_some_and(|p| is_rtf_path(p) == tab.doc.rich);
        if !as_new && ok {
            let p = tab.path.clone().unwrap_or_default();
            self.save_to(wi, ti, p, then);
            return;
        }
        let mut sheet = Sheet::new(SheetKind::Save { then });
        sheet.name = Field::new(&tab.title);
        if let Some(dir) = tab.path.as_ref().and_then(|p| p.parent()) {
            sheet.select_dir(dir);
        }
        tab.sheet = Some(sheet);
    }

    fn save_to(&mut self, wi: usize, ti: usize, path: PathBuf, then: Then) {
        let data = contents(&self.wins[wi].tabs[ti], &self.names);
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let tab = &mut self.wins[wi].tabs[ti];
        match std::fs::write(&path, &data) {
            Ok(()) => {
                println!("textedit: saved {} ({} bytes)", path.display(), data.len());
                tab.title = stem(&path);
                tab.path = Some(path);
                tab.hist.mark_saved();
                if then == Then::Close {
                    self.remove_tab(wi, ti);
                }
            }
            Err(e) => {
                eprintln!("textedit: cannot save {}: {e}", path.display());
                tab.sheet = Some(Sheet::note(format!("The document \u{201c}{}\u{201d} could not be saved.", tab.title), e.to_string()));
            }
        }
    }

    fn revert(&mut self, wi: usize, ti: usize) {
        let Some(path) = self.wins[wi].tabs[ti].path.clone() else { return };
        match load(&path, &mut self.names) {
            Ok((doc, page, zoom)) => {
                self.fonts.sync(&self.names);
                let tab = &mut self.wins[wi].tabs[ti];
                tab.doc = doc;
                tab.page = page;
                tab.zoom = zoom;
                tab.hist = model::History::new();
                let n = tab.doc.len();
                tab.sel = Sel::at(tab.sel.caret.min(n));
                tab.invalidate_all();
                tab.update_typing();
                tab.follow = true;
            }
            Err(e) => self.note(Some(wi), String::from("The document could not be reverted."), e),
        }
    }

    fn sheet_button(&mut self, wi: usize, k: u8) {
        let ti = self.wins[wi].active;
        self.wins[wi].dirty = true;
        self.wins[wi].popup = None;
        let Some(mut sheet) = self.wins[wi].tabs[ti].sheet.take() else { return };
        let rich = self.wins[wi].tabs[ti].doc.rich;
        match (&sheet.kind, k) {
            (SheetKind::Save { then }, 1) => {
                let then = *then;
                let name = sheet.name.string().trim().replace('/', ":");
                if name.is_empty() {
                    self.wins[wi].tabs[ti].sheet = Some(sheet);
                    return;
                }
                let target = sheet.dir().join(with_ext(&name, rich));
                if target.exists() && Some(&target) != self.wins[wi].tabs[ti].path.as_ref() {
                    self.wins[wi].tabs[ti].sheet = Some(Sheet::new(SheetKind::Replace { target, then }));
                } else {
                    self.save_to(wi, ti, target, then);
                }
            }
            (SheetKind::Replace { target, then }, 1) => {
                let (target, then) = (target.clone(), *then);
                self.save_to(wi, ti, target, then);
            }
            (SheetKind::Plain, 1) => {
                let tab = &mut self.wins[wi].tabs[ti];
                tab.make_plain();
                println!("textedit: {} is now plain text", tab.title);
            }
            (SheetKind::Close, 0) => self.remove_tab(wi, ti),
            (SheetKind::Close, 2) => self.save(wi, ti, false, Then::Close),
            (SheetKind::Revert, 1) => self.revert(wi, ti),
            (SheetKind::Open, 1) => {
                let Some(pick) = sheet.pick.and_then(|p| sheet.files.get(p).cloned()) else {
                    self.wins[wi].tabs[ti].sheet = Some(sheet);
                    return;
                };
                let path = sheet.dir().join(&pick.0);
                if pick.1 {
                    sheet.select_dir(&path);
                    sheet.list();
                    self.wins[wi].tabs[ti].sheet = Some(sheet);
                } else {
                    self.front = Some(self.wins[wi].win.id);
                    self.open_path(path);
                }
            }
            _ => {}
        }
    }

    fn sheet_key(&mut self, wi: usize, key: Key, mods: u32) {
        let (m, g, _) = self.geometry(wi);
        let w = &mut self.wins[wi];
        let ti = w.active;
        let sw = w.win.screen.w;
        let Some(sheet) = w.tabs[ti].sheet.as_mut() else { return };
        let cmd = mods & CMD != 0;
        let (primary, cancel) = match sheet.kind {
            SheetKind::Close => (2, 1),
            SheetKind::Note(..) => (0, 0),
            _ => (1, 0),
        };
        match key {
            Key::Enter => return self.sheet_button(wi, primary),
            Key::Esc => return self.sheet_button(wi, cancel),
            Key::Char('.') if cmd => return self.sheet_button(wi, cancel),
            Key::Char('d') if cmd && matches!(sheet.kind, SheetKind::Close) => return self.sheet_button(wi, 0),
            _ => {}
        }
        match sheet.kind {
            SheetKind::Save { .. } => {
                field_edit(&mut sheet.name, key, mods);
            }
            SheetKind::Open => {
                let n = sheet.files.len();
                let cur = sheet.pick.unwrap_or(0);
                let next = match key {
                    Key::Left => {
                        let dir = sheet.dir();
                        if let Some(up) = dir.parent() {
                            sheet.select_dir(up);
                            sheet.list();
                        }
                        return;
                    }
                    _ if n == 0 => return,
                    Key::Up => cur.saturating_sub(1),
                    Key::Down => (cur + 1).min(n - 1),
                    Key::Home | Key::PageUp => 0,
                    Key::End | Key::PageDown => n - 1,
                    Key::Right if sheet.files[cur].1 => return self.sheet_button(wi, 1),
                    _ => return,
                };
                sheet.pick = Some(next);
                let r = view::sheet_rect(&m, sheet, &g, sw);
                let l = view::sheet_layout(&m, sheet, r);
                let rows = (l.list.h / m.p(22.0)).max(1);
                if (next as i32) < sheet.top {
                    sheet.top = next as i32;
                } else if next as i32 >= sheet.top + rows {
                    sheet.top = next as i32 - rows + 1;
                }
            }
            _ => {}
        }
    }

    fn open_sheet(&mut self, wi: usize) {
        let w = &mut self.wins[wi];
        let tab = w.tab();
        if tab.sheet.is_some() {
            return;
        }
        let mut sheet = Sheet::new(SheetKind::Open);
        if let Some(dir) = tab.path.as_ref().and_then(|p| p.parent()) {
            sheet.select_dir(dir);
        }
        sheet.list();
        tab.sheet = Some(sheet);
    }

    fn open_popup(&mut self, wi: usize, kind: PopKind, anchor: Rect) {
        let w = &self.wins[wi];
        let t = &w.tabs[w.active];
        let st = t.shown_style();
        let ps = t.shown_para();
        let mut grid = false;
        let items: Vec<Item> = match kind {
            PopKind::Style => NAMED
                .iter()
                .enumerate()
                .map(|(k, n)| {
                    let mut it = Item::text(n.name).checked(ps.style as usize == k);
                    it.style = Some(n.style);
                    it
                })
                .collect(),
            PopKind::Font => {
                let cur = self.names.name(st.font).to_string();
                let mut v = Vec::new();
                if !FAMILIES.contains(&cur.as_str()) {
                    let mut it = Item::text(&cur).checked(true);
                    it.family = Some(family_of(&cur));
                    v.push(it);
                    v.push(Item::sep());
                }
                for (k, f) in FAMILIES.iter().enumerate() {
                    if !self.fonts.available(k) {
                        continue;
                    }
                    let mut it = Item::text(f).checked(cur == *f);
                    it.family = Some(k);
                    v.push(it);
                }
                v
            }
            PopKind::Face => [("Regular", false, false), ("Italic", false, true), ("Bold", true, false), ("Bold Italic", true, true)]
                .iter()
                .map(|&(l, b, i)| {
                    let mut it = Item::text(l).checked(st.bold == b && st.italic == i);
                    it.style = Some(CharStyle { bold: b, italic: i, size: 26, underline: false, strike: false, color: None, back: None, ..st });
                    it
                })
                .collect(),
            PopKind::Size => view::SIZES.iter().map(|&n| Item::text(&n.to_string()).checked((st.points() - n as f32).abs() < 0.01)).collect(),
            PopKind::Color | PopKind::Back => {
                grid = true;
                let cur = if kind == PopKind::Color { st.color } else { st.back };
                view::palette()
                    .into_iter()
                    .map(|c| {
                        let mut it = Item::text("").checked(cur == Some(c));
                        it.color = Some(c);
                        it
                    })
                    .collect()
            }
            PopKind::Spacing => view::spacing_items(&ps),
            PopKind::List => view::list_items(&ps),
            PopKind::FindOpts => {
                let (case, wrap) = t.find.as_ref().map_or((false, true), |f| (f.case, f.wrap));
                vec![Item::text("Ignore Case").checked(!case), Item::text("Wrap Around").checked(wrap)]
            }
            PopKind::Folder => match &t.sheet {
                Some(s) => s.folders.iter().enumerate().map(|(k, f)| Item::text(&f.0).checked(k == s.folder)).collect(),
                None => return,
            },
        };
        let w = &mut self.wins[wi];
        let hover = items.iter().position(|it| it.checked);
        w.popup = Some(Popup { kind, items, anchor, rect: anchor, hover: if grid { None } else { hover }, grid, armed: None });
        w.dirty = true;
    }

    fn choose(&mut self, wi: usize, k: usize) {
        let w = &mut self.wins[wi];
        w.dirty = true;
        let Some(pop) = w.popup.take() else { return };
        let ti = w.active;
        let item = pop.items.get(k).cloned();
        let tab = &mut w.tabs[ti];
        match pop.kind {
            PopKind::Style => tab.named_style(k.min(NAMED.len() - 1)),
            PopKind::Font => {
                let Some(item) = item else { return };
                let id = self.names.get(&item.label);
                self.fonts.sync(&self.names);
                let tab = &mut self.wins[wi].tabs[ti];
                tab.style_chars("Font", &move |s| s.font = id);
            }
            PopKind::Face => {
                let (b, i) = [(false, false), (false, true), (true, false), (true, true)][k.min(3)];
                tab.style_chars("Font", &move |s| {
                    s.bold = b;
                    s.italic = i;
                });
            }
            PopKind::Size => {
                let pt = view::SIZES[k.min(view::SIZES.len() - 1)];
                tab.style_chars("Font Size", &move |s| s.size = pt * 2);
            }
            PopKind::Color => {
                let c = item.and_then(|i| i.color);
                tab.style_chars("Text Colour", &move |s| s.color = c);
            }
            PopKind::Back => {
                let c = item.and_then(|i| i.color);
                tab.style_chars("Highlight", &move |s| s.back = c);
            }
            PopKind::Spacing => {
                if k < view::SPACINGS.len() {
                    let v = view::SPACINGS[k].0;
                    tab.style_paras("Line Spacing", &move |p| p.line = v);
                } else if k == view::SPACINGS.len() + 1 {
                    let on = tab.shown_para().before == 0;
                    tab.style_paras("Paragraph Spacing", &move |p| p.before = if on { 240 } else { 0 });
                } else if k == view::SPACINGS.len() + 2 {
                    let on = tab.shown_para().after == 0;
                    tab.style_paras("Paragraph Spacing", &move |p| p.after = if on { 240 } else { 0 });
                }
            }
            PopKind::List => {
                let l = List::ALL[k.min(List::ALL.len() - 1)];
                tab.style_paras("List", &move |p| {
                    p.list = l;
                    if l == List::None {
                        p.level = 0;
                    }
                });
            }
            PopKind::FindOpts => {
                if let Some(f) = &mut tab.find {
                    if k == 0 {
                        f.case = !f.case;
                    } else {
                        f.wrap = !f.wrap;
                    }
                }
                tab.refresh_find();
            }
            PopKind::Folder => {
                if let Some(s) = &mut tab.sheet {
                    s.folder = k.min(s.folders.len().saturating_sub(1));
                    if matches!(s.kind, SheetKind::Open) {
                        s.list();
                    }
                }
            }
        }
    }

    fn popup_key(&mut self, wi: usize, key: Key) {
        let w = &mut self.wins[wi];
        let Some(pop) = &mut w.popup else { return };
        let n = pop.items.len();
        if n == 0 {
            w.popup = None;
            return;
        }
        let grid_step = if pop.grid { view::GRID_COLS } else { 1 };
        match key {
            Key::Esc => w.popup = None,
            Key::Enter | Key::Char(' ') => {
                if let Some(k) = pop.hover {
                    self.choose(wi, k);
                } else {
                    w.popup = None;
                }
            }
            Key::Up | Key::Left | Key::Down | Key::Right => {
                let back = matches!(key, Key::Up | Key::Left);
                let step = if matches!(key, Key::Left | Key::Right) { 1 } else { grid_step };
                let mut k = pop.hover;
                for _ in 0..n {
                    let next = match k {
                        None if back => n - 1,
                        None => 0,
                        Some(i) if back => i.saturating_sub(step),
                        Some(i) => (i + step).min(n - 1),
                    };
                    let stuck = k == Some(next);
                    k = Some(next);
                    if stuck || (pop.items[next].enabled && !pop.items[next].sep) {
                        break;
                    }
                }
                if let Some(k) = k
                    && pop.items[k].enabled
                {
                    pop.hover = Some(k);
                }
            }
            _ => {}
        }
    }

    fn field_key(&mut self, wi: usize, key: Key, mods: u32) {
        let w = &mut self.wins[wi];
        let focus = w.focus;
        let ti = w.active;
        let out = match focus {
            Focus::Size => field_edit(&mut w.size, key, mods),
            Focus::Find | Focus::Replace => {
                let Some(f) = w.tabs[ti].find.as_mut() else {
                    w.focus = Focus::Text;
                    return;
                };
                field_edit(if focus == Focus::Find { &mut f.query } else { &mut f.with }, key, mods)
            }
            Focus::Text => return,
        };
        let shift = mods & SHIFT != 0;
        match (focus, out) {
            (Focus::Size, Out::Enter | Out::Tab(_)) => {
                let v: Option<f32> = w.size.string().trim().parse().ok();
                w.focus = Focus::Text;
                if let Some(pt) = v.filter(|v| v.is_finite()) {
                    let half = (pt * 2.0).round().clamp(2.0, 1296.0) as u16;
                    w.tabs[ti].style_chars("Font Size", &move |s| s.size = half);
                }
            }
            (Focus::Size, Out::Esc) => w.focus = Focus::Text,
            (Focus::Find, Out::Changed) => {
                let tab = &mut w.tabs[ti];
                if let Some(f) = &tab.find {
                    self.last_find = f.query.string();
                }
                tab.refresh_find();
                let (a, _) = tab.sel.range();
                tab.sel = Sel::at(a);
                if !tab.find_step(false) {
                    tab.set_sel(Sel::at(a), false);
                }
            }
            (Focus::Find, Out::Enter) | (Focus::Find, Out::Down) => {
                w.tabs[ti].find_step(shift);
            }
            (Focus::Find, Out::Up) => {
                w.tabs[ti].find_step(true);
            }
            (Focus::Replace, Out::Enter) => {
                w.tabs[ti].replace_one();
            }
            (Focus::Find, Out::Tab(_)) => {
                if w.tabs[ti].find.as_ref().is_some_and(|f| f.replace) {
                    w.focus = Focus::Replace;
                }
            }
            (Focus::Replace, Out::Tab(_)) => w.focus = Focus::Find,
            (Focus::Find | Focus::Replace, Out::Esc) => {
                w.tabs[ti].find = None;
                w.focus = Focus::Text;
            }
            _ => {}
        }
    }

    fn key(&mut self, wi: usize, key: Key, mods: u32) {
        self.prepare(wi);
        let w = &mut self.wins[wi];
        w.dirty = true;
        if w.popup.is_some() {
            self.popup_key(wi, key);
            return;
        }
        let cmd = mods & CMD != 0;
        if w.tab().sheet.is_some() {
            if let Key::Char(c) = key
                && cmd
                && matches!(c, 'a' | 'c' | 'x' | 'v')
            {
                if let Some(s) = w.tab().sheet.as_mut()
                    && matches!(s.kind, SheetKind::Save { .. })
                {
                    field_clip(&mut s.name, c);
                }
                return;
            }
            if let Key::Char(c @ ('w' | 'n' | 't')) = key
                && cmd
            {
                self.command(wi, c as u32);
                return;
            }
            self.sheet_key(wi, key, mods);
            return;
        }
        if w.focus != Focus::Text {
            match key {
                Key::Char(c) if cmd && matches!(c, 'a' | 'c' | 'x' | 'v') => {
                    let ti = w.active;
                    let focus = w.focus;
                    let f = match focus {
                        Focus::Size => Some(&mut w.size),
                        Focus::Find => w.tabs[ti].find.as_mut().map(|f| &mut f.query),
                        _ => w.tabs[ti].find.as_mut().map(|f| &mut f.with),
                    };
                    if let Some(f) = f {
                        field_clip(f, c);
                    }
                    if focus == Focus::Find && (c == 'x' || c == 'v') {
                        self.field_key(wi, Key::Char('\u{0}'), 0);
                    }
                }
                Key::Char(c) if cmd => {
                    if let Some(id) = key_command(c, mods) {
                        self.command(wi, id);
                    }
                }
                _ => self.field_key(wi, key, mods),
            }
            return;
        }
        if cmd && let Key::Char(c) = key {
            if let Some(id) = key_command(c, mods) {
                self.command(wi, id);
            }
            return;
        }
        if key == Key::Tab && mods & CTRL != 0 {
            self.cycle(wi, mods & SHIFT == 0);
            return;
        }
        self.text_key(wi, key, mods);
    }

    fn text_key(&mut self, wi: usize, key: Key, mods: u32) {
        let (_, g, _) = self.geometry(wi);
        let w = &mut self.wins[wi];
        let tab = w.tab();
        let shift = mods & SHIFT != 0;
        let alt = mods & ALT != 0;
        let cmd = mods & CMD != 0;
        let ctrl = mods & CTRL != 0;
        let key = match key {
            Key::Char(c) if ctrl && !cmd => match c {
                'a' => Key::Home,
                'e' => Key::End,
                'b' => Key::Left,
                'f' => Key::Right,
                'p' => Key::Up,
                'n' => Key::Down,
                'd' => Key::Delete,
                'h' => Key::Back,
                'k' => {
                    let (a, _) = tab.sel.range();
                    let p = tab.doc.para_of(a);
                    let e = tab.doc.para_end(p);
                    if e > a {
                        tab.sel = Sel { anchor: a, caret: e };
                    }
                    tab.delete(true, Unit::Char);
                    return;
                }
                _ => return,
            },
            k => k,
        };
        match key {
            Key::Char(c) if !c.is_control() => {
                tab.type_text(c.encode_utf8(&mut [0; 4]));
                tab.want_x = None;
            }
            Key::Enter => {
                if ctrl || shift {
                    tab.insert_other(&LINE_BREAK.to_string(), "Line Break");
                } else if cmd {
                    tab.insert_other(&PAGE_BREAK.to_string(), "Page Break");
                } else {
                    tab.enter();
                }
            }
            Key::Tab => {
                let ps = tab.shown_para();
                let (a, b) = tab.sel.range();
                let at_start = a == tab.doc.para_start(tab.doc.para_of(a));
                if tab.doc.rich && ps.list != List::None && (at_start || a != b) {
                    tab.style_paras("Indent", &move |p| {
                        p.level = if shift { p.level.saturating_sub(1) } else { (p.level + 1).min(8) };
                    });
                } else if !shift {
                    tab.type_text("\t");
                }
            }
            Key::Back | Key::Delete => {
                let unit = if alt {
                    Unit::Word
                } else if cmd {
                    Unit::Line
                } else {
                    Unit::Char
                };
                tab.delete(key == Key::Delete, unit);
            }
            Key::Esc | Key::Char(_) => {}
            _ => move_caret(tab, key, shift, alt, cmd, g.text.h as f32),
        }
    }

    fn cycle(&mut self, wi: usize, forward: bool) {
        let w = &mut self.wins[wi];
        let n = w.tabs.len();
        if n < 2 {
            return;
        }
        w.active = if forward { (w.active + 1) % n } else { (w.active + n - 1) % n };
        w.focus = Focus::Text;
        w.popup = None;
        w.dirty = true;
    }

    fn open_find(&mut self, wi: usize, replace: bool) {
        let last = self.last_find.clone();
        let w = &mut self.wins[wi];
        let tab = w.tab();
        let f = tab.find.get_or_insert_with(|| {
            let mut f = Find::new();
            f.query.set(&last);
            f
        });
        if replace {
            f.replace = true;
        }
        f.query.select_all();
        tab.refresh_find();
        w.focus = Focus::Find;
    }

    fn command(&mut self, wi: usize, id: u32) {
        self.prepare(wi);
        let room = self.wins.len() < MAX_WINDOWS;
        let w = &mut self.wins[wi];
        w.dirty = true;
        w.popup = None;
        let ti = w.active;
        if w.tabs[ti].sheet.is_some() && !matches!(id, N_NEW | N_TAB | N_CLOSE | N_STATUS) {
            return;
        }
        if w.focus != Focus::Text && !matches!(id, N_FIND | N_REPLACE | N_NEXT | N_PREV | N_USE_SEL | N_NEW | N_TAB | N_SAVE | N_SAVE_AS | N_STATUS | N_RULER | N_WRAP | N_CLOSE) {
            w.focus = Focus::Text;
        }
        let tab = &mut w.tabs[ti];
        match id {
            N_NEW => {
                self.new_window(None);
            }
            N_TAB => self.new_tab(wi),
            N_OPEN => self.open_sheet(wi),
            N_CLOSE => self.close_tab(wi, ti),
            N_SAVE => self.save(wi, ti, false, Then::Stay),
            N_SAVE_AS => self.save(wi, ti, true, Then::Stay),
            N_REVERT => {
                if tab.path.is_some() && tab.edited() {
                    tab.sheet = Some(Sheet::new(SheetKind::Revert));
                }
            }
            N_UNDO => {
                tab.undo(false);
            }
            N_REDO => {
                tab.undo(true);
            }
            N_COPY | N_CUT => {
                let (a, b) = tab.sel.range();
                if a == b {
                    return;
                }
                let text = tab.selected_text();
                window::set_clipboard(&text);
                self.clip = if tab.doc.rich { Some((text, tab.doc.frag(a, b))) } else { None };
                if id == N_CUT {
                    let p = tab.doc.para_of(a);
                    let empty = Frag { text: Vec::new(), attrs: Vec::new(), paras: vec![tab.doc.para(p).clone()] };
                    tab.replace_sel(&empty, "Cut", Kind::Other);
                }
            }
            N_DELETE => {
                let (a, b) = tab.sel.range();
                if a != b {
                    let p = tab.doc.para_of(a);
                    let empty = Frag { text: Vec::new(), attrs: Vec::new(), paras: vec![tab.doc.para(p).clone()] };
                    tab.replace_sel(&empty, "Delete", Kind::Other);
                }
            }
            N_PASTE | N_PASTE_PLAIN => {
                let text = clean_paste(&window::clipboard());
                if text.is_empty() {
                    return;
                }
                match &self.clip {
                    Some((s, f)) if id == N_PASTE && *s == text && tab.doc.rich => tab.paste_frag(f),
                    _ => tab.insert_other(&text, "Paste"),
                }
            }
            N_ALL => {
                let n = tab.doc.len();
                tab.set_sel(Sel { anchor: 0, caret: n }, false);
                tab.follow = false;
            }
            N_LINE_BREAK => tab.insert_other(&LINE_BREAK.to_string(), "Line Break"),
            N_PAGE_BREAK => tab.insert_other(&PAGE_BREAK.to_string(), "Page Break"),
            N_FIND => self.open_find(wi, false),
            N_REPLACE => self.open_find(wi, true),
            N_NEXT | N_PREV => {
                if tab.find.is_none() {
                    self.open_find(wi, false);
                }
                self.wins[wi].tab().find_step(id == N_PREV);
            }
            N_USE_SEL => {
                let s: String = tab.selected_text().lines().next().unwrap_or("").to_string();
                if s.is_empty() {
                    return;
                }
                self.last_find = s.clone();
                if let Some(f) = &mut tab.find {
                    f.query.set(&s);
                }
                tab.refresh_find();
            }
            N_BOLD => tab.toggle(0),
            N_ITALIC => tab.toggle(1),
            N_UNDERLINE => tab.toggle(2),
            N_STRIKE => tab.toggle(3),
            N_BIGGER => tab.bigger(1),
            N_SMALLER => tab.bigger(-1),
            N_COPY_STYLE => {
                if tab.doc.rich {
                    self.style_clip = Some((tab.shown_style(), tab.shown_para()));
                }
            }
            N_PASTE_STYLE => {
                if let Some((cs, ps)) = self.style_clip.clone() {
                    tab.style_chars("Paste Style", &move |s| *s = cs);
                    tab.style_paras("Paste Style", &move |p| *p = ps.clone());
                }
            }
            N_LEFT | N_CENTER | N_RIGHT | N_JUSTIFY => {
                let a = match id {
                    N_LEFT => Align::Left,
                    N_CENTER => Align::Center,
                    N_RIGHT => Align::Right,
                    _ => Align::Justify,
                };
                tab.style_paras("Alignment", &move |p| p.align = a);
            }
            N_RULER => {
                if tab.doc.rich {
                    tab.ruler = !tab.ruler;
                }
            }
            N_PLAIN => {
                if tab.doc.rich {
                    if tab.doc.is_empty() {
                        tab.make_plain();
                    } else {
                        tab.sheet = Some(Sheet::new(SheetKind::Plain));
                    }
                } else {
                    tab.make_rich();
                    tab.ruler = true;
                    println!("textedit: {} is now rich text", tab.title);
                }
            }
            N_WRAP => {
                tab.page = !tab.page;
                tab.follow = true;
            }
            N_ACTUAL => {
                tab.zoom = 100;
                tab.follow = true;
            }
            N_ZOOM_IN => {
                tab.zoom = ZOOMS.iter().copied().find(|&z| z > tab.zoom).unwrap_or(400);
                tab.follow = true;
            }
            N_ZOOM_OUT => {
                tab.zoom = ZOOMS.iter().rev().copied().find(|&z| z < tab.zoom).unwrap_or(50);
                tab.follow = true;
            }
            N_STATUS => {
                self.status = !self.status;
                for w in &mut self.wins {
                    w.dirty = true;
                }
            }
            N_TABBAR => w.tabbar = !w.tabbar,
            N_PREV_TAB => self.cycle(wi, false),
            N_NEXT_TAB => self.cycle(wi, true),
            N_MOVE_TAB => {
                if w.tabs.len() > 1 && room {
                    let tab = w.tabs.remove(ti);
                    w.active = w.active.min(w.tabs.len() - 1);
                    w.focus = Focus::Text;
                    self.new_window(Some(tab));
                }
            }
            N_MERGE => self.merge(wi),
            c if (('1' as u32)..=('9' as u32)).contains(&c) => {
                let k = (c - '1' as u32) as usize;
                if k < w.tabs.len() {
                    w.active = k;
                    w.focus = Focus::Text;
                }
            }
            _ => {}
        }
    }

    fn merge(&mut self, wi: usize) {
        let id = self.wins[wi].win.id;
        let mut moved = Vec::new();
        let mut k = 0;
        while k < self.wins.len() {
            if self.wins[k].win.id != id && self.wins[k].tabs.iter().all(|t| t.sheet.is_none()) {
                let mut w = self.wins.remove(k);
                moved.append(&mut w.tabs);
                w.win.close();
            } else {
                k += 1;
            }
        }
        if let Some(wi) = self.wins.iter().position(|w| w.win.id == id) {
            let w = &mut self.wins[wi];
            w.tabs.append(&mut moved);
            w.dirty = true;
        }
    }

    fn down(&mut self, wi: usize, x: i32, y: i32, clicks: u8, mods: u32) {
        self.prepare(wi);
        let hit = self.hit_at(wi, x, y);
        let w = &mut self.wins[wi];
        w.dirty = true;
        if w.popup.is_some() {
            if let Some((_, Hit::Item(k))) = hit {
                self.choose(wi, k);
            } else {
                w.popup = None;
            }
            return;
        }
        let Some((rect, hit)) = hit else { return };
        if w.focus == Focus::Size && hit != Hit::SizeField {
            w.focus = Focus::Text;
        }
        w.press = Some(hit);
        let ti = w.active;
        let shift = mods & SHIFT != 0;
        match hit {
            Hit::Text => {
                w.focus = Focus::Text;
                let (i, up) = self.doc_hit(wi, x, y);
                let w = &mut self.wins[wi];
                let tab = &mut w.tabs[ti];
                tab.want_x = None;
                if clicks >= 3 {
                    let (a, b) = tab.para_span(i);
                    tab.set_sel(Sel { anchor: a, caret: b }, false);
                    w.drag = Drag::Select { unit: Unit::Para, a, b };
                } else if clicks == 2 {
                    let (a, b) = word_at(tab.doc.chars(), i);
                    tab.set_sel(Sel { anchor: a, caret: b }, false);
                    w.drag = Drag::Select { unit: Unit::Word, a, b };
                } else if shift {
                    let anchor = tab.sel.anchor;
                    tab.set_sel(Sel { anchor, caret: i }, up);
                    w.drag = Drag::Select { unit: Unit::Char, a: anchor, b: anchor };
                } else {
                    tab.set_sel(Sel::at(i), up);
                    w.drag = Drag::Select { unit: Unit::Char, a: i, b: i };
                }
            }
            Hit::Scroller => {
                w.drag = Drag::Scroller;
                w.scrolled = Some(now_ms());
                self.scroll_to(wi, y);
            }
            Hit::Ruler => {
                let (_, _, pl) = self.geometry(wi);
                let w = &mut self.wins[wi];
                if (x as f32) >= pl.origin && (x as f32) <= pl.origin + pl.vg.width {
                    w.drag = Drag::TabStop { index: usize::MAX, x: x as f32, gone: false };
                }
            }
            Hit::TabStop(i) => w.drag = Drag::TabStop { index: i, x: x as f32, gone: false },
            Hit::Marker(k) => w.drag = Drag::Marker { kind: k, x: x as f32 },
            Hit::Pop(kind) => {
                self.open_popup(wi, kind, rect);
                if let Some(p) = &mut self.wins[wi].popup {
                    p.armed = Some((x, y));
                }
            }
            Hit::SizeField => {
                let st = w.tabs[ti].shown_style();
                w.size = Field::new(&view::fmt_size(st.points()));
                w.focus = Focus::Size;
            }
            Hit::Toggle(k) => w.tabs[ti].toggle(k),
            Hit::Align(k) => {
                let a = [Align::Left, Align::Center, Align::Right, Align::Justify][k.min(3) as usize];
                w.tabs[ti].style_paras("Alignment", &move |p| p.align = a);
            }
            Hit::FindField => {
                if w.focus != Focus::Find {
                    w.focus = Focus::Find;
                    if let Some(f) = &mut w.tabs[ti].find {
                        f.query.select_all();
                    }
                }
            }
            Hit::FindClear => {
                let tab = &mut w.tabs[ti];
                if let Some(f) = &mut tab.find {
                    f.query.set("");
                }
                tab.refresh_find();
                w.focus = Focus::Find;
            }
            Hit::FindPrev | Hit::FindNext => {
                w.tabs[ti].find_step(hit == Hit::FindPrev);
            }
            Hit::FindDone => {
                w.tabs[ti].find = None;
                w.focus = Focus::Text;
            }
            Hit::ReplaceToggle => {
                if let Some(f) = &mut w.tabs[ti].find {
                    f.replace = !f.replace;
                    if !f.replace && w.focus == Focus::Replace {
                        w.focus = Focus::Find;
                    }
                }
            }
            Hit::ReplaceField => w.focus = Focus::Replace,
            Hit::ReplaceOne => {
                w.tabs[ti].replace_one();
            }
            Hit::ReplaceAll => {
                let n = w.tabs[ti].replace_all();
                println!("textedit: replaced {n} matches");
            }
            Hit::Tab(k) => {
                if k < w.tabs.len() {
                    w.active = k;
                    w.focus = Focus::Text;
                }
            }
            Hit::TabClose(k) => {
                if k < w.tabs.len() {
                    self.close_tab(wi, k);
                }
            }
            Hit::TabNew => self.new_tab(wi),
            Hit::Button(k) => self.sheet_button(wi, k),
            Hit::File(k) => {
                if let Some(s) = &mut w.tabs[ti].sheet {
                    s.pick = Some(k);
                }
                if clicks >= 2 {
                    self.sheet_button(wi, 1);
                }
            }
            Hit::SheetName | Hit::Blocker | Hit::Item(_) => {}
        }
    }

    fn scroll_to(&mut self, wi: usize, y: i32) {
        let (_, g, _) = self.geometry(wi);
        let tab = self.wins[wi].tab();
        let total = tab.flow.as_ref().map_or(0.0, |f| f.height);
        let view = g.text.h as f32;
        if total <= view {
            return;
        }
        let f = ((y - g.text.y) as f32 / view).clamp(0.0, 1.0);
        tab.scroll = (f * total - view / 2.0).clamp(0.0, total - view);
        tab.follow = false;
    }

    fn mouse_move(&mut self, wi: usize, x: i32, y: i32, held: bool) {
        let hit = self.hit_at(wi, x, y).map(|h| h.1);
        let w = &mut self.wins[wi];
        if let Some(pop) = &mut w.popup {
            let hov = match hit {
                Some(Hit::Item(k)) => Some(k),
                _ => None,
            };
            if hov != pop.hover && (hov.is_some() || pop.grid) {
                pop.hover = hov;
                w.dirty = true;
            }
            return;
        }
        if !held {
            let hov = hit.filter(|h| matches!(h, Hit::Tab(_) | Hit::TabClose(_)));
            if hov != w.hover {
                w.hover = hov;
                w.dirty = true;
            }
            return;
        }
        match w.drag {
            Drag::Select { unit, a, b } => {
                let (j, up) = self.doc_hit(wi, x, y);
                let tab = self.wins[wi].tab();
                let sel = match unit {
                    Unit::Word => {
                        let (wa, wb) = word_at(tab.doc.chars(), j);
                        if j < a { Sel { anchor: b, caret: wa } } else { Sel { anchor: a, caret: wb.max(b) } }
                    }
                    Unit::Para | Unit::Line => {
                        let (pa, pb) = tab.para_span(j);
                        if pa < a { Sel { anchor: b, caret: pa } } else { Sel { anchor: a, caret: pb.max(b) } }
                    }
                    Unit::Char => Sel { anchor: a, caret: j },
                };
                if sel != tab.sel {
                    tab.set_sel(sel, up);
                    self.wins[wi].dirty = true;
                }
            }
            Drag::Scroller => {
                self.scroll_to(wi, y);
                let w = &mut self.wins[wi];
                w.scrolled = Some(now_ms());
                w.dirty = true;
            }
            Drag::Marker { kind, .. } => {
                w.drag = Drag::Marker { kind, x: x as f32 };
                w.dirty = true;
            }
            Drag::TabStop { index, .. } => {
                let (m, g, _) = self.geometry(wi);
                let gone = g.ruler.is_none_or(|r| y > r.bottom() + m.p(14.0) || y < r.y - m.p(14.0));
                let w = &mut self.wins[wi];
                w.drag = Drag::TabStop { index, x: x as f32, gone };
                w.dirty = true;
            }
            Drag::None => {}
        }
    }

    fn up(&mut self, wi: usize, x: i32, y: i32) {
        let (_, _, pl) = self.geometry(wi);
        let hit = self.hit_at(wi, x, y).map(|h| h.1);
        let w = &mut self.wins[wi];
        w.dirty |= w.press.is_some() || w.drag != Drag::None;
        w.press = None;
        let drag = std::mem::replace(&mut w.drag, Drag::None);
        if let Some(pop) = &mut w.popup
            && let Some((ax, ay)) = pop.armed.take()
            && ((x - ax).abs() > 4 || (y - ay).abs() > 4)
            && let Some(Hit::Item(k)) = hit
        {
            self.choose(wi, k);
            return;
        }
        let tab = w.tab();
        match drag {
            Drag::Marker { kind, x } => {
                let t = view::twips_at(&pl, x).max(0);
                let width = (pl.vg.width / pl.zs * 20.0) as i32;
                tab.style_paras("Paragraph Indent", &move |p| {
                    let base = if p.list == List::None { 0 } else { LIST_INDENT * (p.level as i32 + 1) };
                    match kind {
                        0 => {
                            let first = p.left + p.first;
                            p.left = (t - base).max(0);
                            if p.list == List::None {
                                p.first = first - p.left;
                            }
                        }
                        1 => {
                            if p.list == List::None {
                                p.first = t - p.left;
                            }
                        }
                        _ => p.right = (width - t).max(0),
                    }
                });
            }
            Drag::TabStop { index, x, gone } => {
                let t = view::twips_at(&pl, x).max(0);
                let mut tabs = view::shown_tabs(tab);
                if index < tabs.len() {
                    if gone {
                        tabs.remove(index);
                    } else {
                        tabs[index] = t;
                    }
                } else if !gone {
                    tabs.push(t);
                } else {
                    return;
                }
                tabs.sort_unstable();
                tabs.dedup();
                tab.style_paras("Tab Stops", &move |p| p.tabs = tabs.clone());
            }
            _ => {}
        }
    }

    fn wheel(&mut self, wi: usize, x: i32, y: i32, dy: i32) {
        let (m, _, _) = self.geometry(wi);
        let w = &mut self.wins[wi];
        if w.popup.is_some() || dy == 0 {
            return;
        }
        let over_list = w.hits.iter().rev().find(|(r, _)| r.contains(x, y)).is_some_and(|(_, h)| matches!(h, Hit::File(_)));
        let ti = w.active;
        let tab = &mut w.tabs[ti];
        if let Some(s) = &mut tab.sheet {
            if matches!(s.kind, SheetKind::Open) && over_list {
                s.top = (s.top + dy.signum() * 3).clamp(0, (s.files.len() as i32 - 3).max(0));
                w.dirty = true;
            }
            return;
        }
        tab.scroll += dy.signum() as f32 * m.f(48.0);
        tab.follow = false;
        w.scrolled = Some(now_ms());
        w.dirty = true;
    }
}

fn field_clip(f: &mut Field, c: char) {
    match c {
        'a' => f.select_all(),
        'c' | 'x' => {
            let s = f.selected();
            if !s.is_empty() {
                window::set_clipboard(&s);
                if c == 'x' {
                    f.insert("");
                }
            }
        }
        _ => {
            let s = clean_paste(&window::clipboard());
            f.insert(s.lines().next().unwrap_or(""));
        }
    }
}

fn field_edit(f: &mut Field, key: Key, mods: u32) -> Out {
    if key == Key::Char('\u{0}') {
        return Out::Changed;
    }
    f.key(key, mods)
}

fn move_caret(tab: &mut Tab, key: Key, shift: bool, alt: bool, cmd: bool, view_h: f32) {
    let (a, b) = tab.sel.range();
    let caret = tab.sel.caret;
    let up = tab.upstream;
    let len = tab.doc.len();
    let collapse = !shift && a != b;
    let mut want = None;
    let (to, upstream) = match key {
        Key::Left if collapse && !alt && !cmd => (a, false),
        Key::Right if collapse && !alt && !cmd => (b, false),
        Key::Left if alt => (model::word_left(tab.doc.chars(), if collapse { a } else { caret }), false),
        Key::Right if alt => (model::word_right(tab.doc.chars(), if collapse { b } else { caret }), false),
        Key::Home if cmd => (0, false),
        Key::End if cmd => (len, false),
        Key::Left | Key::Home if cmd || key == Key::Home => {
            let (s, _, _) = tab.line_bounds(if collapse { a } else { caret }, up);
            (s, false)
        }
        Key::Right | Key::End if cmd || key == Key::End => {
            let (_, e, soft) = tab.line_bounds(if collapse { b } else { caret }, up);
            (e, soft)
        }
        Key::Left => (caret.saturating_sub(1), false),
        Key::Right => ((caret + 1).min(len), false),
        Key::Up if cmd => (0, false),
        Key::Down if cmd => (len, false),
        Key::Up if alt => {
            let i = if collapse { a } else { caret };
            let p = tab.doc.para_of(i);
            let s = tab.doc.para_start(p);
            if i > s || p == 0 { (s, false) } else { (tab.doc.para_start(p - 1), false) }
        }
        Key::Down if alt => {
            let i = if collapse { b } else { caret };
            let p = tab.doc.para_of(i);
            let e = tab.doc.para_end(p);
            if i < e || p + 1 >= tab.doc.paras() { (e, false) } else { (tab.doc.para_end(p + 1), false) }
        }
        Key::Up | Key::Down | Key::PageUp | Key::PageDown => {
            let back = matches!(key, Key::Up | Key::PageUp);
            let from = if collapse { if back { a } else { b } } else { caret };
            let fu = !collapse && up;
            let x = tab.want_x.unwrap_or_else(|| tab.caret(from, fu).0);
            want = Some(x);
            let page = matches!(key, Key::PageUp | Key::PageDown);
            let lines = if page { tab.lines_in(view_h) } else { 1 };
            if page {
                let d = (view_h - 24.0).max(20.0);
                tab.scroll = (tab.scroll + if back { -d } else { d }).max(0.0);
            }
            tab.vertical(from, fu, x, if back { -lines } else { lines })
        }
        _ => return,
    };
    let anchor = if shift { tab.sel.anchor } else { to };
    tab.set_sel(Sel { anchor, caret: to }, upstream);
    tab.want_x = want;
}

fn paint_caret(w: &mut Win, on: bool) {
    let accent = ui::pal(true).accent;
    let sw = w.win.screen.w;
    let sh = w.win.screen.h;
    let Some(c) = &mut w.caret else { return };
    if c.on == on {
        return;
    }
    c.on = on;
    let r = c.rect;
    if r.right() > sw || r.bottom() > sh || r.x < 0 || r.y < 0 {
        return;
    }
    for (k, y) in (r.y..r.bottom()).enumerate() {
        let row = (y * sw) as usize;
        let dst = &mut w.win.screen.px[row + r.x as usize..row + r.right() as usize];
        if on {
            dst.fill(accent);
        } else {
            dst.copy_from_slice(&c.under[k * r.w as usize..(k + 1) * r.w as usize]);
        }
    }
    w.win.present_rect(r.x, r.y, r.w, r.h);
}

fn main() {
    let sources = FontSet::sources();
    if sources.len() < 4 {
        eprintln!("textedit: cannot load the system fonts");
        std::process::exit(1);
    }
    font::install(&sources);
    let Some(fonts) = FontSet::load() else {
        eprintln!("textedit: cannot load the system fonts");
        std::process::exit(1);
    };
    let mut app = App::new(fonts);
    app.read_theme();
    let mut paths: Vec<PathBuf> = std::env::args().skip(1).map(|a| full(&a)).collect();
    while let Some(p) = window::opened() {
        paths.push(full(&p));
    }
    for p in paths {
        app.open_path(p);
    }
    if app.wins.is_empty() {
        app.new_window(None);
    }
    if app.wins.is_empty() {
        std::process::exit(1);
    }
    app.flush();
    loop {
        match window::wait(app.timeout(), &[]) {
            Wake::Event(id, e) => {
                app.event(id, e);
                for _ in 0..window::BATCH_MAX {
                    let Wake::Event(id, e) = window::wait(0, &[]) else { break };
                    app.event(id, e);
                    if app.wins.is_empty() {
                        break;
                    }
                }
            }
            _ => app.tick(),
        }
        if app.wins.is_empty() {
            break;
        }
        app.flush();
    }
    std::process::exit(0);
}
