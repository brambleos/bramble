use std::fs;
use std::path::PathBuf;

use bramble_gui::rgb;
use bramble_gui::ui::{self, Fonts, Rect, LIGHT};
use bramble_gui::window::{self, ALT, CMD, CTRL, Event, Key, SHIFT, Window};

const UNDO_MAX: usize = 200;
const SIZE: f32 = 13.5;

type Pos = (usize, usize);

#[derive(Clone)]
struct Snapshot {
    lines: Vec<String>,
    cursor: Pos,
}

struct Doc {
    lines: Vec<String>,
    cursor: Pos,
    anchor: Option<Pos>,
    top: usize,
    want_col: Option<usize>,
    path: Option<PathBuf>,
    edited: bool,
    undo: Vec<Snapshot>,
    redo: Vec<Snapshot>,
}

struct App {
    docs: Vec<Doc>,
    active: usize,
    status: String,
    dragging: bool,
}

fn chars(s: &str) -> usize {
    s.chars().count()
}

fn byte_at(s: &str, col: usize) -> usize {
    s.char_indices().nth(col).map_or(s.len(), |(i, _)| i)
}

fn home() -> PathBuf {
    PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| String::from("/")))
}

fn full(arg: &str) -> PathBuf {
    let p = PathBuf::from(arg);
    if p.is_absolute() {
        p
    } else {
        std::env::current_dir().unwrap_or_else(|_| home()).join(p)
    }
}

fn untitled() -> PathBuf {
    let dir = home().join("Documents");
    let _ = fs::create_dir_all(&dir);
    for n in 1.. {
        let name = if n == 1 { String::from("Untitled.txt") } else { format!("Untitled {n}.txt") };
        let p = dir.join(name);
        if !p.exists() {
            return p;
        }
    }
    dir.join("Untitled.txt")
}

fn wants_save(d: &Doc) -> bool {
    d.edited && (d.path.is_some() || d.lines.iter().any(|l| !l.is_empty()))
}

impl Doc {
    fn open(path: Option<PathBuf>) -> (Doc, String) {
        let mut status = String::new();
        let text = match &path {
            Some(p) if p.exists() => match fs::read(p) {
                Ok(b) => String::from_utf8_lossy(&b).replace("\r\n", "\n"),
                Err(e) => {
                    status = format!("Could not open: {e}");
                    String::new()
                }
            },
            _ => String::new(),
        };
        let lines = text.split('\n').map(String::from).collect();
        (Doc { lines, cursor: (0, 0), anchor: None, top: 0, want_col: None, path, edited: false, undo: Vec::new(), redo: Vec::new() }, status)
    }

    fn name(&self) -> String {
        self.path.as_ref().and_then(|p| p.file_name()).map_or_else(|| String::from("Untitled"), |n| n.to_string_lossy().into_owned())
    }

    fn text(&self) -> String {
        self.lines.join("\n")
    }

    fn save(&mut self) -> Result<PathBuf, String> {
        let path = self.path.clone().unwrap_or_else(untitled);
        fs::write(&path, self.text()).map_err(|e| e.to_string())?;
        self.path = Some(path.clone());
        self.edited = false;
        Ok(path)
    }

    fn snapshot(&mut self) {
        self.undo.push(Snapshot { lines: self.lines.clone(), cursor: self.cursor });
        if self.undo.len() > UNDO_MAX {
            self.undo.remove(0);
        }
        self.redo.clear();
        self.edited = true;
    }

    fn restore(&mut self, redo: bool) {
        let (from, to) = if redo { (&mut self.redo, &mut self.undo) } else { (&mut self.undo, &mut self.redo) };
        if let Some(s) = from.pop() {
            to.push(Snapshot { lines: self.lines.clone(), cursor: self.cursor });
            self.lines = s.lines;
            self.cursor = s.cursor;
            self.anchor = None;
            self.edited = true;
        }
    }

    fn selection(&self) -> Option<(Pos, Pos)> {
        let a = self.anchor?;
        if a == self.cursor {
            return None;
        }
        Some(if a < self.cursor { (a, self.cursor) } else { (self.cursor, a) })
    }

