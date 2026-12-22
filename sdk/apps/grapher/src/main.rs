mod draw;
mod gfx;

use std::fs;
use std::path::{Path, PathBuf};

use bramble_draw::metrics::M;
use bramble_draw::{Rect, Surface, font, rgb, theme};
use bramble_gui::sys::monotonic_us;
use bramble_gui::window::{self, CMD, Event, Key, Menu, MenuItem, SHIFT, Window};
use grapher::equation::{self, Equation, Form};
use grapher::plot::{self, Bounds, Line, View};
use grapher::{doc, expr, png};

const FONT_DIR: &str = "/System/Library/Fonts/";
const FONTS: [&str; 4] = ["UI-Regular.ttf", "UI-Bold.ttf", "Mono-Regular.ttf", "Mono-Bold.ttf"];

pub const COLOURS: [(&str, u32, u32); 10] = [
    ("Blue", rgb(0, 122, 255), rgb(10, 132, 255)),
    ("Red", rgb(255, 59, 48), rgb(255, 69, 58)),
    ("Green", rgb(40, 180, 80), rgb(48, 209, 88)),
    ("Orange", rgb(255, 149, 0), rgb(255, 159, 10)),
    ("Purple", rgb(175, 82, 222), rgb(191, 90, 242)),
    ("Pink", rgb(255, 45, 85), rgb(255, 55, 95)),
    ("Teal", rgb(30, 165, 190), rgb(64, 200, 224)),
    ("Indigo", rgb(88, 86, 214), rgb(110, 108, 240)),
    ("Brown", rgb(162, 132, 94), rgb(182, 152, 114)),
    ("Graphite", rgb(110, 110, 115), rgb(160, 160, 166)),
];

const ID: u32 = 0x11_0000;
const ID_FORM: u32 = ID;
const ID_COLOUR: u32 = ID + 0x100;
const ID_TOGGLE: u32 = ID + 0x200;
const ID_DELETE: u32 = ID + 0x201;
const ID_GRID: u32 = ID + 0x202;
const ID_EQUAL: u32 = ID + 0x203;
const ID_NEXT: u32 = ID + 0x204;
const ID_PREV: u32 = ID + 0x205;

pub const PARAM_MIN: f64 = -10.0;
pub const PARAM_MAX: f64 = 10.0;

