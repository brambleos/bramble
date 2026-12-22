use std::fs;

use bramble_draw::art::{self, Glyph, Look};
use bramble_draw::brand;
use bramble_draw::metrics::M;
use bramble_draw::ui;
use bramble_draw::ui::{Group, button, button_rect, ellipsize, human, mem_size};
use bramble_draw::{Face, Rect, Surface, font, rgb, rgba, theme};
use bramble_gui::sys::now_seconds;
use bramble_gui::window::{self, CMD, Event, FULL, Key, Menu, MenuItem, Window};

const FONT_DIR: &str = "/System/Library/Fonts/";
const FONTS: [&str; 4] = ["UI-Regular.ttf", "UI-Bold.ttf", "Mono-Regular.ttf", "Mono-Bold.ttf"];
const SECTIONS: [&str; 7] = ["Overview", "Hardware", "Memory", "Displays", "Storage", "Network", "Software"];
const MARKS: [Glyph; 7] = [Glyph::Info, Glyph::Chip, Glyph::Memory, Glyph::Display, Glyph::Drive, Glyph::Globe, Glyph::Gear];
const SIDE: f32 = 178.0;
const TOOLBAR: f32 = 44.0;
const FOOT: f32 = 46.0;
const FREE: u32 = rgb(142, 142, 147);
const NOTE_S: u64 = 5;
const REFRESH_MS: i64 = 2000;

#[derive(Clone, Copy, PartialEq)]
enum Hit {
    Section(usize),
    Copy,
    Save,
}

#[derive(Clone)]
struct Part {
    label: String,
    bytes: u64,
    color: u32,
}

#[derive(Clone, Default)]
struct Card {
    heading: Option<String>,
    rows: Vec<(String, String)>,
    bar: Vec<Part>,
    total: u64,
    lines: Vec<String>,
    note: Option<String>,
}

#[derive(Default)]
struct Facts {
    version: String,
    board: String,
    sections: Vec<Vec<Card>>,
}