    fn selected_text(&self) -> String {
        let Some((a, b)) = self.selection() else { return String::new() };
        if a.0 == b.0 {
            let l = &self.lines[a.0];
            return l[byte_at(l, a.1)..byte_at(l, b.1)].to_string();
        }
        let mut out = self.lines[a.0][byte_at(&self.lines[a.0], a.1)..].to_string();
        for l in &self.lines[a.0 + 1..b.0] {
            out.push('\n');
            out.push_str(l);
        }
        out.push('\n');
        out.push_str(&self.lines[b.0][..byte_at(&self.lines[b.0], b.1)]);
        out
    }

    fn delete_selection(&mut self) -> bool {
        let Some((a, b)) = self.selection() else { return false };
        let tail = self.lines[b.0][byte_at(&self.lines[b.0], b.1)..].to_string();
        let head = byte_at(&self.lines[a.0], a.1);
        self.lines[a.0].truncate(head);
        self.lines[a.0].push_str(&tail);
        self.lines.drain(a.0 + 1..=b.0);
        self.cursor = a;
        self.anchor = None;
        true
    }

    fn insert(&mut self, text: &str) {
        self.snapshot();
        self.delete_selection();
        let (row, col) = self.cursor;
        let at = byte_at(&self.lines[row], col);
        let tail = self.lines[row].split_off(at);
        let mut parts = text.split('\n');
        let first = parts.next().unwrap_or("");
        self.lines[row].push_str(first);
        let mut r = row;
        let mut c = col + chars(first);
        for p in parts {
            r += 1;
            self.lines.insert(r, p.to_string());
            c = chars(p);
        }
        self.lines[r].push_str(&tail);
        self.cursor = (r, c);
        self.want_col = None;
    }

    fn backspace(&mut self, forward: bool) {
        self.snapshot();
        if self.delete_selection() {
            return;
        }
        let (row, col) = self.cursor;
        if forward {
            if col < chars(&self.lines[row]) {
                let at = byte_at(&self.lines[row], col);
                self.lines[row].remove(at);
            } else if row + 1 < self.lines.len() {
                let next = self.lines.remove(row + 1);
                self.lines[row].push_str(&next);
            }
        } else if col > 0 {
            let at = byte_at(&self.lines[row], col - 1);
            self.lines[row].remove(at);
            self.cursor.1 -= 1;
        } else if row > 0 {
            let line = self.lines.remove(row);
            let prev = chars(&self.lines[row - 1]);
            self.lines[row - 1].push_str(&line);
            self.cursor = (row - 1, prev);
        }
        self.want_col = None;
    }

    fn word_edge(&self, pos: Pos, forward: bool) -> Pos {
        let line: Vec<char> = self.lines[pos.0].chars().collect();
        let mut c = pos.1;
        if forward {
            while c < line.len() && !line[c].is_alphanumeric() {
                c += 1;
            }
            while c < line.len() && line[c].is_alphanumeric() {
                c += 1;
            }
        } else {
            while c > 0 && !line[c - 1].is_alphanumeric() {
                c -= 1;
            }
            while c > 0 && line[c - 1].is_alphanumeric() {
                c -= 1;
            }
        }
        (pos.0, c)
    }

    fn step(&mut self, key: Key, mods: u32, page: usize) {
        let select = mods & SHIFT != 0;
        if select && self.anchor.is_none() {
            self.anchor = Some(self.cursor);
        }
        if !select {
            if let Some((a, b)) = self.selection() {
                match key {
                    Key::Left | Key::Up => {
                        self.cursor = a;
                        self.anchor = None;
                        return;
                    }
                    Key::Right | Key::Down => {
                        self.cursor = b;
                        self.anchor = None;
                        return;
                    }
                    _ => {}
                }
            }
            self.anchor = None;
        }
        let (row, col) = self.cursor;
        let len = |r: usize| chars(&self.lines[r]);
        let vertical = matches!(key, Key::Up | Key::Down | Key::PageUp | Key::PageDown);
        let want = self.want_col.unwrap_or(col);
        self.cursor = match key {
            Key::Left if mods & CMD != 0 => (row, 0),
            Key::Right if mods & CMD != 0 => (row, len(row)),
            Key::Left if mods & ALT != 0 => self.word_edge(self.cursor, false),
            Key::Right if mods & ALT != 0 => self.word_edge(self.cursor, true),
            Key::Left if col > 0 => (row, col - 1),
            Key::Left if row > 0 => (row - 1, len(row - 1)),
            Key::Right if col < len(row) => (row, col + 1),
            Key::Right if row + 1 < self.lines.len() => (row + 1, 0),
            Key::Up if mods & CMD != 0 => (0, 0),
            Key::Down if mods & CMD != 0 => (self.lines.len() - 1, len(self.lines.len() - 1)),
            Key::Up if row > 0 => (row - 1, want.min(len(row - 1))),
            Key::Up => (0, 0),
            Key::Down if row + 1 < self.lines.len() => (row + 1, want.min(len(row + 1))),
            Key::Down => (row, len(row)),
            Key::PageUp => {
                let r = row.saturating_sub(page);
                (r, want.min(len(r)))
            }
            Key::PageDown => {
                let r = (row + page).min(self.lines.len() - 1);
                (r, want.min(len(r)))
            }
            Key::Home => (row, 0),
            Key::End => (row, len(row)),
            _ => self.cursor,
        };
        self.want_col = if vertical { Some(want) } else { None };
    }
}

