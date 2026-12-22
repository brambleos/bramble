use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use bramble_gui::ui::{self, Fonts, Rect, rounded};
use bramble_gui::window::{ALT, CMD, CTRL, Event, FULL, Key, Menu, MenuItem, SHIFT, Window, clipboard, set_clipboard};
use bramble_gui::{Face, Screen, rgb};

const SAVE_MS: u128 = 800;
const UNDO_MAX: usize = 200;
const LIST_W: f32 = 260.0;
const BAR_H: f32 = 52.0;
const ROW_H: f32 = 62.0;
const HEAD_H: f32 = 32.0;
const SIDE: f32 = 30.0;
const TOP: f32 = 44.0;
const TITLE: f32 = 22.0;
const BODY: f32 = 14.5;

const GOLD: u32 = rgb(226, 166, 0);

const MONTHS: [&str; 12] = ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];
const DAYS: [&str; 7] = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];

struct Pal {
    ink: u32,
    soft: u32,
    dim: u32,
    hair: u32,
    bar: u32,
    list: u32,
    paper: u32,
    pick: u32,
    pick_off: u32,
    mark: u32,
    mark_off: u32,
    hover: u32,
    field: u32,
    icon: u32,
    icon_off: u32,
}

const LIGHT_PAL: Pal = Pal {
    ink: rgb(29, 29, 31),
    soft: rgb(88, 88, 92),
    dim: rgb(140, 140, 145),
    hair: rgb(226, 226, 228),
    bar: rgb(246, 246, 246),
    list: rgb(252, 252, 252),
    paper: rgb(255, 255, 255),
    pick: rgb(255, 222, 117),
    pick_off: rgb(226, 226, 228),
    mark: rgb(255, 232, 160),
    mark_off: rgb(222, 222, 226),
    hover: rgb(228, 228, 230),
    field: rgb(229, 229, 231),
    icon: rgb(104, 104, 110),
    icon_off: rgb(190, 190, 194),
};

const DARK_PAL: Pal = Pal {
    ink: rgb(236, 236, 238),
    soft: rgb(196, 196, 202),
    dim: rgb(142, 142, 148),
    hair: rgb(58, 58, 62),
    bar: rgb(40, 40, 43),
    list: rgb(34, 34, 36),
    paper: rgb(30, 30, 32),
    pick: rgb(132, 104, 30),
    pick_off: rgb(66, 66, 70),
    mark: rgb(112, 92, 40),
    mark_off: rgb(70, 70, 74),
    hover: rgb(54, 54, 58),
    field: rgb(56, 56, 60),
    icon: rgb(200, 200, 206),
    icon_off: rgb(98, 98, 104),
};

fn pal() -> &'static Pal {
    if ui::dark() { &DARK_PAL } else { &LIGHT_PAL }
}

struct Note {
    path: PathBuf,
    text: String,
    modified: u64,
    dirty: bool,
    on_disk: bool,
    cursor: usize,
    anchor: Option<usize>,
    scroll: i32,
}

impl Note {
    fn title(&self) -> String {
        self.text.lines().map(str::trim).find(|l| !l.is_empty()).map_or_else(|| String::from("New Note"), String::from)
    }

    fn preview(&self) -> String {
        let mut lines = self.text.lines().map(str::trim).filter(|l| !l.is_empty());
        lines.next();
        lines.next().map_or_else(|| String::from("No additional text"), String::from)
    }

    fn range(&self) -> Option<(usize, usize)> {
        let a = self.anchor?;
        (a != self.cursor).then(|| (a.min(self.cursor), a.max(self.cursor)))
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Focus {
    List,
    Editor,
    Search,
}

#[derive(Clone, Copy, PartialEq)]
enum Hot {
    None,
    Compose,
    Trash,
    Clear,
}

#[derive(Clone, Copy)]
struct Line {
    start: usize,
    end: usize,
    y: i32,
    h: i32,
    title: bool,
    hard: bool,
}

enum Row {
    Head(String, i32),
    Note(usize, i32),
}

struct App {
    dir: PathBuf,
    notes: Vec<Note>,
    sel: Option<usize>,
    query: String,
    focus: Focus,
    active: bool,
    list_top: i32,
    undo: Vec<(String, usize)>,
    redo: Vec<(String, usize)>,
    last_kind: u8,
    last_undo: Option<Instant>,
    edited: Option<Instant>,
    selecting: bool,
    want_x: Option<f32>,
    hot: Hot,
    tz: bramble_tz::Cache,
}

struct Geo {
    w: i32,
    h: i32,
    bar: i32,
    list: Rect,
    ed: Rect,
    compose: Rect,
    trash: Rect,
    search: Rect,
    text_x: i32,
    text_w: i32,
    text_y: i32,
    full: bool,
}

fn geo(win: &Window) -> Geo {
    let (w, h) = (win.screen.w, win.screen.h);
    let bar = win.px(BAR_H);
    let lw = win.px(LIST_W).min(w * 2 / 5);
    let list = Rect::new(0, bar, lw, h - bar);
    let ed = Rect::new(lw + 1, bar, w - lw - 1, h - bar);
    let bh = win.px(28.0);
    let by = (bar - bh) / 2;
    let sw = win.px(200.0).min((w - lw) / 2);
    let side = win.px(SIDE).min(ed.w / 6);
    Geo {
        w,
        h,
        bar,
        list,
        ed,
        compose: Rect::new(lw - win.px(46.0), by, win.px(34.0), bh),
        trash: Rect::new(lw + win.px(14.0), by, win.px(34.0), bh),
        search: Rect::new(w - win.px(14.0) - sw, by, sw, bh),
        text_x: ed.x + side,
        text_w: (ed.w - 2 * side).max(win.px(40.0)),
        text_y: ed.y + win.px(TOP),
        full: win.full(),
    }
}

fn now_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

fn civil(days: i64) -> (i64, usize, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y, (m - 1) as usize, d)
}

impl App {
    fn local(&self, t: u64) -> i64 {
        self.tz.tz().local(t as i64)
    }

    fn day(&self, t: u64) -> i64 {
        self.local(t).div_euclid(86_400)
    }

