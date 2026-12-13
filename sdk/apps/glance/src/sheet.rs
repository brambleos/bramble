use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::time::{Duration, Instant};

use bramble_draw::metrics::M;
use bramble_draw::{Face, Rect, Surface, font, rgb, theme, ui, with_alpha};
use glance_data::{Config, Place, Units};

pub const PAGES: [&str; 3] = ["Place", "Display", "Sections"];
const SECTIONS: [&str; 8] = ["Hourly forecast", "7-day forecast", "Rain in the next hour", "Air quality", "Sun and moon", "Calendar", "Holidays", "System"];
const KEYS: [&str; 4] = ["1234567890", "qwertyuiop", "asdfghjkl", "zxcvbnm"];
const DEBOUNCE: Duration = Duration::from_millis(700);

#[derive(Clone, Copy, PartialEq, Debug)]
enum Hit {
    Page(usize),
    Done,
    Field,
    Clear,
    Result(usize),
    Units(usize),
    Clock(usize),
    Seconds,
    Section(usize),
    Keyboard,
    Key(char),
    Back,
    Search,
}

pub enum Action {
    None,
    Redraw,
    Config,
    Close,
}

pub struct Sheet {
    pub cfg: Config,
    pub page: usize,
    query: String,
    results: Vec<Place>,
    message: Option<String>,
    keyboard: bool,
    pending: Option<Receiver<Result<Vec<Place>, String>>>,
    typed: Option<Instant>,
    hits: Vec<(Rect, Hit)>,
    pub panel: Rect,
}

fn place_line(p: &Place) -> String {
    match (p.region.is_empty(), p.country_code.is_empty()) {
        (false, false) => format!("{}, {} ({})", p.name, p.region, p.country_code),
        (false, true) => format!("{}, {}", p.name, p.region),
        (true, false) => format!("{} ({})", p.name, p.country_code),
        _ => p.name.clone(),
    }
}

fn section(c: &mut Config, i: usize) -> &mut bool {
    let s = &mut c.sections;
    match i {
        0 => &mut s.hourly,
        1 => &mut s.daily,
        2 => &mut s.rain_soon,
        3 => &mut s.air,
        4 => &mut s.sun_moon,
        5 => &mut s.calendar,
        6 => &mut s.holiday,
        _ => &mut s.system,
    }
}

fn units_index(u: &Units) -> usize {
    match u {
        Units::Metric => 0,
        Units::Uk => 1,
        Units::Us => 2,
    }
}

impl Sheet {
    pub fn new(cfg: Config, page: usize) -> Sheet {
        Sheet {
            cfg,
            page,
            query: String::new(),
            results: Vec::new(),
            message: None,
            keyboard: false,
            pending: None,
            typed: None,
            hits: Vec::new(),
            panel: Rect::default(),
        }
    }

    pub fn wake_ms(&self) -> Option<i64> {
        if self.pending.is_some() {
            return Some(100);
        }
        self.typed.map(|t| DEBOUNCE.saturating_sub(t.elapsed()).as_millis() as i64 + 5)
    }

    pub fn tick(&mut self) -> bool {
        if self.typed.is_some_and(|t| t.elapsed() >= DEBOUNCE) {
            self.typed = None;
            if self.query.trim().chars().count() >= 2 {
                self.search();
                return true;
            }
        }
        let Some(rx) = &self.pending else { return false };
        match rx.try_recv() {
            Ok(r) => {
                self.pending = None;
                match r {
                    Ok(list) => {
                        self.message = list.is_empty().then(|| format!("No places match \u{201c}{}\u{201d}", self.query.trim()));
                        self.results = list;
                        if !self.results.is_empty() {
                            self.keyboard = false;
                        }
                    }
                    Err(e) => {
                        self.results.clear();
                        self.message = Some(e);
                    }
                }
                true
            }
            Err(TryRecvError::Empty) => false,
            Err(TryRecvError::Disconnected) => {
                self.pending = None;
                self.message = Some(String::from("The search stopped"));
                true
            }
        }
    }