impl App {
    fn doc(&self) -> &Doc {
        &self.docs[self.active]
    }

    fn doc_mut(&mut self) -> &mut Doc {
        &mut self.docs[self.active]
    }

    fn new_tab(&mut self) {
        self.docs.push(Doc::open(None).0);
        self.active = self.docs.len() - 1;
    }

    fn open(&mut self, path: PathBuf) {
        if let Some(i) = self.docs.iter().position(|d| d.path.as_ref() == Some(&path)) {
            self.active = i;
            return;
        }
        let (doc, status) = Doc::open(Some(path));
        if !status.is_empty() {
            self.status = status;
        }
        if let [only] = &self.docs[..]
            && only.path.is_none()
            && !only.edited
            && only.lines.iter().all(|l| l.is_empty())
        {
            self.docs.clear();
        }
        self.docs.push(doc);
        self.active = self.docs.len() - 1;
    }

    fn select(&mut self, i: usize) {
        if i < self.docs.len() {
            self.active = i;
        }
    }

    fn cycle(&mut self, forward: bool) {
        let n = self.docs.len();
        self.active = (self.active + if forward { 1 } else { n - 1 }) % n;
    }

    fn save_at(&mut self, i: usize) {
        match self.docs[i].save() {
            Ok(p) => self.status = format!("Saved to {}", p.display()),
            Err(e) => self.status = format!("Could not save: {e}"),
        }
    }

    fn close(&mut self, i: usize) {
        if wants_save(&self.docs[i]) {
            self.save_at(i);
        }
        self.docs.remove(i);
        if self.docs.is_empty() {
            self.docs.push(Doc::open(None).0);
        }
        self.active = if i < self.active { self.active - 1 } else { self.active.min(self.docs.len() - 1) };
    }
}

fn bar_h(win: &Window) -> i32 {
    win.px(30.0)
}

struct View {
    pad: i32,
    line_h: i32,
    char_w: f32,
    ascent: i32,
    status_h: i32,
    tab_h: i32,
}

fn view(win: &Window, fonts: &Fonts) -> View {
    let size = SIZE * win.scale;
    let (ascent, descent) = fonts.mono.metrics(size);
    View { pad: win.px(10.0), line_h: ascent + descent.abs() + win.px(4.0), char_w: fonts.mono.advance(size, 'M'), ascent, status_h: win.px(22.0), tab_h: bar_h(win) }
}

fn rows(win: &Window, v: &View) -> usize {
    ((win.screen.h - v.status_h - v.tab_h - v.pad) / v.line_h).max(1) as usize
}

fn scroll_to_cursor(ed: &mut Doc, win: &Window, v: &View) {
    let n = rows(win, v);
    if ed.cursor.0 < ed.top {
        ed.top = ed.cursor.0;
    } else if ed.cursor.0 >= ed.top + n {
        ed.top = ed.cursor.0 + 1 - n;
    }
}

fn pos_at(ed: &Doc, v: &View, x: i32, y: i32) -> Pos {
    let row = (ed.top as i64 + ((y - v.tab_h - v.pad / 2).max(0) / v.line_h) as i64).clamp(0, ed.lines.len() as i64 - 1) as usize;
    let col = (((x - v.pad) as f32 / v.char_w) + 0.5).max(0.0) as usize;
    (row, col.min(chars(&ed.lines[row])))
}