    fn clock(&self, t: u64) -> String {
        let s = self.local(t).rem_euclid(86_400);
        format!("{:02}:{:02}", s / 3600, s / 60 % 60)
    }

    fn short_date(&self, t: u64) -> String {
        let (d, today) = (self.day(t), self.day(now_secs()));
        match today - d {
            i64::MIN..=0 => self.clock(t),
            1 => String::from("Yesterday"),
            2..=6 => String::from(DAYS[(d + 4).rem_euclid(7) as usize]),
            _ => {
                let (y, m, day) = civil(d);
                format!("{day:02}/{:02}/{y}", m + 1)
            }
        }
    }

    fn long_date(&self, t: u64) -> String {
        let (y, m, d) = civil(self.day(t));
        format!("{d} {} {y} at {}", MONTHS[m], self.clock(t))
    }

    fn section(&self, t: u64) -> String {
        let (d, today) = (self.day(t), self.day(now_secs()));
        match today - d {
            i64::MIN..=0 => String::from("Today"),
            1 => String::from("Yesterday"),
            2..=7 => String::from("Previous 7 Days"),
            8..=30 => String::from("Previous 30 Days"),
            _ => {
                let (y, m, _) = civil(d);
                format!("{} {y}", MONTHS[m])
            }
        }
    }

    fn shown(&self) -> Vec<usize> {
        let q = self.query.trim().to_lowercase();
        (0..self.notes.len()).filter(|&i| q.is_empty() || self.notes[i].text.to_lowercase().contains(&q)).collect()
    }

    fn rows(&self, win: &Window) -> (Vec<Row>, i32) {
        let mut rows = Vec::new();
        let mut y = win.px(6.0);
        let mut last = String::new();
        for i in self.shown() {
            let s = self.section(self.notes[i].modified);
            if s != last {
                rows.push(Row::Head(s.clone(), y));
                y += win.px(HEAD_H);
                last = s;
            }
            rows.push(Row::Note(i, y));
            y += win.px(ROW_H);
        }
        (rows, y + win.px(8.0))
    }

    fn note(&self) -> Option<&Note> {
        self.sel.and_then(|i| self.notes.get(i))
    }

    fn note_mut(&mut self) -> Option<&mut Note> {
        self.sel.and_then(|i| self.notes.get_mut(i))
    }

    fn unique_path(&self) -> PathBuf {
        for n in 1.. {
            let p = self.dir.join(format!("Note {n}.txt"));
            if !p.exists() && !self.notes.iter().any(|x| x.path == p) {
                return p;
            }
        }
        self.dir.join("Note.txt")
    }

    fn save(&mut self, i: usize) {
        let Some(n) = self.notes.get_mut(i) else { return };
        if !n.dirty {
            return;
        }
        if n.text.trim().is_empty() && !n.on_disk {
            n.dirty = false;
            return;
        }
        let _ = fs::create_dir_all(&self.dir);
        match fs::write(&n.path, n.text.as_bytes()) {
            Ok(()) => {
                n.dirty = false;
                n.on_disk = true;
            }
            Err(e) => eprintln!("notes: cannot save {}: {e}", n.path.display()),
        }
    }

    fn save_all(&mut self) {
        for i in 0..self.notes.len() {
            self.save(i);
        }
        self.edited = None;
    }

    fn leave(&mut self) {
        let Some(i) = self.sel else { return };
        self.save(i);
        if self.notes[i].text.trim().is_empty() {
            if self.notes[i].on_disk {
                let _ = fs::remove_file(&self.notes[i].path);
            }
            self.notes.remove(i);
            self.sel = None;
        }
        self.undo.clear();
        self.redo.clear();
        self.want_x = None;
    }

    fn select(&mut self, i: usize) {
        if self.sel == Some(i) {
            return;
        }
        let path = self.notes[i].path.clone();
        self.leave();
        self.sel = self.notes.iter().position(|n| n.path == path);
    }

    fn new_note(&mut self) {
        self.leave();
        let path = self.unique_path();
        self.notes.insert(0, Note { path, text: String::new(), modified: now_secs(), dirty: false, on_disk: false, cursor: 0, anchor: None, scroll: 0 });
        self.sel = Some(0);
        self.query.clear();
        self.focus = Focus::Editor;
        self.list_top = 0;
        println!("notes: new note");
    }

    fn delete_note(&mut self) {
        let Some(i) = self.sel else { return };
        self.save(i);
        let n = self.notes.remove(i);
        if n.on_disk {
            match to_bin(&n.path) {
                Ok(()) => println!("notes: moved {} to the Bin", n.title()),
                Err(e) => eprintln!("notes: cannot move {} to the Bin: {e}", n.path.display()),
            }
        }
        let shown = self.shown();
        self.sel = shown.iter().copied().find(|&k| k >= i).or_else(|| shown.last().copied());
        self.undo.clear();
        self.redo.clear();
    }

    fn snapshot(&mut self, kind: u8) {
        let Some((text, cursor)) = self.note().map(|n| (n.text.clone(), n.cursor)) else { return };
        let stale = self.last_undo.is_none_or(|t| t.elapsed().as_millis() > 1200);
        if kind == 0 || kind != self.last_kind || stale {
            self.undo.push((text, cursor));
            if self.undo.len() > UNDO_MAX {
                self.undo.remove(0);
            }
        }
        self.redo.clear();
        self.last_kind = kind;
        self.last_undo = Some(Instant::now());
    }

    fn restore(&mut self, redo: bool) {
        let Some(i) = self.sel else { return };
        let item = if redo { self.redo.pop() } else { self.undo.pop() };
        let Some((text, cursor)) = item else { return };
        let n = &mut self.notes[i];
        let back = (core::mem::replace(&mut n.text, text), n.cursor);
        n.cursor = cursor.min(n.text.len());
        n.anchor = None;
        if redo {
            self.undo.push(back);
        } else {
            self.redo.push(back);
        }
        self.last_kind = 0;
        self.touched();
    }