    fn search(&mut self) {
        let q = self.query.trim().to_string();
        if q.is_empty() {
            return;
        }
        self.typed = None;
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            let _ = tx.send(glance_data::search_places(&q));
        });
        self.pending = Some(rx);
        self.message = None;
    }

    fn typed_char(&mut self, c: char) {
        if self.query.chars().count() < 60 {
            self.query.push(c);
            self.typed = Some(Instant::now());
        }
    }

    fn backspace(&mut self) {
        self.query.pop();
        self.typed = Some(Instant::now());
        if self.query.is_empty() {
            self.typed = None;
            self.results.clear();
            self.message = None;
        }
    }

    pub fn key(&mut self, k: ui::Key) -> Action {
        match k {
            ui::Key::Esc => return Action::Close,
            ui::Key::Tab => {
                self.page = (self.page + 1) % PAGES.len();
                return Action::Redraw;
            }
            _ => {}
        }
        if self.page != 0 {
            return Action::None;
        }
        match k {
            ui::Key::Char(c) if !c.is_control() => self.typed_char(c),
            ui::Key::Back => self.backspace(),
            ui::Key::Enter => {
                if self.results.len() == 1 && self.pending.is_none() && self.typed.is_none() {
                    return self.choose(0);
                }
                self.search();
            }
            _ => return Action::None,
        }
        Action::Redraw
    }

    fn choose(&mut self, i: usize) -> Action {
        let Some(p) = self.results.get(i).cloned() else { return Action::None };
        self.cfg.place = Some(p);
        self.results.clear();
        self.query.clear();
        self.message = None;
        self.keyboard = false;
        Action::Config
    }

    pub fn click(&mut self, x: i32, y: i32) -> Action {
        if !self.panel.contains(x, y) {
            return Action::Close;
        }
        let Some(h) = self.hits.iter().rev().find(|(r, _)| r.contains(x, y)).map(|(_, h)| *h) else { return Action::None };
        match h {
            Hit::Page(p) => self.page = p,
            Hit::Done => return Action::Close,
            Hit::Field => {}
            Hit::Clear => {
                self.query.clear();
                self.results.clear();
                self.message = None;
                self.typed = None;
            }
            Hit::Result(i) => return self.choose(i),
            Hit::Units(i) => {
                self.cfg.units = [Units::Metric, Units::Uk, Units::Us][i];
                return Action::Config;
            }
            Hit::Clock(i) => {
                self.cfg.clock_24h = i == 0;
                return Action::Config;
            }
            Hit::Seconds => {
                self.cfg.seconds = !self.cfg.seconds;
                return Action::Config;
            }
            Hit::Section(i) => {
                let s = section(&mut self.cfg, i);
                *s = !*s;
                return Action::Config;
            }
            Hit::Keyboard => self.keyboard = !self.keyboard,
            Hit::Key(c) => self.typed_char(c),
            Hit::Back => self.backspace(),
            Hit::Search => self.search(),
        }
        Action::Redraw
    }

    pub fn draw(&mut self, s: &mut Surface, m: &M) {
        let t = theme::get();
        let b = s.bounds();
        s.blend_fill(b, with_alpha(rgb(0, 0, 0), 120));
        let margin = m.p(12.0).min(b.w / 20);
        let w = m.p(520.0).min(b.w - 2 * margin);
        let h = m.p(380.0).min(b.h - 2 * margin);
        let r = Rect::new((b.w - w) / 2, (b.h - h) / 2, w, h);
        self.panel = r;
        self.hits.clear();
        s.rounded(r, m.f(12.0), t.alert | 0xFF00_0000);
        s.rounded_border(r, m.f(12.0), 1.0, t.menu_border);
        let pad = m.p(14.0).min(w / 16);
        let row = m.p(26.0);
        let done = ui::button_rect(m, r.right() - pad, r.y + pad, row, "Done");
        ui::button(s, m, done, "Done", true);
        self.hits.push((done.grow(m.p(4.0)), Hit::Done));
        let seg = Rect::new(r.x + pad, done.y, done.x - m.p(10.0) - r.x - pad, done.h);
        for (i, sr) in ui::segmented(s, m, seg, &PAGES, self.page).into_iter().enumerate() {
            self.hits.push((sr, Hit::Page(i)));
        }
        let body = Rect::new(r.x + pad, done.bottom() + m.p(14.0), w - 2 * pad, r.bottom() - done.bottom() - m.p(14.0) - pad);
        match self.page {
            0 => self.draw_place(s, m, body),
            1 => self.draw_display(s, m, body),
            _ => self.draw_sections(s, m, body),
        }
    }

    fn draw_place(&mut self, s: &mut Surface, m: &M, body: Rect) {
        let t = theme::get();
        let clip = s.bounds();
        let (asc, desc) = font::metrics(Face::Regular, m.font);
        let current = self.cfg.place.as_ref().map_or(String::from("No place chosen"), place_line);
        let label = "Showing";
        font::draw(s, body.x as f32, body.y + asc - m.p(2.0), Face::Regular, m.small, label, t.dim, clip);
        let lw = font::measure(Face::Regular, m.small, label) + m.p(8.0);
        let cur = ui::ellipsize(Face::Bold, m.font, &current, body.w - lw);
        font::draw(s, (body.x + lw) as f32, body.y + asc - m.p(2.0), Face::Bold, m.font, &cur, t.text, clip);
        let fy = body.y + m.p(24.0);
        let kb = ui::button_rect(m, body.right(), fy, m.p(26.0), "Keyboard");
        ui::button_state(s, m, kb, "Keyboard", false, self.keyboard, true);
        self.hits.push((kb, Hit::Keyboard));
        let field = Rect::new(body.x, fy + m.p(2.0), kb.x - m.p(8.0) - body.x, m.p(24.0));
        if let Some(c) = ui::search_field(s, m, field, &self.query, true) {
            self.hits.push((c.grow(m.p(4.0)), Hit::Clear));
        }
        self.hits.push((field, Hit::Field));
        let mut y = field.bottom() + m.p(12.0);
        if self.keyboard {
            self.draw_keyboard(s, m, Rect::new(body.x, y, body.w, body.bottom() - y));
            return;
        }
        let status = if self.pending.is_some() {
            Some(String::from("Searching…"))
        } else if let Some(msg) = &self.message {
            Some(msg.clone())
        } else if self.results.is_empty() && self.query.is_empty() {
            Some(String::from("Type a town or city, then press Return."))
        } else {
            None
        };
        if let Some(msg) = status {
            for line in ui::wrap(&msg, Face::Regular, m.small, body.w).into_iter().take(3) {
                font::draw(s, body.x as f32, y + asc, Face::Regular, m.small, &line, t.dim, clip);
                y += m.p(16.0);
            }
            return;
        }
        let rh = m.p(30.0);
        for (i, p) in self.results.iter().enumerate() {
            if y + rh > body.bottom() {
                break;
            }
            let rr = Rect::new(body.x, y, body.w, rh);
            if i > 0 {
                s.fill(Rect::new(rr.x, rr.y, rr.w, 1), t.line);
            }
            let base = y + (rh + asc - desc) / 2;
            let name = ui::ellipsize(Face::Bold, m.font, &p.name, body.w / 2);
            let end = font::draw(s, (body.x + m.p(4.0)) as f32, base, Face::Bold, m.font, &name, t.text, clip) as i32;
            let rest = [p.region.as_str(), p.country_code.as_str()].iter().filter(|x| !x.is_empty()).cloned().collect::<Vec<_>>().join(", ");
            let rest = ui::ellipsize(Face::Regular, m.font, &rest, body.right() - end - m.p(12.0));
            font::draw(s, (end + m.p(8.0)) as f32, base, Face::Regular, m.font, &rest, t.dim, clip);
            self.hits.push((rr, Hit::Result(i)));
            y += rh;
        }
    }

    fn draw_keyboard(&mut self, s: &mut Surface, m: &M, area: Rect) {
        let t = theme::get();
        let clip = s.bounds();
        let gap = m.p(4.0).max(2);
        let kh = ((area.h - 4 * gap) / 5).min(m.p(34.0));
        let kw = (area.w - 9 * gap) / 10;
        let (asc, desc) = font::metrics(Face::Regular, m.font);
        let key = |s: &mut Surface, r: Rect, label: &str, strong: bool| {
            s.rounded(r, m.f(5.0), if strong { theme::accent() } else { t.button });
            s.rounded_border(r, m.f(5.0), 1.0, t.button_border);
            let tw = font::measure(Face::Regular, m.font, label);
            font::draw(s, (r.x + (r.w - tw) / 2) as f32, r.y + (r.h + asc - desc) / 2, Face::Regular, m.font, label, if strong { rgb(255, 255, 255) } else { t.text }, clip);
        };
        for (ri, keys) in KEYS.iter().enumerate() {
            let n = keys.chars().count() as i32;
            let y = area.y + ri as i32 * (kh + gap);
            let x0 = area.x + (area.w - (n * kw + (n - 1) * gap)) / 2 - if ri == 3 { (kw + gap) * 3 / 4 } else { 0 };
            for (i, c) in keys.chars().enumerate() {
                let r = Rect::new(x0 + i as i32 * (kw + gap), y, kw, kh);
                key(s, r, &c.to_string(), false);
                self.hits.push((r, Hit::Key(c)));
            }
            if ri == 3 {
                let r = Rect::new(x0 + n * (kw + gap), y, kw * 3 / 2 + gap, kh);
                key(s, r, "\u{232B}", false);
                self.hits.push((r, Hit::Back));
            }
        }
        let y = area.y + 4 * (kh + gap);
        let sw = kw * 3 + gap * 2;
        let space = Rect::new(area.x + (area.w - (kw * 5 + gap * 4)) / 2 - sw / 2, y, kw * 5 + gap * 4, kh);
        key(s, space, "space", false);
        self.hits.push((space, Hit::Key(' ')));
        let go = Rect::new(space.right() + gap, y, sw, kh);
        key(s, go, "Search", true);
        self.hits.push((go, Hit::Search));
    }

    fn draw_display(&mut self, s: &mut Surface, m: &M, body: Rect) {
        let t = theme::get();
        let clip = s.bounds();
        let (asc, desc) = font::metrics(Face::Regular, m.font);
        let rh = m.p(34.0).min(body.h / 4);
        let label_w = body.w * 2 / 5;
        let ctrl = |y: i32| Rect::new(body.x + label_w, y + (rh - m.p(24.0)) / 2, body.w - label_w, m.p(24.0));
        let mut y = body.y;
        font::draw(s, body.x as f32, y + (rh + asc - desc) / 2, Face::Regular, m.font, "Units", t.text, clip);
        for (i, r) in ui::segmented(s, m, ctrl(y), &["Metric", "UK", "US"], units_index(&self.cfg.units)).into_iter().enumerate() {
            self.hits.push((r, Hit::Units(i)));
        }
        y += rh;
        let note = ["°C, km/h and mm", "°C, mph and mm", "°F, mph and inches"][units_index(&self.cfg.units)];
        font::draw(s, (body.x + label_w + m.p(2.0)) as f32, y + m.p(4.0), Face::Regular, m.small, note, t.dim, clip);
        y += m.p(16.0);
        font::draw(s, body.x as f32, y + (rh + asc - desc) / 2, Face::Regular, m.font, "Clock", t.text, clip);
        for (i, r) in ui::segmented(s, m, ctrl(y), &["24-hour", "12-hour"], if self.cfg.clock_24h { 0 } else { 1 }).into_iter().enumerate() {
            self.hits.push((r, Hit::Clock(i)));
        }
        y += rh + m.p(6.0);
        font::draw(s, body.x as f32, y + (rh + asc - desc) / 2, Face::Regular, m.font, "Show seconds", t.text, clip);
        let tg = ui::toggle_rect(m, Rect::new(body.x, y, body.w + m.p(12.0), rh));
        ui::toggle(s, m, tg, self.cfg.seconds, true);
        self.hits.push((Rect::new(body.x, y, body.w, rh), Hit::Seconds));
    }

    fn draw_sections(&mut self, s: &mut Surface, m: &M, body: Rect) {
        let t = theme::get();
        let clip = s.bounds();
        let (asc, desc) = font::metrics(Face::Regular, m.font);
        let cols = if body.w >= m.p(400.0) { 2 } else { 1 };
        let rows = SECTIONS.len().div_ceil(cols) as i32;
        let note_h = m.p(if cols == 1 { 30.0 } else { 18.0 });
        let rh = ((body.h - note_h) / rows).min(m.p(34.0));
        let gap = m.p(24.0);
        let cw = (body.w - gap * (cols as i32 - 1)) / cols as i32;
        for (i, name) in SECTIONS.iter().enumerate() {
            let (c, r) = ((i / rows as usize) as i32, (i % rows as usize) as i32);
            let rr = Rect::new(body.x + c * (cw + gap), body.y + r * rh, cw, rh);
            if r > 0 {
                s.fill(Rect::new(rr.x, rr.y, rr.w, 1), t.line);
            }
            let tg = ui::toggle_rect(m, Rect::new(rr.x, rr.y, rr.w + m.p(12.0), rh));
            let label = ui::ellipsize(Face::Regular, m.font, name, tg.x - rr.x - m.p(8.0));
            font::draw(s, rr.x as f32, rr.y + (rh + asc - desc) / 2, Face::Regular, m.font, &label, t.text, clip);
            let on = *section(&mut self.cfg, i);
            ui::toggle(s, m, tg, on, true);
            self.hits.push((rr, Hit::Section(i)));
        }
        let mut ny = body.y + rows * rh + m.p(14.0);
        for line in ui::wrap("Sections with nothing to show stay hidden. Larger screens show more of them.", Face::Regular, m.small, body.w) {
            if ny > body.bottom() + m.p(4.0) {
                break;
            }
            font::draw(s, body.x as f32, ny, Face::Regular, m.small, &line, t.dim, clip);
            ny += m.p(14.0);
        }
    }
}
