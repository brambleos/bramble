use bramble_draw::{Face, Rect, Surface, rgb, with_alpha};
use glance_data::{Condition, Config, Day, Hour, Snapshot};

use crate::icons;
use crate::text::{self, cap, deg};

pub const INK: u32 = rgb(250, 251, 253);
const RAIN_INK: u32 = rgb(150, 202, 255);
const WARN: u32 = rgb(255, 196, 96);
const BAYER: [f32; 16] = [0.03, 0.53, 0.16, 0.66, 0.78, 0.28, 0.91, 0.41, 0.22, 0.72, 0.09, 0.59, 0.97, 0.47, 0.84, 0.34];

fn dim() -> u32 {
    with_alpha(INK, 196)
}

fn faint() -> u32 {
    with_alpha(INK, 150)
}

fn hair() -> u32 {
    with_alpha(INK, 38)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Class {
    Compact,
    Portrait,
    Medium,
    Large,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Hit {
    Settings,
    Place,
    Retry,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Align {
    Right,
    Center,
}

pub struct Zone {
    tz: Option<bramble_tz::Tz>,
}

impl Zone {
    pub fn named(name: Option<&str>) -> Zone {
        let tz = name.and_then(bramble_tz::load).or_else(|| Some(bramble_tz::Cache::new().tz().clone()));
        Zone { tz }
    }

    pub fn local(&self, t: i64) -> i64 {
        self.tz.as_ref().map_or(t, |z| z.local(t))
    }
}

pub struct View<'a> {
    pub snap: &'a Snapshot,
    pub config: &'a Config,
    pub zone: &'a Zone,
    pub busy: bool,
    pub now: i64,
}

impl View<'_> {
    fn local(&self, t: i64) -> i64 {
        self.zone.local(t)
    }

    fn weather(&self) -> bool {
        self.snap.place.is_some() && self.snap.now.is_some()
    }

    fn upcoming(&self) -> Vec<&Hour> {
        self.snap.hours.iter().filter(|h| h.at + 3600 > self.now).collect()
    }

    fn today(&self) -> Option<&Day> {
        let c = text::civil(self.local(self.now));
        self.snap.days.iter().find(|d| d.date == (c.year as i32, c.month as u8, c.day as u8)).or(self.snap.days.first())
    }

    fn days(&self) -> Vec<&Day> {
        let c = text::civil(self.local(self.now));
        let key = (c.year as i32, c.month as u8, c.day as u8);
        self.snap.days.iter().filter(|d| d.date >= key).collect()
    }
}

#[derive(Clone, Copy, Default)]
struct Slot {
    x: i32,
    base: i32,
    size: f32,
    centered: bool,
    width: i32,
}

#[derive(Clone, Copy, Default)]
struct Status {
    left: i32,
    right: i32,
    base: i32,
    size: f32,
}

pub struct Board {
    pub w: i32,
    pub h: i32,
    pub scale: f32,
    pub class: Class,
    k: f32,
    base: Surface,
    cache: icons::Cache,
    pub hits: Vec<(Rect, Hit)>,
    slot: Slot,
    status: Status,
    pub time_rect: Rect,
    pub secs_rect: Rect,
    pub status_rect: Rect,
    pub key: (i64, i64, u32),
}

fn sky(group: u8, phase: u8) -> (u32, u32) {
    match (phase, group) {
        (0, 0) => (rgb(30, 74, 130), rgb(68, 114, 164)),
        (0, 1) => (rgb(42, 76, 116), rgb(80, 110, 144)),
        (0, 2) => (rgb(64, 74, 88), rgb(94, 104, 118)),
        (0, 3) => (rgb(42, 52, 66), rgb(70, 82, 98)),
        (0, _) => (rgb(70, 84, 104), rgb(98, 112, 132)),
        (1, 0) => (rgb(28, 34, 70), rgb(112, 88, 108)),
        (1, 1) => (rgb(32, 38, 64), rgb(94, 84, 102)),
        (1, 2) => (rgb(38, 40, 52), rgb(82, 78, 90)),
        (1, 3) => (rgb(28, 32, 44), rgb(64, 64, 78)),
        (1, _) => (rgb(42, 48, 66), rgb(92, 94, 112)),
        (_, 0) => (rgb(7, 12, 28), rgb(24, 36, 62)),
        (_, 1) => (rgb(12, 18, 32), rgb(32, 42, 62)),
        (_, 2) => (rgb(18, 20, 26), rgb(40, 44, 52)),
        (_, 3) => (rgb(13, 17, 25), rgb(32, 38, 50)),
        _ => (rgb(22, 28, 40), rgb(46, 54, 70)),
    }
}

fn group(c: &Condition) -> u8 {
    match c {
        Condition::Clear | Condition::MostlyClear => 0,
        Condition::PartlyCloudy => 1,
        Condition::Overcast | Condition::Fog => 2,
        Condition::Drizzle | Condition::Rain | Condition::HeavyRain | Condition::FreezingRain | Condition::Showers | Condition::Thunder | Condition::ThunderHail => 3,
        Condition::Sleet | Condition::Snow | Condition::HeavySnow | Condition::SnowShowers => 4,
    }
}

fn gradient(s: &mut Surface, top: u32, bottom: u32) {
    let ch = |c: u32, sh: u32| ((c >> sh) & 0xFF) as f32;
    let h = (s.h - 1).max(1) as f32;
    let w = s.w as usize;
    for y in 0..s.h {
        let t = y as f32 / h;
        let v = [16u32, 8, 0].map(|sh| ch(top, sh) + (ch(bottom, sh) - ch(top, sh)) * t);
        let mut quad = [0u32; 4];
        for (x, q) in quad.iter_mut().enumerate() {
            let d = BAYER[((y & 3) * 4) as usize + x];
            let c = v.map(|c| ((c + d) as u32).min(255));
            *q = 0xFF00_0000 | c[0] << 16 | c[1] << 8 | c[2];
        }
        let row = &mut s.px[y as usize * w..(y as usize + 1) * w];
        for (i, p) in row.iter_mut().enumerate() {
            *p = quad[i & 3];
        }
    }
}

impl Default for Board {
    fn default() -> Self {
        Self::new()
    }
}

impl Board {
    pub fn new() -> Board {
        Board {
            w: 0,
            h: 0,
            scale: 1.0,
            class: Class::Medium,
            k: 1.0,
            base: Surface::new(1, 1, 0),
            cache: icons::Cache::new(),
            hits: Vec::new(),
            slot: Slot::default(),
            status: Status::default(),
            time_rect: Rect::default(),
            secs_rect: Rect::default(),
            status_rect: Rect::default(),
            key: (0, 0, 0),
        }
    }

    pub fn resize(&mut self, w: i32, h: i32, scale: f32) -> bool {
        if (w, h) == (self.w, self.h) && scale == self.scale {
            return false;
        }
        self.w = w.max(1);
        self.h = h.max(1);
        self.scale = scale.max(0.5);
        let (pw, ph) = (self.w as f32 / self.scale, self.h as f32 / self.scale);
        let (class, dw, dh) = if pw < ph * 0.9 {
            (Class::Portrait, 320.0, 480.0)
        } else if ph < 400.0 || pw < 600.0 {
            (Class::Compact, 480.0, 320.0)
        } else if pw < 1120.0 || ph < 660.0 {
            (Class::Medium, 800.0, 480.0)
        } else {
            (Class::Large, 1280.0, 720.0)
        };
        self.class = class;
        self.k = (self.w as f32 / dw).min(self.h as f32 / dh);
        self.cache.clear();
        true
    }

    fn u(&self, v: f32) -> i32 {
        (v * self.k + 0.5) as i32
    }

    fn f(&self, v: f32) -> f32 {
        v * self.k
    }

    fn small(&self, v: f32) -> f32 {
        (v * self.k).max(10.0 * self.scale.min(1.5))
    }

    pub fn wanted(&self, v: &View) -> (i64, i64, u32) {
        let local = v.local(v.now);
        (local.div_euclid(3600), text::day_number(local), self.sky_key(v))
    }

    fn sky_key(&self, v: &View) -> u32 {
        let local_h = text::civil(v.local(v.now)).hour;
        let (g, day) = match &v.snap.now {
            Some(c) if v.snap.place.is_some() => (group(&c.condition), c.is_day),
            _ => (2, (7..19).contains(&local_h)),
        };
        let twilight = v.snap.sun.as_ref().is_some_and(|s| (v.now - s.sunrise).abs() < 40 * 60 || (v.now - s.sunset).abs() < 40 * 60);
        let phase = if twilight { 1 } else if day { 0 } else { 2 };
        (g as u32) << 8 | phase
    }

    pub fn render(&mut self, s: &mut Surface, v: &View) {
        self.key = self.wanted(v);
        let mut b = std::mem::replace(&mut self.base, Surface::new(1, 1, 0));
        if b.w != self.w || b.h != self.h {
            b = Surface::new(self.w, self.h, 0);
        }
        let (top, bottom) = sky((self.key.2 >> 8) as u8, (self.key.2 & 0xFF) as u8);
        gradient(&mut b, top, bottom);
        self.hits.clear();
        self.secs_rect = Rect::default();
        let body = self.footer(&mut b, v);
        if !v.weather() {
            self.calm(&mut b, v, body);
        } else {
            match self.class {
                Class::Compact => self.compact(&mut b, v, body),
                Class::Portrait => self.portrait(&mut b, v, body),
                Class::Medium => self.medium(&mut b, v, body),
                Class::Large => self.large(&mut b, v, body),
            }
        }
        self.base = b;
        if s.w != self.w || s.h != self.h {
            *s = Surface::new(self.w, self.h, 0);
        }
        s.px.copy_from_slice(&self.base.px);
        self.dynamic(s, v);
    }

    pub fn compose(&mut self, s: &mut Surface, v: &View) {
        if s.w != self.w || s.h != self.h || self.base.w != self.w || self.base.h != self.h {
            return self.render(s, v);
        }
        s.px.copy_from_slice(&self.base.px);
        self.dynamic(s, v);
    }

    fn restore(&self, s: &mut Surface, r: Rect) {
        let r = r.intersect(&s.bounds());
        for y in r.y..r.bottom() {
            let at = (y * self.w + r.x) as usize;
            s.px[at..at + r.w as usize].copy_from_slice(&self.base.px[at..at + r.w as usize]);
        }
    }

    pub fn minute(&mut self, s: &mut Surface, v: &View) -> [Rect; 2] {
        let clock = self.time_rect.union(&self.secs_rect);
        let status = self.status_rect;
        self.restore(s, clock);
        self.restore(s, status);
        self.dynamic(s, v);
        [clock.union(&self.time_rect).union(&self.secs_rect), status.union(&self.status_rect)]
    }

    pub fn second(&mut self, s: &mut Surface, v: &View) -> Rect {
        let r = self.secs_rect;
        self.restore(s, r);
        self.seconds(s, v);
        r
    }

    fn dynamic(&mut self, s: &mut Surface, v: &View) {
        self.time(s, v);
        self.seconds(s, v);
        self.status_line(s, v);
    }

    fn time(&mut self, s: &mut Surface, v: &View) {
        let sl = self.slot;
        if sl.size <= 0.0 {
            return;
        }
        let local = v.local(v.now);
        let (t, suffix) = text::clock(local, v.config.clock_24h);
        let small = sl.size * 0.3;
        let tw = text::time_width(Face::Regular, sl.size, &t);
        let side = if suffix.is_some() || v.config.seconds { (sl.size * 0.06) as i32 + text::width(Face::Regular, small, "00") } else { 0 };
        let x = if sl.centered { sl.x - (tw + side) / 2 } else { sl.x };
        let end = text::draw_time(s, x, sl.base, Face::Regular, sl.size, &t, INK);
        let sx = end + (sl.size * 0.06) as i32;
        if let Some(sfx) = suffix {
            text::draw(s, sx, sl.base - cap(sl.size) + cap(small), Face::Regular, small, sfx, dim());
        }
        let top = sl.base - cap(sl.size) - (sl.size * 0.04) as i32;
        let bottom = sl.base + (sl.size * 0.06) as i32;
        let left = if sl.centered { sl.x - sl.width / 2 } else { sl.x };
        self.time_rect = Rect::new(left, top, sl.width, bottom - top);
        self.secs_rect = if v.config.seconds {
            let w = text::time_width(Face::Regular, small, "00") + (small * 0.2) as i32;
            Rect::new(sx, sl.base - cap(small) - (small * 0.1) as i32, w, cap(small) + (small * 0.3) as i32)
        } else {
            Rect::default()
        };
    }

    fn seconds(&mut self, s: &mut Surface, v: &View) {
        if !v.config.seconds || self.secs_rect.is_empty() || self.slot.size <= 0.0 {
            return;
        }
        let small = self.slot.size * 0.3;
        let c = text::civil(v.local(v.now));
        text::draw_time(s, self.secs_rect.x, self.slot.base, Face::Regular, small, &format!("{:02}", c.second), dim());
    }

    fn status_line(&mut self, s: &mut Surface, v: &View) {
        let st = self.status;
        if st.size <= 0.0 {
            return;
        }
        let snap = v.snap;
        let (msg, warn) = if snap.place.is_none() {
            (String::new(), false)
        } else if v.busy && snap.now.is_none() {
            (String::from("Updating…"), false)
        } else if let Some(at) = snap.updated {
            if snap.stale || (snap.error.is_some() && v.now - at > 20 * 60) {
                (format!("Offline, updated {}", text::ago(v.now - at)), true)
            } else {
                (format!("Updated {}", text::short_time(v.local(at), v.config.clock_24h)), false)
            }
        } else {
            (String::new(), false)
        };
        let h = cap(st.size) + (st.size * 0.6) as i32;
        self.status_rect = Rect::new(st.left, st.base - cap(st.size) - (st.size * 0.3) as i32, st.right - st.left, h);
        if msg.is_empty() {
            return;
        }
        let room = st.right - st.left;
        let msg = text::fit(Face::Regular, st.size, &msg, room - if warn { (st.size * 0.9) as i32 } else { 0 });
        let x = text::right(s, st.right, st.base, Face::Regular, st.size, &msg, dim());
        if warn {
            let r = st.size * 0.22;
            s.circle(x as f32 - st.size * 0.5, st.base as f32 - cap(st.size) as f32 / 2.0, r, WARN);
        }
    }

    fn footer(&mut self, b: &mut Surface, v: &View) -> Rect {
        let (fh, pad, fs) = match self.class {
            Class::Compact | Class::Portrait => (self.u(26.0), self.u(16.0), self.small(11.0)),
            Class::Medium => (self.u(30.0), self.u(26.0), self.small(12.0)),
            Class::Large => (self.u(36.0), self.u(40.0), self.small(14.0)),
        };
        let y = self.h - fh - self.u(4.0);
        let base = y + (fh + cap(fs)) / 2;
        let g = (fs * 1.35) as i32;
        let gx = self.w - pad - g;
        let gy = y + (fh - g) / 2;
        let gear = self.cache.gear(g, faint());
        b.blit(gear, gx, gy, b.bounds());
        let reach = (40.0 * self.scale) as i32;
        let hit = Rect::new(gx + g / 2 - reach / 2, gy + g / 2 - reach / 2, reach, reach).union(&Rect::new(gx - self.u(6.0), y, self.w - gx + self.u(6.0), self.h - y));
        self.hits.push((hit, Hit::Settings));
        let mut left = pad;
        if v.snap.place.is_some() && v.weather() || v.snap.updated.is_some() {
            left = text::draw(b, pad, base, Face::Regular, fs, "Weather: Open-Meteo", faint());
        }
        let place = v.snap.place.as_ref().filter(|_| self.class != Class::Large && v.weather());
        if let Some(p) = place {
            let room = (gx - left) / 3;
            let name = text::fit(Face::Regular, fs, &p.name, room);
            let x = left + self.u(12.0);
            let end = text::draw(b, x, base, Face::Regular, fs, &name, dim());
            self.hits.push((Rect::new(x - self.u(4.0), y, end - x + self.u(8.0), fh), Hit::Place));
            left = end;
        }
        self.status = Status { left: left + self.u(14.0), right: gx - self.u(12.0), base, size: fs };
        Rect::new(pad, pad, self.w - 2 * pad, y - pad)
    }

    fn set_time(&mut self, x: i32, base: i32, size: f32, centered: bool) {
        let small = size * 0.3;
        let side = (size * 0.06) as i32 + text::width(Face::Regular, small, "00") + (small * 0.3) as i32;
        let width = text::time_width(Face::Regular, size, "00:00") + side;
        self.slot = Slot { x, base, size, centered, width };
    }

    fn icon(&mut self, b: &mut Surface, c: &Condition, day: bool, size: i32, x: i32, y: i32) {
        let clip = b.bounds();
        let i = self.cache.icon(c, day, size);
        b.blit(i, x, y, clip);
    }

    fn calm(&mut self, b: &mut Surface, v: &View, body: Rect) {
        let (size, date) = match self.class {
            Class::Compact => (self.f(96.0), self.f(20.0)),
            Class::Portrait => (self.f(84.0), self.f(19.0)),
            Class::Medium => (self.f(150.0), self.f(26.0)),
            Class::Large => (self.f(230.0), self.f(36.0)),
        };
        let cx = body.x + body.w / 2;
        let base = body.y + (body.h as f32 * 0.46) as i32;
        self.set_time(cx, base, size, true);
        text::center(b, cx, base + (date * 2.0) as i32, Face::Regular, date, &text::long_date(v.local(v.now), text::us(v.config)), dim());
        let my = base + (date * 3.9) as i32;
        let ms = date * 0.85;
        let snap = v.snap;
        let (title, button, hit) = match (&snap.place, &snap.error) {
            (None, _) => ("Choose a place to see the weather", Some("Choose a place…"), Hit::Place),
            (Some(_), Some(_)) if !v.busy => ("The forecast could not be loaded", Some("Try again"), Hit::Retry),
            (Some(p), _) => {
                let msg = format!("Getting the forecast for {}…", p.name);
                text::center(b, cx, my, Face::Regular, ms, &text::fit(Face::Regular, ms, &msg, body.w), faint());
                return;
            }
        };
        text::center(b, cx, my, Face::Regular, ms, &text::fit(Face::Regular, ms, title, body.w), dim());
        if let Some(label) = button {
            let bh = (ms * 2.2) as i32;
            let bw = text::width(Face::Regular, ms, label) + (ms * 2.4) as i32;
            let r = Rect::new(cx - bw / 2, my + (ms * 1.1) as i32, bw, bh);
            b.rounded(r, bh as f32 / 2.0, with_alpha(INK, 34));
            b.rounded_border(r, bh as f32 / 2.0, 1.0, with_alpha(INK, 70));
            text::center(b, cx, r.y + (bh + cap(ms)) / 2, Face::Regular, ms, label, INK);
            self.hits.push((r.grow(self.u(6.0)), hit));
        }
    }

    fn now_lines(&self, v: &View, width: i32, size: f32, rows: usize) -> Vec<String> {
        let Some(c) = &v.snap.now else { return Vec::new() };
        let today = v.today();
        let hl = today.map(|d| format!("H {}  L {}", deg(d.max), deg(d.min)));
        let feels = format!("Feels like {}", deg(c.feels));
        let rain = today.map(|d| format!("Rain {}%", d.precip_prob_pct));
        let wind = format!("Wind {} {} {}", c.wind.round() as i32, text::speed_unit(v.config), text::compass(c.wind_dir_deg));
        let humid = format!("Humidity {}%", c.humidity_pct);
        let groups: Vec<Vec<String>> = vec![vec![text::condition(&c.condition).to_string()], [hl, Some(feels)].into_iter().flatten().collect(), [rain, Some(wind), Some(humid)].into_iter().flatten().collect()];
        let mut out = Vec::new();
        for g in groups.into_iter().take(rows) {
            let mut line = String::new();
            for item in g {
                let next = if line.is_empty() { item.clone() } else { format!("{line}   {item}") };
                if text::width(Face::Regular, size, &next) <= width {
                    line = next;
                } else if line.is_empty() {
                    line = text::fit(Face::Regular, size, &item, width);
                }
            }
            out.push(line);
        }
        out
    }

    #[allow(clippy::too_many_arguments)]
    fn now_block(&mut self, b: &mut Surface, v: &View, area: Rect, align: Align, icon: i32, temp: f32, line: f32, rows: usize) -> i32 {
        let Some(c) = v.snap.now.clone() else { return area.y };
        let t = deg(c.temp);
        let tw = text::width(Face::Regular, temp, &t);
        let gap = (temp * 0.12) as i32;
        let row_h = icon.max(cap(temp));
        let cy = area.y + row_h / 2;
        let total = icon + gap + tw;
        let x0 = match align {
            Align::Right => area.right() - total,
            Align::Center => area.x + (area.w - total) / 2,
        };
        self.icon(b, &c.condition, c.is_day, icon, x0, cy - icon / 2);
        text::draw(b, x0 + icon + gap, cy + cap(temp) / 2, Face::Regular, temp, &t, INK);
        let mut y = area.y + row_h + (line * 0.5) as i32;
        for (i, l) in self.now_lines(v, area.w, line, rows).iter().enumerate() {
            y += (line * 1.45) as i32;
            let color = if i == 0 { INK } else { dim() };
            match align {
                Align::Right => {
                    text::right(b, area.right(), y, Face::Regular, line, l, color);
                }
                Align::Center => text::center(b, area.x + area.w / 2, y, Face::Regular, line, l, color),
            }
        }
        y + (line * 0.4) as i32
    }

    #[allow(clippy::too_many_arguments)]
    fn hours(&mut self, b: &mut Surface, v: &View, area: Rect, max_cols: usize, label: f32, icon: i32, temp: f32) {
        let hours: Vec<Hour> = v.upcoming().into_iter().cloned().collect();
        let min_w = (label * 4.6) as i32;
        let cols = ((area.w / min_w.max(1)) as usize).clamp(1, max_cols).min(hours.len());
        if cols == 0 {
            return;
        }
        let cw = area.w / cols as i32;
        let free = area.h - (cap(label) + icon + cap(temp) + cap(label) + (label * 1.6) as i32 + (temp * 0.5) as i32);
        let pad = (free / 5).max(0);
        let rainy = hours.iter().take(cols).any(|h| h.precip_prob_pct >= 10);
        let top = area.y + if rainy { pad } else { pad * 2 };
        for (i, h) in hours.iter().take(cols).enumerate() {
            let cx = area.x + i as i32 * cw + cw / 2;
            let l = if i == 0 { String::from("Now") } else { text::hour_label(v.local(h.at), v.config.clock_24h) };
            let lb = top + cap(label);
            text::center(b, cx, lb, if i == 0 { Face::Bold } else { Face::Regular }, label, &l, if i == 0 { INK } else { dim() });
            let iy = lb + (label * 0.55) as i32 + pad;
            self.icon(b, &h.condition, h.is_day, icon, cx - icon / 2, iy);
            let tb = iy + icon + pad + cap(temp);
            text::center(b, cx, tb, Face::Regular, temp, &deg(h.temp), INK);
            if h.precip_prob_pct >= 10 {
                text::center(b, cx, tb + (label * 1.6) as i32, Face::Regular, label, &format!("{}%", h.precip_prob_pct), RAIN_INK);
            }
        }
    }

    fn rule(&self, b: &mut Surface, x: i32, y: i32, w: i32) {
        b.blend_fill(Rect::new(x, y, w, self.scale.round().max(1.0) as i32), hair());
    }

    fn days_row(&mut self, b: &mut Surface, v: &View, area: Rect, label: f32, icon: i32, temp: f32) {
        let days: Vec<Day> = v.days().into_iter().take(7).cloned().collect();
        if days.is_empty() {
            return;
        }
        let n = days.len() as i32;
        let cw = area.w / n;
        let block = cap(label) + (label * 0.6) as i32 + icon + (temp * 0.5) as i32 + cap(temp);
        let top = area.y + (area.h - block) / 2;
        for (i, d) in days.iter().enumerate() {
            let cx = area.x + i as i32 * cw + cw / 2;
            let name = if i == 0 { "Today" } else { bramble_draw::date::DAYS[text::weekday_of(d.date)] };
            let lb = top + cap(label);
            text::center(b, cx, lb, if i == 0 { Face::Bold } else { Face::Regular }, label, name, if i == 0 { INK } else { dim() });
            let iy = lb + (label * 0.6) as i32;
            self.icon(b, &d.condition, true, icon, cx - icon / 2, iy);
            let tb = iy + icon + (temp * 0.5) as i32 + cap(temp);
            let hi = deg(d.max);
            let lo = deg(d.min);
            let gap = (temp * 0.45) as i32;
            let w = text::width(Face::Regular, temp, &hi) + gap + text::width(Face::Regular, temp, &lo);
            let x = text::draw(b, cx - w / 2, tb, Face::Regular, temp, &hi, INK);
            text::draw(b, x + gap, tb, Face::Regular, temp, &lo, faint());
        }
    }

    fn days_list(&mut self, b: &mut Surface, v: &View, area: Rect, row: i32, size: f32, icon: i32) -> i32 {
        let days: Vec<Day> = v.days().into_iter().take(7).cloned().collect();
        let n = ((area.h / row.max(1)) as usize).min(days.len());
        if n == 0 {
            return area.y;
        }
        let lo = days.iter().take(n).map(|d| d.min).fold(f32::MAX, f32::min);
        let hi = days.iter().take(n).map(|d| d.max).fold(f32::MIN, f32::max);
        let span = (hi - lo).max(1.0);
        let name_w = text::width(Face::Bold, size, "Today") + (size * 0.8) as i32;
        let pct_w = text::width(Face::Regular, size * 0.85, "100%") + (size * 0.6) as i32;
        let t_w = text::width(Face::Regular, size, "\u{2212}00°") + (size * 0.4) as i32;
        let bar_x = area.x + name_w + icon + pct_w + t_w + (size * 0.5) as i32;
        let bar_w = area.right() - t_w - (size * 0.5) as i32 - bar_x;
        let now_temp = v.snap.now.as_ref().map(|c| c.temp);
        for (i, d) in days.iter().take(n).enumerate() {
            let y = area.y + i as i32 * row;
            if i > 0 {
                self.rule(b, area.x, y, area.w);
            }
            let base = y + (row + cap(size)) / 2;
            let name = if i == 0 { "Today" } else { bramble_draw::date::DAYS[text::weekday_of(d.date)] };
            text::draw(b, area.x, base, if i == 0 { Face::Bold } else { Face::Regular }, size, name, INK);
            self.icon(b, &d.condition, true, icon, area.x + name_w, y + (row - icon) / 2);
            if d.precip_prob_pct >= 20 {
                text::draw(b, area.x + name_w + icon + (size * 0.4) as i32, base, Face::Regular, size * 0.85, &format!("{}%", d.precip_prob_pct), RAIN_INK);
            }
            text::right(b, bar_x - (size * 0.5) as i32, base, Face::Regular, size, &deg(d.min), faint());
            text::right(b, area.right(), base, Face::Regular, size, &deg(d.max), INK);
            if bar_w > 8 {
                let th = (size * 0.28).max(3.0) as i32;
                let ty = y + (row - th) / 2;
                b.rounded(Rect::new(bar_x, ty, bar_w, th), th as f32 / 2.0, with_alpha(INK, 40));
                let a = bar_x + ((d.min - lo) / span * bar_w as f32) as i32;
                let e = bar_x + ((d.max - lo) / span * bar_w as f32) as i32;
                b.rounded(Rect::new(a, ty, (e - a).max(th), th), th as f32 / 2.0, with_alpha(INK, 215));
                if i == 0
                    && let Some(t) = now_temp
                {
                    let x = bar_x as f32 + ((t - lo) / span).clamp(0.0, 1.0) * bar_w as f32;
                    let cy = ty as f32 + th as f32 / 2.0;
                    b.circle(x, cy, th as f32 * 0.95, rgb(40, 56, 80));
                    b.circle(x, cy, th as f32 * 0.6, INK);
                }
            }
        }
        area.y + n as i32 * row
    }

    fn compact(&mut self, b: &mut Surface, v: &View, body: Rect) {
        let show_hours = v.config.sections.hourly && !v.upcoming().is_empty();
        let strip_h = if show_hours { self.u(96.0) } else { 0 };
        let strip = Rect::new(body.x, body.bottom() - strip_h, body.w, strip_h);
        let top = Rect::new(body.x, body.y, body.w, body.h - strip_h - self.u(8.0));
        let ts = self.f(if show_hours { 80.0 } else { 96.0 });
        let left_w = (body.w as f32 * 0.58) as i32;
        let tb = top.y + (top.h as f32 * if show_hours { 0.55 } else { 0.5 }) as i32;
        self.set_time(top.x, tb, ts, false);
        let ds = self.f(18.0);
        let date = text::fit(Face::Regular, ds, &text::long_date(v.local(v.now), text::us(v.config)), left_w);
        text::draw(b, top.x, tb + (ds * 1.9) as i32, Face::Regular, ds, &date, dim());
        let right = Rect::new(top.x + left_w + self.u(8.0), top.y + self.u(6.0), body.w - left_w - self.u(8.0), top.h);
        let icon = self.u(50.0);
        let used = icon + 3 * (self.f(15.0) * 1.45) as i32;
        let y = top.y + ((top.h - used) / 2).max(0);
        self.now_block(b, v, Rect::new(right.x, y, right.w, right.h), Align::Right, icon, self.f(44.0), self.f(15.0), 3);
        if show_hours {
            self.rule(b, strip.x, strip.y, strip.w);
            self.hours(b, v, Rect::new(strip.x, strip.y + self.u(4.0), strip.w, strip.h - self.u(4.0)), 6, self.f(13.0), self.u(30.0), self.f(17.0));
        }
    }

    fn portrait(&mut self, b: &mut Surface, v: &View, body: Rect) {
        let cx = body.x + body.w / 2;
        let ts = self.f(78.0);
        let tb = body.y + self.u(12.0) + cap(ts);
        self.set_time(cx, tb, ts, true);
        let ds = self.f(17.0);
        text::center(b, cx, tb + (ds * 2.0) as i32, Face::Regular, ds, &text::fit(Face::Regular, ds, &text::long_date(v.local(v.now), text::us(v.config)), body.w), dim());
        let show_hours = v.config.sections.hourly && !v.upcoming().is_empty();
        let strip_h = if show_hours { self.u(100.0) } else { 0 };
        let days_room = body.bottom() - strip_h - (tb + (ds * 2.0) as i32 + self.u(190.0));
        let row = self.u(34.0);
        let list = v.config.sections.daily && !v.days().is_empty() && days_room >= row * 3;
        let now_y = tb + (ds * 2.0) as i32 + self.u(24.0);
        let end = self.now_block(b, v, Rect::new(body.x, now_y, body.w, self.u(160.0)), Align::Center, self.u(52.0), self.f(46.0), self.f(15.0), 3);
        let mut y = end + self.u(10.0);
        if show_hours {
            let h = if list { strip_h } else { (body.bottom() - y).min(self.u(130.0)) };
            let r = Rect::new(body.x, if list { y } else { body.bottom() - h }, body.w, h);
            self.rule(b, r.x, r.y, r.w);
            self.hours(b, v, Rect::new(r.x, r.y + self.u(4.0), r.w, r.h - self.u(4.0)), 5, self.f(13.0), self.u(30.0), self.f(17.0));
            y = r.bottom() + self.u(6.0);
        }
        if list {
            self.rule(b, body.x, y, body.w);
            let n = v.days().len().min(7) as i32;
            let fit = ((body.bottom() - y) / n.max(1)).clamp(self.u(26.0), row);
            self.days_list(b, v, Rect::new(body.x, y, body.w, body.bottom() - y), fit, self.f(15.0), self.u(24.0));
        }
    }

    fn medium(&mut self, b: &mut Surface, v: &View, body: Rect) {
        let sec = &v.config.sections;
        let show_hours = sec.hourly && !v.upcoming().is_empty();
        let show_days = sec.daily && !v.days().is_empty();
        let hours_h = if show_hours { self.u(if show_days { 110.0 } else { 140.0 }) } else { 0 };
        let days_h = if show_days { self.u(if show_hours { 96.0 } else { 130.0 }) } else { 0 };
        let top_h = body.h - hours_h - days_h;
        let ts = self.f(if show_hours || show_days { 132.0 } else { 160.0 });
        let left_w = (body.w as f32 * 0.58) as i32;
        let tb = body.y + ((top_h - cap(ts) - self.u(44.0)) / 2).max(0) + cap(ts);
        self.set_time(body.x - self.u(4.0), tb, ts, false);
        let ds = self.f(24.0);
        let date = text::fit(Face::Regular, ds, &text::long_date(v.local(v.now), text::us(v.config)), left_w);
        text::draw(b, body.x, tb + (ds * 1.85) as i32, Face::Regular, ds, &date, dim());
        let area = Rect::new(body.x + left_w, body.y, body.w - left_w, top_h);
        let icon = self.u(80.0);
        let ls = self.f(17.0);
        let used = icon + (ls * 0.5) as i32 + 3 * (ls * 1.45) as i32;
        let y = body.y + ((top_h - used - self.u(10.0)) / 2).max(0);
        self.now_block(b, v, Rect::new(area.x, y, area.w, top_h), Align::Right, icon, self.f(70.0), ls, 3);
        let mut y = body.y + top_h;
        if show_hours {
            self.rule(b, body.x, y, body.w);
            self.hours(b, v, Rect::new(body.x, y + self.u(4.0), body.w, hours_h - self.u(4.0)), 10, self.f(14.0), self.u(34.0), self.f(19.0));
            y += hours_h;
        }
        if show_days {
            self.rule(b, body.x, y, body.w);
            self.days_row(b, v, Rect::new(body.x, y + self.u(4.0), body.w, days_h - self.u(4.0)), self.f(14.0), self.u(30.0), self.f(17.0));
        }
    }

    fn large(&mut self, b: &mut Surface, v: &View, body: Rect) {
        let sec = &v.config.sections;
        let show_hours = sec.hourly && !v.upcoming().is_empty();
        let side = sec.daily && !v.days().is_empty() || sec.calendar && !v.snap.events.is_empty() || sec.holiday && v.snap.holiday.is_some() || sec.system;
        let gap = self.u(48.0);
        let side_w = if side { self.u(360.0) } else { 0 };
        let main = Rect::new(body.x, body.y, body.w - side_w - if side { gap } else { 0 }, body.h);
        let facts = self.fact_list(v);
        let facts_h = if facts.is_empty() { 0 } else { self.u(118.0) };
        let hours_h = if show_hours { self.u(150.0) } else { 0 };
        let top_h = main.h - facts_h - hours_h;
        let ts = self.f(if show_hours || !facts.is_empty() { 196.0 } else { 240.0 });
        let tb = main.y + ((top_h - cap(ts) - self.u(64.0)) / 2).max(0) + cap(ts);
        self.set_time(main.x - self.u(6.0), tb, ts, false);
        let ds = self.f(32.0);
        let time_w = text::time_width(Face::Regular, ts, "00:00");
        let date = text::fit(Face::Regular, ds, &text::long_date(v.local(v.now), text::us(v.config)), main.w);
        text::draw(b, main.x, tb + (ds * 1.8) as i32, Face::Regular, ds, &date, dim());
        let area = Rect::new(main.x + time_w + self.u(70.0), main.y, main.right() - main.x - time_w - self.u(70.0), top_h);
        let ps = self.f(18.0);
        let icon = self.u(100.0);
        let ls = self.f(20.0);
        let used = (ps * 1.6) as i32 + icon + 3 * (ls * 1.45) as i32;
        let y = main.y + ((top_h - used) / 2).max(0);
        if let Some(p) = &v.snap.place {
            let name = text::fit(Face::Regular, ps, &p.name, area.w);
            let x = text::right(b, area.right(), y + cap(ps), Face::Regular, ps, &name, dim());
            self.hits.push((Rect::new(x - self.u(4.0), y - self.u(4.0), area.right() - x + self.u(8.0), cap(ps) + self.u(8.0)), Hit::Place));
        }
        self.now_block(b, v, Rect::new(area.x, y + (ps * 1.6) as i32, area.w, top_h), Align::Right, icon, self.f(84.0), ls, 3);
        let mut y = main.y + top_h;
        if show_hours {
            self.rule(b, main.x, y, main.w);
            self.hours(b, v, Rect::new(main.x, y + self.u(6.0), main.w, hours_h - self.u(6.0)), 12, self.f(17.0), self.u(42.0), self.f(23.0));
            y += hours_h;
        }
        if !facts.is_empty() {
            self.rule(b, main.x, y, main.w);
            self.facts(b, v, Rect::new(main.x, y + self.u(18.0), main.w, facts_h - self.u(18.0)), &facts);
        }
        if side {
            let r = Rect::new(main.right() + gap, body.y, side_w, body.h);
            self.side(b, v, r);
        }
    }

    fn fact_list(&self, v: &View) -> Vec<u8> {
        let sec = &v.config.sections;
        let mut out = Vec::new();
        if sec.rain_soon && v.snap.rain_soon.is_some() {
            out.push(0);
        }
        if sec.sun_moon && v.snap.sun.is_some() {
            out.push(1);
        }
        if sec.sun_moon {
            out.push(2);
        }
        if sec.air && v.snap.air.is_some() {
            out.push(3);
        }
        out
    }

    fn facts(&mut self, b: &mut Surface, v: &View, area: Rect, list: &[u8]) {
        let (ls, vs, ss) = (self.f(14.0), self.f(20.0), self.f(14.0));
        let h24 = v.config.clock_24h;
        let ms = (vs * 1.15) as i32;
        let wrap_w = self.u(210.0);
        struct Fact {
            label: &'static str,
            lines: Vec<String>,
            sub: Option<String>,
            moon: bool,
            bars: Vec<f32>,
            w: i32,
        }
        let mut facts: Vec<Fact> = Vec::new();
        for &f in list {
            let fact = match f {
                0 => {
                    let r = v.snap.rain_soon.as_ref().unwrap();
                    let lines: Vec<String> = bramble_draw::ui::wrap(&r.summary, Face::Regular, ss, wrap_w).into_iter().take(2).collect();
                    Fact { label: "Next hour", lines, sub: None, moon: false, bars: r.mm_per_15min.clone(), w: 0 }
                }
                1 => {
                    let s = v.snap.sun.as_ref().unwrap();
                    let up = text::clock(v.local(s.sunrise), h24).0;
                    let down = text::clock(v.local(s.sunset), h24).0;
                    let change = s.change_vs_yesterday_secs;
                    let sub = if change.abs() >= 60 {
                        format!("{} daylight, {} {}", text::duration(s.daylight_secs as i64), text::duration(change as i64), if change < 0 { "less" } else { "more" })
                    } else {
                        format!("{} of daylight", text::duration(s.daylight_secs as i64))
                    };
                    Fact { label: "Sun", lines: vec![format!("\u{2191} {up}   \u{2193} {down}")], sub: Some(sub), moon: false, bars: Vec::new(), w: 0 }
                }
                2 => {
                    let m = &v.snap.moon;
                    Fact { label: "Moon", lines: vec![m.name.clone()], sub: Some(format!("{}% lit", m.illumination_pct)), moon: true, bars: Vec::new(), w: 0 }
                }
                _ => {
                    let a = v.snap.air.as_ref().unwrap();
                    let mut sub = format!("PM2.5 {:.0}", a.pm2_5);
                    if let Some(p) = &a.pollen {
                        sub = format!("{sub}, pollen {}", p.to_lowercase());
                    }
                    Fact { label: "Air quality", lines: vec![format!("{} ({})", a.label, a.index)], sub: Some(sub), moon: false, bars: Vec::new(), w: 0 }
                }
            };
            facts.push(fact);
        }
        for f in facts.iter_mut() {
            let lead = if f.moon { ms + (vs * 0.45) as i32 } else { 0 };
            let face_size = if f.bars.is_empty() { vs } else { ss };
            let lw = f.lines.iter().map(|l| text::width(Face::Regular, face_size, l)).max().unwrap_or(0) + lead;
            let sw = f.sub.as_ref().map_or(0, |x| text::width(Face::Regular, ss, x));
            f.w = lw.max(sw).max(text::width(Face::Regular, ls, f.label)).max(if f.bars.is_empty() { 0 } else { self.u(150.0) });
        }
        let n = facts.len() as i32;
        let min_gap = self.u(28.0);
        let total: i32 = facts.iter().map(|f| f.w).sum();
        let room = area.w - min_gap * (n - 1);
        if total > room {
            let mut over = total - room;
            while over > 0 {
                let Some(widest) = facts.iter_mut().max_by_key(|f| f.w) else { break };
                let cut = over.min(widest.w / 4).max(1);
                widest.w -= cut;
                over -= cut;
            }
        }
        let total: i32 = facts.iter().map(|f| f.w).sum();
        let gap = if n > 1 { ((area.w - total) / (n - 1)).clamp(min_gap, self.u(90.0)) } else { 0 };
        let mut x = area.x;
        for f in &facts {
            let cw = f.w;
            let lb = area.y + cap(ls);
            let vb = lb + (vs * 1.6) as i32;
            let sb = vb + (ss * 1.55) as i32;
            text::draw(b, x, lb, Face::Regular, ls, f.label, faint());
            let mut vx = x;
            if f.moon {
                let clip = b.bounds();
                let moon = self.cache.moon(ms, v.snap.moon.phase);
                b.blit(moon, x, vb - cap(vs) / 2 - ms / 2, clip);
                vx = x + ms + (vs * 0.45) as i32;
            }
            if f.bars.is_empty() {
                for (j, l) in f.lines.iter().enumerate() {
                    text::draw(b, vx, vb + j as i32 * (vs * 1.25) as i32, Face::Regular, vs, &text::fit(Face::Regular, vs, l, x + cw - vx), INK);
                }
            } else {
                let h = cap(vs) + (vs * 0.2) as i32;
                self.rain_bars(b, Rect::new(x, vb - h, cw.min(self.u(180.0)), h), &f.bars);
                for (j, l) in f.lines.iter().enumerate() {
                    text::draw(b, x, sb + j as i32 * (ss * 1.35) as i32, Face::Regular, ss, &text::fit(Face::Regular, ss, l, cw), dim());
                }
            }
            if let Some(sub) = &f.sub {
                text::draw(b, x, sb, Face::Regular, ss, &text::fit(Face::Regular, ss, sub, cw), dim());
            }
            x += cw + gap;
        }
    }

    fn rain_bars(&self, b: &mut Surface, r: Rect, mm: &[f32]) {
        if mm.is_empty() || r.w < 8 {
            return;
        }
        let n = mm.len() as i32;
        let gap = (r.w / n / 4).max(1);
        let bw = (r.w - gap * (n - 1)) / n;
        let peak = mm.iter().cloned().fold(0.5f32, f32::max);
        let base = r.bottom();
        b.blend_fill(Rect::new(r.x, base, r.w, 1), with_alpha(INK, 50));
        for (i, &v) in mm.iter().enumerate() {
            let h = ((v / peak).clamp(0.0, 1.0) * r.h as f32) as i32;
            if h > 0 {
                b.rounded(Rect::new(r.x + i as i32 * (bw + gap), base - h, bw, h), (bw as f32 / 3.0).min(3.0), with_alpha(RAIN_INK, 220));
            }
        }
    }

    fn side(&mut self, b: &mut Surface, v: &View, r: Rect) {
        let sec = &v.config.sections;
        let (hs, size) = (self.f(15.0), self.f(19.0));
        let mut y = r.y;
        let head = |b: &mut Surface, y: i32, t: &str| {
            text::draw(b, r.x, y + cap(hs), Face::Regular, hs, t, faint());
            y + cap(hs) + (hs * 0.7) as i32
        };
        if sec.daily && !v.days().is_empty() {
            y = head(b, y, "Next 7 days");
            y = self.days_list(b, v, Rect::new(r.x, y, r.w, (r.bottom() - y).min(self.u(48.0) * 7)), self.u(48.0), size, self.u(32.0));
            y += self.u(24.0);
        }
        let line = (size * 1.6) as i32;
        let h24 = v.config.clock_24h;
        if sec.calendar && !v.snap.events.is_empty() && r.bottom() - y > line * 2 {
            self.rule(b, r.x, y - self.u(10.0), r.w);
            y = head(b, y, "Today");
            let tw = text::width(Face::Regular, size, if h24 { "00:00" } else { "00:00 pm" }) + (size * 0.8) as i32;
            for e in v.snap.events.iter().take(3) {
                if r.bottom() - y < line {
                    break;
                }
                let base = y + (line + cap(size)) / 2;
                let when = if e.all_day { String::from("All day") } else { text::short_time(v.local(e.start), h24) };
                text::draw(b, r.x, base, Face::Regular, size, &when, dim());
                text::draw(b, r.x + tw, base, Face::Regular, size, &text::fit(Face::Regular, size, &e.title, r.w - tw), INK);
                y += line;
            }
            y += self.u(16.0);
        }
        if sec.holiday
            && let Some(hd) = &v.snap.holiday
            && r.bottom() - y > line * 2
        {
            self.rule(b, r.x, y - self.u(10.0), r.w);
            y = head(b, y, "Next holiday");
            let today = text::day_number(v.local(v.now));
            let days = bramble_draw::date::days_from_civil(hd.date.0 as i64, hd.date.1 as u32, hd.date.2 as u32) - today;
            let when = match days {
                0 => String::from("today"),
                1 => String::from("tomorrow"),
                n => format!("in {n} days"),
            };
            let base = y + (line + cap(size)) / 2;
            let x = text::draw(b, r.x, base, Face::Regular, size, &text::fit(Face::Regular, size, &hd.name, r.w * 2 / 3), INK);
            text::draw(b, x + (size * 0.5) as i32, base, Face::Regular, size, &when, dim());
            y += line + self.u(16.0);
        }
        if sec.system && r.bottom() - y > line * 2 {
            self.rule(b, r.x, y - self.u(10.0), r.w);
            y = head(b, y, "This Bramble");
            let s = &v.snap.system;
            let mut parts = Vec::new();
            if let Some((name, bars)) = &s.wifi {
                let signal = match bars {
                    0 | 1 => "weak",
                    2 => "good",
                    _ => "strong",
                };
                parts.push(format!("Wi-Fi {name}, {signal}"));
            }
            if let Some(ip) = &s.ip {
                parts.push(ip.clone());
            }
            let mut second = Vec::new();
            if let Some(c) = s.cpu_temp_c {
                second.push(format!("CPU {c:.0} °C"));
            }
            let d = s.uptime_secs / 86_400;
            second.push(if d > 0 { format!("Up {d} day{}", if d == 1 { "" } else { "s" }) } else { format!("Up {} h", s.uptime_secs / 3600) });
            for l in [parts.join("   "), second.join("   ")] {
                if l.is_empty() || r.bottom() - y < line {
                    continue;
                }
                text::draw(b, r.x, y + (line + cap(size * 0.9)) / 2, Face::Regular, size * 0.9, &text::fit(Face::Regular, size * 0.9, &l, r.w), dim());
                y += line;
            }
        }
    }
}