    fn touched(&mut self) {
        let Some(i) = self.sel else { return };
        self.notes[i].dirty = true;
        self.notes[i].modified = now_secs();
        self.edited = Some(Instant::now());
        if i != 0 {
            let n = self.notes.remove(i);
            self.notes.insert(0, n);
            self.sel = Some(0);
        }
        self.want_x = None;
    }

    fn delete_range(&mut self, a: usize, b: usize) {
        if let Some(n) = self.note_mut() {
            n.text.replace_range(a..b, "");
            n.cursor = a;
            n.anchor = None;
        }
    }

    fn insert(&mut self, s: &str, kind: u8) {
        if self.note().is_none() {
            return;
        }
        self.snapshot(kind);
        if let Some((a, b)) = self.note().and_then(Note::range) {
            self.delete_range(a, b);
        }
        let Some(n) = self.note_mut() else { return };
        n.anchor = None;
        n.text.insert_str(n.cursor, s);
        n.cursor += s.len();
        self.touched();
    }

    fn erase(&mut self, forward: bool, mods: u32, lines: &[Line]) {
        let Some(n) = self.note() else { return };
        let (a, b) = match n.range() {
            Some(r) => r,
            None => {
                let c = n.cursor;
                let t = &n.text;
                let other = if mods & CMD != 0 {
                    let l = line_of(lines, c);
                    if forward { l.map_or(t.len(), |l| lines[l].end) } else { l.map_or(0, |l| lines[l].start) }
                } else if mods & ALT != 0 {
                    word_edge(t, c, forward)
                } else if forward {
                    next_char(t, c)
                } else {
                    prev_char(t, c)
                };
                (c.min(other), c.max(other))
            }
        };
        if a == b {
            return;
        }
        self.snapshot(3);
        self.delete_range(a, b);
        self.touched();
    }

    fn copy(&self) -> bool {
        let Some(n) = self.note() else { return false };
        let Some((a, b)) = n.range() else { return false };
        set_clipboard(&n.text[a..b]);
        true
    }
}

fn to_bin(path: &Path) -> std::io::Result<()> {
    let home = PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| String::from("/")));
    let bin = home.join(".Bin");
    fs::create_dir_all(&bin)?;
    let base = path.file_name().map_or_else(|| String::from("Note.txt"), |n| n.to_string_lossy().into_owned());
    let (stem, ext) = base.rsplit_once('.').map_or((base.clone(), String::new()), |(s, e)| (s.to_string(), format!(".{e}")));
    let mut name = base.clone();
    let mut k = 2;
    while bin.join(&name).exists() {
        name = format!("{stem} {k}{ext}");
        k += 1;
    }
    fs::rename(path, bin.join(&name))?;
    let mut index = fs::OpenOptions::new().create(true).append(true).open(bin.join(".places"))?;
    writeln!(index, "{name}\t{}", path.display())
}

fn next_char(t: &str, i: usize) -> usize {
    t[i..].chars().next().map_or(i, |c| i + c.len_utf8())
}

fn prev_char(t: &str, i: usize) -> usize {
    t[..i].chars().next_back().map_or(i, |c| i - c.len_utf8())
}

fn word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_' || c == '\''
}

fn word_edge(t: &str, i: usize, forward: bool) -> usize {
    let mut j = i;
    if forward {
        while j < t.len() && !t[j..].chars().next().is_some_and(word_char) {
            j = next_char(t, j);
        }
        while j < t.len() && t[j..].chars().next().is_some_and(word_char) {
            j = next_char(t, j);
        }
    } else {
        while j > 0 && !t[..j].chars().next_back().is_some_and(word_char) {
            j = prev_char(t, j);
        }
        while j > 0 && t[..j].chars().next_back().is_some_and(word_char) {
            j = prev_char(t, j);
        }
    }
    j
}

fn word_at(t: &str, i: usize) -> (usize, usize) {
    let mut a = i;
    while a > 0 && t[..a].chars().next_back().is_some_and(word_char) {
        a = prev_char(t, a);
    }
    let mut b = i;
    while b < t.len() && t[b..].chars().next().is_some_and(word_char) {
        b = next_char(t, b);
    }
    if a == b { (i, next_char(t, i)) } else { (a, b) }
}

fn face_of<'a>(fonts: &'a Fonts, l: &Line) -> &'a Face {
    if l.title { &fonts.bold } else { &fonts.regular }
}

fn size_of(scale: f32, l: &Line) -> f32 {
    if l.title { TITLE * scale } else { BODY * scale }
}

fn layout(text: &str, fonts: &Fonts, scale: f32, width: i32) -> Vec<Line> {
    let width = width.max(8) as f32;
    let mut out = Vec::new();
    let mut y = 0;
    let mut ps = 0;
    let mut first = true;
    loop {
        let pe = text[ps..].find('\n').map_or(text.len(), |k| ps + k);
        let (face, size) = if first { (&fonts.bold, TITLE * scale) } else { (&fonts.regular, BODY * scale) };
        let h = (size * if first { 1.32 } else { 1.5 }) as i32;
        let mut start = ps;
        let mut x = 0.0f32;
        let mut brk: Option<usize> = None;
        let mut i = ps;
        while i < pe {
            let c = text[i..].chars().next().unwrap_or(' ');
            let adv = face.advance(size, c);
            if x + adv > width && i > start && c != ' ' {
                let cut = brk.filter(|&b| b > start).unwrap_or(i);
                out.push(Line { start, end: cut, y, h, title: first, hard: false });
                y += h;
                start = cut;
                x = text[start..i].chars().map(|c| face.advance(size, c)).sum();
                brk = None;
                continue;
            }
            x += adv;
            i += c.len_utf8();
            if c == ' ' {
                brk = Some(i);
            }
        }
        out.push(Line { start, end: pe, y, h, title: first, hard: true });
        y += h;
        if first {
            y += (6.0 * scale) as i32;
        }
        first = false;
        if pe >= text.len() {
            break;
        }
        ps = pe + 1;
    }
    out
}

fn line_of(lines: &[Line], i: usize) -> Option<usize> {
    lines.iter().position(|l| i >= l.start && (i < l.end || (i == l.end && l.hard))).or(lines.len().checked_sub(1))
}