pub fn colour(i: usize) -> u32 {
    let c = COLOURS[i % COLOURS.len()];
    if theme::dark() { c.2 } else { c.1 }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Field {
    Eq(usize),
    From(usize),
    To(usize),
    Name,
}

pub struct Entry {
    pub text: String,
    pub colour: usize,
    pub shown: bool,
    pub from: String,
    pub to: String,
    pub parsed: Result<Equation, String>,
    pub range: Result<(f64, f64), String>,
}

impl Entry {
    fn new(text: &str, colour: usize) -> Entry {
        let mut e = Entry { text: text.to_string(), colour, shown: true, from: String::new(), to: String::new(), parsed: Err(String::new()), range: Ok((0.0, 1.0)) };
        e.reparse();
        e
    }

    pub fn form(&self) -> Option<Form> {
        self.parsed.as_ref().ok().map(|e| e.form)
    }

    fn reparse(&mut self) {
        self.parsed = equation::parse(&self.text);
        if self.form().is_some_and(|f| f.ranged()) && self.from.trim().is_empty() && self.to.trim().is_empty() {
            self.from = String::from("0");
            self.to = String::from("2pi");
        }
        self.range = match (expr::constant(&self.from), expr::constant(&self.to)) {
            (Ok(a), Ok(b)) if a != b => Ok((a, b)),
            (Ok(_), Ok(_)) => Err(String::from("The range is empty")),
            (Err(e), _) | (_, Err(e)) => Err(e.message),
        };
    }

    pub fn error(&self) -> Option<String> {
        match (&self.parsed, &self.range) {
            (Err(e), _) => Some(e.clone()),
            (Ok(eq), Err(e)) if eq.form.ranged() => Some(format!("Range: {e}")),
            _ => None,
        }
    }

    pub fn drawable(&self) -> Option<(&Equation, (f64, f64))> {
        let eq = self.parsed.as_ref().ok()?;
        let r = if eq.form.ranged() { *self.range.as_ref().ok()? } else { (0.0, 0.0) };
        Some((eq, r))
    }
}

pub struct Edit {
    pub field: Field,
    pub caret: usize,
    pub before: String,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Popup {
    Add,
    Colour(usize),
}

pub enum Sheet {
    Save { name: String, then_close: bool },
    Open { files: Vec<PathBuf>, picked: Option<usize> },
}

#[derive(Clone, Copy)]
pub enum Drag {
    None,
    Pan { x: i32, y: i32, view: View, moved: bool },
    Slider(usize),
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Hit {
    Add,
    Remove,
    Fit,
    Copy,
    Export,
    Row(usize),
    Check(usize),
    Well(usize),
    Field(Field),
    Slider(usize),
    AddForm(Form),
    Swatch(usize),
    SheetOk,
    SheetCancel,
    SheetFile(usize),
    Popup,
    Sheet,
    List,
}

#[derive(Clone, Copy)]
pub struct Snap {
    pub entry: usize,
    pub px: f64,
    pub py: f64,
    pub x: f64,
    pub y: f64,
}

#[derive(Clone, Copy, PartialEq)]
pub struct Key2 {
    pub generation: u64,
    pub view: View,
    pub w: i32,
    pub h: i32,
    pub params: [f64; 3],
    pub dark: bool,
    pub grid: bool,
    pub scale: f32,
}

pub struct Cache {
    pub key: Key2,
    pub layer: Surface,
    pub lines: Vec<(usize, Vec<Line>)>,
}

#[derive(Clone, Copy, Default)]
pub struct Layout {
    pub w: i32,
    pub h: i32,
    pub toolbar: Rect,
    pub sidebar: Rect,
    pub plot: Rect,
    pub list: Rect,
    pub params: Rect,
}

#[derive(Clone, Copy, PartialEq, PartialOrd)]
enum Dirty {
    None,
    Plot,
    Full,
}

pub struct App {
    pub entries: Vec<Entry>,
    pub selected: Option<usize>,
    pub edit: Option<Edit>,
    pub params: [f64; 3],
    pub view: View,
    pub view_ready: bool,
    pub pending: Option<((f64, f64), (f64, f64))>,
    pub grid: bool,
    pub path: Option<PathBuf>,
    pub modified: bool,
    pub popup: Option<Popup>,
    pub sheet: Option<Sheet>,
    pub drag: Drag,
    pub hover: Option<(i32, i32)>,
    pub snap: Option<Snap>,
    pub toast: Option<(String, u64)>,
    pub hits: Vec<(Rect, Hit)>,
    pub scroll: i32,
    pub cache: Option<Cache>,
    pub generation: u64,
    pub layout: Layout,
    pub m: M,
    pub logged: String,
    pub mouse: (i32, i32),
}

fn load_fonts() -> bool {
    let mut sources: Vec<&'static [u8]> = Vec::new();
    for name in FONTS {
        match fs::read(format!("{FONT_DIR}{name}")) {
            Ok(b) => sources.push(Box::leak(b.into_boxed_slice())),
            Err(_) => return false,
        }
    }
    font::install(&sources);
    true
}

fn home() -> PathBuf {
    PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| String::from("/")))
}

fn read_desktop() -> bool {
    let Ok(text) = fs::read_to_string("/proc/bramble/desktop") else { return false };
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
    changed
}

fn chars(s: &str) -> usize {
    s.chars().count()
}

fn byte_at(s: &str, i: usize) -> usize {
    s.char_indices().nth(i).map_or(s.len(), |(b, _)| b)
}

fn unique(dir: &Path, stem: &str, ext: &str) -> PathBuf {
    for n in 1.. {
        let name = if n == 1 { format!("{stem}.{ext}") } else { format!("{stem} {n}.{ext}") };
        let p = dir.join(name);
        if !p.exists() {
            return p;
        }
    }
    dir.join(format!("{stem}.{ext}"))
}

fn tidy_name(name: &str) -> String {
    let n: String = name.trim().chars().filter(|c| *c != '/' && !c.is_control()).collect();
    let n = n.strip_suffix(".grapher").unwrap_or(&n).trim().to_string();
    if n.is_empty() { String::from("Untitled") } else { n }
}

impl App {
    fn new() -> App {
        let mut a = App {
            entries: Vec::new(),
            selected: None,
            edit: None,
            params: [1.0, 1.0, 1.0],
            view: View::new(0.0, 0.0, 0.025),
            view_ready: false,
            pending: None,
            grid: true,
            path: None,
            modified: false,
            popup: None,
            sheet: None,
            drag: Drag::None,
            hover: None,
            snap: None,
            toast: None,
            hits: Vec::new(),
            scroll: 0,
            cache: None,
            generation: 1,
            layout: Layout::default(),
            m: M::scaled(1.0),
            logged: String::new(),
            mouse: (-1, -1),
        };
        a.entries.push(Entry::new("y = sin(x)", 0));
        a
    }

    pub fn name(&self) -> String {
        self.path.as_ref().and_then(|p| p.file_stem()).map_or_else(|| String::from("Untitled"), |s| s.to_string_lossy().into_owned())
    }

    fn title(&self) -> String {
        if self.modified { format!("{} \u{2014} Edited", self.name()) } else { self.name() }
    }

    fn changed(&mut self) {
        self.generation += 1;
        self.modified = true;
        self.snap = None;
    }

    pub fn used_params(&self) -> Vec<usize> {
        let mut bits = 0;
        let editing = self.edit.as_ref().and_then(|e| if let Field::Eq(i) = e.field { Some((i, e.before.as_str())) } else { None });
        for (i, e) in self.entries.iter().enumerate() {
            match editing {
                Some((k, before)) if k == i => bits |= equation::parse(before).map_or(0, |eq| eq.params),
                _ => {
                    if let Ok(eq) = &e.parsed {
                        bits |= eq.params;
                    }
                }
            }
        }
        [5u32, 6, 7].iter().enumerate().filter(|(_, b)| bits & (1 << **b) != 0).map(|(i, _)| i).collect()
    }

    pub fn field_text(&self, f: Field) -> String {
        match f {
            Field::Eq(i) => self.entries.get(i).map(|e| e.text.clone()).unwrap_or_default(),
            Field::From(i) => self.entries.get(i).map(|e| e.from.clone()).unwrap_or_default(),
            Field::To(i) => self.entries.get(i).map(|e| e.to.clone()).unwrap_or_default(),
            Field::Name => match &self.sheet {
                Some(Sheet::Save { name, .. }) => name.clone(),
                _ => String::new(),
            },
        }
    }

    fn set_field(&mut self, f: Field, text: String) {
        match f {
            Field::Eq(i) | Field::From(i) | Field::To(i) => {
                let Some(e) = self.entries.get_mut(i) else { return };
                match f {
                    Field::Eq(_) => e.text = text,
                    Field::From(_) => e.from = text,
                    _ => e.to = text,
                }
                e.reparse();
                self.changed();
            }
            Field::Name => {
                if let Some(Sheet::Save { name, .. }) = &mut self.sheet {
                    *name = text;
                }
            }
        }
    }

    pub fn begin_edit(&mut self, f: Field, caret: Option<usize>) {
        if self.edit.as_ref().is_some_and(|e| e.field == f) {
            if let (Some(e), Some(c)) = (&mut self.edit, caret) {
                e.caret = c;
            }
            return;
        }
        self.end_edit(true);
        let text = self.field_text(f);
        let caret = caret.unwrap_or(chars(&text)).min(chars(&text));
        if let Field::Eq(i) | Field::From(i) | Field::To(i) = f {
            self.selected = Some(i);
        }
        self.edit = Some(Edit { field: f, caret, before: text });
    }

    pub fn end_edit(&mut self, keep: bool) {
        let Some(e) = self.edit.take() else { return };
        if !keep {
            self.set_field(e.field, e.before);
        }
    }

    fn edit_key(&mut self, key: Key, mods: u32) -> bool {
        let Some(ed) = &self.edit else { return false };
        let (field, caret) = (ed.field, ed.caret);
        let mut text = self.field_text(field);
        let n = chars(&text);
        let mut caret = caret.min(n);
        match key {
            Key::Char(c) if !c.is_control() => {
                text.insert(byte_at(&text, caret), c);
                caret += 1;
            }
            Key::Back if caret > 0 => {
                let b = byte_at(&text, caret - 1);
                text.remove(b);
                caret -= 1;
            }
            Key::Delete if caret < n => {
                let b = byte_at(&text, caret);
                text.remove(b);
            }
            Key::Left => caret = caret.saturating_sub(1),
            Key::Right => caret = (caret + 1).min(n),
            Key::Home | Key::Up if matches!(field, Field::Name) || key == Key::Home => caret = 0,
            Key::End => caret = n,
            Key::Esc => {
                if field == Field::Name {
                    self.sheet = None;
                    self.edit = None;
                } else {
                    self.end_edit(false);
                }
                return true;
            }
            Key::Enter => {
                if field == Field::Name {
                    self.sheet_ok();
                } else {
                    self.end_edit(true);
                }
                return true;
            }
            Key::Tab => {
                self.tab(mods & SHIFT != 0);
                return true;
            }
            Key::Up | Key::Down => {
                if let Field::Eq(i) = field {
                    let j = if key == Key::Up { i.checked_sub(1) } else { Some(i + 1).filter(|j| *j < self.entries.len()) };
                    if let Some(j) = j {
                        self.begin_edit(Field::Eq(j), None);
                    }
                }
                return true;
            }
            _ => return true,
        }
        if text != self.field_text(field) {
            self.set_field(field, text);
        }
        if let Some(ed) = &mut self.edit {
            ed.caret = caret;
        }
        true
    }

    fn fields(&self) -> Vec<Field> {
        let mut v = Vec::new();
        for (i, e) in self.entries.iter().enumerate() {
            v.push(Field::Eq(i));
            if e.form().is_some_and(|f| f.ranged()) {
                v.push(Field::From(i));
                v.push(Field::To(i));
            }
        }
        v
    }

    fn tab(&mut self, back: bool) {
        let Some(cur) = self.edit.as_ref().map(|e| e.field) else { return };
        if cur == Field::Name {
            return;
        }
        let all = self.fields();
        let Some(k) = all.iter().position(|f| *f == cur) else { return };
        let next = if back { (k + all.len() - 1) % all.len() } else { (k + 1) % all.len() };
        self.begin_edit(all[next], None);
    }

    pub fn add(&mut self, form: Form) {
        self.end_edit(true);
        let used: Vec<usize> = self.entries.iter().map(|e| e.colour).collect();
        let colour = (0..COLOURS.len()).find(|c| !used.contains(c)).unwrap_or(self.entries.len() % COLOURS.len());
        let mut e = Entry::new(form.template(), colour);
        if form.ranged() {
            e.from = String::from("0");
            e.to = String::from("2pi");
            e.reparse();
        }
        self.entries.push(e);
        let i = self.entries.len() - 1;
        self.changed();
        self.popup = None;
        self.begin_edit(Field::Eq(i), None);
        self.reveal(i);
        println!("grapher: added {:?} equation {}", form, i + 1);
    }

    fn add_text(&mut self, text: &str) {
        self.end_edit(true);
        let used: Vec<usize> = self.entries.iter().map(|e| e.colour).collect();
        let colour = (0..COLOURS.len()).find(|c| !used.contains(c)).unwrap_or(self.entries.len() % COLOURS.len());
        self.entries.push(Entry::new(text, colour));
        self.selected = Some(self.entries.len() - 1);
        self.changed();
    }

    fn remove(&mut self) {
        let Some(i) = self.selected.filter(|i| *i < self.entries.len()) else { return };
        self.edit = None;
        self.entries.remove(i);
        self.selected = if self.entries.is_empty() { None } else { Some(i.min(self.entries.len() - 1)) };
        self.popup = None;
        self.changed();
    }

    fn reveal(&mut self, _i: usize) {
        self.scroll = i32::MAX;
    }

    fn toggle(&mut self, i: usize) {
        if let Some(e) = self.entries.get_mut(i) {
            e.shown = !e.shown;
            self.changed();
        }
    }

    fn set_colour(&mut self, i: usize, c: usize) {
        if let Some(e) = self.entries.get_mut(i) {
            e.colour = c;
            self.changed();
        }
        self.popup = None;
    }

    pub fn toast(&mut self, text: impl Into<String>) {
        self.toast = Some((text.into(), monotonic_us() + 2_600_000));
    }

    fn plot_size(&self) -> (f64, f64) {
        (self.layout.plot.w.max(1) as f64, self.layout.plot.h.max(1) as f64)
    }

    fn reset_view(&mut self) {
        let (w, _) = self.plot_size();
        self.view = View::new(0.0, 0.0, 20.0 / w);
        self.snap = None;
    }

    fn zoom(&mut self, k: f64) {
        let (w, h) = self.plot_size();
        self.view.zoom(k, w / 2.0, h / 2.0, w, h);
        self.snap = None;
    }

    fn equalize(&mut self) {
        let u = (self.view.ux * self.view.uy).sqrt();
        self.view.ux = u;
        self.view.uy = u;
    }

    pub fn fit(&mut self) {
        let (w, h) = self.plot_size();
        let mut xb: Option<(f64, f64)> = None;
        let mut yb: Option<(f64, f64)> = None;
        let mut closed: Option<Bounds> = None;
        let join = |a: Option<(f64, f64)>, lo: f64, hi: f64| Some(a.map_or((lo, hi), |(x, y)| (x.min(lo), y.max(hi))));
        for e in self.entries.iter().filter(|e| e.shown) {
            let Some((eq, range)) = e.drawable() else { continue };
            let Some(b): Option<Bounds> = plot::bounds(eq, self.params, &self.view, w, h, range) else { continue };
            match eq.form {
                Form::Function => yb = join(yb, b.y0, b.y1),
                Form::Inverse => xb = join(xb, b.x0, b.x1),
                _ => closed = Some(closed.map_or(b, |c| c.union(b))),
            }
        }
        let pad = |r: (f64, f64)| {
            let s = r.1 - r.0;
            let s = if s.abs() < 1e-9 { r.0.abs().max(1.0) } else { s };
            let mid = (r.0 + r.1) / 2.0;
            let half = s * 0.54;
            (mid - half, mid + half)
        };
        let (vx, vy) = (self.view.x_range(w), self.view.y_range(h));
        let (x, y) = if let Some(c) = closed {
            let (x, y) = (pad((c.x0, c.x1)), pad((c.y0, c.y1)));
            let u = ((x.1 - x.0) / w).max((y.1 - y.0) / h).max(1e-12);
            self.view = View { cx: (x.0 + x.1) / 2.0, cy: (y.0 + y.1) / 2.0, ux: u, uy: u };
            (self.view.x_range(w), self.view.y_range(h))
        } else if xb.is_some() || yb.is_some() {
            let x = xb.map_or(vx, |b| {
                let b = pad(b);
                if yb.is_some() { (vx.0.min(b.0), vx.1.max(b.1)) } else { b }
            });
            let y = yb.map_or(vy, |b| {
                let b = pad(b);
                if xb.is_some() { (vy.0.min(b.0), vy.1.max(b.1)) } else { b }
            });
            self.view = View::from_ranges(x.0, x.1, y.0, y.1, w, h);
            (x, y)
        } else {
            self.toast("Nothing to fit");
            return;
        };
        self.snap = None;
        println!("grapher: fit x {:.4} to {:.4}, y {:.4} to {:.4}", x.0, x.1, y.0, y.1);
    }

    fn copy(&mut self, all: bool) {
        let text = match self.selected.filter(|_| !all).and_then(|i| self.entries.get(i)) {
            Some(e) => e.text.clone(),
            None => self.entries.iter().map(|e| e.text.clone()).collect::<Vec<_>>().join("\n"),
        };
        if text.trim().is_empty() {
            self.toast("Nothing to copy");
            return;
        }
        window::set_clipboard(&text);
        let lines = text.lines().count();
        self.toast(if lines == 1 { String::from("Copied the equation") } else { format!("Copied {lines} equations") });
        println!("grapher: copied {text:?}");
    }

    fn paste(&mut self) {
        let clip = window::clipboard();
        if self.edit.is_some() {
            let line = clip.lines().next().unwrap_or("").to_string();
            for c in line.chars() {
                self.edit_key(Key::Char(c), 0);
            }
            return;
        }
        let mut n = 0;
        for line in clip.lines().map(str::trim).filter(|l| !l.is_empty()).take(50) {
            self.add_text(line);
            n += 1;
        }
        if n == 0 {
            self.toast("The clipboard has no equations");
        }
    }

    fn to_doc(&self) -> doc::Doc {
        let (w, h) = self.plot_size();
        doc::Doc {
            entries: self
                .entries
                .iter()
                .map(|e| doc::Entry {
                    text: e.text.clone(),
                    colour: COLOURS[e.colour % COLOURS.len()].0.to_string(),
                    shown: e.shown,
                    from: if e.form().is_some_and(|f| f.ranged()) { e.from.clone() } else { String::new() },
                    to: if e.form().is_some_and(|f| f.ranged()) { e.to.clone() } else { String::new() },
                })
                .collect(),
            x: Some(self.view.x_range(w)),
            y: Some(self.view.y_range(h)),
            params: self.params,
            grid: self.grid,
        }
    }

    fn write(&mut self, path: PathBuf) -> bool {
        if let Some(dir) = path.parent() {
            let _ = fs::create_dir_all(dir);
        }
        match fs::write(&path, doc::to_text(&self.to_doc())) {
            Ok(()) => {
                println!("grapher: saved {}", path.display());
                self.path = Some(path);
                self.modified = false;
                self.toast(format!("Saved {}", self.name()));
                true
            }
            Err(e) => {
                self.toast(format!("Could not save: {e}"));
                false
            }
        }
    }

    fn save(&mut self, ask: bool) {
        self.end_edit(true);
        match (&self.path, ask) {
            (Some(p), false) => {
                let p = p.clone();
                self.write(p);
            }
            _ => self.open_save_sheet(false),
        }
    }

    fn open_save_sheet(&mut self, then_close: bool) {
        self.end_edit(true);
        self.popup = None;
        let name = self.name();
        self.sheet = Some(Sheet::Save { name: name.clone(), then_close });
        self.edit = Some(Edit { field: Field::Name, caret: chars(&name), before: name });
    }

    fn open_sheet(&mut self) {
        self.end_edit(true);
        self.popup = None;
        let mut files = Vec::new();
        let h = home();
        for dir in [h.join("Documents"), h.join("Desktop"), h.clone()] {
            let Ok(rd) = fs::read_dir(&dir) else { continue };
            let mut found: Vec<PathBuf> = rd.filter_map(|e| e.ok()).map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x.eq_ignore_ascii_case("grapher"))).collect();
            found.sort();
            files.extend(found);
        }
        let picked = (!files.is_empty()).then_some(0);
        self.sheet = Some(Sheet::Open { files, picked });
    }

    fn sheet_ok(&mut self) -> bool {
        match self.sheet.take() {
            Some(Sheet::Save { name, then_close }) => {
                self.edit = None;
                let file = format!("{}.grapher", tidy_name(&name));
                let path = home().join("Documents").join(file);
                let ok = self.write(path);
                ok && then_close
            }
            Some(Sheet::Open { files, picked }) => {
                if let Some(p) = picked.and_then(|i| files.get(i)) {
                    let p = p.clone();
                    self.load(&p);
                }
                false
            }
            None => false,
        }
    }

    pub fn load(&mut self, path: &Path) {
        let text = match fs::read_to_string(path) {
            Ok(t) => t,
            Err(e) => {
                self.toast(format!("Could not open {}: {e}", path.display()));
                return;
            }
        };
        let d = match doc::from_text(&text) {
            Ok(d) => d,
            Err(e) => {
                self.toast(e);
                return;
            }
        };
        self.end_edit(true);
        self.entries = d
            .entries
            .iter()
            .enumerate()
            .map(|(i, e)| {
                let c = COLOURS.iter().position(|c| c.0.eq_ignore_ascii_case(e.colour.trim())).unwrap_or(i % COLOURS.len());
                let mut n = Entry { text: e.text.clone(), colour: c, shown: e.shown, from: e.from.clone(), to: e.to.clone(), parsed: Err(String::new()), range: Ok((0.0, 1.0)) };
                n.reparse();
                n
            })
            .collect();
        self.params = d.params.map(|v| v.clamp(PARAM_MIN, PARAM_MAX));
        self.grid = d.grid;
        self.selected = None;
        self.popup = None;
        self.sheet = None;
        self.scroll = 0;
        if let (Some(x), Some(y)) = (d.x, d.y) {
            if self.view_ready {
                let (w, h) = self.plot_size();
                self.view = View::from_ranges(x.0, x.1, y.0, y.1, w, h);
            } else {
                self.pending = Some((x, y));
            }
        }
        self.path = Some(path.to_path_buf());
        self.generation += 1;
        self.modified = false;
        self.snap = None;
        println!("grapher: opened {} with {} equations", path.display(), self.entries.len());
    }

    fn export(&mut self) {
        let Some(c) = &self.cache else {
            self.toast("Nothing to export yet");
            return;
        };
        let data = png::encode(c.layer.w as u32, c.layer.h as u32, &c.layer.px);
        let path = unique(&home(), &self.name(), "png");
        match fs::write(&path, &data) {
            Ok(()) => {
                println!("grapher: exported {} ({}x{}, {} bytes)", path.display(), c.layer.w, c.layer.h, data.len());
                let shown = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                self.toast(format!("Exported {shown} to your home folder"));
            }
            Err(e) => self.toast(format!("Could not export: {e}")),
        }
    }

    fn save_on_close(&mut self) {
        self.end_edit(true);
        if !self.modified {
            return;
        }
        let path = self.path.clone().unwrap_or_else(|| {
            let dir = home().join("Documents");
            let _ = fs::create_dir_all(&dir);
            unique(&dir, "Untitled", "grapher")
        });
        self.write(path);
    }

    fn hit(&self, x: i32, y: i32) -> Option<Hit> {
        self.hits.iter().rev().find(|(r, _)| r.contains(x, y)).map(|(_, h)| *h)
    }

    fn snap_at(&mut self, x: i32, y: i32) {
        self.snap = None;
        let p = self.layout.plot;
        let Some(c) = &self.cache else { return };
        let (lx, ly) = ((x - p.x) as f64, (y - p.y) as f64);
        let mut best: Option<(f64, usize, (f64, f64))> = None;
        for (i, lines) in &c.lines {
            if let Some((d, pt)) = plot::nearest(lines, lx, ly)
                && best.is_none_or(|b| d < b.0)
            {
                best = Some((d, *i, pt));
            }
        }
        let Some((d, i, (px, py))) = best else { return };
        if d > self.m.f(12.0) as f64 {
            return;
        }
        let (w, h) = (p.w as f64, p.h as f64);
        let (mut dx, mut dy) = self.view.data(px, py, w, h);
        let (mut spx, mut spy) = (px, py);
        if let Some(Ok(eq)) = self.entries.get(i).map(|e| &e.parsed) {
            let mut v = [0.0; expr::SLOTS];
            v[expr::A] = self.params[0];
            v[expr::B] = self.params[1];
            v[expr::C] = self.params[2];
            match eq.form {
                Form::Function => {
                    v[expr::X] = dx;
                    let fy = eq.progs[0].eval(&v);
                    if fy.is_finite() {
                        dy = fy;
                        spy = self.view.px(dx, dy, w, h).1;
                    }
                }
                Form::Inverse => {
                    v[expr::Y] = dy;
                    let fx = eq.progs[0].eval(&v);
                    if fx.is_finite() {
                        dx = fx;
                        spx = self.view.px(dx, dy, w, h).0;
                    }
                }
                _ => {}
            }
        }
        self.snap = Some(Snap { entry: i, px: spx, py: spy, x: dx, y: dy });
    }

    fn set_param(&mut self, k: usize, x: i32) {
        let Some(track) = self.slider_track(k) else { return };
        let t = ((x - track.x) as f64 / track.w.max(1) as f64).clamp(0.0, 1.0);
        let v = PARAM_MIN + t * (PARAM_MAX - PARAM_MIN);
        let v = (v * 20.0).round() / 20.0;
        if v != self.params[k] {
            self.params[k] = v;
            self.modified = true;
            self.snap = None;
        }
    }

    fn slider_track(&self, k: usize) -> Option<Rect> {
        self.hits.iter().find(|(_, h)| *h == Hit::Slider(k)).map(|(r, _)| draw::track_of(&self.m, *r))
    }

    fn down(&mut self, x: i32, y: i32, clicks: u8, mods: u32) -> Dirty {
        let hit = self.hit(x, y);
        if self.sheet.is_some() {
            match hit {
                Some(Hit::SheetOk) => {
                    if self.sheet_ok() {
                        return Dirty::Full;
                    }
                }
                Some(Hit::SheetCancel) => {
                    self.sheet = None;
                    self.edit = None;
                }
                Some(Hit::SheetFile(i)) => {
                    if let Some(Sheet::Open { picked, .. }) = &mut self.sheet {
                        *picked = Some(i);
                    }
                    if clicks >= 2 {
                        self.sheet_ok();
                    }
                }
                Some(Hit::Field(Field::Name)) => {
                    let caret = draw::caret_at(self, Field::Name, x);
                    self.begin_edit(Field::Name, caret);
                }
                _ => return Dirty::None,
            }
            return Dirty::Full;
        }
        if let Some(p) = self.popup {
            match hit {
                Some(Hit::AddForm(f)) => self.add(f),
                Some(Hit::Swatch(c)) => {
                    if let Popup::Colour(i) = p {
                        self.set_colour(i, c);
                    }
                }
                Some(Hit::Popup) => return Dirty::None,
                _ => self.popup = None,
            }
            return Dirty::Full;
        }
        match hit {
            Some(Hit::Add) => {
                self.end_edit(true);
                self.popup = Some(Popup::Add);
            }
            Some(Hit::Remove) => self.remove(),
            Some(Hit::Fit) => {
                self.end_edit(true);
                self.fit();
            }
            Some(Hit::Copy) => self.copy(false),
            Some(Hit::Export) => {
                self.end_edit(true);
                self.export();
            }
            Some(Hit::Check(i)) => self.toggle(i),
            Some(Hit::Well(i)) => {
                self.end_edit(true);
                self.selected = Some(i);
                self.popup = Some(Popup::Colour(i));
            }
            Some(Hit::Field(f)) => {
                let caret = draw::caret_at(self, f, x);
                self.begin_edit(f, caret);
            }
            Some(Hit::Row(i)) => {
                self.end_edit(true);
                self.selected = Some(i);
                if clicks >= 2 {
                    self.begin_edit(Field::Eq(i), None);
                }
            }
            Some(Hit::Slider(k)) => {
                self.end_edit(true);
                self.drag = Drag::Slider(k);
                self.set_param(k, x);
            }
            Some(Hit::List) => {
                self.end_edit(true);
                self.selected = None;
            }
            _ if self.layout.plot.contains(x, y) => {
                self.end_edit(true);
                let _ = mods;
                self.drag = Drag::Pan { x, y, view: self.view, moved: false };
                return Dirty::Full;
            }
            _ => return Dirty::None,
        }
        Dirty::Full
    }

    fn moved(&mut self, x: i32, y: i32, held: bool) -> Dirty {
        match self.drag {
            Drag::Pan { x: sx, y: sy, view, .. } if held => {
                self.view = View { cx: view.cx - (x - sx) as f64 * view.ux, cy: view.cy + (y - sy) as f64 * view.uy, ..view };
                self.drag = Drag::Pan { x: sx, y: sy, view, moved: true };
                self.hover = Some((x, y));
                self.snap = None;
                return Dirty::Plot;
            }
            Drag::Slider(k) if held => {
                self.set_param(k, x);
                return Dirty::Full;
            }
            _ => {}
        }
        self.mouse = (x, y);
        if self.popup == Some(Popup::Add) {
            return Dirty::Full;
        }
        let inside = self.layout.plot.contains(x, y) && self.popup.is_none() && self.sheet.is_none();
        let before = (self.hover, self.snap.map(|s| (s.entry, s.px, s.py)));
        if inside {
            self.hover = Some((x, y));
            self.snap_at(x, y);
        } else {
            self.hover = None;
            self.snap = None;
        }
        if before == (self.hover, self.snap.map(|s| (s.entry, s.px, s.py))) { Dirty::None } else { Dirty::Plot }
    }

    fn up(&mut self) -> Dirty {
        let d = match self.drag {
            Drag::Pan { moved: true, .. } => {
                self.modified = true;
                Dirty::Full
            }
            Drag::Slider(_) => Dirty::Full,
            _ => Dirty::None,
        };
        self.drag = Drag::None;
        d
    }

    fn wheel(&mut self, x: i32, y: i32, dy: i32) -> Dirty {
        if self.sheet.is_some() || self.popup.is_some() {
            return Dirty::None;
        }
        let p = self.layout.plot;
        if p.contains(x, y) {
            let (w, h) = (p.w as f64, p.h as f64);
            let k = 1.2f64.powi(-dy.clamp(-6, 6));
            self.view.zoom(k, (x - p.x) as f64, (y - p.y) as f64, w, h);
            self.modified = true;
            self.hover = Some((x, y));
            self.snap = None;
            return Dirty::Plot;
        }
        if self.layout.list.contains(x, y) {
            self.scroll = (self.scroll - dy * self.m.p(30.0)).max(0);
            return Dirty::Full;
        }
        Dirty::None
    }

    fn key(&mut self, key: Key, mods: u32) -> Dirty {
        if mods & CMD != 0 {
            return self.command(key, mods);
        }
        if let Some(Sheet::Open { files, picked }) = &mut self.sheet {
            match key {
                Key::Up => *picked = picked.map(|p| p.saturating_sub(1)),
                Key::Down => *picked = picked.map(|p| (p + 1).min(files.len().saturating_sub(1))),
                Key::Enter => {
                    self.sheet_ok();
                }
                Key::Esc => self.sheet = None,
                _ => return Dirty::None,
            }
            return Dirty::Full;
        }
        if self.edit.is_some() {
            self.edit_key(key, mods);
            return Dirty::Full;
        }
        if self.popup.is_some() {
            if key == Key::Esc {
                self.popup = None;
                return Dirty::Full;
            }
            return Dirty::None;
        }
        let n = self.entries.len();
        match key {
            Key::Up => self.selected = (n > 0).then(|| self.selected.map_or(n - 1, |s| s.saturating_sub(1))),
            Key::Down => self.selected = (n > 0).then(|| self.selected.map_or(0, |s| (s + 1).min(n - 1))),
            Key::Enter => {
                if let Some(i) = self.selected {
                    self.begin_edit(Field::Eq(i), None);
                } else {
                    self.add(Form::Function);
                }
            }
            Key::Back | Key::Delete => self.remove(),
            Key::Esc => self.selected = None,
            Key::Char(' ') => {
                if let Some(i) = self.selected {
                    self.toggle(i);
                }
            }
            Key::Char('+' | '=') => self.zoom(1.0 / 1.5),
            Key::Char('-') => self.zoom(1.5),
            Key::Left | Key::Right => {
                let (w, _) = self.plot_size();
                self.view.cx += if key == Key::Left { -0.1 } else { 0.1 } * w * self.view.ux;
                self.snap = None;
            }
            Key::Char(c) if c.is_alphanumeric() || "(".contains(c) => {
                self.add(Form::Implicit);
                if let Some(e) = self.entries.last_mut() {
                    e.text.clear();
                }
                self.edit_key(Key::Char(c), 0);
            }
            _ => return Dirty::None,
        }
        Dirty::Full
    }

    fn command(&mut self, key: Key, _mods: u32) -> Dirty {
        let Key::Char(c) = key else { return Dirty::None };
        match c {
            'o' => self.open_sheet(),
            's' => self.save(false),
            'S' => self.save(true),
            'e' => {
                self.end_edit(true);
                self.export();
            }
            'c' => self.copy(false),
            'C' => self.copy(true),
            'v' => self.paste(),
            'n' => self.add(Form::Function),
            'f' => {
                self.end_edit(true);
                self.fit();
            }
            '=' | '+' => self.zoom(1.0 / 1.5),
            '-' => self.zoom(1.5),
            'r' => self.reset_view(),
            _ => return Dirty::None,
        }
        Dirty::Full
    }

    fn menu(&mut self, id: u32) -> Dirty {
        match id {
            _ if (ID_FORM..ID_FORM + 5).contains(&id) => self.add(Form::ALL[(id - ID_FORM) as usize]),
            _ if (ID_COLOUR..ID_COLOUR + COLOURS.len() as u32).contains(&id) => {
                if let Some(i) = self.selected {
                    self.set_colour(i, (id - ID_COLOUR) as usize);
                }
            }
            ID_TOGGLE => {
                if let Some(i) = self.selected {
                    self.toggle(i);
                }
            }
            ID_DELETE => self.remove(),
            ID_GRID => {
                self.grid = !self.grid;
                self.modified = true;
            }
            ID_EQUAL => self.equalize(),
            ID_NEXT | ID_PREV => {
                let n = self.entries.len();
                if n > 0 {
                    self.end_edit(true);
                    let s = self.selected.unwrap_or(0);
                    self.selected = Some(if id == ID_NEXT { (s + 1) % n } else { (s + n - 1) % n });
                }
            }
            _ => return Dirty::None,
        }
        Dirty::Full
    }

    fn tick(&mut self) -> Dirty {
        let mut d = Dirty::None;
        if read_desktop() {
            d = Dirty::Full;
        }
        if let Some((_, until)) = &self.toast
            && monotonic_us() >= *until
        {
            self.toast = None;
            d = Dirty::Full;
        }
        d
    }

    fn timeout(&self) -> i64 {
        match &self.toast {
            Some((_, until)) => ((until.saturating_sub(monotonic_us())) / 1000).clamp(20, 1000) as i64,
            None => 1000,
        }
    }

    fn menus(&self) -> Vec<Menu> {
        let sel = self.selected.and_then(|i| self.entries.get(i));
        let mut eq = vec![
            MenuItem::key("New Function of x", 'n'),
            MenuItem::new("New Function of y", ID_FORM + 1),
            MenuItem::new("New Polar Curve", ID_FORM + 2),
            MenuItem::new("New Parametric Curve", ID_FORM + 3),
            MenuItem::new("New Implicit Curve", ID_FORM + 4),
            MenuItem::separator(),
            MenuItem::new(if sel.is_some_and(|e| !e.shown) { "Show Equation" } else { "Hide Equation" }, ID_TOGGLE).enabled(sel.is_some()),
            MenuItem::new("Delete Equation", ID_DELETE).enabled(sel.is_some()),
            MenuItem::separator(),
            MenuItem::new("Select Previous", ID_PREV).enabled(!self.entries.is_empty()),
            MenuItem::new("Select Next", ID_NEXT).enabled(!self.entries.is_empty()),
            MenuItem::separator(),
        ];
        for (i, c) in COLOURS.iter().enumerate() {
            eq.push(MenuItem::new(c.0, ID_COLOUR + i as u32).enabled(sel.is_some()).checked(sel.is_some_and(|e| e.colour == i)));
        }
        vec![
            Menu::new(
                "File",
                vec![
                    MenuItem::key("Open…", 'o'),
                    MenuItem::separator(),
                    MenuItem::key("Save", 's'),
                    MenuItem::key("Save As…", 'S'),
                    MenuItem::key("Export PNG", 'e'),
                    MenuItem::separator(),
                    MenuItem::key("Close", 'w'),
                ],
            ),
            Menu::new(
                "Edit",
                vec![
                    MenuItem::key("Copy Equation", 'c').enabled(!self.entries.is_empty()),
                    MenuItem::key("Copy All Equations", 'C').enabled(!self.entries.is_empty()),
                    MenuItem::key("Paste", 'v'),
                ],
            ),
            Menu::new("Equation", eq),
            Menu::new(
                "View",
                vec![
                    MenuItem::key("Fit", 'f'),
                    MenuItem::key("Zoom In", '='),
                    MenuItem::key("Zoom Out", '-'),
                    MenuItem::key("Standard View", 'r'),
                    MenuItem::new("Equal Axes", ID_EQUAL),
                    MenuItem::separator(),
                    MenuItem::new("Show Grid", ID_GRID).checked(self.grid),
                ],
            ),
        ]
    }

    fn opened(&mut self, p: &str) {
        let path = PathBuf::from(p);
        let path = if path.is_absolute() { path } else { std::env::current_dir().unwrap_or_else(|_| home()).join(path) };
        if self.modified {
            self.save_on_close();
        }
        self.load(&path);
    }
}

