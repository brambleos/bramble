use alloc::format;

use super::ui::{self, Key};
use super::{M, draw_centered, prefs, theme};
use crate::clock;
use crate::gfx::{Face, Rect, Surface, font, rgb, with_alpha};

const WEEKDAYS: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
const TODAY: u32 = rgb(240, 64, 56);

pub enum Click {
    None,
    Redraw,
    Settings,
}

fn days(year: i64, month: u32, day: u32) -> i64 {
    clock::days_from_civil(year, month, day)
}

fn month_len(year: i64, month: u32) -> u32 {
    let (ny, nm) = if month == 12 { (year + 1, 1) } else { (year, month + 1) };
    (days(ny, nm, 1) - days(year, month, 1)) as u32
}

fn weekday(day: i64) -> usize {
    (day + 3).rem_euclid(7) as usize
}

fn iso_week(day: i64) -> u32 {
    let wd = weekday(day) as i64;
    let thursday = day - wd + 3;
    let c = clock::civil((thursday * 86_400).max(0) as u64);
    ((thursday - days(c.year, 1, 1)) / 7 + 1) as u32
}

fn today() -> i64 {
    (prefs::local(clock::now()) / 86_400) as i64
}

pub struct Calendar {
    year: i64,
    month: u32,
    selected: i64,
    shown_today: i64,
    hits: alloc::vec::Vec<(Rect, Hit)>,
}

#[derive(Clone, Copy)]
enum Hit {
    Prev,
    Next,
    Today,
    Day(i64),
    Settings,
}

impl Calendar {
    pub fn new() -> Self {
        let t = today();
        let c = clock::civil((t * 86_400) as u64);
        Calendar { year: c.year, month: c.month, selected: t, shown_today: t, hits: alloc::vec::Vec::new() }
    }

    pub fn tick(&mut self) -> bool {
        let t = today();
        if t != self.shown_today {
            if self.selected == self.shown_today {
                self.selected = t;
            }
            self.shown_today = t;
            return true;
        }
        false
    }

    fn shift(&mut self, by: i32) {
        let total = self.year * 12 + self.month as i64 - 1 + by as i64;
        self.year = total.div_euclid(12);
        self.month = (total.rem_euclid(12) + 1) as u32;
    }

    fn go_today(&mut self) {
        let t = today();
        let c = clock::civil((t * 86_400) as u64);
        self.year = c.year;
        self.month = c.month;
        self.selected = t;
    }

    pub fn key(&mut self, k: Key) -> bool {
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
                self.go_today();
                return true;
            }
            _ => return false,
        };
        self.selected += step;
        let c = clock::civil((self.selected.max(0) * 86_400) as u64);
        self.year = c.year;
        self.month = c.month;
        true
    }

    pub fn wheel(&mut self, d: i32) -> bool {
        self.shift(if d > 0 { -1 } else { 1 });
        true
    }

    pub fn click(&mut self, _m: &M, x: i32, y: i32) -> Click {
        let Some(h) = self.hits.iter().find(|(r, _)| r.contains(x, y)).map(|(_, h)| *h) else { return Click::None };
        match h {
            Hit::Prev => self.shift(-1),
            Hit::Next => self.shift(1),
            Hit::Today => self.go_today(),
            Hit::Day(d) => {
                self.selected = d;
                let c = clock::civil((d.max(0) * 86_400) as u64);
                if c.month != self.month || c.year != self.year {
                    self.year = c.year;
                    self.month = c.month;
                }
            }
            Hit::Settings => return Click::Settings,
        }
        Click::Redraw
    }

    pub fn draw(&mut self, s: &mut Surface, m: &M) {
        let t = theme::get();
        let b = s.bounds();
        s.fill(b, t.window);
        self.hits.clear();
        let clip = b;
        let pad = m.p(18.0);
        let top = m.title_h + m.p(8.0);
        let title = format!("{} {}", clock::MONTH_NAMES[(self.month - 1) as usize], self.year);
        font::draw(s, pad as f32, top + m.p(24.0), Face::Bold, m.f(22.0), &title, t.text, clip);
        let bh = m.p(24.0);
        let next = Rect::new(b.w - pad - m.p(28.0), top + m.p(4.0), m.p(28.0), bh);
        let today_r = Rect::new(next.x - m.p(6.0) - m.p(64.0), next.y, m.p(64.0), bh);
        let prev = Rect::new(today_r.x - m.p(6.0) - m.p(28.0), next.y, m.p(28.0), bh);
        ui::button(s, m, prev, "", false);
        ui::button(s, m, today_r, "Today", false);
        ui::button(s, m, next, "", false);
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
        let now = today();
        let accent = prefs::accent();
        for k in 0..42i64 {
            let d = start + k;
            let (col, row) = ((k % 7) as i32, (k / 7) as i32);
            let cell = Rect::new(grid.x + col * cw, grid.y + row * ch, cw, ch);
            if col >= 5 {
                s.fill(cell, t.stripe);
            }
            s.fill(Rect::new(cell.x, cell.y, cell.w, 1), t.line);
            let inside = d >= first && d < first + len;
            let c = clock::civil((d.max(0) * 86_400) as u64);
            let n = format!("{}", c.day);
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
            draw_centered(s, cx, cy + m.p(5.0), if d == now { Face::Bold } else { Face::Regular }, m.font, &n, color, clip);
            if c.day == 1 && !inside {
                draw_centered(s, cx, cell.y + m.p(36.0), Face::Regular, m.f(10.0), clock::MONTHS[(c.month - 1) as usize], t.faint, clip);
            }
            self.hits.push((cell, Hit::Day(d)));
        }
        let fy = b.h - footer;
        s.fill(Rect::new(0, fy, b.w, 1), t.line);
        let sel = clock::civil((self.selected.max(0) * 86_400) as u64);
        let doy = self.selected - days(sel.year, 1, 1) + 1;
        let rel = match self.selected - now {
            0 => " · today".into(),
            1 => " · tomorrow".into(),
            -1 => " · yesterday".into(),
            n if n > 0 => format!(" · in {n} days"),
            n => format!(" · {} days ago", -n),
        };
        let text = format!(
            "{} {} {} {} · week {} · day {doy}{rel}",
            clock::DAY_NAMES[weekday(self.selected).wrapping_add(4) % 7],
            sel.day,
            clock::MONTH_NAMES[(sel.month - 1) as usize],
            sel.year,
            iso_week(self.selected)
        );
        let br = ui::button_rect(m, b.w - pad, fy, footer, "Date & Time Settings…");
        ui::button(s, m, br, "Date & Time Settings…", false);
        self.hits.push((br, Hit::Settings));
        let text = ui::ellipsize(Face::Regular, m.small, &text, br.x - pad - m.p(10.0));
        let (asc, desc) = font::metrics(Face::Regular, m.small);
        font::draw(s, pad as f32, fy + (footer + asc - desc) / 2, Face::Regular, m.small, &text, t.dim, clip);
    }
}