fn x_at(text: &str, fonts: &Fonts, scale: f32, l: &Line, i: usize) -> f32 {
    let (face, size) = (face_of(fonts, l), size_of(scale, l));
    text[l.start..i.clamp(l.start, l.end)].chars().map(|c| face.advance(size, c)).sum()
}

fn index_at(text: &str, fonts: &Fonts, scale: f32, l: &Line, x: f32) -> usize {
    let (face, size) = (face_of(fonts, l), size_of(scale, l));
    let mut acc = 0.0;
    for (k, c) in text[l.start..l.end].char_indices() {
        let adv = face.advance(size, c);
        if x < acc + adv / 2.0 {
            return l.start + k;
        }
        acc += adv;
    }
    if !l.hard && text[..l.end].ends_with(' ') { l.end - 1 } else { l.end }
}

fn point_index(app: &App, i: usize, fonts: &Fonts, win: &Window, x: i32, y: i32) -> usize {
    let g = geo(win);
    let k = win.scale;
    let n = &app.notes[i];
    let lines = layout(&n.text, fonts, k, g.text_w);
    let yy = y - g.text_y + n.scroll;
    if lines.is_empty() {
        return 0;
    }
    if yy >= lines.last().map_or(0, |l| l.y + l.h) {
        return n.text.len();
    }
    let li = lines.iter().rposition(|l| l.y <= yy).unwrap_or(0);
    index_at(&n.text, fonts, k, &lines[li], (x - g.text_x) as f32)
}

fn fit(face: &Face, size: f32, text: &str, width: i32) -> String {
    if face.measure(size, text) <= width {
        return String::from(text);
    }
    let mut s: String = text.chars().take(200).collect();
    while !s.is_empty() && face.measure(size, &format!("{s}…")) > width {
        s.pop();
    }
    format!("{}…", s.trim_end())
}

fn baseline(face: &Face, size: f32, top: i32, h: i32) -> i32 {
    let (asc, desc) = face.metrics(size);
    top + (h - asc - desc.abs()) / 2 + asc
}

fn draw_compose(s: &mut Screen, r: Rect, k: f32, color: u32) {
    let (x0, y0) = (r.x as f32 + r.w as f32 / 2.0 - 8.0 * k, r.y as f32 + r.h as f32 / 2.0 - 7.5 * k);
    let w = 1.6 * k;
    ui::line(s, x0, y0 + 2.0 * k, x0, y0 + 15.0 * k, w, color);
    ui::line(s, x0, y0 + 15.0 * k, x0 + 13.0 * k, y0 + 15.0 * k, w, color);
    ui::line(s, x0 + 13.0 * k, y0 + 15.0 * k, x0 + 13.0 * k, y0 + 8.0 * k, w, color);
    ui::line(s, x0, y0 + 2.0 * k, x0 + 7.0 * k, y0 + 2.0 * k, w, color);
    ui::line(s, x0 + 6.0 * k, y0 + 9.0 * k, x0 + 15.0 * k, y0, w * 1.1, color);
}

fn draw_trash(s: &mut Screen, r: Rect, k: f32, color: u32) {
    let (cx, cy) = (r.x as f32 + r.w as f32 / 2.0, r.y as f32 + r.h as f32 / 2.0);
    let w = 1.6 * k;
    ui::line(s, cx - 7.0 * k, cy - 5.0 * k, cx + 7.0 * k, cy - 5.0 * k, w, color);
    ui::line(s, cx - 2.5 * k, cy - 7.5 * k, cx + 2.5 * k, cy - 7.5 * k, w, color);
    ui::line(s, cx - 5.5 * k, cy - 5.0 * k, cx - 4.5 * k, cy + 8.0 * k, w, color);
    ui::line(s, cx + 5.5 * k, cy - 5.0 * k, cx + 4.5 * k, cy + 8.0 * k, w, color);
    ui::line(s, cx - 4.5 * k, cy + 8.0 * k, cx + 4.5 * k, cy + 8.0 * k, w, color);
    ui::line(s, cx - 1.8 * k, cy - 2.0 * k, cx - 1.6 * k, cy + 5.0 * k, w * 0.8, color);
    ui::line(s, cx + 1.8 * k, cy - 2.0 * k, cx + 1.6 * k, cy + 5.0 * k, w * 0.8, color);
}

fn clear_rect(g: &Geo, k: f32) -> Rect {
    let d = (16.0 * k) as i32;
    Rect::new(g.search.x + g.search.w - d - (6.0 * k) as i32, g.search.y + (g.search.h - d) / 2, d, d)
}

fn draw_list(s: &mut Screen, fonts: &mut Fonts, app: &App, g: &Geo, rows: &[Row], k: f32) {
    s.fill(g.list.x, g.list.y, g.list.w, g.list.h, pal().list);
    let row_h = (ROW_H * k) as i32;
    let head_h = (HEAD_H * k) as i32;
    let pad = (8.0 * k) as i32;
    for (n, row) in rows.iter().enumerate() {
        match row {
            Row::Head(name, y) => {
                let top = g.list.y + y - app.list_top;
                if top + head_h < g.list.y || top > g.h {
                    continue;
                }
                let size = 12.0 * k;
                let b = baseline(&fonts.bold, size, top, head_h) + (4.0 * k) as i32;
                s.text(&mut fonts.bold, g.list.x + (18.0 * k) as i32, b, size, name, pal().soft);
            }
            Row::Note(i, y) => {
                let top = g.list.y + y - app.list_top;
                if top + row_h < g.list.y || top > g.h {
                    continue;
                }
                let note = &app.notes[*i];
                let r = Rect::new(g.list.x + pad, top, g.list.w - 2 * pad, row_h);
                let picked = app.sel == Some(*i);
                if picked {
                    rounded(s, r, 8.0 * k, if app.focus == Focus::List && app.active { pal().pick } else { pal().pick_off });
                }
                let inner = r.w - (24.0 * k) as i32;
                let tx = r.x + (12.0 * k) as i32;
                let ts = 13.5 * k;
                let title = fit(&fonts.bold, ts, &note.title(), inner);
                s.text(&mut fonts.bold, tx, top + (25.0 * k) as i32, ts, &title, pal().ink);
                let ss = 12.0 * k;
                let when = app.short_date(note.modified);
                let end = s.text(&mut fonts.regular, tx, top + (45.0 * k) as i32, ss, &when, pal().soft);
                let gap = (8.0 * k) as i32;
                let room = inner - (end - tx) - gap;
                if room > (20.0 * k) as i32 {
                    let p = fit(&fonts.regular, ss, &note.preview(), room);
                    s.text(&mut fonts.regular, end + gap, top + (45.0 * k) as i32, ss, &p, pal().dim);
                }
                let next_picked = matches!(rows.get(n + 1), Some(Row::Note(j, _)) if app.sel == Some(*j));
                if !picked && !next_picked && matches!(rows.get(n + 1), Some(Row::Note(..))) {
                    s.fill(tx, top + row_h - 1, inner, 1, pal().hair);
                }
            }
        }
    }
    if rows.is_empty() {
        let msg = if app.query.is_empty() { "No Notes" } else { "No Results" };
        ui::text_centered(s, &mut fonts.regular, Rect::new(g.list.x, g.list.y, g.list.w, (120.0 * k) as i32), 13.0 * k, msg, pal().dim);
    }
}