struct App {
    section: usize,
    raw: String,
    facts: Facts,
    hits: Vec<(Rect, Hit)>,
    scroll: i32,
    content_h: i32,
    view_h: i32,
    note: Option<(String, u64)>,
    size: (i32, i32),
    active: bool,
    full: bool,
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

fn read_theme() -> bool {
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

fn parse(text: &str) -> Facts {
    let mut f = Facts::default();
    for line in text.lines() {
        let mut it = line.split('\t');
        let Some(tag) = it.next() else { continue };
        let a: Vec<&str> = it.collect();
        let get = |i: usize| a.get(i).copied().unwrap_or("").to_string();
        let num = |i: usize| a.get(i).and_then(|v| v.parse::<u64>().ok()).unwrap_or(0);
        match tag {
            "version" => f.version = get(0),
            "board" => f.board = get(0),
            "section" => f.sections.push(Vec::new()),
            "card" => {
                if let Some(s) = f.sections.last_mut() {
                    s.push(Card::default());
                }
            }
            _ => {
                let Some(c) = f.sections.last_mut().and_then(|s| s.last_mut()) else { continue };
                match tag {
                    "heading" => c.heading = Some(get(0)),
                    "row" => c.rows.push((get(0), get(1))),
                    "bar" => c.total = num(0),
                    "part" => c.bar.push(Part { label: get(0), bytes: num(1), color: u32::from_str_radix(&get(2), 16).unwrap_or(FREE) }),
                    "line" => c.lines.push(get(0)),
                    "note" => c.note = Some(get(0)),
                    _ => {}
                }
            }
        }
    }
    f
}

fn home() -> String {
    std::env::var("HOME").unwrap_or_else(|_| String::from("/root"))
}

impl App {
    fn new() -> Self {
        let mut a = App { section: 0, raw: String::new(), facts: Facts::default(), hits: Vec::new(), scroll: 0, content_h: 0, view_h: 0, note: None, size: (0, 0), active: true, full: false };
        a.refresh();
        a
    }

    fn refresh(&mut self) -> bool {
        let themed = read_theme();
        let raw = fs::read_to_string("/proc/bramble/sysinfo").unwrap_or_default();
        if raw == self.raw {
            return themed;
        }
        self.facts = parse(&raw);
        self.raw = raw;
        true
    }

    fn say(&mut self, text: &str) {
        self.note = Some((String::from(text), now_seconds()));
    }

    fn select(&mut self, at: usize) -> bool {
        if at >= SECTIONS.len() || at == self.section {
            return false;
        }
        self.section = at;
        self.scroll = 0;
        println!("sysinfo: section {}", SECTIONS[at]);
        true
    }

    fn copy(&mut self) {
        let text = fs::read_to_string("/proc/bramble/report").unwrap_or_default();
        window::set_clipboard(&text);
        println!("sysinfo: report copied, {} lines, {} bytes", text.lines().count(), text.len());
        self.say("The report is on the clipboard; paste it in Terminal with Cmd+V.");
    }

    fn save(&mut self) {
        let path = format!("{}/System Information.txt", home().trim_end_matches('/'));
        let text = fs::read_to_string("/proc/bramble/report").unwrap_or_default();
        match fs::write(&path, text.as_bytes()) {
            Ok(()) => {
                println!("sysinfo: report saved to {path}");
                self.say(&format!("Saved to {path}."));
            }
            Err(e) => self.say(&format!("The report was not saved to {path}: {e}.")),
        }
    }

    fn click(&mut self, x: i32, y: i32) -> bool {
        let Some(&(_, hit)) = self.hits.iter().find(|(r, _)| r.contains(x, y)) else { return false };
        match hit {
            Hit::Section(i) => self.select(i),
            Hit::Copy => {
                self.copy();
                true
            }
            Hit::Save => {
                self.save();
                true
            }
        }
    }

    fn key(&mut self, k: Key) -> bool {
        let last = SECTIONS.len() - 1;
        let next = match k {
            Key::Down | Key::Right => (self.section + 1).min(last),
            Key::Up | Key::Left => self.section.saturating_sub(1),
            Key::Home => 0,
            Key::End => last,
            _ => return false,
        };
        self.select(next)
    }

    fn band(&self, m: &M) -> i32 {
        if self.full { m.toolbar_h } else { m.p(TOOLBAR) }
    }

    fn in_band(&self, m: &M, x: i32, y: i32) -> bool {
        self.full && y < self.band(m) && !self.hits.iter().any(|(r, _)| r.contains(x, y)) && (x >= m.p(SIDE) || y < m.toolbar_h - m.p(4.0))
    }

    fn wheel(&mut self, m: &M, d: i32) -> bool {
        let max = (self.content_h - self.view_h).max(0);
        let next = (self.scroll - d * m.p(24.0)).clamp(0, max);
        if next == self.scroll {
            return false;
        }
        self.scroll = next;
        true
    }

    fn draw(&mut self, s: &mut Surface, m: &M) {
        if self.note.as_ref().is_some_and(|&(_, at)| now_seconds().saturating_sub(at) > NOTE_S) {
            self.note = None;
        }
        self.hits.clear();
        let b = s.bounds();
        let t = theme::get();
        let active = self.active;
        let side = m.p(SIDE);
        let tb = self.band(m);
        let clip = s.bounds();
        s.fill(b, t.window);
        let cx = side + m.p(20.0);
        let cw = b.w - side - m.p(40.0);
        let top = tb + m.p(14.0);
        self.view_h = b.h - tb - m.p(FOOT);
        if self.size != (b.w, b.h) {
            self.size = (b.w, b.h);
            announce(m, b, self.full);
        }
        let cards = self.facts.sections.get(self.section).cloned().unwrap_or_default();
        let mut g = Group { s, m, x: cx, w: cw, y: top - self.scroll };
        if self.section == 0 {
            hero(&mut g, m, &self.facts);
        }
        for card in &cards {
            draw_card(&mut g, card);
        }
        if let Some((text, _)) = &self.note {
            let text = text.clone();
            g.note(&text);
        }
        self.content_h = g.y + self.scroll - top + m.p(12.0);
        let max = (self.content_h - self.view_h).max(0);
        if self.scroll > max {
            self.scroll = max;
        }
        s.fill(Rect::new(side, 0, b.w - side, tb), t.window);
        font::draw(s, cx as f32, tb / 2 + m.p(6.0), Face::Bold, m.f(15.0), SECTIONS[self.section], t.text, clip);
        if self.scroll > 0 || !self.full {
            s.fill(Rect::new(side, tb - 1, b.w - side, 1), t.line);
        }
        let foot = Rect::new(side, b.h - m.p(FOOT), b.w - side, m.p(FOOT));
        s.fill(foot, t.window);
        s.fill(Rect::new(side, foot.y, b.w - side, 1), t.line);
        let (copy, save) = buttons(m, b);
        button(s, m, copy, "Copy Report", true);
        button(s, m, save, "Save…", false);
        self.hits.push((copy, Hit::Copy));
        self.hits.push((save, Hit::Save));
        if max > 0 {
            let track = b.h - tb - m.p(FOOT) - m.p(8.0);
            let len = (track * self.view_h / self.content_h.max(1)).max(m.p(30.0));
            let pos = tb + m.p(4.0) + (track - len) * self.scroll / max;
            s.rounded(Rect::new(b.w - m.p(8.0), pos, m.p(5.0), len), m.f(2.5), if t.dark { rgba(255, 255, 255, 70) } else { rgba(0, 0, 0, 70) });
        }
        s.fill(Rect::new(0, 0, side, b.h), if active { t.sidebar } else { t.sidebar_off });
        s.fill(Rect::new(side - 1, 0, 1, b.h), t.divider);
        let (asc, desc) = font::metrics(Face::Regular, m.font);
        for (i, r) in section_rects(m, self.full).into_iter().enumerate() {
            let picked = i == self.section;
            if picked {
                ui::sidebar_pill(s, m, r, active);
            }
            let lit = picked && ui::picked_accent(active);
            let ink = if lit { rgb(255, 255, 255) } else { t.glyph };
            let ic = Rect::new(r.x + m.p(4.0), r.y + (r.h - m.p(18.0)) / 2, m.p(18.0), m.p(18.0));
            art::glyph(s, MARKS[i], (ic.x + ic.w / 2) as f32, (ic.y + ic.h / 2) as f32, ic.w as f32, ink, if lit { theme::accent() } else { t.sidebar });
            font::draw(s, (ic.right() + m.p(8.0)) as f32, r.y + (r.h + asc - desc) / 2, Face::Regular, m.font, SECTIONS[i], if lit { rgb(255, 255, 255) } else { t.text }, clip);
            self.hits.push((r, Hit::Section(i)));
        }
    }
}

fn announce(m: &M, b: Rect, full: bool) {
    let lift = if full { m.title_h } else { 0 };
    for (i, r) in section_rects(m, full).into_iter().enumerate() {
        println!("sysinfo: {} at {} {} {} {}", SECTIONS[i], r.x, r.y - lift, r.w, r.h);
    }
    let (copy, save) = buttons(m, b);
    for (name, r) in [("copy", copy), ("save", save)] {
        println!("sysinfo: {name} at {} {} {} {}", r.x, r.y - lift, r.w, r.h);
    }
}

fn buttons(m: &M, b: Rect) -> (Rect, Rect) {
    let h = m.p(22.0);
    let top = b.h - m.p(FOOT) + (m.p(FOOT) - h) / 2;
    let save = button_rect(m, b.w - m.p(16.0), top, h, "Save…");
    let copy = button_rect(m, save.x - m.p(8.0), top, h, "Copy Report");
    (copy, save)
}

fn section_rects(m: &M, full: bool) -> Vec<Rect> {
    let side = m.p(SIDE);
    let h = m.p(26.0);
    let mut y = if full { m.toolbar_h } else { m.p(12.0) };
    let mut out = Vec::new();
    for _ in 0..SECTIONS.len() {
        out.push(Rect::new(m.p(10.0), y, side - m.p(18.0), h));
        y += h + m.p(2.0);
    }
    out
}

fn hero(g: &mut Group, m: &M, f: &Facts) {
    let t = theme::get();
    let clip = g.s.bounds();
    let cx = g.x + g.w / 2;
    let look = if t.dark { Look::Dark } else { Look::Light };
    let room = (g.w - m.p(40.0)) as f32;
    let h = m.p(52.0).min((room * brand::LOGO.height / brand::LOGO.width) as i32) as f32;
    let w = h * brand::LOGO.width / brand::LOGO.height;
    art::wordmark(g.s, cx as f32 - w / 2.0, (g.y + m.p(8.0)) as f32, h, look);
    g.y += m.p(16.0) + h as i32;
    let title = "BrambleOS";
    let tw = font::measure(Face::Bold, m.f(18.0), title);
    font::draw(g.s, (cx - tw / 2) as f32, g.y + m.p(14.0), Face::Bold, m.f(18.0), title, t.text, clip);
    g.y += m.p(22.0);
    let sub = format!("Version {} · {}", f.version, f.board);
    let sw = font::measure(Face::Regular, m.small, &sub);
    font::draw(g.s, (cx - sw / 2) as f32, g.y + m.p(11.0), Face::Regular, m.small, &sub, t.dim, clip);
    g.y += m.p(26.0);
}

fn draw_card(g: &mut Group, b: &Card) {
    let m = *g.m;
    let t = theme::get();
    if let Some(h) = &b.heading {
        g.heading(h);
    }
    if !b.rows.is_empty() {
        let heights = vec![m.p(34.0); b.rows.len()];
        let rects = g.card_rows(&heights);
        for ((label, value), r) in b.rows.iter().zip(rects) {
            g.label(r, label, true);
            let lw = font::measure(Face::Regular, m.font, label);
            let room = (r.w - lw - m.p(36.0)).max(m.p(48.0));
            let shown = ellipsize(Face::Regular, m.font, value, room);
            g.value(r, &shown);
        }
    }
    if !b.bar.is_empty() {
        draw_bar(g, &b.bar, b.total, b.heading.as_deref() == Some("Physical memory"));
    }
    if !b.lines.is_empty() {
        let clip = g.s.bounds();
        let step = m.p(16.0);
        let r = Rect::new(g.x, g.y, g.w, step * b.lines.len() as i32 + m.p(18.0));
        g.s.rounded(r, m.f(9.0), t.card);
        g.s.rounded_border(r, m.f(9.0), 1.0, t.card_border);
        for (i, text) in b.lines.iter().enumerate() {
            let shown = ellipsize(Face::Regular, m.small, text, r.w - m.p(24.0));
            font::draw(g.s, (r.x + m.p(12.0)) as f32, r.y + m.p(12.0) + i as i32 * step, Face::Regular, m.small, &shown, t.dim, clip);
        }
        g.y += r.h + m.p(14.0);
    }
    if let Some(n) = &b.note {
        g.note(n);
    }
}

fn draw_bar(g: &mut Group, parts: &[Part], total: u64, mem: bool) {
    let m = *g.m;
    let t = theme::get();
    let sum: u64 = parts.iter().map(|p| p.bytes).sum();
    let total = total.max(sum).max(1);
    let h = m.p(16.0);
    let r = Rect::new(g.x, g.y, g.w, h);
    g.s.rounded(r, m.f(8.0), t.control);
    let mut x = r.x;
    for p in parts {
        let w = (r.w as u128 * p.bytes as u128 / total as u128) as i32;
        if w > 0 {
            g.s.rounded_in(r, m.f(8.0), p.color, Rect::new(x, r.y, w, h));
        }
        x += w;
    }
    g.s.rounded_border(r, m.f(8.0), 1.0, t.card_border);
    g.y += h + m.p(8.0);
    let clip = g.s.bounds();
    let mut legend: Vec<Part> = parts.to_vec();
    if total > sum {
        legend.push(Part { label: String::from("Free"), bytes: total - sum, color: FREE });
    }
    let mut x = g.x + m.p(4.0);
    for p in &legend {
        let text = format!("{} {}", p.label, if mem { mem_size(p.bytes) } else { human(p.bytes) });
        let tw = font::measure(Face::Regular, m.small, &text);
        if x + tw > g.x + g.w - m.p(10.0) {
            break;
        }
        g.s.circle(x as f32 + m.f(4.0), g.y as f32 + m.f(5.0), m.f(4.0), p.color);
        font::draw(g.s, (x + m.p(13.0)) as f32, g.y + m.p(9.0), Face::Regular, m.small, &text, t.dim, clip);
        x += m.p(22.0) + tw;
    }
    g.y += m.p(20.0);
}

fn menus() -> Vec<Menu> {
    vec![Menu::new("File", vec![MenuItem::key("Save Report…", 's')]), Menu::new("Edit", vec![MenuItem::key("Copy Report", 'c')])]
}

fn draw(win: &mut Window, app: &mut App) {
    if win.screen.w <= 1 || win.screen.h <= 1 {
        return;
    }
    let m = M::scaled(win.scale);
    let mut s = Surface { w: win.screen.w, h: win.screen.h, px: std::mem::take(&mut win.screen.px) };
    app.draw(&mut s, &m);
    win.screen.px = s.px;
    win.present();
}

fn command(app: &mut App, key: Key, mods: u32) -> Option<bool> {
    if mods & CMD == 0 {
        return Some(app.key(key));
    }
    match key {
        Key::Char('w' | 'q') => None,
        Key::Char('c') => {
            app.copy();
            Some(true)
        }
        Key::Char('s') => {
            app.save();
            Some(true)
        }
        _ => Some(false),
    }
}

fn main() {
    if !load_fonts() {
        eprintln!("sysinfo: cannot load the system fonts");
        std::process::exit(1);
    }
    let mut win = match Window::open("System Information", 860, 560) {
        Ok(w) => w,
        Err(e) => {
            eprintln!("sysinfo: cannot open a window ({e})");
            std::process::exit(1);
        }
    };
    win.set_menus(&menus());
    win.set_style(FULL);
    let mut app = App::new();
    app.full = win.full();
    println!("sysinfo: opened in window {}", win.id);
    draw(&mut win, &mut app);
    let mut dirty = false;
    // Whether the window can be seen: a page of figures nobody can see is not worth
    // reading /proc for twice a second, so out of sight there is no timeout at all.
    let mut shown = true;
    while win.open {
        let Some(e) = win.next(if shown { REFRESH_MS } else { -1 }) else {
            let expired = app.note.as_ref().is_some_and(|&(_, at)| now_seconds().saturating_sub(at) > NOTE_S);
            if app.refresh() || expired {
                draw(&mut win, &mut app);
            }
            continue;
        };
        win.apply(&e);
        let redraw = match e {
            Event::Close => break,
            Event::Resize { .. } => true,
            Event::Focus(on) => {
                app.active = on;
                app.refresh();
                true
            }
            Event::Shown(on) => {
                shown = on;
                if on {
                    app.refresh()
                } else {
                    false
                }
            }
            Event::Down { x, y, clicks, .. } if app.in_band(&M::scaled(win.scale), x, y) => {
                if clicks >= 2 {
                    win.zoom();
                } else {
                    win.begin_move();
                }
                false
            }
            Event::Down { x, y, .. } => app.click(x, y),
            Event::Wheel { dy, .. } => {
                let m = M::scaled(win.scale);
                app.wheel(&m, dy)
            }
            Event::Menu(_) => match e.shortcut() {
                Event::Key { key, mods } => match command(&mut app, key, mods) {
                    Some(r) => r,
                    None => break,
                },
                _ => false,
            },
            Event::Key { key, mods } => match command(&mut app, key, mods) {
                Some(r) => r,
                None => break,
            },
            _ => false,
        };
        dirty |= redraw;
        if dirty && shown && !win.more() {
            draw(&mut win, &mut app);
            dirty = false;
        }
    }
    win.close();
}