fn render(win: &mut Window, app: &mut App, full: bool) {
    if win.screen.w <= 1 || win.screen.h <= 1 {
        return;
    }
    let m = M::scaled(win.scale);
    let mut s = Surface { w: win.screen.w, h: win.screen.h, px: std::mem::take(&mut win.screen.px) };
    let full = full || app.popup.is_some() || app.sheet.is_some() || app.cache.is_none();
    if full {
        draw::all(app, &mut s, &m);
    } else {
        draw::plot_only(app, &mut s, &m);
    }
    win.screen.px = s.px;
    if full {
        win.present();
    } else {
        let p = app.layout.plot;
        win.present_rect(p.x, p.y, p.w, p.h);
    }
}

fn main() {
    if !load_fonts() {
        eprintln!("grapher: cannot load the system fonts");
        std::process::exit(1);
    }
    read_desktop();
    let mut app = App::new();
    let mut win = match Window::open("Grapher", 900, 560) {
        Ok(w) => w,
        Err(e) => {
            eprintln!("grapher: cannot open a window ({e}); run it from the desktop");
            std::process::exit(1);
        }
    };
    if let Some(p) = std::env::args().nth(1).or_else(window::opened) {
        app.opened(&p);
    }
    win.accept_drops();
    let mut title = String::new();
    println!("grapher: opened in window {}", win.id);
    while win.open {
        win.set_menus(&app.menus());
        let want = app.title();
        if want != title {
            win.set_title(&want);
            title = want;
        }
        let Some(first) = win.next(app.timeout()) else {
            if app.tick() == Dirty::Full {
                render(&mut win, &mut app, true);
            }
            continue;
        };
        let mut dirty = Dirty::None;
        let mut quit = false;
        let mut next = Some(first);
        while let Some(e) = next {
            let d = match e {
                Event::Resize { w, h, .. } => {
                    println!("grapher: size {w}x{h}");
                    Dirty::Full
                }
                Event::Close => {
                    quit = true;
                    Dirty::None
                }
                Event::Focus(_) => {
                    read_desktop();
                    Dirty::Full
                }
                // Grapher draws when it is told to and on no timer of its own, so
                // being unseen costs it nothing it could save.
                Event::Shown(_) => Dirty::None,
                Event::Open | Event::Drop { .. } => {
                    let mut got = None;
                    while let Some(p) = window::opened() {
                        got = Some(p);
                    }
                    if let Some(p) = got {
                        app.opened(&p);
                    }
                    Dirty::Full
                }
                Event::Down { x, y, clicks, mods, .. } => app.down(x, y, clicks, mods),
                Event::Move { x, y, held } => app.moved(x, y, held),
                Event::Up { .. } => app.up(),
                Event::Wheel { x, y, dy } => app.wheel(x, y, dy),
                Event::Menu(id) if id >= ID => app.menu(id),
                Event::Menu(_) => match e.shortcut() {
                    Event::Key { key: Key::Char('w' | 'q'), mods } if mods & CMD != 0 => {
                        quit = true;
                        Dirty::None
                    }
                    Event::Key { key, mods } => app.key(key, mods),
                    _ => Dirty::None,
                },
                Event::Key { key: Key::Char('w' | 'q'), mods } if mods & CMD != 0 => {
                    quit = true;
                    Dirty::None
                }
                Event::Key { key, mods } => app.key(key, mods),
            };
            if d > dirty {
                dirty = d;
            }
            if quit {
                break;
            }
            next = win.next(0);
        }
        if quit {
            break;
        }
        if dirty == Dirty::None && app.tick() == Dirty::Full {
            dirty = Dirty::Full;
        }
        match dirty {
            Dirty::None => {}
            Dirty::Plot => render(&mut win, &mut app, false),
            Dirty::Full => render(&mut win, &mut app, true),
        }
    }
    app.save_on_close();
    win.close();
}