fn draw_editor(s: &mut Screen, fonts: &mut Fonts, app: &App, g: &Geo, k: f32) {
    s.fill(g.ed.x, g.ed.y, g.ed.w, g.ed.h, pal().paper);
    let Some(note) = app.note() else {
        let msg = if app.notes.is_empty() { "Press ⌘N to write a note" } else { "No Note Selected" };
        ui::text_centered(s, &mut fonts.regular, g.ed, 14.0 * k, msg, pal().dim);
        return;
    };
    let lines = layout(&note.text, fonts, k, g.text_w);
    let top = g.text_y - note.scroll;
    let ds = 11.5 * k;
    let date = app.long_date(note.modified);
    let dw = fonts.regular.measure(ds, &date);
    s.text(&mut fonts.regular, g.ed.x + (g.ed.w - dw) / 2, top - (18.0 * k) as i32, ds, &date, pal().dim);
    let editing = app.focus == Focus::Editor && app.active;
    if let Some((a, b)) = note.range() {
        for l in &lines {
            if b < l.start || a > l.end {
                continue;
            }
            let x1 = x_at(&note.text, fonts, k, l, a.max(l.start));
            let x2 = if b > l.end { x_at(&note.text, fonts, k, l, l.end) + if l.hard { 6.0 * k } else { 0.0 } } else { x_at(&note.text, fonts, k, l, b) };
            if x2 > x1 {
                s.fill(g.text_x + x1 as i32, top + l.y, (x2 - x1).ceil() as i32, l.h, if editing { pal().mark } else { pal().mark_off });
            }
        }
    }
    for l in &lines {
        let y = top + l.y;
        if y + l.h < g.ed.y || y > g.h || l.start == l.end {
            continue;
        }
        let size = size_of(k, l);
        let face = if l.title { &mut fonts.bold } else { &mut fonts.regular };
        let b = baseline(face, size, y, l.h);
        s.text(face, g.text_x, b, size, &note.text[l.start..l.end], pal().ink);
    }
    if editing && note.range().is_none() {
        let (cx, cy, ch) = match line_of(&lines, note.cursor) {
            Some(i) => {
                let l = &lines[i];
                let (asc, desc) = face_of(fonts, l).metrics(size_of(k, l));
                let hh = asc + desc.abs() + (2.0 * k) as i32;
                (x_at(&note.text, fonts, k, l, note.cursor), top + l.y + (l.h - hh) / 2, hh)
            }
            None => (0.0, top, (TITLE * k * 1.2) as i32),
        };
        s.fill(g.text_x + cx as i32, cy, ((2.0 * k) as i32).max(2), ch, GOLD);
    }
}

fn draw_bar(s: &mut Screen, fonts: &mut Fonts, app: &App, g: &Geo, k: f32) {
    s.fill(0, 0, g.w, g.bar, pal().bar);
    s.fill(0, g.bar - 1, g.w, 1, pal().hair);
    s.fill(g.list.w, g.bar, 1, g.list.h, pal().hair);
    let tx = (if g.full { 88.0 } else { 18.0 } * k) as i32;
    s.text(&mut fonts.bold, tx, (24.0 * k) as i32, 15.0 * k, "Notes", pal().ink);
    let count = app.shown().len();
    let label = if count == 1 { String::from("1 note") } else { format!("{count} notes") };
    s.text(&mut fonts.regular, tx, (41.0 * k) as i32, 11.0 * k, &label, pal().dim);
    let glass = ui::glass();
    let round = |r: Rect| if glass { r.h as f32 / 2.0 } else { 6.0 * k };
    if glass {
        ui::capsule(s, g.compose, k);
        ui::capsule(s, g.trash, k);
    }
    if app.hot == Hot::Compose {
        rounded(s, g.compose, round(g.compose), pal().hover);
    }
    if app.hot == Hot::Trash && app.sel.is_some() {
        rounded(s, g.trash, round(g.trash), pal().hover);
    }
    draw_compose(s, g.compose, k, pal().icon);
    draw_trash(s, g.trash, k, if app.sel.is_some() { pal().icon } else { pal().icon_off });
    let searching = app.focus == Focus::Search && app.active;
    let sr = if glass { g.search.h as f32 / 2.0 } else { 7.0 * k };
    rounded(s, g.search, sr, if searching { GOLD } else { pal().field });
    if searching {
        rounded(s, g.search.inset((2.0 * k) as i32), if glass { sr - 2.0 * k } else { 6.0 * k }, pal().paper);
    }
    let back = if searching { pal().paper } else { pal().field };
    let (mx, my) = (g.search.x as f32 + 15.0 * k, g.search.y as f32 + g.search.h as f32 / 2.0 - 1.0 * k);
    ui::circle(s, mx, my, 5.0 * k, pal().icon);
    ui::circle(s, mx, my, 3.5 * k, back);
    ui::line(s, mx + 3.6 * k, my + 3.6 * k, mx + 7.0 * k, my + 7.0 * k, 1.7 * k, pal().icon);
    let tx = g.search.x + (28.0 * k) as i32;
    let fs = 13.0 * k;
    let sb = baseline(&fonts.regular, fs, g.search.y, g.search.h);
    let caret = |s: &mut Screen, x: i32| s.fill(x, g.search.y + (6.0 * k) as i32, (1.5 * k) as i32 + 1, g.search.h - (12.0 * k) as i32, GOLD);
    if app.query.is_empty() {
        s.text(&mut fonts.regular, tx, sb, fs, "Search", pal().dim);
        if searching {
            caret(s, tx - 1);
        }
    } else {
        let shown = fit(&fonts.regular, fs, &app.query, g.search.w - (56.0 * k) as i32);
        let end = s.text(&mut fonts.regular, tx, sb, fs, &shown, pal().ink);
        if searching {
            caret(s, end + 1);
        }
        let c = clear_rect(g, k);
        let (cx, cy) = (c.x as f32 + c.w as f32 / 2.0, c.y as f32 + c.h as f32 / 2.0);
        ui::circle(s, cx, cy, c.w as f32 / 2.0, if app.hot == Hot::Clear { pal().soft } else { pal().dim });
        ui::line(s, cx - 3.0 * k, cy - 3.0 * k, cx + 3.0 * k, cy + 3.0 * k, 1.4 * k, pal().paper);
        ui::line(s, cx + 3.0 * k, cy - 3.0 * k, cx - 3.0 * k, cy + 3.0 * k, 1.4 * k, pal().paper);
    }
}

