use std::fs;

use bramble_draw::date::{self, DAY_NAMES, MONTH_NAMES, MONTHS};
use bramble_draw::metrics::M;
use bramble_draw::ui::{self, draw_centered};
use bramble_draw::{Face, Rect, Surface, font, rgb, theme, with_alpha};
use bramble_gui::sys::{now_seconds, syscall};
use bramble_gui::window::{CMD, Event, Key, Menu, MenuItem, NO_TITLE, SEAMLESS, Window};

const DESK_OPEN: u64 = 1038;
const FONT_DIR: &str = "/System/Library/Fonts/";
const FONTS: [&str; 4] = ["UI-Regular.ttf", "UI-Bold.ttf", "Mono-Regular.ttf", "Mono-Bold.ttf"];
const WEEKDAYS: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
const TODAY: u32 = rgb(240, 64, 56);
const MENU_TODAY: u32 = 1;
const MENU_PREV: u32 = 2;
const MENU_NEXT: u32 = 3;
const MENU_SETTINGS: u32 = 4;

#[derive(Clone, Copy)]
enum Hit {
    Prev,
    Next,
    Today,
    Day(i64),
    Settings,
}

struct Calendar {
    year: i64,
    month: u32,
    selected: i64,
    shown_today: i64,
    tz_minutes: i64,
    hits: Vec<(Rect, Hit)>,
    logged: bool,
}

fn days(year: i64, month: u32, day: u32) -> i64 {
    date::days_from_civil(year, month, day)
}

fn month_len(year: i64, month: u32) -> u32 {
    let (ny, nm) = if month == 12 { (year + 1, 1) } else { (year, month + 1) };
    (days(ny, nm, 1) - days(year, month, 1)) as u32
}

fn weekday(day: i64) -> usize {
    (day + 3).rem_euclid(7) as usize
}

fn civil(day: i64) -> date::Civil {
    date::civil((day.max(0) * 86_400) as u64)
}