fn tab_rects(win: &Window, fonts: &Fonts, names: &[String]) -> (Vec<Rect>, Rect) {
    let h = bar_h(win);
    let plus_w = win.px(32.0);
    let avail = (win.screen.w - plus_w).max(win.px(60.0));
    let size = 12.0 * win.scale;
    let nat: Vec<i32> = names.iter().map(|s| win.px(12.0) + ui::text_width(&fonts.regular, size, s) + win.px(34.0)).collect();
    let total: i32 = nat.iter().sum();
    let widths = if total <= avail {
        nat
    } else {
        let w = (avail / names.len() as i32).max(win.px(56.0));
        vec![w; names.len()]
    };
    let mut rects = Vec::with_capacity(widths.len());
    let mut x = 0;
    for w in widths {
        rects.push(Rect::new(x, 0, w, h));
        x += w;
    }
    (rects, Rect::new(win.screen.w - plus_w, 0, plus_w, h))
}

fn close_at(win: &Window, r: Rect) -> (i32, i32) {
    (r.x + r.w - win.px(12.0), r.y + r.h / 2)
}

fn close_rect(win: &Window, r: Rect) -> Rect {
    let (cx, cy) = close_at(win, r);
    let s = win.px(20.0);
    Rect::new(cx - s / 2, cy - s / 2, s, s)
}

enum TabHit {
    Tab(usize),
    Close(usize),
    New,
}

fn tab_hit(win: &Window, fonts: &Fonts, app: &App, x: i32, y: i32) -> Option<TabHit> {
    if y < 0 || y >= bar_h(win) {
        return None;
    }
    let names: Vec<String> = app.docs.iter().map(|d| d.name()).collect();
    let (rects, plus) = tab_rects(win, fonts, &names);
    if plus.contains(x, y) {
        return Some(TabHit::New);
    }
    for (i, r) in rects.iter().enumerate() {
        if r.contains(x, y) {
            return Some(if close_rect(win, *r).contains(x, y) { TabHit::Close(i) } else { TabHit::Tab(i) });
        }
    }
    None
}

fn fit(fonts: &Fonts, size: f32, text: &str, width: i32) -> String {
    if width <= 0 {
        return String::new();
    }
    if ui::text_width(&fonts.regular, size, text) <= width {
        return text.to_string();
    }
    let mut t = text.to_string();
    while !t.is_empty() && ui::text_width(&fonts.regular, size, &format!("{t}…")) > width {
        t.pop();
    }
    format!("{}…", t.trim_end())
}

fn draw_bar(win: &mut Window, fonts: &mut Fonts, app: &App) {
    let t = LIGHT;
    let scale = win.scale;
    let px = |p: f32| (p * scale + 0.5) as i32;
    let (w, h) = (win.screen.w, bar_h(win));
    win.screen.fill(0, 0, w, h, t.window);
    let names: Vec<String> = app.docs.iter().map(|d| d.name()).collect();
    let (rects, plus) = tab_rects(win, fonts, &names);
    let size = 12.0 * scale;
    let (a, d) = fonts.regular.metrics(size);
    let th = a + d.abs();
    let s = &mut win.screen;
    for (i, r) in rects.iter().enumerate() {
        let on = i == app.active;
        if on {
            ui::rounded(s, *r, px(6.0) as f32, t.button);
        } else if i > 0 && i - 1 != app.active {
            s.fill(r.x, r.y + h / 4, 1, h / 2, t.line);
        }
        let label = fit(fonts, size, &names[i], r.w - px(44.0));
        s.text(&mut fonts.regular, r.x + px(10.0), r.y + (r.h - th) / 2 + a, size, &label, if on { t.text } else { t.dim });
        if app.docs[i].edited {
            let (dx, dy) = (r.x + r.w - px(25.0), r.y + r.h / 2);
            ui::circle(s, dx as f32, dy as f32, px(2.5) as f32, t.dim);
        }
        let (cx, cy) = (r.x + r.w - px(12.0), r.y + r.h / 2);
        let k = px(3.5) as f32;
        let lw = (1.2 * scale).max(1.0);
        let col = if on { t.text } else { t.dim };
        ui::line(s, cx as f32 - k, cy as f32 - k, cx as f32 + k, cy as f32 + k, lw, col);
        ui::line(s, cx as f32 - k, cy as f32 + k, cx as f32 + k, cy as f32 - k, lw, col);
    }
    let (pxc, pyc) = plus.center();
    let k = px(5.0) as f32;
    let lw = (1.4 * scale).max(1.0);
    ui::line(s, pxc as f32 - k, pyc as f32, pxc as f32 + k, pyc as f32, lw, t.text);
    ui::line(s, pxc as f32, pyc as f32 - k, pxc as f32, pyc as f32 + k, lw, t.text);
    s.fill(0, h - 1, w, 1, t.line);
}