fn draw(win: &mut Window, fonts: &mut Fonts, app: &App) {
    let g = geo(win);
    let k = win.scale;
    let (rows, _) = app.rows(win);
    let s = &mut win.screen;
    draw_list(s, fonts, app, &g, &rows, k);
    draw_editor(s, fonts, app, &g, k);
    draw_bar(s, fonts, app, &g, k);
}

fn load(dir: &Path) -> Vec<Note> {
    let paths: Vec<PathBuf> = fs::read_dir(dir)
        .map(|r| r.filter_map(|e| e.ok()).map(|e| e.path()).filter(|p| p.is_file() && p.extension().is_some_and(|x| x == "txt")).collect())
        .unwrap_or_default();
    let mut notes: Vec<Note> = paths
        .into_iter()
        .map(|path| {
            let text = fs::read(&path).map(|b| String::from_utf8_lossy(&b).replace("\r\n", "\n")).unwrap_or_default();
            let modified = fs::metadata(&path).and_then(|m| m.modified()).ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs());
            let cursor = text.len();
            Note { path, text, modified, dirty: false, on_disk: true, cursor, anchor: None, scroll: 0 }
        })
        .collect();
    notes.sort_by(|a, b| b.modified.cmp(&a.modified).then_with(|| b.path.cmp(&a.path)));
    notes
}

fn keep_cursor(app: &mut App, win: &Window, fonts: &Fonts) {
    let g = geo(win);
    let Some(i) = app.sel else { return };
    let lines = layout(&app.notes[i].text, fonts, win.scale, g.text_w);
    let n = &mut app.notes[i];
    let Some(li) = line_of(&lines, n.cursor) else { return };
    let l = lines[li];
    let view = g.h - g.text_y - win.px(16.0);
    if l.y < n.scroll {
        n.scroll = l.y;
    } else if l.y + l.h > n.scroll + view {
        n.scroll = l.y + l.h - view;
    }
    let total = lines.last().map_or(0, |l| l.y + l.h);
    n.scroll = n.scroll.clamp(0, (total - view).max(0));
}

fn keep_row(app: &mut App, win: &Window) {
    let g = geo(win);
    let (rows, total) = app.rows(win);
    let row_h = win.px(ROW_H);
    for r in &rows {
        if let Row::Note(i, y) = r
            && app.sel == Some(*i)
        {
            if *y < app.list_top {
                app.list_top = (*y - win.px(HEAD_H)).max(0);
            } else if y + row_h > app.list_top + g.list.h {
                app.list_top = y + row_h - g.list.h;
            }
        }
    }
    app.list_top = app.list_top.clamp(0, (total - g.list.h).max(0));
}

fn editor_key(app: &mut App, win: &Window, fonts: &Fonts, key: Key, mods: u32) {
    let g = geo(win);
    let k = win.scale;
    let Some(i) = app.sel else { return };
    let lines = layout(&app.notes[i].text, fonts, k, g.text_w);
    match key {
        Key::Char(c) if mods & (CMD | CTRL) == 0 && !c.is_control() => {
            let mut b = [0u8; 4];
            app.insert(c.encode_utf8(&mut b), if c == ' ' { 2 } else { 1 });
            return;
        }
        Key::Enter => return app.insert("\n", 0),
        Key::Tab => return app.insert("    ", 2),
        Key::Back => return app.erase(false, mods, &lines),
        Key::Delete => return app.erase(true, mods, &lines),
        Key::Esc => {
            app.focus = Focus::List;
            return;
        }
        _ => {}
    }
    let shift = mods & SHIFT != 0;
    let n = &app.notes[i];
    let t = &n.text;
    let c = n.cursor;
    let cur = line_of(&lines, c);
    let page = ((g.h - g.text_y) / win.px(BODY * 1.5)).max(1) as i64;
    let mut want = app.want_x;
    let mut vertical = |steps: i64| -> usize {
        let Some(li) = cur else { return c };
        let x = *want.get_or_insert_with(|| x_at(t, fonts, k, &lines[li], c));
        let target = li as i64 + steps;
        if target < 0 {
            0
        } else if target as usize >= lines.len() {
            t.len()
        } else {
            index_at(t, fonts, k, &lines[target as usize], x)
        }
    };
    let plain = mods & (CMD | ALT) == 0;
    let collapse = !shift && n.range().is_some();
    let (lo, hi) = n.range().unwrap_or((c, c));
    let line_end = |l: usize| if lines[l].hard || lines[l].end == lines[l].start { lines[l].end } else { prev_char(t, lines[l].end) };
    let to = match key {
        Key::Left if collapse && plain => lo,
        Key::Right if collapse && plain => hi,
        Key::Left if mods & CMD != 0 => cur.map_or(0, |l| lines[l].start),
        Key::Right if mods & CMD != 0 => cur.map_or(t.len(), line_end),
        Key::Left if mods & ALT != 0 => word_edge(t, c, false),
        Key::Right if mods & ALT != 0 => word_edge(t, c, true),
        Key::Left => prev_char(t, c),
        Key::Right => next_char(t, c),
        Key::Up if mods & CMD != 0 => 0,
        Key::Down if mods & CMD != 0 => t.len(),
        Key::Up => vertical(-1),
        Key::Down => vertical(1),
        Key::PageUp => vertical(-page),
        Key::PageDown => vertical(page),
        Key::Home => cur.map_or(0, |l| lines[l].start),
        Key::End => cur.map_or(t.len(), line_end),
        _ => return,
    };
    let keep = matches!(key, Key::Up | Key::Down | Key::PageUp | Key::PageDown) && mods & CMD == 0;
    let n = &mut app.notes[i];
    if shift {
        n.anchor.get_or_insert(c);
    } else {
        n.anchor = None;
    }
    n.cursor = to;
    app.want_x = if keep { want } else { None };
}