fn iso_week(day: i64) -> u32 {
    let thursday = day - weekday(day) as i64 + 3;
    ((thursday - days(civil(thursday).year, 1, 1)) / 7 + 1) as u32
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

impl Calendar {
    fn new() -> Self {
        let mut c = Calendar { year: 0, month: 1, selected: 0, shown_today: 0, tz_minutes: 0, hits: Vec::new(), logged: false };
        c.read_desktop();
        let t = c.today();
        c.shown_today = t;
        c.go_to(t);
        c
    }

    fn read_desktop(&mut self) -> bool {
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
                "tz_minutes" => {
                    let tz = v.parse().unwrap_or(0);
                    changed |= tz != self.tz_minutes;
                    self.tz_minutes = tz;
                }
                _ => {}
            }
        }
        changed
    }

    fn today(&self) -> i64 {
        (now_seconds() as i64 + self.tz_minutes * 60).div_euclid(86_400)
    }

    fn tick(&mut self) -> bool {
        let changed = self.read_desktop();
        let t = self.today();
        if t != self.shown_today {
            if self.selected == self.shown_today {
                self.selected = t;
            }
            self.shown_today = t;
            return true;
        }
        changed
    }

    fn go_to(&mut self, day: i64) {
        let c = civil(day);
        self.year = c.year;
        self.month = c.month;
        self.selected = day;
    }

    fn shift(&mut self, by: i32) {
        let total = self.year * 12 + self.month as i64 - 1 + by as i64;
        self.year = total.div_euclid(12);
        self.month = (total.rem_euclid(12) + 1) as u32;
    }

    fn key(&mut self, k: Key) -> bool {
        let step = match k {
            Key::Left => -1,
            Key::Right => 1,
            Key::Up => -7,
            Key::Down => 7,
            Key::PageUp => {
                self.shift(-1);
                return true;
            }
            Key::PageDown => {
                self.shift(1);
                return true;
            }
            Key::Char('t') | Key::Home => {
                self.go_to(self.today());
                return true;
            }
            _ => return false,
        };
        self.go_to(self.selected + step);
        true
    }

    fn click(&mut self, x: i32, y: i32) -> bool {
        let Some(h) = self.hits.iter().find(|(r, _)| r.contains(x, y)).map(|(_, h)| *h) else { return false };
        match h {
            Hit::Prev => self.shift(-1),
            Hit::Next => self.shift(1),
            Hit::Today => self.go_to(self.today()),
            Hit::Day(d) => self.go_to(d),
            Hit::Settings => {
                open_settings();
                return false;
            }
        }
        true
    }

    fn draw(&mut self, s: &mut Surface, m: &M) {
        let t = theme::get();
        let b = s.bounds();
        s.fill(b, t.window);
        self.hits.clear();
        let clip = b;
        let pad = m.p(18.0);
        let top = m.p(8.0);
        let title = format!("{} {}", MONTH_NAMES[(self.month - 1) as usize], self.year);
        font::draw(s, pad as f32, top + m.p(24.0), Face::Bold, m.f(22.0), &title, t.text, clip);
        let bh = m.p(24.0);
        let next = Rect::new(b.w - pad - m.p(28.0), top + m.p(4.0), m.p(28.0), bh);
        let today_r = Rect::new(next.x - m.p(6.0) - m.p(64.0), next.y, m.p(64.0), bh);
        let prev = Rect::new(today_r.x - m.p(6.0) - m.p(28.0), next.y, m.p(28.0), bh);
        if theme::glass() {
            ui::capsule(s, m, prev.union(&next));
            ui::tool_label(s, m, today_r, "Today");
        } else {
            ui::button(s, m, prev, "", false);
            ui::button(s, m, today_r, "Today", false);
            ui::button(s, m, next, "", false);
        }
        ui::chevron(s, m, (prev.x + prev.w / 2) as f32, (prev.y + prev.h / 2) as f32, m.f(10.0), 0, t.text);
        ui::chevron(s, m, (next.x + next.w / 2) as f32, (next.y + next.h / 2) as f32, m.f(10.0), 1, t.text);
        self.hits.push((prev, Hit::Prev));
        self.hits.push((today_r, Hit::Today));
        self.hits.push((next, Hit::Next));
        let head_y = top + m.p(46.0);
        let footer = m.p(48.0);
        let grid = Rect::new(pad, head_y + m.p(22.0), b.w - 2 * pad, b.h - head_y - m.p(22.0) - footer);
        let cw = grid.w / 7;
        let ch = grid.h / 6;
        for (i, d) in WEEKDAYS.iter().enumerate() {
            draw_centered(s, grid.x + i as i32 * cw + cw / 2, head_y + m.p(14.0), Face::Bold, m.small, d, t.dim, clip);
        }
        let first = days(self.year, self.month, 1);
        let start = first - weekday(first) as i64;
        let len = month_len(self.year, self.month) as i64;
        let now = self.today();
        let accent = theme::accent();
        for k in 0..42i64 {
            let d = start + k;
            let (col, row) = ((k % 7) as i32, (k / 7) as i32);
            let cell = Rect::new(grid.x + col * cw, grid.y + row * ch, cw, ch);
            if col >= 5 {
                s.fill(cell, t.stripe);
            }
            s.fill(Rect::new(cell.x, cell.y, cell.w, 1), t.line);
            let inside = d >= first && d < first + len;
            let c = civil(d);
            let cx = cell.x + cell.w / 2;
            let cy = cell.y + m.p(18.0);
            if d == self.selected && d != now {
                s.circle(cx as f32, cy as f32, m.f(12.0), with_alpha(accent, 60));
            }
            let color = if d == now {
                s.circle(cx as f32, cy as f32, m.f(12.0), TODAY);
                rgb(255, 255, 255)
            } else if inside {
                t.text
            } else {
                t.faint
            };
            draw_centered(s, cx, cy + m.p(5.0), if d == now { Face::Bold } else { Face::Regular }, m.font, &c.day.to_string(), color, clip);
            if c.day == 1 && !inside {
                draw_centered(s, cx, cell.y + m.p(36.0), Face::Regular, m.f(10.0), MONTHS[(c.month - 1) as usize], t.faint, clip);
            }
            self.hits.push((cell, Hit::Day(d)));
        }
        let fy = b.h - footer;
        s.fill(Rect::new(0, fy, b.w, 1), t.line);
        let sel = civil(self.selected);
        let doy = self.selected - days(sel.year, 1, 1) + 1;
        let rel = match self.selected - now {
            0 => " · today".to_string(),
            1 => " · tomorrow".to_string(),
            -1 => " · yesterday".to_string(),
            n if n > 0 => format!(" · in {n} days"),
            n => format!(" · {} days ago", -n),
        };
        let text = format!(
            "{} {} {} {} · week {} · day {doy}{rel}",
            DAY_NAMES[(weekday(self.selected) + 4) % 7],
            sel.day,
            MONTH_NAMES[(sel.month - 1) as usize],
            sel.year,
            iso_week(self.selected)
        );
        let label = "Date & Time Settings…";
        let br = ui::button_rect(m, b.w - pad, fy, footer, label);
        ui::button(s, m, br, label, false);
        self.hits.push((br, Hit::Settings));
        if !self.logged {
            self.logged = true;
            println!("calendar: settings button {} {} today {} {}", br.x + br.w / 2, br.y + br.h / 2, today_r.x + today_r.w / 2, today_r.y + today_r.h / 2);
        }
        let text = ui::ellipsize(Face::Regular, m.small, &text, br.x - pad - m.p(10.0));
        let (asc, desc) = font::metrics(Face::Regular, m.small);
        font::draw(s, pad as f32, fy + (footer + asc - desc) / 2, Face::Regular, m.small, &text, t.dim, clip);
    }
}