fn draw(win: &mut Window, fonts: &mut Fonts, app: &App) {
    let scale = win.scale;
    let px = |p: f32| (p * scale + 0.5) as i32;
    let v = view(win, fonts);
    let t = LIGHT;
    let size = SIZE * win.scale;
    let (w, h) = (win.screen.w, win.screen.h);
    let n = rows(win, &v);
    win.screen.fill(0, 0, w, h, t.panel);
    draw_bar(win, fonts, app);
    let s = &mut win.screen;
    let ed = app.doc();
    let sel = ed.selection();
    for (i, line) in ed.lines.iter().enumerate().skip(ed.top).take(n + 1) {
        let y = v.tab_h + v.pad / 2 + (i - ed.top) as i32 * v.line_h;
        if let Some((a, b)) = sel
            && i >= a.0
            && i <= b.0
        {
            let from = if i == a.0 { a.1 } else { 0 };
            let to = if i == b.0 { b.1 } else { chars(line) + 1 };
            let x0 = v.pad + (from as f32 * v.char_w) as i32;
            let x1 = v.pad + (to as f32 * v.char_w) as i32;
            s.fill(x0, y, (x1 - x0).max(1), v.line_h, rgb(179, 215, 255));
        }
        s.text(&mut fonts.mono, v.pad, y + px(2.0) + v.ascent, size, line, t.text);
        if i == ed.cursor.0 {
            let cx = v.pad + (ed.cursor.1 as f32 * v.char_w) as i32;
            s.fill(cx, y + px(1.0), px(1.5).max(1), v.line_h - px(2.0), t.accent);
        }
    }
    let sy = h - v.status_h;
    s.fill(0, sy, w, v.status_h, t.window);
    s.fill(0, sy, w, 1, t.line);
    let small = 11.0 * win.scale;
    let (a, _) = fonts.regular.metrics(small);
    let words: usize = ed.lines.iter().map(|l| l.split_whitespace().count()).sum();
    let info = format!("Line {}, column {}   {} words", ed.cursor.0 + 1, ed.cursor.1 + 1, words);
    s.text(&mut fonts.regular, v.pad, sy + (v.status_h + a) / 2 - px(1.0), small, &info, t.dim);
    if !app.status.is_empty() {
        let tw = fonts.regular.measure(small, &app.status);
        s.text(&mut fonts.regular, w - v.pad - tw, sy + (v.status_h + a) / 2 - px(1.0), small, &app.status, t.dim);
    }
}