fn click(app: &mut App, win: &Window, fonts: &Fonts, x: i32, y: i32, clicks: u8, mods: u32) -> (bool, bool) {
    let g = geo(win);
    if g.search.contains(x, y) {
        let cleared = !app.query.is_empty() && clear_rect(&g, win.scale).contains(x, y);
        if cleared {
            app.query.clear();
        }
        app.focus = Focus::Search;
        return (false, cleared);
    }
    if g.compose.contains(x, y) {
        app.new_note();
        return (false, true);
    }
    if g.trash.contains(x, y) {
        app.delete_note();
        return (false, true);
    }
    if y < g.bar && g.full {
        if clicks >= 2 {
            win.zoom();
        } else {
            win.begin_move();
        }
        return (false, false);
    }
    if g.list.contains(x, y) {
        let (rows, _) = app.rows(win);
        let row_h = win.px(ROW_H);
        let yy = y - g.list.y + app.list_top;
        let hit = rows.iter().find_map(|r| match r {
            Row::Note(i, ry) if yy >= *ry && yy < ry + row_h => Some(*i),
            _ => None,
        });
        if let Some(i) = hit {
            app.select(i);
            app.focus = if clicks >= 2 { Focus::Editor } else { Focus::List };
        } else {
            app.focus = Focus::List;
        }
        return (false, true);
    }
    let Some(i) = app.sel.filter(|_| g.ed.contains(x, y)) else { return (false, false) };
    app.focus = Focus::Editor;
    let at = point_index(app, i, fonts, win, x, y);
    let n = &mut app.notes[i];
    if clicks >= 3 {
        n.anchor = Some(n.text[..at].rfind('\n').map_or(0, |p| p + 1));
        n.cursor = n.text[at..].find('\n').map_or(n.text.len(), |p| at + p);
    } else if clicks == 2 {
        let (a, b) = word_at(&n.text, at);
        n.anchor = Some(a);
        n.cursor = b.min(n.text.len());
    } else if mods & SHIFT != 0 {
        n.anchor.get_or_insert(n.cursor);
        n.cursor = at;
    } else {
        n.anchor = Some(at);
        n.cursor = at;
        app.selecting = true;
    }
    app.want_x = None;
    (true, false)
}