fn open_settings() {
    let url = "settings:time";
    syscall(DESK_OPEN, url.as_ptr() as u64, url.len() as u64, 0, 0);
}

fn menus() -> Vec<Menu> {
    vec![
        Menu::new("Calendar", vec![MenuItem::new("Date & Time Settings…", MENU_SETTINGS)]),
        Menu::new(
            "View",
            vec![MenuItem::key("Go to Today", 't'), MenuItem::separator(), MenuItem::new("Previous Month", MENU_PREV), MenuItem::new("Next Month", MENU_NEXT)],
        ),
    ]
}

fn draw(win: &mut Window, cal: &mut Calendar) {
    if win.screen.w <= 1 || win.screen.h <= 1 {
        return;
    }
    let m = M::scaled(win.scale);
    let mut s = Surface { w: win.screen.w, h: win.screen.h, px: std::mem::take(&mut win.screen.px) };
    cal.draw(&mut s, &m);
    win.screen.px = s.px;
    win.present();
}

fn main() {
    if !load_fonts() {
        eprintln!("calendar: cannot load the system fonts");
        std::process::exit(1);
    }
    let mut win = match Window::open("Calendar", 600, 442) {
        Ok(w) => w,
        Err(e) => {
            eprintln!("calendar: cannot open a window ({e})");
            std::process::exit(1);
        }
    };
    win.set_style(SEAMLESS | NO_TITLE);
    win.set_menus(&menus());
    let mut cal = Calendar::new();
    println!("calendar: opened in window {}", win.id);
    draw(&mut win, &mut cal);
    let mut dirty = false;
    while win.open {
        let Some(e) = win.next(1000) else {
            if cal.tick() {
                draw(&mut win, &mut cal);
            }
            continue;
        };
        win.apply(&e);
        let redraw = match e {
            Event::Close => break,
            Event::Resize { .. } | Event::Focus(_) => {
                cal.tick();
                true
            }
            Event::Down { x, y, .. } => cal.click(x, y),
            Event::Wheel { dy, .. } => {
                cal.shift(if dy > 0 { -1 } else { 1 });
                true
            }
            Event::Menu(MENU_TODAY) => cal.key(Key::Char('t')),
            Event::Menu(MENU_PREV) => cal.key(Key::PageUp),
            Event::Menu(MENU_NEXT) => cal.key(Key::PageDown),
            Event::Menu(MENU_SETTINGS) => {
                open_settings();
                false
            }
            Event::Menu(_) => match e.shortcut() {
                Event::Key { key: Key::Char('w' | 'q'), mods } if mods & CMD != 0 => break,
                Event::Key { key: Key::Char('t'), mods } if mods & CMD != 0 => cal.key(Key::Char('t')),
                _ => false,
            },
            Event::Key { key: Key::Char('w' | 'q'), mods } if mods & CMD != 0 => break,
            Event::Key { key, mods } if mods & CMD == 0 => cal.key(key),
            _ => false,
        };
        dirty |= redraw;
        if dirty && !win.more() {
            draw(&mut win, &mut cal);
            dirty = false;
        }
    }
    win.close();
}