fn main() {
    let mut app = App { docs: Vec::new(), active: 0, status: String::new(), dragging: false };
    let args: Vec<PathBuf> = std::env::args().skip(1).map(|a| full(&a)).collect();
    if args.is_empty() {
        app.new_tab();
    } else {
        for p in args {
            app.open(p);
        }
    }
    let mut title = format!("{} - TextEdit", app.doc().name());
    let mut win = match Window::open(&title, 620, 460) {
        Ok(w) => w,
        Err(e) => {
            eprintln!("textedit: cannot open a window ({e}); run it from the desktop");
            std::process::exit(1);
        }
    };
    let Some(mut fonts) = Fonts::system() else {
        eprintln!("textedit: cannot load the system fonts");
        std::process::exit(1);
    };
    while win.open {
        let Some(e) = win.next(-1) else { continue };
        let v = view(&win, &fonts);
        let page = rows(&win, &v).saturating_sub(1).max(1);
        let mut follow = true;
        match e {
            Event::Resize { .. } => {}
            Event::Close => {
                for doc in app.docs.iter_mut() {
                    if wants_save(doc)
                        && let Ok(p) = doc.save()
                    {
                        println!("Saved to {}", p.display());
                    }
                }
                break;
            }
            Event::Open => {
                while let Some(p) = window::opened() {
                    app.open(full(&p));
                }
            }
            Event::Key { key: Key::Char(c), mods } if mods & CMD != 0 => match c {
                's' => app.save_at(app.active),
                't' => app.new_tab(),
                'W' => app.close(app.active),
                '1'..='9' => app.select((c as u8 - b'0') as usize - 1),
                'a' => {
                    let ed = app.doc_mut();
                    ed.anchor = Some((0, 0));
                    let last = ed.lines.len() - 1;
                    ed.cursor = (last, chars(&ed.lines[last]));
                    follow = false;
                }
                'c' | 'x' => {
                    let text = app.doc().selected_text();
                    if !text.is_empty() {
                        window::set_clipboard(&text);
                        if c == 'x' {
                            app.doc_mut().backspace(false);
                        }
                    }
                }
                'v' => {
                    let text = window::clipboard().replace("\r\n", "\n");
                    if !text.is_empty() {
                        app.doc_mut().insert(&text);
                    }
                }
                'z' => app.doc_mut().restore(false),
                'Z' => app.doc_mut().restore(true),
                _ => continue,
            },
            Event::Key { key, mods } => match key {
                Key::Char('w') if mods & CTRL != 0 => app.close(app.active),
                Key::Tab if mods & CTRL != 0 => app.cycle(mods & SHIFT == 0),
                Key::Char(c) if !c.is_control() => app.doc_mut().insert(c.encode_utf8(&mut [0; 4])),
                Key::Char(_) => continue,
                Key::Enter => {
                    let ed = app.doc_mut();
                    let indent: String = ed.lines[ed.cursor.0].chars().take_while(|c| *c == ' ' || *c == '\t').collect();
                    ed.insert(&format!("\n{indent}"));
                }
                Key::Tab => app.doc_mut().insert("    "),
                Key::Back => app.doc_mut().backspace(false),
                Key::Delete => app.doc_mut().backspace(true),
                Key::Esc => app.doc_mut().anchor = None,
                k => app.doc_mut().step(k, mods, page),
            },
            Event::Down { x, y, button: 1, clicks, mods } => {
                if y < v.tab_h {
                    if let Some(hit) = tab_hit(&win, &fonts, &app, x, y) {
                        match hit {
                            TabHit::New => app.new_tab(),
                            TabHit::Tab(i) => app.select(i),
                            TabHit::Close(i) => app.close(i),
                        }
                    }
                    follow = false;
                } else {
                    let p = pos_at(app.doc(), &v, x, y);
                    if clicks >= 2 {
                        let ed = app.doc_mut();
                        ed.anchor = Some(ed.word_edge(p, false));
                        ed.cursor = ed.word_edge(p, true);
                    } else if mods & SHIFT != 0 {
                        if app.doc().anchor.is_none() {
                            let at = app.doc().cursor;
                            app.doc_mut().anchor = Some(at);
                        }
                        app.doc_mut().cursor = p;
                    } else {
                        app.doc_mut().cursor = p;
                        app.doc_mut().anchor = Some(p);
                        app.dragging = true;
                    }
                    app.doc_mut().want_col = None;
                    follow = false;
                }
            }
            Event::Move { x, y, held: true } if app.dragging => {
                let p = pos_at(app.doc(), &v, x, y);
                app.doc_mut().cursor = p;
            }
            Event::Up { .. } => {
                app.dragging = false;
                continue;
            }
            Event::Wheel { dy, .. } => {
                let step = dy.signum() * 3;
                let ed = app.doc_mut();
                ed.top = (ed.top as i64 + step as i64).clamp(0, ed.lines.len().saturating_sub(1) as i64) as usize;
                follow = false;
            }
            _ => continue,
        }
        if follow {
            scroll_to_cursor(app.doc_mut(), &win, &v);
        }
        let next = format!("{} - TextEdit", app.doc().name());
        if next != title {
            title = next;
            win.set_title(&title);
        }
        draw(&mut win, &mut fonts, &app);
        win.present();
    }
}