fn main() {
    let dir = PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| String::from("/"))).join("Notes");
    let _ = fs::create_dir_all(&dir);
    let notes = load(&dir);
    let mut app = App {
        dir,
        sel: if notes.is_empty() { None } else { Some(0) },
        notes,
        query: String::new(),
        focus: Focus::List,
        active: true,
        list_top: 0,
        undo: Vec::new(),
        redo: Vec::new(),
        last_kind: 0,
        last_undo: None,
        edited: None,
        selecting: false,
        want_x: None,
        hot: Hot::None,
        tz: bramble_tz::Cache::new(),
    };
    if app.notes.is_empty() {
        app.new_note();
    }
    let mut win = match Window::open("Notes", 820, 520) {
        Ok(w) => w,
        Err(e) => {
            eprintln!("notes: cannot open a window ({e}); run it from the desktop");
            std::process::exit(1);
        }
    };
    let Some(mut fonts) = Fonts::system() else {
        eprintln!("notes: cannot load the system fonts");
        std::process::exit(1);
    };
    win.set_style(FULL);
    ui::sync_appearance();
    let mut dirty = false;
    while win.open {
        let due = app.edited.map_or(-1, |t| SAVE_MS.saturating_sub(t.elapsed().as_millis()) as i64);
        win.set_menus(&menus());
        let e = win.next(due).map(Event::shortcut);
        let mut redraw = true;
        let mut follow = false;
        let mut follow_row = false;
        match e {
            None => {
                if app.edited.is_some_and(|t| t.elapsed().as_millis() >= SAVE_MS) {
                    app.edited = None;
                    if let Some(i) = app.sel {
                        app.save(i);
                    }
                }
                redraw = false;
            }
            Some(Event::Close) => break,
            Some(Event::Resize { .. }) => follow = true,
            Some(Event::Focus(f)) => {
                app.active = f;
                ui::sync_appearance();
            }
            Some(Event::Open) => while bramble_gui::window::opened().is_some() {},
            Some(Event::Key { key: Key::Char(c), mods }) if mods & CMD != 0 => match c.to_ascii_lowercase() {
                'n' => {
                    app.new_note();
                    follow_row = true;
                }
                'f' => app.focus = Focus::Search,
                'q' | 'w' => break,
                's' => {
                    app.save_all();
                    redraw = false;
                }
                'z' => {
                    app.restore(mods & SHIFT != 0 || c == 'Z');
                    follow = true;
                }
                'a' if app.focus != Focus::Search => {
                    if let Some(n) = app.note_mut() {
                        n.anchor = Some(0);
                        n.cursor = n.text.len();
                        app.focus = Focus::Editor;
                    }
                }
                'c' => {
                    if app.focus == Focus::Editor {
                        app.copy();
                    }
                    redraw = false;
                }
                'x' if app.focus == Focus::Editor && app.copy() => {
                    app.erase(false, 0, &[]);
                    follow = true;
                }
                'v' => {
                    let clip = clipboard().replace("\r\n", "\n");
                    if app.focus == Focus::Search {
                        app.query.push_str(clip.lines().next().unwrap_or(""));
                    } else if !clip.is_empty() && app.sel.is_some() {
                        app.focus = Focus::Editor;
                        app.insert(&clip, 0);
                        follow = true;
                    }
                }
                _ => redraw = false,
            },
            Some(Event::Key { key: Key::Back, mods }) if mods & CMD != 0 && app.focus == Focus::List => {
                app.delete_note();
                follow_row = true;
            }
            Some(Event::Key { key, mods }) => match app.focus {
                Focus::Search => match key {
                    Key::Char(c) if !c.is_control() && mods & CTRL == 0 => {
                        app.query.push(c);
                        let shown = app.shown();
                        if app.sel.is_none_or(|s| !shown.contains(&s))
                            && let Some(&f) = shown.first()
                        {
                            app.select(f);
                        }
                        app.list_top = 0;
                    }
                    Key::Back => {
                        app.query.pop();
                    }
                    Key::Esc => {
                        app.query.clear();
                        app.focus = Focus::List;
                        follow_row = true;
                    }
                    Key::Enter | Key::Down | Key::Tab => app.focus = Focus::List,
                    _ => redraw = false,
                },
                Focus::List => {
                    let shown = app.shown();
                    let at = app.sel.and_then(|s| shown.iter().position(|&x| x == s));
                    match key {
                        Key::Up | Key::Down => {
                            let next = match (at, key) {
                                (Some(p), Key::Up) => p.saturating_sub(1),
                                (Some(p), _) => (p + 1).min(shown.len().saturating_sub(1)),
                                (None, _) => 0,
                            };
                            if let Some(&n) = shown.get(next) {
                                app.select(n);
                            }
                            follow_row = true;
                        }
                        Key::Enter | Key::Tab | Key::Right if app.sel.is_some() => app.focus = Focus::Editor,
                        Key::Back | Key::Delete => {
                            app.delete_note();
                            follow_row = true;
                        }
                        Key::Char(c) if !c.is_control() && mods & CTRL == 0 && app.sel.is_some() => {
                            app.focus = Focus::Editor;
                            if let Some(n) = app.note_mut() {
                                n.cursor = n.text.len();
                                n.anchor = None;
                            }
                            editor_key(&mut app, &win, &fonts, key, mods);
                            follow = true;
                        }
                        _ => redraw = false,
                    }
                }
                Focus::Editor => {
                    editor_key(&mut app, &win, &fonts, key, mods);
                    follow = true;
                }
            },
            Some(Event::Down { x, y, button: 1, clicks, mods }) => {
                let (f, r) = click(&mut app, &win, &fonts, x, y, clicks, mods);
                follow = f;
                follow_row = r;
            }
            Some(Event::Move { x, y, held }) => {
                let g = geo(&win);
                if held && app.selecting {
                    if let Some(i) = app.sel {
                        if y < g.ed.y + win.px(TOP) / 2 {
                            app.notes[i].scroll = (app.notes[i].scroll - win.px(12.0)).max(0);
                        } else if y > g.h - win.px(8.0) {
                            app.notes[i].scroll += win.px(12.0);
                        }
                        let at = point_index(&app, i, &fonts, &win, x, y);
                        app.notes[i].cursor = at;
                        follow = true;
                    }
                } else {
                    let hot = if g.compose.contains(x, y) {
                        Hot::Compose
                    } else if g.trash.contains(x, y) {
                        Hot::Trash
                    } else if !app.query.is_empty() && clear_rect(&g, win.scale).contains(x, y) {
                        Hot::Clear
                    } else {
                        Hot::None
                    };
                    redraw = hot != app.hot;
                    app.hot = hot;
                }
            }
            Some(Event::Up { .. }) => {
                app.selecting = false;
                if let Some(n) = app.note_mut()
                    && n.anchor == Some(n.cursor)
                {
                    n.anchor = None;
                }
            }
            Some(Event::Wheel { x, dy, .. }) => {
                let g = geo(&win);
                let step = dy.signum() * win.px(40.0);
                if x < g.list.w {
                    let (_, total) = app.rows(&win);
                    app.list_top = (app.list_top + step).clamp(0, (total - g.list.h).max(0));
                } else if let Some(i) = app.sel {
                    let lines = layout(&app.notes[i].text, &fonts, win.scale, g.text_w);
                    let total = lines.last().map_or(0, |l| l.y + l.h);
                    let view = g.h - g.text_y - win.px(16.0);
                    let n = &mut app.notes[i];
                    n.scroll = (n.scroll + step).clamp(0, (total - view).max(0));
                }
            }
            _ => redraw = false,
        }
        if follow && app.focus == Focus::Editor {
            keep_cursor(&mut app, &win, &fonts);
        }
        if follow_row || (follow && app.sel == Some(0)) {
            keep_row(&mut app, &win);
        }
        dirty |= redraw;
        if dirty && win.open && !win.more() {
            draw(&mut win, &mut fonts, &app);
            win.present();
            dirty = false;
        }
    }
    app.save_all();
    app.leave();
}

fn menus() -> Vec<Menu> {
    vec![
        Menu::new("File", vec![MenuItem::key("New Note", 'n'), MenuItem::separator(), MenuItem::key("Save", 's')]),
        Menu::new("Edit", vec![MenuItem::key("Undo", 'z'), MenuItem::key("Redo", 'Z'), MenuItem::separator(), MenuItem::key("Copy", 'c'), MenuItem::key("Paste", 'v'), MenuItem::separator(), MenuItem::key("Find", 'f')]),
    ]
}
