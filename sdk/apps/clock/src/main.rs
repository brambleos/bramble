use std::fs;

use bramble_draw::date;
use bramble_draw::metrics::M;
use bramble_draw::ui::{self, draw_centered};
use bramble_draw::{Face, Mask, PI, Rect, Surface, abs, cos, fill_polygon, font, mix, rgb, rgba, sin, theme, with_alpha};
use bramble_gui::sys::{CLOCK_REALTIME, clock_gettime, monotonic_us, syscall};
use bramble_gui::window::{CMD, Event, Key, Menu, MenuItem, Window};

const CHIME_MS: i64 = 2000;
const DESK_OPEN: u64 = 1038;
const FONT_DIR: &str = "/System/Library/Fonts/";
const FONTS: [&str; 4] = ["UI-Regular.ttf", "UI-Bold.ttf", "Mono-Regular.ttf", "Mono-Bold.ttf"];
const PREFS: &str = "Library/Preferences/Clock.conf";
const TABS: [&str; 4] = ["World Clock", "Alarms", "Stopwatch", "Timers"];
const ORANGE: u32 = rgb(255, 149, 0);
const GREEN: u32 = rgb(52, 199, 89);
const RED: u32 = rgb(255, 59, 48);
const SNOOZE_SECS: i64 = 9 * 60;
const RING_LIMIT_MS: i64 = 15 * 60 * 1000;
const DAY_LETTERS: [&str; 7] = ["M", "T", "W", "T", "F", "S", "S"];
const DAY_SHORT: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
const PRESETS: [u32; 8] = [60, 180, 300, 600, 900, 1800, 2700, 3600];
const LABEL_MAX: usize = 32;
const MENU_SETTINGS: u32 = 300;
const MENU_DELETE: u32 = 301;
const MENU_H24: u32 = 302;
const MENU_START: u32 = 303;
const MENU_LAP: u32 = 304;
const MENU_RESET: u32 = 305;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Dst {
    No,
    Eu,
    Us,
    Au,
    Nz,
}

struct City {
    name: &'static str,
    country: &'static str,
    offset: i32,
    dst: Dst,
}

const fn city(name: &'static str, country: &'static str, offset: i32, dst: Dst) -> City {
    City { name, country, offset, dst }
}

static CITIES: [City; 57] = [
    city("Honolulu", "United States", -600, Dst::No),
    city("Anchorage", "United States", -540, Dst::Us),
    city("Cupertino", "United States", -480, Dst::Us),
    city("Los Angeles", "United States", -480, Dst::Us),
    city("San Francisco", "United States", -480, Dst::Us),
    city("Vancouver", "Canada", -480, Dst::Us),
    city("Denver", "United States", -420, Dst::Us),
    city("Phoenix", "United States", -420, Dst::No),
    city("Chicago", "United States", -360, Dst::Us),
    city("Mexico City", "Mexico", -360, Dst::No),
    city("New York", "United States", -300, Dst::Us),
    city("Toronto", "Canada", -300, Dst::Us),
    city("Bogotá", "Colombia", -300, Dst::No),
    city("Lima", "Peru", -300, Dst::No),
    city("Halifax", "Canada", -240, Dst::Us),
    city("St. John's", "Canada", -210, Dst::Us),
    city("Buenos Aires", "Argentina", -180, Dst::No),
    city("São Paulo", "Brazil", -180, Dst::No),
    city("Reykjavík", "Iceland", 0, Dst::No),
    city("London", "United Kingdom", 0, Dst::Eu),
    city("Dublin", "Ireland", 0, Dst::Eu),
    city("Lisbon", "Portugal", 0, Dst::Eu),
    city("Lagos", "Nigeria", 60, Dst::No),
    city("Paris", "France", 60, Dst::Eu),
    city("Berlin", "Germany", 60, Dst::Eu),
    city("Madrid", "Spain", 60, Dst::Eu),
    city("Rome", "Italy", 60, Dst::Eu),
    city("Amsterdam", "Netherlands", 60, Dst::Eu),
    city("Zürich", "Switzerland", 60, Dst::Eu),
    city("Warsaw", "Poland", 60, Dst::Eu),
    city("Stockholm", "Sweden", 60, Dst::Eu),
    city("Athens", "Greece", 120, Dst::Eu),
    city("Helsinki", "Finland", 120, Dst::Eu),
    city("Kyiv", "Ukraine", 120, Dst::Eu),
    city("Johannesburg", "South Africa", 120, Dst::No),
    city("Istanbul", "Türkiye", 180, Dst::No),
    city("Moscow", "Russia", 180, Dst::No),
    city("Nairobi", "Kenya", 180, Dst::No),
    city("Dubai", "United Arab Emirates", 240, Dst::No),
    city("Karachi", "Pakistan", 300, Dst::No),
    city("Mumbai", "India", 330, Dst::No),
    city("New Delhi", "India", 330, Dst::No),
    city("Kathmandu", "Nepal", 345, Dst::No),
    city("Dhaka", "Bangladesh", 360, Dst::No),
    city("Bangkok", "Thailand", 420, Dst::No),
    city("Jakarta", "Indonesia", 420, Dst::No),
    city("Singapore", "Singapore", 480, Dst::No),
    city("Hong Kong", "China", 480, Dst::No),
    city("Beijing", "China", 480, Dst::No),
    city("Perth", "Australia", 480, Dst::No),
    city("Seoul", "South Korea", 540, Dst::No),
    city("Tokyo", "Japan", 540, Dst::No),
    city("Adelaide", "Australia", 570, Dst::Au),
    city("Brisbane", "Australia", 600, Dst::No),
    city("Sydney", "Australia", 600, Dst::Au),
    city("Melbourne", "Australia", 600, Dst::Au),
    city("Auckland", "New Zealand", 720, Dst::Nz),
];

const DEFAULT_CITIES: [&str; 4] = ["New York", "London", "Tokyo", "Sydney"];

#[derive(Clone)]
struct Alarm {
    hour: u32,
    minute: u32,
    label: String,
    days: u8,
    on: bool,
    snooze: bool,
}

struct Stopwatch {
    running: bool,
    since: u64,
    base: u64,
    laps: Vec<u64>,
}

impl Stopwatch {
    fn total(&self, now: u64) -> u64 {
        self.base + if self.running { now.saturating_sub(self.since) } else { 0 }
    }

    fn current_lap(&self, now: u64) -> u64 {
        self.total(now).saturating_sub(self.laps.iter().sum())
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Run {
    Idle,
    Running,
    Paused,
}

struct Timer {
    state: Run,
    total: u64,
    end: u64,
    left: u64,
    parts: [u32; 3],
    seg: usize,
    typed: u32,
}

impl Timer {
    fn remaining(&self, now: u64) -> u64 {
        match self.state {
            Run::Running => self.end.saturating_sub(now),
            Run::Paused => self.left,
            Run::Idle => self.total,
        }
    }

    fn custom_secs(&self) -> u32 {
        self.parts[0] * 3600 + self.parts[1] * 60 + self.parts[2]
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Field {
    Seg(usize),
    Label,
}

struct AlarmSheet {
    edit: Option<usize>,
    hour: u32,
    minute: u32,
    label: String,
    days: u8,
    snooze: bool,
    focus: Field,
    typed: u32,
}

struct CitySheet {
    query: String,
    sel: usize,
    scroll: i32,
}

enum Sheet {
    City(CitySheet),
    Alarm(AlarmSheet),
}

struct Ring {
    timer: bool,
    snooze: bool,
    title: String,
    time: String,
    sub: String,
    since: i64,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Hit {
    Tab(usize),
    Add,
    Edit,
    City(usize),
    Remove(usize),
    Alarm(usize),
    Toggle(usize),
    SwLeft,
    SwRight,
    Preset(usize),
    TSeg(usize),
    TUp(usize),
    TDown(usize),
    TStart,
    TCancel,
    TPause,
    Row(usize),
    Search,
    Cancel,
    Ok,
    Delete,
    Day(usize),
    SnoozeToggle,
    ASeg(usize),
    AUp(usize),
    ADown(usize),
    Label,
    Stop,
    Snooze,
    Sheet,
}

struct App {
    tab: usize,
    h24: bool,
    tz: i64,
    cities: Vec<usize>,
    sel_city: Option<usize>,
    editing: bool,
    world_scroll: i32,
    world_max: i32,
    alarms: Vec<Alarm>,
    alarm_scroll: i32,
    alarm_max: i32,
    sw: Stopwatch,
    lap_scroll: i32,
    lap_max: i32,
    timer: Timer,
    sheet: Option<Sheet>,
    rings: Vec<Ring>,
    snoozes: Vec<(i64, String, String)>,
    last_minute: i64,
    hits: Vec<(Rect, Hit)>,
    hover: Option<(i32, i32)>,
    hot: Option<Hit>,
    frame: (i64, i64, i64, i64),
    read_at: i64,
    logged: String,
    chimed: i64,
    shadow: Option<(i32, i32, Mask)>,
    list_max: i32,
    /// Whether the window can be seen. Alarms and the countdown are timed whatever
    /// the answer is; the drawing and the fast cadences around it are not.
    shown: bool,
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

fn prefs_path() -> String {
    let home = std::env::var("HOME").unwrap_or_else(|_| String::from("/"));
    format!("{}/{PREFS}", home.trim_end_matches('/'))
}

fn now_ms() -> i64 {
    let t = clock_gettime(CLOCK_REALTIME);
    t.tv_sec * 1000 + t.tv_nsec / 1_000_000
}

fn days(year: i64, month: u32, day: u32) -> i64 {
    date::days_from_civil(year, month, day)
}

fn month_len(year: i64, month: u32) -> u32 {
    let (ny, nm) = if month == 12 { (year + 1, 1) } else { (year, month + 1) };
    (days(ny, nm, 1) - days(year, month, 1)) as u32
}

fn sunday_index(day: i64) -> i64 {
    (day + 4).rem_euclid(7)
}

fn last_sunday(year: i64, month: u32) -> i64 {
    let d = days(year, month, month_len(year, month));
    d - sunday_index(d)
}

fn nth_sunday(year: i64, month: u32, n: i64) -> i64 {
    let first = days(year, month, 1);
    first + (7 - sunday_index(first)) % 7 + 7 * (n - 1)
}

fn city_offset(c: &City, utc: i64) -> i32 {
    let std = c.offset as i64;
    let year = date::civil(((utc + std * 60).div_euclid(86_400).max(0) * 86_400) as u64).year;
    let at = |day: i64, minute: i64| day * 86_400 + (minute - std) * 60;
    let summer = match c.dst {
        Dst::No => false,
        Dst::Eu => utc >= last_sunday(year, 3) * 86_400 + 3600 && utc < last_sunday(year, 10) * 86_400 + 3600,
        Dst::Us => utc >= at(nth_sunday(year, 3, 2), 120) && utc < at(nth_sunday(year, 11, 1), 60),
        Dst::Au => utc < at(nth_sunday(year, 4, 1), 120) || utc >= at(nth_sunday(year, 10, 1), 120),
        Dst::Nz => utc < at(nth_sunday(year, 4, 1), 120) || utc >= at(last_sunday(year, 9), 120),
    };
    c.offset + if summer { 60 } else { 0 }
}

fn h12(h: u32) -> u32 {
    match h % 12 {
        0 => 12,
        v => v,
    }
}

fn ampm(h: u32) -> &'static str {
    if h < 12 { "AM" } else { "PM" }
}

fn clock_text(h: u32, m: u32, h24: bool) -> String {
    if h24 { format!("{h:02}:{m:02}") } else { format!("{}:{m:02} {}", h12(h), ampm(h)) }
}

fn offset_text(diff: i32) -> String {
    if diff == 0 {
        return String::from("same time");
    }
    let sign = if diff > 0 { "+" } else { "−" };
    let a = diff.abs();
    if a % 60 == 0 {
        let h = a / 60;
        format!("{sign}{h} {}", if h == 1 { "hr" } else { "hrs" })
    } else {
        format!("{sign}{}:{:02} hrs", a / 60, a % 60)
    }
}

fn utc_text(min: i32) -> String {
    if min == 0 {
        return String::from("UTC");
    }
    let sign = if min > 0 { '+' } else { '−' };
    let a = min.abs();
    if a % 60 == 0 { format!("UTC{sign}{}", a / 60) } else { format!("UTC{sign}{}:{:02}", a / 60, a % 60) }
}

fn repeat_text(d: u8) -> String {
    match d & 0x7F {
        0 => String::new(),
        0x7F => String::from("every day"),
        0x1F => String::from("every weekday"),
        0x60 => String::from("every weekend"),
        d => (0..7).filter(|i| d & (1 << i) != 0).map(|i| DAY_SHORT[i]).collect::<Vec<_>>().join(", "),
    }
}

fn long_date(day: i64) -> String {
    let c = date::civil((day.max(0) * 86_400) as u64);
    format!("{} {} {}", date::DAY_NAMES[day.rem_euclid(7) as usize], c.day, date::MONTH_NAMES[(c.month - 1) as usize])
}

fn alarm_sub(a: &Alarm) -> String {
    let r = repeat_text(a.days);
    if r.is_empty() { a.label.clone() } else { format!("{}, {r}", a.label) }
}

fn sw_text(us: u64) -> String {
    let cs = us / 10_000;
    let (h, m, s, c) = (cs / 360_000, cs / 6000 % 60, cs / 100 % 60, cs % 100);
    if h > 0 { format!("{h}:{m:02}:{s:02}.{c:02}") } else { format!("{m:02}:{s:02}.{c:02}") }
}

fn timer_text(us: u64) -> String {
    let secs = us.div_ceil(1_000_000);
    let (h, m, s) = (secs / 3600, secs / 60 % 60, secs % 60);
    if h > 0 { format!("{h}:{m:02}:{s:02}") } else { format!("{m:02}:{s:02}") }
}

fn duration_text(secs: u64) -> String {
    let (h, m, s) = (secs / 3600, secs / 60 % 60, secs % 60);
    let mut parts = Vec::new();
    if h > 0 {
        parts.push(format!("{h} hr"));
    }
    if m > 0 {
        parts.push(format!("{m} min"));
    }
    if s > 0 || parts.is_empty() {
        parts.push(format!("{s} sec"));
    }
    parts.join(" ")
}

fn preset_text(secs: u32) -> (String, &'static str) {
    if secs >= 3600 {
        ((secs / 3600).to_string(), "hr")
    } else if secs >= 60 {
        ((secs / 60).to_string(), "min")
    } else {
        (secs.to_string(), "sec")
    }
}

fn type_digit(value: u32, typed: u32, d: u32, max: u32) -> (u32, bool) {
    if typed == 0 {
        return (d, d * 10 > max);
    }
    let v = value * 10 + d;
    if v <= max { (v, true) } else { (d, d * 10 > max) }
}

fn digit_w(face: Face, size: f32) -> i32 {
    (0..10).map(|d: u32| font::measure(face, size, &d.to_string())).max().unwrap_or(0)
}

fn measure_tab(face: Face, size: f32, text: &str) -> i32 {
    let dw = digit_w(face, size);
    text.chars().map(|c| if c.is_ascii_digit() { dw } else { font::measure(face, size, &c.to_string()) }).sum()
}

#[allow(clippy::too_many_arguments)]
fn draw_tab(s: &mut Surface, x: i32, base: i32, face: Face, size: f32, text: &str, color: u32, clip: Rect) {
    let dw = digit_w(face, size);
    let mut pen = x;
    for c in text.chars() {
        let cs = c.to_string();
        let w = font::measure(face, size, &cs);
        if c.is_ascii_digit() {
            font::draw(s, (pen + (dw - w) / 2) as f32, base, face, size, &cs, color, clip);
            pen += dw;
        } else {
            font::draw(s, pen as f32, base, face, size, &cs, color, clip);
            pen += w;
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_tab_centered(s: &mut Surface, cx: i32, base: i32, face: Face, size: f32, text: &str, color: u32, clip: Rect) {
    let w = measure_tab(face, size, text);
    draw_tab(s, cx - w / 2, base, face, size, text, color, clip);
}

fn text_base(face: Face, size: f32, top: i32, h: i32) -> i32 {
    let (a, d) = font::metrics(face, size);
    top + (h + a - d) / 2
}

fn digits_base(cy: i32, size: f32) -> i32 {
    cy + (size * 0.36) as i32
}

#[allow(clippy::too_many_arguments)]
fn hand(s: &mut Surface, cx: f32, cy: f32, a: f32, len: f32, tail: f32, w: f32, color: u32) {
    let (dx, dy) = (sin(a), -cos(a));
    s.line(cx - dx * tail, cy - dy * tail, cx + dx * len, cy + dy * len, w, color);
}

fn rim_color(night: bool) -> u32 {
    let t = theme::get();
    match (night, t.dark) {
        (true, true) => rgb(84, 84, 90),
        (true, false) => rgb(18, 18, 20),
        (false, true) => rgb(70, 70, 74),
        (false, false) => rgb(206, 206, 212),
    }
}

fn clock_face(s: &mut Surface, cx: f32, cy: f32, r: f32, secs: f32, night: bool) {
    let (face, ink, tick) = if night { (rgb(30, 30, 33), rgb(242, 242, 245), rgb(112, 112, 118)) } else { (rgb(255, 255, 255), rgb(28, 28, 30), rgb(180, 180, 186)) };
    s.circle(cx, cy, r + 1.2, rim_color(night));
    s.circle(cx, cy, r, face);
    for i in 0..60 {
        let a = i as f32 * PI / 30.0;
        let (dx, dy) = (sin(a), -cos(a));
        let major = i % 5 == 0;
        let r0 = r * if major { 0.87 } else { 0.91 };
        let r1 = r * 0.96;
        let w = if major { (r * 0.03).max(1.3) } else { (r * 0.014).max(0.8) };
        s.line(cx + dx * r0, cy + dy * r0, cx + dx * r1, cy + dy * r1, w, if major { ink } else { tick });
    }
    let size = r * 0.2;
    let clip = s.bounds();
    for n in 1..=12 {
        let a = n as f32 * PI / 6.0;
        let (x, y) = (cx + sin(a) * r * 0.69, cy - cos(a) * r * 0.69);
        let txt = n.to_string();
        let w = font::measure(Face::Regular, size, &txt);
        font::draw(s, x - w as f32 / 2.0, (y + size * 0.36) as i32, Face::Regular, size, &txt, ink, clip);
    }
    let h = secs / 3600.0 % 12.0;
    let mi = secs / 60.0 % 60.0;
    let se = (secs as i64 % 60) as f32;
    hand(s, cx, cy, h * PI / 6.0, r * 0.5, 0.0, (r * 0.065).max(2.2), ink);
    hand(s, cx, cy, mi * PI / 30.0, r * 0.76, 0.0, (r * 0.045).max(1.7), ink);
    s.circle(cx, cy, (r * 0.07).max(2.6), ink);
    hand(s, cx, cy, se * PI / 30.0, r * 0.86, r * 0.16, (r * 0.018).max(1.0), ORANGE);
    s.circle(cx, cy, (r * 0.045).max(2.0), ORANGE);
    s.circle(cx, cy, (r * 0.018).max(0.9), face);
}

fn sun(s: &mut Surface, cx: f32, cy: f32, r: f32, color: u32) {
    s.circle(cx, cy, r * 0.45, color);
    for i in 0..8 {
        let a = i as f32 * PI / 4.0;
        s.line(cx + sin(a) * r * 0.7, cy - cos(a) * r * 0.7, cx + sin(a) * r, cy - cos(a) * r, (r * 0.16).max(1.2), color);
    }
}

fn moon(s: &mut Surface, cx: f32, cy: f32, r: f32, color: u32, bg: u32) {
    s.circle(cx, cy, r * 0.78, color);
    s.circle(cx + r * 0.36, cy - r * 0.3, r * 0.64, bg);
}

#[allow(clippy::too_many_arguments)]
fn ring(s: &mut Surface, cx: f32, cy: f32, r: f32, w: f32, frac: f32, color: u32, track: u32, bg: u32) {
    s.circle(cx, cy, r + w / 2.0, track);
    s.circle(cx, cy, r - w / 2.0, bg);
    if frac <= 0.0 {
        return;
    }
    let frac = frac.min(1.0);
    let n = (frac * 180.0) as usize + 2;
    let end = frac * 2.0 * PI;
    let mut pts = Vec::with_capacity(2 * n + 2);
    for i in 0..=n {
        let a = end * i as f32 / n as f32;
        pts.push((cx + sin(a) * (r + w / 2.0), cy - cos(a) * (r + w / 2.0)));
    }
    for i in (0..=n).rev() {
        let a = end * i as f32 / n as f32;
        pts.push((cx + sin(a) * (r - w / 2.0), cy - cos(a) * (r - w / 2.0)));
    }
    let clip = s.bounds();
    fill_polygon(s, &pts, color, clip);
    s.circle(cx, cy - r, w / 2.0, color);
    s.circle(cx + sin(end) * r, cy - cos(end) * r, w / 2.0, color);
}

fn alarm_icon(s: &mut Surface, cx: f32, cy: f32, r: f32, color: u32, bg: u32) {
    for sg in [-1.0f32, 1.0] {
        let a = sg * 0.72;
        s.circle(cx + sin(a) * r * 0.98, cy - cos(a) * r * 0.98, r * 0.34, color);
        let b = PI + sg * 0.62;
        s.line(cx + sin(b) * r * 0.8, cy - cos(b) * r * 0.8, cx + sin(b) * r * 1.18, cy - cos(b) * r * 1.18, r * 0.16, color);
    }
    s.circle(cx, cy, r * 1.04, bg);
    s.circle(cx, cy, r * 0.92, color);
    s.circle(cx, cy, r * 0.74, bg);
    hand(s, cx, cy, 0.0, r * 0.48, 0.0, r * 0.12, color);
    hand(s, cx, cy, PI * 0.62, r * 0.36, 0.0, r * 0.12, color);
    s.circle(cx, cy, r * 0.11, color);
}

fn timer_icon(s: &mut Surface, cx: f32, cy: f32, r: f32, color: u32, bg: u32) {
    s.line(cx, cy - r * 1.32, cx, cy - r * 0.9, r * 0.16, color);
    s.line(cx - r * 0.24, cy - r * 1.32, cx + r * 0.24, cy - r * 1.32, r * 0.18, color);
    s.circle(cx, cy, r * 0.92, color);
    s.circle(cx, cy, r * 0.74, bg);
    hand(s, cx, cy, PI * 0.3, r * 0.5, 0.0, r * 0.12, color);
    s.circle(cx, cy, r * 0.11, color);
}

fn plus_glyph(s: &mut Surface, m: &M, cx: f32, cy: f32, color: u32) {
    let k = m.f(6.5);
    s.line(cx - k, cy, cx + k, cy, m.f(1.6), color);
    s.line(cx, cy - k, cx, cy + k, m.f(1.6), color);
}

fn bell_glyph(s: &mut Surface, cx: f32, cy: f32, r: f32, color: u32) {
    s.circle(cx, cy - r * 0.2, r * 0.62, color);
    let pts = [(cx - r * 0.62, cy - r * 0.2), (cx + r * 0.62, cy - r * 0.2), (cx + r * 0.85, cy + r * 0.55), (cx - r * 0.85, cy + r * 0.55)];
    let clip = s.bounds();
    fill_polygon(s, &pts, color, clip);
    s.circle(cx, cy + r * 0.72, r * 0.2, color);
}

fn magnifier(s: &mut Surface, m: &M, cx: f32, cy: f32, color: u32, bg: u32) {
    s.circle(cx - m.f(1.0), cy - m.f(1.0), m.f(5.0), color);
    s.circle(cx - m.f(1.0), cy - m.f(1.0), m.f(3.6), bg);
    s.line(cx + m.f(2.4), cy + m.f(2.4), cx + m.f(5.2), cy + m.f(5.2), m.f(1.6), color);
}

#[derive(Clone, Copy, PartialEq)]
enum Style {
    Normal,
    Primary,
    Danger,
}

fn push_button(s: &mut Surface, m: &M, r: Rect, text: &str, style: Style, hover: bool) {
    let t = theme::get();
    match style {
        Style::Primary => {
            let c = theme::accent();
            s.rounded(r, m.f(6.0), if hover { mix(c, rgb(255, 255, 255), 30) } else { c });
        }
        _ => {
            s.rounded(r, m.f(6.0), if hover { mix(t.button, if t.dark { rgb(255, 255, 255) } else { rgb(0, 0, 0) }, 14) } else { t.button });
            s.rounded_border(r, m.f(6.0), 1.0, t.button_border);
        }
    }
    let color = match style {
        Style::Primary => rgb(255, 255, 255),
        Style::Danger => RED,
        Style::Normal => t.text,
    };
    let clip = s.bounds();
    let tw = font::measure(Face::Regular, m.font, text);
    font::draw(s, (r.x + (r.w - tw) / 2) as f32, text_base(Face::Regular, m.font, r.y, r.h), Face::Regular, m.font, text, color, clip);
}

fn button_w(m: &M, text: &str) -> i32 {
    (font::measure(Face::Regular, m.font, text) + m.p(32.0)).max(m.p(84.0))
}

#[allow(clippy::too_many_arguments)]
fn round_button(s: &mut Surface, m: &M, cx: i32, cy: i32, r: f32, text: &str, color: Option<u32>, enabled: bool, hover: bool) {
    let t = theme::get();
    let shade = if t.dark { rgb(255, 255, 255) } else { rgb(0, 0, 0) };
    let (bg, fg) = match color {
        Some(c) => (mix(t.window, c, if t.dark { 80 } else { 52 }), if t.dark { mix(c, rgb(255, 255, 255), 50) } else { mix(c, rgb(0, 0, 0), 50) }),
        None => (t.control, t.text),
    };
    let bg = if hover && enabled { mix(bg, shade, 20) } else { bg };
    s.circle(cx as f32, cy as f32, r, bg);
    s.circle(cx as f32, cy as f32, r - m.f(2.5), t.window);
    s.circle(cx as f32, cy as f32, r - m.f(4.0), bg);
    let clip = s.bounds();
    let fg = if enabled { fg } else { t.faint };
    draw_centered(s, cx, text_base(Face::Regular, m.font, cy - r as i32, 2 * r as i32), Face::Regular, m.font, text, fg, clip);
}

#[allow(clippy::too_many_arguments)]
fn text_field(s: &mut Surface, m: &M, r: Rect, text: &str, placeholder: &str, focused: bool, caret: bool, left_pad: i32) {
    let t = theme::get();
    if focused {
        s.rounded(r.grow(m.p(3.0)), m.f(8.0), with_alpha(theme::accent(), 90));
    }
    s.rounded(r, m.f(6.0), t.field);
    s.rounded_border(r, m.f(6.0), 1.0, t.button_border);
    let clip = s.bounds();
    let base = text_base(Face::Regular, m.font, r.y, r.h);
    let x = r.x + left_pad;
    let shown = ui::ellipsize(Face::Regular, m.font, text, r.w - left_pad - m.p(10.0));
    if text.is_empty() {
        font::draw(s, x as f32, base, Face::Regular, m.font, placeholder, t.faint, clip);
    } else {
        font::draw(s, x as f32, base, Face::Regular, m.font, &shown, t.text, clip);
    }
    if focused && caret {
        let cx = x + if text.is_empty() { 0 } else { font::measure(Face::Regular, m.font, &shown) } + 1;
        s.fill(Rect::new(cx, r.y + m.p(5.0), m.p(1.4).max(1), r.h - m.p(10.0)), theme::accent());
    }
}

struct Seg {
    text: String,
    focused: bool,
    colon: bool,
}

fn picker_width(m: &M, segs: &[Seg], seg_w: i32) -> i32 {
    let colon = m.p(22.0);
    segs.iter().map(|g| seg_w + if g.colon { colon } else { m.p(8.0) }).sum::<i32>() - if segs.last().is_some_and(|g| g.colon) { colon } else { m.p(8.0) }
}

#[allow(clippy::too_many_arguments)]
fn picker(s: &mut Surface, m: &M, x: i32, top: i32, segs: &[Seg], seg_w: i32, size: f32, hover: Option<(i32, i32)>) -> Vec<(Rect, Rect, Rect)> {
    let t = theme::get();
    let arrow_h = m.p(24.0);
    let seg_h = m.p(56.0);
    let colon = m.p(22.0);
    let clip = s.bounds();
    let mut out = Vec::new();
    let mut px = x;
    for g in segs {
        let up = Rect::new(px, top, seg_w, arrow_h);
        let box_r = Rect::new(px, top + arrow_h, seg_w, seg_h);
        let down = Rect::new(px, box_r.bottom(), seg_w, arrow_h);
        for (r, dir) in [(up, 3), (down, 2)] {
            let hot = hover.is_some_and(|(hx, hy)| r.contains(hx, hy));
            if hot {
                s.rounded(r.grow(-m.p(2.0)), m.f(5.0), t.hover);
            }
            ui::chevron(s, m, (r.x + r.w / 2) as f32, (r.y + r.h / 2) as f32, m.f(10.0), dir, if hot { t.text } else { t.dim });
        }
        if g.focused {
            s.rounded(box_r, m.f(8.0), theme::accent());
        } else {
            s.rounded(box_r, m.f(8.0), t.field);
            s.rounded_border(box_r, m.f(8.0), 1.0, t.button_border);
        }
        let color = if g.focused { rgb(255, 255, 255) } else { t.text };
        draw_tab_centered(s, box_r.x + box_r.w / 2, digits_base(box_r.y + box_r.h / 2, size), Face::Regular, size, &g.text, color, clip);
        out.push((box_r, up, down));
        px += seg_w;
        if g.colon {
            draw_centered(s, px + colon / 2, digits_base(box_r.y + box_r.h / 2, size) - m.p(3.0), Face::Regular, size, ":", t.dim, clip);
            px += colon;
        } else {
            px += m.p(8.0);
        }
    }
    out
}

impl App {
    fn new() -> Self {
        let mut a = App {
            tab: 0,
            h24: true,
            tz: 0,
            cities: Vec::new(),
            sel_city: None,
            editing: false,
            world_scroll: 0,
            world_max: 0,
            alarms: Vec::new(),
            alarm_scroll: 0,
            alarm_max: 0,
            sw: Stopwatch { running: false, since: 0, base: 0, laps: Vec::new() },
            lap_scroll: 0,
            lap_max: 0,
            timer: Timer { state: Run::Idle, total: 300_000_000, end: 0, left: 0, parts: [0, 5, 0], seg: 1, typed: 0 },
            sheet: None,
            rings: Vec::new(),
            snoozes: Vec::new(),
            last_minute: 0,
            hits: Vec::new(),
            hover: None,
            hot: None,
            frame: (0, 0, 0, 0),
            read_at: 0,
            logged: String::new(),
            chimed: 0,
            shadow: None,
            list_max: 0,
            shown: true,
        };
        a.read_desktop();
        a.load();
        a.last_minute = (now_ms() / 1000 + a.tz * 60).div_euclid(60);
        a
    }

    fn load(&mut self) {
        let Ok(text) = fs::read_to_string(prefs_path()) else {
            self.cities = DEFAULT_CITIES.iter().filter_map(|n| CITIES.iter().position(|c| c.name == *n)).collect();
            return;
        };
        for line in text.lines() {
            let Some((k, v)) = line.split_once('=') else { continue };
            match k.trim() {
                "city" => {
                    if let Some(i) = CITIES.iter().position(|c| c.name == v.trim())
                        && !self.cities.contains(&i)
                    {
                        self.cities.push(i);
                    }
                }
                "alarm" => {
                    let mut p = v.splitn(5, ';');
                    let (Some(time), Some(on), Some(d), Some(snooze), label) = (p.next(), p.next(), p.next(), p.next(), p.next()) else { continue };
                    let Some((h, mi)) = time.split_once(':') else { continue };
                    let (Ok(h), Ok(mi), Ok(d)) = (h.parse::<u32>(), mi.parse::<u32>(), d.parse::<u8>()) else { continue };
                    if h < 24 && mi < 60 {
                        let label = label.unwrap_or("").trim();
                        self.alarms.push(Alarm { hour: h, minute: mi, label: String::from(if label.is_empty() { "Alarm" } else { label }), days: d & 0x7F, on: on == "1", snooze: snooze != "0" });
                    }
                }
                "h24" => self.h24 = v.trim() != "0",
                "tab" => self.tab = v.trim().parse::<usize>().unwrap_or(0).min(3),
                "timer" => {
                    let secs = v.trim().parse::<u32>().unwrap_or(300).clamp(1, 24 * 3600 - 1);
                    self.timer.parts = [secs / 3600, secs / 60 % 60, secs % 60];
                    self.timer.total = secs as u64 * 1_000_000;
                }
                _ => {}
            }
        }
        self.sort_alarms();
    }

    fn save(&self) {
        let path = prefs_path();
        if let Some((dir, _)) = path.rsplit_once('/') {
            let _ = fs::create_dir_all(dir);
        }
        let mut out = format!("h24={}\ntab={}\ntimer={}\n", u8::from(self.h24), self.tab, self.timer.custom_secs());
        for &c in &self.cities {
            out.push_str(&format!("city={}\n", CITIES[c].name));
        }
        for a in &self.alarms {
            out.push_str(&format!("alarm={:02}:{:02};{};{};{};{}\n", a.hour, a.minute, u8::from(a.on), a.days, u8::from(a.snooze), a.label));
        }
        if fs::write(&path, out).is_err() {
            eprintln!("clock: cannot save {path}");
        }
    }

    fn sort_alarms(&mut self) {
        self.alarms.sort_by_key(|a| (a.hour, a.minute));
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
                    changed |= tz != self.tz;
                    self.tz = tz;
                }
                _ => {}
            }
        }
        changed
    }

    fn local_secs(&self, now: i64) -> i64 {
        now / 1000 + self.tz * 60
    }

    fn hov(&self, r: Rect) -> bool {
        self.hover.is_some_and(|(x, y)| r.contains(x, y))
    }

    fn hit_at(&self, x: i32, y: i32) -> Option<Hit> {
        self.hits.iter().find(|(r, _)| r.contains(x, y)).map(|(_, h)| *h)
    }

    fn set_tab(&mut self, t: usize) -> bool {
        if self.tab == t || self.sheet.is_some() || !self.rings.is_empty() {
            return false;
        }
        self.tab = t;
        self.editing = false;
        println!("clock: tab {}", TABS[t]);
        self.save();
        true
    }

    fn tick(&mut self) -> bool {
        let now = now_ms();
        let mut changed = false;
        if now - self.read_at >= 1000 || now < self.read_at {
            self.read_at = now;
            changed |= self.read_desktop();
        }
        changed |= self.check_alarms(now);
        changed |= self.check_timer(now);
        if self.rings.is_empty() {
            self.chimed = 0;
        } else if now - self.chimed >= CHIME_MS {
            if self.chimed == 0 {
                println!("clock: playing the alert sound");
            }
            self.chimed = now;
            bramble_gui::sound::alert();
        }
        let us = monotonic_us();
        let frame = (
            now / 1000,
            if self.tab == 2 && self.sw.running { (us / 20_000) as i64 } else { 0 },
            if self.tab == 3 && self.timer.state == Run::Running { (us / 100_000) as i64 } else { 0 },
            if !self.rings.is_empty() { now / 500 } else if self.sheet.is_some() { now / 530 } else { 0 },
        );
        if frame != self.frame {
            self.frame = frame;
            changed = true;
        }
        if let Some(r) = self.rings.first()
            && now - r.since > RING_LIMIT_MS
        {
            self.rings.remove(0);
            changed = true;
        }
        changed
    }

    fn wake_ms(&self) -> i64 {
        let now = now_ms();
        // Out of sight, only the clocks that have to go off are still timed: the minute's
        // edge, so an alarm is not late; the moment a countdown ends; and half a second
        // while an alert is ringing. Nothing is drawn, so the stopwatch's thirtieths, the
        // calendar sheet and the tenth-seconds of a countdown face wait for the window.
        let mut w = if self.shown { 1000 - now.rem_euclid(1000) + 3 } else { 1000 };
        if self.shown && self.tab == 2 && self.sw.running {
            w = w.min(30);
        }
        if self.timer.state == Run::Running {
            let left = (self.timer.remaining(monotonic_us()) / 1000) as i64 + 1;
            w = w.min(if self.shown && self.tab == 3 { 100 } else { left });
        }
        if !self.rings.is_empty() {
            w = w.min(500 - now.rem_euclid(500) + 3);
        }
        if self.shown && self.sheet.is_some() {
            w = w.min(530 - now.rem_euclid(530) + 3);
        }
        w.max(1)
    }

    fn check_alarms(&mut self, now: i64) -> bool {
        let utc = now / 1000;
        let mut fired = false;
        let mut due = Vec::new();
        self.snoozes.retain(|(at, title, time)| {
            if *at <= utc {
                due.push((title.clone(), time.clone()));
                false
            } else {
                true
            }
        });
        for (title, time) in due {
            println!("clock: snoozed alarm ringing {time} {title}");
            self.rings.push(Ring { timer: false, snooze: true, title, time, sub: String::from("Snoozed alarm"), since: now });
            fired = true;
        }
        let minute = (utc + self.tz * 60).div_euclid(60);
        if minute == self.last_minute {
            return fired;
        }
        let from = if minute < self.last_minute { minute } else { (self.last_minute + 1).max(minute - 2) };
        self.last_minute = minute;
        let mut save = false;
        for mi in from..=minute {
            let wd = (mi.div_euclid(1440) + 3).rem_euclid(7) as u8;
            let of_day = mi.rem_euclid(1440) as u32;
            let (h, mm) = (of_day / 60, of_day % 60);
            for i in 0..self.alarms.len() {
                let a = &self.alarms[i];
                if a.on && a.hour == h && a.minute == mm && (a.days == 0 || a.days & (1 << wd) != 0) {
                    let time = clock_text(h, mm, self.h24);
                    println!("clock: alarm ringing {time} {}", a.label);
                    let sub = match repeat_text(a.days) {
                        r if r.is_empty() => long_date(mi.div_euclid(1440)),
                        r => format!("Repeats {r}"),
                    };
                    self.rings.push(Ring { timer: false, snooze: a.snooze, title: a.label.clone(), time, sub, since: now });
                    if a.days == 0 {
                        self.alarms[i].on = false;
                        save = true;
                    }
                    fired = true;
                }
            }
        }
        if save {
            self.save();
        }
        fired
    }

    fn check_timer(&mut self, now: i64) -> bool {
        if self.timer.state != Run::Running || monotonic_us() < self.timer.end {
            return false;
        }
        self.timer.state = Run::Idle;
        println!("clock: timer done");
        self.rings.push(Ring { timer: true, snooze: true, title: String::from("Timer"), time: String::from("00:00"), sub: format!("{} timer", duration_text(self.timer.total / 1_000_000)), since: now });
        true
    }

    fn start_timer(&mut self, secs: u64) {
        if secs == 0 {
            return;
        }
        self.timer.total = secs * 1_000_000;
        self.timer.end = monotonic_us() + self.timer.total;
        self.timer.state = Run::Running;
        println!("clock: timer started for {secs} s");
    }

    fn timer_pause(&mut self) {
        let now = monotonic_us();
        match self.timer.state {
            Run::Running => {
                self.timer.left = self.timer.end.saturating_sub(now);
                self.timer.state = Run::Paused;
                println!("clock: timer paused");
            }
            Run::Paused => {
                self.timer.end = now + self.timer.left;
                self.timer.state = Run::Running;
                println!("clock: timer resumed");
            }
            Run::Idle => {}
        }
    }

    fn timer_cancel(&mut self) {
        self.timer.state = Run::Idle;
        println!("clock: timer cancelled");
    }

    fn timer_adjust(&mut self, seg: usize, delta: i32) {
        let max = if seg == 0 { 24 } else { 60 };
        let v = (self.timer.parts[seg] as i32 + delta).rem_euclid(max);
        self.timer.parts[seg] = v as u32;
        self.timer.seg = seg;
        self.timer.typed = 0;
    }

    fn sw_toggle(&mut self) {
        let now = monotonic_us();
        if self.sw.running {
            self.sw.base = self.sw.total(now);
            self.sw.running = false;
            println!("clock: stopwatch stopped at {}", sw_text(self.sw.base));
        } else {
            self.sw.since = now;
            self.sw.running = true;
            println!("clock: stopwatch started");
        }
    }

    fn sw_lap_or_reset(&mut self) {
        let now = monotonic_us();
        if self.sw.running {
            let lap = self.sw.current_lap(now);
            self.sw.laps.push(lap);
            println!("clock: lap {} {}", self.sw.laps.len(), sw_text(lap));
        } else if self.sw.base > 0 {
            self.sw.base = 0;
            self.sw.laps.clear();
            self.lap_scroll = 0;
            println!("clock: stopwatch reset");
        }
    }

    fn open_city_sheet(&mut self) {
        if self.rings.is_empty() {
            self.tab = 0;
            self.sheet = Some(Sheet::City(CitySheet { query: String::new(), sel: 0, scroll: 0 }));
        }
    }

    fn open_alarm_sheet(&mut self, edit: Option<usize>) {
        if !self.rings.is_empty() {
            return;
        }
        self.tab = 1;
        let sheet = match edit.and_then(|i| self.alarms.get(i)) {
            Some(a) => AlarmSheet { edit, hour: a.hour, minute: a.minute, label: a.label.clone(), days: a.days, snooze: a.snooze, focus: Field::Seg(0), typed: 0 },
            None => {
                let l = self.local_secs(now_ms()).rem_euclid(86_400) as u32;
                AlarmSheet { edit: None, hour: l / 3600, minute: l / 60 % 60, label: String::from("Alarm"), days: 0, snooze: true, focus: Field::Seg(0), typed: 0 }
            }
        };
        self.sheet = Some(Sheet::Alarm(sheet));
    }

    fn matches(&self, query: &str) -> Vec<usize> {
        let q = query.trim().to_lowercase();
        (0..CITIES.len())
            .filter(|i| !self.cities.contains(i))
            .filter(|&i| q.is_empty() || CITIES[i].name.to_lowercase().contains(&q) || CITIES[i].country.to_lowercase().contains(&q))
            .collect()
    }

    fn add_city(&mut self, idx: usize) {
        if !self.cities.contains(&idx) {
            self.cities.push(idx);
            self.sel_city = Some(self.cities.len() - 1);
            println!("clock: added city {}", CITIES[idx].name);
            self.save();
        }
        self.sheet = None;
    }

    fn remove_city(&mut self, i: usize) {
        if i < self.cities.len() {
            let c = self.cities.remove(i);
            println!("clock: removed city {}", CITIES[c].name);
            self.sel_city = None;
            self.save();
        }
    }

    fn commit_alarm(&mut self) {
        let Some(Sheet::Alarm(a)) = self.sheet.take() else { return };
        let label = if a.label.trim().is_empty() { String::from("Alarm") } else { String::from(a.label.trim()) };
        let alarm = Alarm { hour: a.hour, minute: a.minute, label, days: a.days, on: true, snooze: a.snooze };
        println!("clock: saved alarm {:02}:{:02} {} days {} snooze {}", alarm.hour, alarm.minute, alarm.label, alarm.days, u8::from(alarm.snooze));
        match a.edit {
            Some(i) if i < self.alarms.len() => self.alarms[i] = alarm,
            _ => self.alarms.push(alarm),
        }
        self.sort_alarms();
        self.save();
    }

    fn delete_alarm(&mut self) {
        let Some(Sheet::Alarm(a)) = self.sheet.take() else { return };
        if let Some(i) = a.edit
            && i < self.alarms.len()
        {
            let gone = self.alarms.remove(i);
            println!("clock: deleted alarm {:02}:{:02}", gone.hour, gone.minute);
            self.save();
        }
    }

    fn stop_ring(&mut self, snooze: bool) {
        if self.rings.is_empty() {
            return;
        }
        let r = self.rings.remove(0);
        if snooze {
            if r.timer {
                self.start_timer(self.timer.total / 1_000_000);
            } else {
                self.snoozes.push((now_ms() / 1000 + SNOOZE_SECS, r.title.clone(), r.time.clone()));
                println!("clock: snoozed {}", r.title);
            }
        } else {
            println!("clock: stopped {}", if r.timer { "timer" } else { "alarm" });
        }
    }

    fn alarm_adjust(&mut self, seg: usize, delta: i32) {
        let h24 = self.h24;
        let Some(Sheet::Alarm(a)) = &mut self.sheet else { return };
        match seg {
            0 if h24 => a.hour = (a.hour as i32 + delta).rem_euclid(24) as u32,
            0 => {
                let pm = a.hour >= 12;
                a.hour = (a.hour as i32 % 12 + delta).rem_euclid(12) as u32 + if pm { 12 } else { 0 };
            }
            1 => a.minute = (a.minute as i32 + delta).rem_euclid(60) as u32,
            _ => a.hour = (a.hour + 12) % 24,
        }
        a.focus = Field::Seg(seg);
        a.typed = 0;
    }

    fn click(&mut self, x: i32, y: i32, clicks: u8) -> bool {
        let Some(h) = self.hit_at(x, y) else {
            if self.sheet.is_none() && self.sel_city.is_some() {
                self.sel_city = None;
                return true;
            }
            return false;
        };
        match h {
            Hit::Tab(i) => return self.set_tab(i),
            Hit::Add => {
                if self.tab == 0 {
                    self.open_city_sheet();
                } else {
                    self.open_alarm_sheet(None);
                }
            }
            Hit::Edit => self.editing = !self.editing,
            Hit::City(i) => self.sel_city = Some(i),
            Hit::Remove(i) => self.remove_city(i),
            Hit::Alarm(i) => self.open_alarm_sheet(Some(i)),
            Hit::Toggle(i) => {
                if let Some(a) = self.alarms.get_mut(i) {
                    a.on = !a.on;
                    println!("clock: alarm {:02}:{:02} {}", a.hour, a.minute, if a.on { "on" } else { "off" });
                    self.save();
                }
            }
            Hit::SwLeft => self.sw_lap_or_reset(),
            Hit::SwRight => self.sw_toggle(),
            Hit::Preset(i) => self.start_timer(PRESETS[i] as u64),
            Hit::TSeg(i) => {
                self.timer.seg = i;
                self.timer.typed = 0;
            }
            Hit::TUp(i) => self.timer_adjust(i, 1),
            Hit::TDown(i) => self.timer_adjust(i, -1),
            Hit::TStart => {
                let secs = self.timer.custom_secs() as u64;
                self.start_timer(secs);
                self.save();
            }
            Hit::TCancel => self.timer_cancel(),
            Hit::TPause => self.timer_pause(),
            Hit::Row(i) => {
                let add = clicks >= 2;
                if let Some(Sheet::City(c)) = &mut self.sheet {
                    c.sel = i;
                }
                if add {
                    self.sheet_ok();
                }
            }
            Hit::Search => {}
            Hit::Cancel => self.sheet = None,
            Hit::Ok => self.sheet_ok(),
            Hit::Delete => self.delete_alarm(),
            Hit::Day(i) => {
                if let Some(Sheet::Alarm(a)) = &mut self.sheet {
                    a.days ^= 1 << i;
                }
            }
            Hit::SnoozeToggle => {
                if let Some(Sheet::Alarm(a)) = &mut self.sheet {
                    a.snooze = !a.snooze;
                }
            }
            Hit::ASeg(i) => {
                if let Some(Sheet::Alarm(a)) = &mut self.sheet {
                    a.focus = Field::Seg(i);
                    a.typed = 0;
                }
            }
            Hit::AUp(i) => self.alarm_adjust(i, 1),
            Hit::ADown(i) => self.alarm_adjust(i, -1),
            Hit::Label => {
                if let Some(Sheet::Alarm(a)) = &mut self.sheet {
                    a.focus = Field::Label;
                }
            }
            Hit::Stop => self.stop_ring(false),
            Hit::Snooze => self.stop_ring(true),
            Hit::Sheet => return false,
        }
        true
    }

    fn sheet_ok(&mut self) {
        match &self.sheet {
            Some(Sheet::City(c)) => {
                let list = self.matches(&c.query);
                if let Some(&idx) = list.get(c.sel) {
                    self.add_city(idx);
                }
            }
            Some(Sheet::Alarm(_)) => self.commit_alarm(),
            None => {}
        }
    }

    fn hover_at(&mut self, x: i32, y: i32) -> bool {
        self.hover = Some((x, y));
        let key = match self.hit_at(x, y) {
            Some(Hit::Remove(i)) => Some(Hit::City(i)),
            h => h,
        };
        if key != self.hot {
            self.hot = key;
            return true;
        }
        false
    }

    fn wheel(&mut self, dy: i32) -> bool {
        let step = 40 * if dy > 0 { -1 } else { 1 };
        if let Some(Sheet::City(c)) = &mut self.sheet {
            let before = c.scroll;
            c.scroll = (c.scroll + step).clamp(0, self.list_max.max(0));
            return c.scroll != before;
        }
        if self.sheet.is_some() {
            return false;
        }
        let (v, max) = match self.tab {
            0 => (&mut self.world_scroll, self.world_max),
            1 => (&mut self.alarm_scroll, self.alarm_max),
            2 => (&mut self.lap_scroll, self.lap_max),
            _ => return false,
        };
        let before = *v;
        *v = (*v + step).clamp(0, max.max(0));
        *v != before
    }

    fn command(&mut self, k: Key) -> bool {
        match k {
            Key::Char(c @ '1'..='4') => self.set_tab(c as usize - '1' as usize),
            Key::Char('n') => {
                self.open_alarm_sheet(None);
                true
            }
            Key::Char('N') => {
                self.open_city_sheet();
                true
            }
            _ => false,
        }
    }

    fn key(&mut self, k: Key) -> bool {
        if !self.rings.is_empty() {
            let can = self.rings.first().is_some_and(|r| r.snooze);
            match k {
                Key::Enter | Key::Esc | Key::Char(' ') => self.stop_ring(false),
                Key::Char('s') | Key::Char('r') if can => self.stop_ring(true),
                _ => return false,
            }
            return true;
        }
        if self.sheet.is_some() {
            return self.sheet_key(k);
        }
        match self.tab {
            0 => self.world_key(k),
            1 => match k {
                Key::Char('+') => {
                    self.open_alarm_sheet(None);
                    true
                }
                _ => false,
            },
            2 => match k {
                Key::Char(' ') | Key::Enter => {
                    self.sw_toggle();
                    true
                }
                Key::Char('l') | Key::Char('L') | Key::Back | Key::Delete | Key::Char('r') => {
                    let wants_reset = matches!(k, Key::Back | Key::Delete | Key::Char('r'));
                    if wants_reset == !self.sw.running {
                        self.sw_lap_or_reset();
                        return true;
                    }
                    false
                }
                _ => false,
            },
            _ => self.timer_key(k),
        }
    }

    fn world_key(&mut self, k: Key) -> bool {
        let n = self.cities.len();
        match k {
            Key::Back | Key::Delete => match self.sel_city {
                Some(i) => {
                    self.remove_city(i);
                    true
                }
                None => false,
            },
            Key::Esc => {
                let was = self.editing || self.sel_city.is_some();
                self.editing = false;
                self.sel_city = None;
                was
            }
            Key::Left | Key::Up if n > 0 => {
                self.sel_city = Some(self.sel_city.map_or(n - 1, |i| i.saturating_sub(1)));
                true
            }
            Key::Right | Key::Down if n > 0 => {
                self.sel_city = Some(self.sel_city.map_or(0, |i| (i + 1).min(n - 1)));
                true
            }
            Key::Char('+') => {
                self.open_city_sheet();
                true
            }
            _ => false,
        }
    }

    fn timer_key(&mut self, k: Key) -> bool {
        match self.timer.state {
            Run::Idle => match k {
                Key::Left | Key::Tab if self.timer.seg > 0 || k == Key::Tab => {
                    self.timer.seg = if k == Key::Tab { (self.timer.seg + 1) % 3 } else { self.timer.seg - 1 };
                    self.timer.typed = 0;
                    true
                }
                Key::Right if self.timer.seg < 2 => {
                    self.timer.seg += 1;
                    self.timer.typed = 0;
                    true
                }
                Key::Up => {
                    self.timer_adjust(self.timer.seg, 1);
                    true
                }
                Key::Down => {
                    self.timer_adjust(self.timer.seg, -1);
                    true
                }
                Key::Char(c) if c.is_ascii_digit() => {
                    let seg = self.timer.seg;
                    let max = if seg == 0 { 23 } else { 59 };
                    let (v, done) = type_digit(self.timer.parts[seg], self.timer.typed, c as u32 - '0' as u32, max);
                    self.timer.parts[seg] = v;
                    self.timer.typed = if done { 0 } else { 1 };
                    if done && seg < 2 {
                        self.timer.seg += 1;
                    }
                    true
                }
                Key::Back | Key::Delete => {
                    self.timer.parts[self.timer.seg] = 0;
                    self.timer.typed = 0;
                    true
                }
                Key::Enter | Key::Char(' ') => {
                    let secs = self.timer.custom_secs() as u64;
                    self.start_timer(secs);
                    self.save();
                    true
                }
                _ => false,
            },
            _ => match k {
                Key::Char(' ') | Key::Enter => {
                    self.timer_pause();
                    true
                }
                Key::Esc | Key::Back | Key::Delete => {
                    self.timer_cancel();
                    true
                }
                _ => false,
            },
        }
    }

    fn sheet_key(&mut self, k: Key) -> bool {
        let h24 = self.h24;
        match k {
            Key::Esc => {
                self.sheet = None;
                return true;
            }
            Key::Enter => {
                self.sheet_ok();
                return true;
            }
            _ => {}
        }
        let list_len = match &self.sheet {
            Some(Sheet::City(c)) => self.matches(&c.query).len(),
            _ => 0,
        };
        match &mut self.sheet {
            Some(Sheet::City(c)) => match k {
                Key::Up => {
                    c.sel = c.sel.saturating_sub(1);
                    true
                }
                Key::Down => {
                    c.sel = (c.sel + 1).min(list_len.saturating_sub(1));
                    true
                }
                Key::Back => {
                    c.query.pop();
                    c.sel = 0;
                    c.scroll = 0;
                    true
                }
                Key::Char(ch) if !ch.is_control() && c.query.chars().count() < LABEL_MAX => {
                    c.query.push(ch);
                    c.sel = 0;
                    c.scroll = 0;
                    true
                }
                _ => false,
            },
            Some(Sheet::Alarm(a)) => {
                let segs = if h24 { 2 } else { 3 };
                match (a.focus, k) {
                    (_, Key::Tab) => {
                        a.focus = match a.focus {
                            Field::Seg(i) if i + 1 < segs => Field::Seg(i + 1),
                            Field::Seg(_) => Field::Label,
                            Field::Label => Field::Seg(0),
                        };
                        a.typed = 0;
                        true
                    }
                    (Field::Label, Key::Back) => {
                        a.label.pop();
                        true
                    }
                    (Field::Label, Key::Char(ch)) if !ch.is_control() && a.label.chars().count() < LABEL_MAX => {
                        a.label.push(ch);
                        true
                    }
                    (Field::Label, _) => false,
                    (Field::Seg(i), Key::Up) => {
                        self.alarm_adjust(i, 1);
                        true
                    }
                    (Field::Seg(i), Key::Down) => {
                        self.alarm_adjust(i, -1);
                        true
                    }
                    (Field::Seg(i), Key::Left) => {
                        a.focus = Field::Seg(i.saturating_sub(1));
                        a.typed = 0;
                        true
                    }
                    (Field::Seg(i), Key::Right) => {
                        a.focus = if i + 1 < segs { Field::Seg(i + 1) } else { Field::Label };
                        a.typed = 0;
                        true
                    }
                    (Field::Seg(2), Key::Char('a' | 'A')) => {
                        a.hour %= 12;
                        true
                    }
                    (Field::Seg(2), Key::Char('p' | 'P')) => {
                        a.hour = a.hour % 12 + 12;
                        true
                    }
                    (Field::Seg(i), Key::Char(ch)) if ch.is_ascii_digit() && i < 2 => {
                        let d = ch as u32 - '0' as u32;
                        if i == 0 && h24 {
                            let (v, done) = type_digit(a.hour, a.typed, d, 23);
                            a.hour = v;
                            a.typed = if done { 0 } else { 1 };
                            if done {
                                a.focus = Field::Seg(1);
                            }
                        } else if i == 0 {
                            let pm = a.hour >= 12;
                            let cur = h12(a.hour);
                            let (v, done) = type_digit(if a.typed == 0 { 0 } else { cur }, a.typed, d, 12);
                            let v = if v == 0 { 12 } else { v };
                            a.hour = v % 12 + if pm { 12 } else { 0 };
                            a.typed = if done { 0 } else { 1 };
                            if done {
                                a.focus = Field::Seg(1);
                            }
                        } else {
                            let (v, done) = type_digit(a.minute, a.typed, d, 59);
                            a.minute = v;
                            a.typed = if done { 0 } else { 1 };
                            if done {
                                a.focus = if h24 { Field::Label } else { Field::Seg(2) };
                            }
                        }
                        true
                    }
                    _ => false,
                }
            }
            None => false,
        }
    }

    fn menu(&mut self, id: u32) -> bool {
        match id {
            MENU_SETTINGS => {
                let url = "settings:time";
                syscall(DESK_OPEN, url.as_ptr() as u64, url.len() as u64, 0, 0);
                false
            }
            MENU_DELETE => {
                if self.sheet.is_some() || !self.rings.is_empty() {
                    return false;
                }
                match self.tab {
                    0 => self.world_key(Key::Delete),
                    _ => false,
                }
            }
            MENU_H24 => {
                self.h24 = !self.h24;
                self.save();
                true
            }
            MENU_START => {
                if self.sheet.is_some() || !self.rings.is_empty() {
                    return false;
                }
                if self.tab == 3 {
                    self.timer_key(Key::Char(' '))
                } else {
                    self.tab = 2;
                    self.sw_toggle();
                    true
                }
            }
            MENU_LAP => {
                if self.sw.running {
                    self.sw_lap_or_reset();
                    return true;
                }
                false
            }
            MENU_RESET => {
                if !self.sw.running && self.sw.base > 0 {
                    self.sw_lap_or_reset();
                    return true;
                }
                false
            }
            _ => false,
        }
    }

    fn title(&self) -> String {
        match self.rings.first() {
            Some(r) if now_ms() / 500 % 2 == 0 => format!("{} – {}", if r.timer { "Timer" } else { r.title.as_str() }, r.time),
            _ => String::from("Clock"),
        }
    }

    fn draw(&mut self, s: &mut Surface, m: &M) {
        let t = theme::get();
        let b = s.bounds();
        s.fill(b, t.window);
        self.hits.clear();
        let bar_h = m.p(52.0);
        let content = Rect::new(0, bar_h, b.w, b.h - bar_h);
        match self.tab {
            0 => self.draw_world(s, m, content),
            1 => self.draw_alarms(s, m, content),
            2 => self.draw_stopwatch(s, m, content),
            _ => self.draw_timer(s, m, content),
        }
        self.draw_toolbar(s, m, Rect::new(0, 0, b.w, bar_h));
        if self.sheet.is_some() || !self.rings.is_empty() {
            self.hits.clear();
            s.blend_fill(b, if t.dark { rgba(0, 0, 0, 110) } else { rgba(0, 0, 0, 56) });
            if !self.rings.is_empty() {
                self.draw_ring(s, m);
            } else {
                match self.sheet.take() {
                    Some(Sheet::City(mut c)) => {
                        self.draw_city_sheet(s, m, &mut c);
                        self.sheet = Some(Sheet::City(c));
                    }
                    Some(Sheet::Alarm(a)) => {
                        self.draw_alarm_sheet(s, m, &a);
                        self.sheet = Some(Sheet::Alarm(a));
                    }
                    None => {}
                }
            }
            self.hits.push((b, Hit::Sheet));
        }
        self.log_hits();
    }

    fn log_hits(&mut self) {
        let mut line = String::new();
        for (r, h) in &self.hits {
            if *h == Hit::Sheet {
                continue;
            }
            line.push_str(&format!(" {:?}@{},{}", h, r.x + r.w / 2, r.y + r.h / 2));
        }
        if line != self.logged {
            println!("clock: hits{line}");
            self.logged = line;
        }
    }

    fn draw_toolbar(&mut self, s: &mut Surface, m: &M, bar: Rect) {
        let t = theme::get();
        s.fill(bar, t.toolbar);
        s.fill(Rect::new(bar.x, bar.bottom() - 1, bar.w, 1), t.divider);
        let sw = m.p(392.0).min(bar.w - m.p(150.0)).max(m.p(240.0));
        let seg = Rect::new(bar.x + (bar.w - sw) / 2, bar.y + (bar.h - m.p(26.0)) / 2, sw, m.p(26.0));
        let rects = ui::segmented(s, m, seg, &TABS, self.tab);
        for (i, r) in rects.into_iter().enumerate() {
            self.hits.push((r, Hit::Tab(i)));
        }
        let mut right = bar.right() - m.p(14.0);
        if self.tab <= 1 {
            let add = Rect::new(right - m.p(30.0), bar.y + (bar.h - m.p(26.0)) / 2, m.p(30.0), m.p(26.0));
            if theme::glass() {
                ui::capsule(s, m, add);
            }
            if self.hov(add) {
                s.rounded(add, if theme::glass() { add.h as f32 / 2.0 } else { m.f(6.0) }, t.hover);
            }
            plus_glyph(s, m, (add.x + add.w / 2) as f32, (add.y + add.h / 2) as f32, t.glyph);
            self.hits.push((add, Hit::Add));
            right = add.x - m.p(6.0);
        }
        if self.tab == 0 && !self.cities.is_empty() {
            let label = if self.editing { "Done" } else { "Edit" };
            let w = font::measure(Face::Regular, m.font, label) + m.p(22.0);
            let r = Rect::new(right - w, bar.y + (bar.h - m.p(24.0)) / 2, w, m.p(24.0));
            if theme::glass() && !self.editing {
                ui::tool_button(s, m, r, label);
                if self.hov(r) {
                    s.rounded(r, r.h as f32 / 2.0, t.hover);
                    ui::tool_label(s, m, r, label);
                }
            } else {
                push_button(s, m, r, label, if self.editing { Style::Primary } else { Style::Normal }, self.hov(r));
            }
            self.hits.push((r, Hit::Edit));
        }
    }

    fn empty_state(&self, s: &mut Surface, m: &M, area: Rect, title: &str, hint: &str, alarm: bool) {
        let t = theme::get();
        let clip = s.bounds();
        let cy = area.y + area.h / 2 + m.p(20.0);
        let (ix, iy) = ((area.x + area.w / 2) as f32, (cy - m.p(62.0)) as f32);
        if alarm {
            alarm_icon(s, ix, iy, m.f(24.0), t.faint, t.window);
        } else {
            s.circle(ix, iy, m.f(26.0), t.faint);
            s.circle(ix, iy, m.f(22.5), t.window);
            hand(s, ix, iy, 0.0, m.f(14.0), 0.0, m.f(3.0), t.faint);
            hand(s, ix, iy, PI * 0.55, m.f(10.0), 0.0, m.f(3.0), t.faint);
            s.circle(ix, iy, m.f(3.0), t.faint);
        }
        draw_centered(s, area.x + area.w / 2, cy, Face::Bold, m.f(17.0), title, t.dim, clip);
        draw_centered(s, area.x + area.w / 2, cy + m.p(24.0), Face::Regular, m.font, hint, t.faint, clip);
    }

    fn draw_world(&mut self, s: &mut Surface, m: &M, area: Rect) {
        let t = theme::get();
        if self.cities.is_empty() {
            self.world_max = 0;
            self.empty_state(s, m, area, "No World Clocks", "Click + to add a city.", false);
            return;
        }
        let now = now_ms();
        let utc = now / 1000;
        let local_day = (utc + self.tz * 60).div_euclid(86_400);
        let (pad, gap) = (m.p(16.0), m.p(10.0));
        let avail = area.w - 2 * pad;
        let n = self.cities.len() as i32;
        let cols = ((avail + gap) / (m.p(150.0) + gap)).clamp(1, n.max(1));
        let cw = ((avail - (cols - 1) * gap) / cols).min(m.p(190.0));
        let r_face = (cw as f32 * 0.33).min(m.f(56.0));
        let ch = (r_face * 2.0) as i32 + m.p(80.0);
        let rows = (n + cols - 1) / cols;
        let grid_w = cols * cw + (cols - 1) * gap;
        let x0 = area.x + (area.w - grid_w) / 2;
        let strip_h = m.p(44.0);
        let labels_h = m.p(30.0);
        let strip = Rect::new(x0, area.y + pad - self.world_scroll, grid_w, strip_h);
        self.draw_daylight(s, m, strip, utc);
        let top = strip.bottom() + labels_h + m.p(4.0);
        self.world_max = (top + self.world_scroll + rows * ch + (rows - 1) * gap + pad - area.bottom()).max(0);
        self.world_scroll = self.world_scroll.clamp(0, self.world_max);
        let clip = s.bounds();
        for (i, &ci) in self.cities.clone().iter().enumerate() {
            let c = &CITIES[ci];
            let (col, row) = (i as i32 % cols, i as i32 / cols);
            let card = Rect::new(x0 + col * (cw + gap), top + row * (ch + gap), cw, ch);
            if card.bottom() < area.y || card.y > area.bottom() {
                continue;
            }
            let off = city_offset(c, utc);
            let local = utc + off as i64 * 60;
            let secs = local.rem_euclid(86_400);
            let hour = secs / 3600;
            let night = !(6..18).contains(&hour);
            let selected = self.sel_city == Some(i);
            let hovered = self.hov(card) && self.sheet.is_none();
            s.rounded(card, m.f(12.0), t.card);
            if selected {
                s.rounded_border(card, m.f(12.0), m.f(2.0), theme::accent());
            } else {
                s.rounded_border(card, m.f(12.0), 1.0, t.card_border);
            }
            let cx = (card.x + card.w / 2) as f32;
            let cy = card.y as f32 + m.f(14.0) + r_face;
            clock_face(s, cx, cy, r_face, secs as f32 + (now.rem_euclid(1000)) as f32 / 1000.0, night);
            let name_y = (cy + r_face) as i32 + m.p(22.0);
            let name = ui::ellipsize(Face::Bold, m.font, c.name, cw - m.p(20.0));
            draw_centered(s, card.x + card.w / 2, name_y, Face::Bold, m.font, &name, t.text, clip);
            let day = local.div_euclid(86_400) - local_day;
            let word = match day {
                0 => "Today",
                1 => "Tomorrow",
                -1 => "Yesterday",
                d if d > 0 => "Later",
                _ => "Earlier",
            };
            let sub = format!("{word}, {}", offset_text(off - self.tz as i32));
            draw_centered(s, card.x + card.w / 2, name_y + m.p(15.0), Face::Regular, m.small, &sub, t.dim, clip);
            let time = clock_text(hour as u32, (secs / 60 % 60) as u32, self.h24);
            let tw = measure_tab(Face::Regular, m.small, &time);
            let tx = card.x + (card.w - tw - m.p(16.0)) / 2 + m.p(16.0);
            let ty = name_y + m.p(30.0);
            if night {
                moon(s, (tx - m.p(9.0)) as f32, (ty - m.p(4.0)) as f32, m.f(6.0), rgb(120, 130, 220), t.card);
            } else {
                sun(s, (tx - m.p(9.0)) as f32, (ty - m.p(4.0)) as f32, m.f(6.0), ORANGE);
            }
            draw_tab(s, tx, ty, Face::Regular, m.small, &time, t.dim, clip);
            if self.editing || hovered {
                let br = m.f(9.0);
                let (bx, by) = (card.x as f32 + m.f(12.0), card.y as f32 + m.f(12.0));
                let bg = if self.editing { RED } else if t.dark { rgb(110, 110, 116) } else { rgb(150, 150, 156) };
                let fg = rgb(255, 255, 255);
                s.circle(bx, by, br + m.f(1.0), t.card);
                s.circle(bx, by, br, bg);
                if self.editing {
                    s.line(bx - br * 0.5, by, bx + br * 0.5, by, m.f(2.0), fg);
                } else {
                    let k = br * 0.38;
                    s.line(bx - k, by - k, bx + k, by + k, m.f(1.6), fg);
                    s.line(bx - k, by + k, bx + k, by - k, m.f(1.6), fg);
                }
                let r = Rect::new((bx - br) as i32 - m.p(3.0), (by - br) as i32 - m.p(3.0), (2.0 * br) as i32 + m.p(6.0), (2.0 * br) as i32 + m.p(6.0));
                self.hits.push((r, Hit::Remove(i)));
            }
            self.hits.push((card.intersect(&area), Hit::City(i)));
        }
    }

    fn draw_daylight(&mut self, s: &mut Surface, m: &M, r: Rect, utc: i64) {
        let t = theme::get();
        let (night, day) = if t.dark { (rgb(18, 24, 52), rgb(64, 118, 186)) } else { (rgb(36, 50, 104), rgb(152, 204, 255)) };
        let dusk = rgb(255, 168, 120);
        let span = 1440.0f32;
        let center = self.tz as f32;
        let utc_min = (utc.rem_euclid(86_400) / 60) as f32 + (utc.rem_euclid(60)) as f32 / 60.0;
        let solar = |x: f32| {
            let off = center + (x - 0.5) * span;
            let h = ((utc_min + off) / 60.0).rem_euclid(24.0);
            cos((h - 12.0) / 24.0 * 2.0 * PI)
        };
        let b = s.bounds();
        let area = r.intersect(&b);
        for x in area.x..area.right() {
            let e = solar((x - r.x) as f32 / r.w.max(1) as f32);
            let k = ((e + 0.22) / 0.5).clamp(0.0, 1.0);
            let k = k * k * (3.0 - 2.0 * k);
            let mut c = bramble_draw::lerp(night, day, (k * 256.0) as u32);
            let tw = (1.0 - abs(e + 0.04) / 0.2).clamp(0.0, 1.0);
            if tw > 0.0 {
                c = mix(c, dusk, (tw * tw * 110.0) as u32);
            }
            s.fill(Rect::new(x, area.y, 1, area.h), c);
        }
        let rad = m.f(10.0);
        for y in area.y..area.bottom() {
            for x in area.x..area.right() {
                let cov = bramble_draw::rounded_coverage(r.w, r.h, rad, x - r.x, y - r.y);
                if cov < 1.0 {
                    let p = s.at(x, y);
                    *p = bramble_draw::blend(*p, with_alpha(t.window, ((1.0 - cov) * 255.0) as u32));
                }
            }
        }
        s.rounded_border(r, rad, 1.0, if t.dark { rgba(255, 255, 255, 30) } else { rgba(0, 0, 0, 30) });
        let xof = |off_min: f32| -> f32 {
            let d = (off_min - center + 720.0).rem_euclid(1440.0) - 720.0;
            r.x as f32 + (0.5 + d / span) * r.w as f32
        };
        let noon = 720.0 - utc_min;
        let sx = xof(noon);
        sun(s, sx, r.y as f32 + m.f(14.0), m.f(7.0), rgb(255, 214, 90));
        let mx = xof(noon + 720.0);
        moon(s, mx, r.y as f32 + m.f(14.0), m.f(7.5), rgb(230, 232, 255), night);
        let lx = r.x + r.w / 2;
        s.blend_fill(Rect::new(lx, r.y + m.p(4.0), m.p(1.5).max(1), r.h - m.p(8.0)), rgba(255, 255, 255, 150));
        let clip = b;
        let mut marks: Vec<(f32, usize, &'static str)> = Vec::new();
        for (i, &ci) in self.cities.iter().enumerate() {
            let c = &CITIES[ci];
            marks.push((xof(city_offset(c, utc) as f32), i, c.name));
        }
        marks.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(core::cmp::Ordering::Equal));
        let dot_y = r.y as f32 + r.h as f32 * 0.66;
        let mut ends = [i32::MIN; 2];
        for (x, i, name) in &marks {
            let sel = self.sel_city == Some(*i);
            s.circle(*x, dot_y, m.f(if sel { 5.5 } else { 4.5 }), if sel { theme::accent() } else { rgba(0, 0, 0, 90) });
            s.circle(*x, dot_y, m.f(if sel { 3.5 } else { 3.0 }), rgb(255, 255, 255));
            let w = font::measure(Face::Regular, m.small, name);
            let lx = (*x as i32 - w / 2).clamp(r.x, r.right() - w);
            if let Some(row) = (0..2).find(|&k| lx > ends[k] + m.p(8.0)) {
                ends[row] = lx + w;
                let y = r.bottom() + m.p(14.0) + row as i32 * m.p(15.0);
                if row == 1 {
                    s.fill(Rect::new(*x as i32, r.bottom() + m.p(2.0), 1, m.p(16.0)), t.line);
                }
                font::draw(s, lx as f32, y, if sel { Face::Bold } else { Face::Regular }, m.small, name, if sel { t.text } else { t.dim }, clip);
            }
        }
    }

    fn draw_alarms(&mut self, s: &mut Surface, m: &M, area: Rect) {
        let t = theme::get();
        if self.alarms.is_empty() {
            self.alarm_max = 0;
            self.empty_state(s, m, area, "No Alarms", "Click + to add an alarm.", true);
            return;
        }
        let clip = s.bounds();
        let pad = m.p(22.0);
        let w = (area.w - 2 * pad).min(m.p(560.0));
        let x = area.x + (area.w - w) / 2;
        let row_h = m.p(70.0);
        let n = self.alarms.len() as i32;
        self.alarm_max = (n * row_h + 2 * pad + self.snoozes.len() as i32 * m.p(20.0) - area.h).max(0);
        self.alarm_scroll = self.alarm_scroll.clamp(0, self.alarm_max);
        let card = Rect::new(x, area.y + pad - self.alarm_scroll, w, n * row_h);
        s.rounded(card, m.f(10.0), t.card);
        s.rounded_border(card, m.f(10.0), 1.0, t.card_border);
        for (i, a) in self.alarms.clone().iter().enumerate() {
            let row = Rect::new(x, card.y + i as i32 * row_h, w, row_h);
            if row.bottom() < area.y || row.y > area.bottom() {
                continue;
            }
            if i > 0 {
                s.fill(Rect::new(x + m.p(16.0), row.y, w - m.p(32.0), 1), t.line);
            }
            let tg = ui::toggle_rect(m, row).offset(-m.p(6.0), 0);
            if self.hov(row) && !self.hov(tg.grow(m.p(6.0))) {
                let hr = Rect::new(row.x + 1, row.y + if i == 0 { 1 } else { 0 }, row.w - 2, row.h - if i as i32 == n - 1 { 1 } else { 0 });
                if i == 0 || i as i32 == n - 1 {
                    s.rounded(hr, m.f(9.0), t.hover);
                } else {
                    s.blend_fill(hr, t.hover);
                }
            }
            let ink = if a.on { t.text } else { t.faint };
            let dim = if a.on { t.dim } else { t.faint };
            let big = m.f(32.0);
            let base = row.y + m.p(38.0);
            let tx = row.x + m.p(18.0);
            let main = if self.h24 { format!("{:02}:{:02}", a.hour, a.minute) } else { format!("{}:{:02}", h12(a.hour), a.minute) };
            draw_tab(s, tx, base, Face::Regular, big, &main, ink, clip);
            if !self.h24 {
                let mw = measure_tab(Face::Regular, big, &main);
                font::draw(s, (tx + mw + m.p(4.0)) as f32, base, Face::Regular, m.f(16.0), ampm(a.hour), ink, clip);
            }
            let sub = ui::ellipsize(Face::Regular, m.small, &alarm_sub(a), tg.x - tx - m.p(12.0));
            font::draw(s, tx as f32, base + m.p(18.0), Face::Regular, m.small, &sub, dim, clip);
            ui::toggle(s, m, tg, a.on, true);
            self.hits.push((tg.grow(m.p(6.0)), Hit::Toggle(i)));
            self.hits.push((row.intersect(&area), Hit::Alarm(i)));
        }
        let mut y = card.bottom() + m.p(24.0);
        for (at, title, _) in &self.snoozes {
            let l = (at + self.tz * 60).rem_euclid(86_400);
            let text = format!("{title} snoozed until {}", clock_text((l / 3600) as u32, (l / 60 % 60) as u32, self.h24));
            bell_glyph(s, (x + m.p(24.0)) as f32, (y - m.p(5.0)) as f32, m.f(6.0), ORANGE);
            font::draw(s, (x + m.p(36.0)) as f32, y, Face::Regular, m.small, &text, t.dim, clip);
            y += m.p(20.0);
        }
    }

    fn draw_stopwatch(&mut self, s: &mut Surface, m: &M, area: Rect) {
        let t = theme::get();
        let clip = s.bounds();
        let now = monotonic_us();
        let total = self.sw.total(now);
        let pad = m.p(24.0);
        let left_w = (area.w as f32 * 0.5) as i32;
        let r = ((left_w - 2 * pad).min(area.h - 2 * pad) / 2).max(m.p(60.0)) as f32;
        let cx = (area.x + left_w / 2 + m.p(8.0)) as f32;
        let cy = (area.y + area.h / 2) as f32;
        let lap = if self.sw.laps.is_empty() { None } else { Some(self.sw.current_lap(now)) };
        self.stopwatch_dial(s, m, cx, cy, r, total, lap);
        let rx = area.x + left_w + m.p(8.0);
        let rw = area.right() - pad - rx;
        let mid = rx + rw / 2;
        let big = m.f(50.0);
        let dig_y = area.y + pad + m.p(48.0);
        draw_tab_centered(s, mid, dig_y, Face::Regular, big, &sw_text(total), t.text, clip);
        let br = m.f(34.0);
        let by = dig_y + m.p(56.0);
        let lx = mid - m.p(70.0);
        let rxb = mid + m.p(70.0);
        let left_label = if self.sw.running || total == 0 { "Lap" } else { "Reset" };
        let left_enabled = self.sw.running || total > 0;
        let lrect = Rect::new(lx - br as i32, by - br as i32, 2 * br as i32, 2 * br as i32);
        let rrect = Rect::new(rxb - br as i32, by - br as i32, 2 * br as i32, 2 * br as i32);
        round_button(s, m, lx, by, br, left_label, None, left_enabled, self.hov(lrect));
        let (rl, rc) = if self.sw.running { ("Stop", RED) } else { ("Start", GREEN) };
        round_button(s, m, rxb, by, br, rl, Some(rc), true, self.hov(rrect));
        if left_enabled {
            self.hits.push((lrect, Hit::SwLeft));
        }
        self.hits.push((rrect, Hit::SwRight));
        let list_top = by + br as i32 + m.p(20.0);
        let row_h = m.p(32.0);
        let list = Rect::new(rx, list_top, rw, area.bottom() - list_top - m.p(12.0));
        let mut rows: Vec<(usize, u64, bool)> = Vec::new();
        if total > 0 {
            rows.push((self.sw.laps.len() + 1, self.sw.current_lap(now), true));
        }
        for (i, &l) in self.sw.laps.iter().enumerate().rev() {
            rows.push((i + 1, l, false));
        }
        let (best, worst) = if self.sw.laps.len() >= 2 {
            (self.sw.laps.iter().copied().min(), self.sw.laps.iter().copied().max())
        } else {
            (None, None)
        };
        self.lap_max = (rows.len() as i32 * row_h - list.h).max(0);
        self.lap_scroll = self.lap_scroll.clamp(0, self.lap_max);
        s.fill(Rect::new(list.x, list.y, list.w, 1), t.line);
        for (k, (n, d, current)) in rows.iter().enumerate() {
            let y = list.y + k as i32 * row_h - self.lap_scroll;
            if y + row_h <= list.y || y >= list.bottom() {
                continue;
            }
            let rr = Rect::new(list.x, y, list.w, row_h);
            let lclip = rr.intersect(&list);
            let color = if *current {
                t.text
            } else if Some(*d) == best {
                GREEN
            } else if Some(*d) == worst {
                RED
            } else {
                t.text
            };
            let base = text_base(Face::Regular, m.font, rr.y, rr.h);
            font::draw(s, (rr.x + m.p(6.0)) as f32, base, Face::Regular, m.font, &format!("Lap {n}"), color, lclip);
            let txt = sw_text(*d);
            let tw = measure_tab(Face::Regular, m.font, &txt);
            draw_tab(s, rr.right() - m.p(6.0) - tw, base, Face::Regular, m.font, &txt, color, lclip);
            if rr.bottom() - 1 < list.bottom() {
                s.fill(Rect::new(rr.x, rr.bottom() - 1, rr.w, 1), t.line);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn stopwatch_dial(&self, s: &mut Surface, m: &M, cx: f32, cy: f32, r: f32, total: u64, lap: Option<u64>) {
        let t = theme::get();
        let clip = s.bounds();
        let face = t.card;
        s.circle(cx, cy, r + 1.2, rim_color(false));
        s.circle(cx, cy, r, face);
        for i in 0..240 {
            let a = i as f32 * PI / 120.0;
            let (dx, dy) = (sin(a), -cos(a));
            let (r0, w, c) = if i % 20 == 0 {
                (0.86, m.f(2.0), t.text)
            } else if i % 4 == 0 {
                (0.9, m.f(1.2), t.text)
            } else {
                (0.93, m.f(0.8), t.faint)
            };
            s.line(cx + dx * r * r0, cy + dy * r * r0, cx + dx * r * 0.97, cy + dy * r * 0.97, w, c);
        }
        let size = r * 0.105;
        for k in 1..=12 {
            let a = k as f32 * PI / 6.0;
            let txt = (k * 5).to_string();
            let (x, y) = (cx + sin(a) * r * 0.74, cy - cos(a) * r * 0.74);
            let w = measure_tab(Face::Regular, size, &txt);
            draw_tab(s, (x - w as f32 / 2.0) as i32, (y + size * 0.36) as i32, Face::Regular, size, &txt, t.text, clip);
        }
        let (scx, scy, sr) = (cx, cy - r * 0.36, r * 0.2);
        s.circle(scx, scy, sr + 1.0, t.line);
        s.circle(scx, scy, sr, face);
        for i in 0..30 {
            let a = i as f32 * PI / 15.0;
            let (dx, dy) = (sin(a), -cos(a));
            let major = i % 5 == 0;
            s.line(scx + dx * sr * if major { 0.72 } else { 0.82 }, scy + dy * sr * if major { 0.72 } else { 0.82 }, scx + dx * sr * 0.95, scy + dy * sr * 0.95, if major { m.f(1.3) } else { m.f(0.8) }, if major { t.text } else { t.faint });
        }
        let small = (sr * 0.3).max(m.f(8.0));
        for k in [10, 20, 30] {
            let a = k as f32 * PI / 15.0;
            let txt = k.to_string();
            let (x, y) = (scx + sin(a) * sr * 0.48, scy - cos(a) * sr * 0.48);
            let w = font::measure(Face::Regular, small, &txt);
            font::draw(s, x - w as f32 / 2.0, (y + small * 0.36) as i32, Face::Regular, small, &txt, t.dim, clip);
        }
        let minutes = (total as f32 / 60_000_000.0) % 30.0;
        hand(s, scx, scy, minutes * PI / 15.0, sr * 0.86, sr * 0.12, m.f(1.8), theme::accent());
        s.circle(scx, scy, m.f(2.5), theme::accent());
        let dsize = r * 0.1;
        draw_tab_centered(s, cx as i32, (cy + r * 0.4 + dsize * 0.36) as i32, Face::Regular, dsize, &sw_text(total), t.dim, clip);
        if let Some(l) = lap {
            let la = (l % 60_000_000) as f32 / 60_000_000.0 * 2.0 * PI;
            hand(s, cx, cy, la, r * 0.9, r * 0.12, m.f(1.6), theme::accent());
        }
        let a = (total % 60_000_000) as f32 / 60_000_000.0 * 2.0 * PI;
        hand(s, cx, cy, a, r * 0.93, r * 0.18, m.f(2.0), ORANGE);
        s.circle(cx, cy, m.f(5.0), ORANGE);
        s.circle(cx, cy, m.f(2.0), face);
    }

    fn draw_timer(&mut self, s: &mut Surface, m: &M, area: Rect) {
        let t = theme::get();
        let clip = s.bounds();
        let now = monotonic_us();
        if self.timer.state == Run::Idle {
            let seg_w = m.p(84.0);
            let size = m.f(40.0);
            let segs: Vec<Seg> = (0..3).map(|i| Seg { text: format!("{:02}", self.timer.parts[i]), focused: self.timer.seg == i, colon: i < 2 }).collect();
            let pw = picker_width(m, &segs, seg_w);
            let top = area.y + m.p(28.0);
            let parts = picker(s, m, area.x + (area.w - pw) / 2, top, &segs, seg_w, size, self.hover);
            for (i, (b, up, down)) in parts.iter().enumerate() {
                draw_centered(s, b.x + b.w / 2, down.bottom() + m.p(12.0), Face::Regular, m.small, ["hours", "min", "sec"][i], t.dim, clip);
                self.hits.push((*up, Hit::TUp(i)));
                self.hits.push((*down, Hit::TDown(i)));
                self.hits.push((*b, Hit::TSeg(i)));
            }
            let enabled = self.timer.custom_secs() > 0;
            let br = m.f(34.0);
            let by = top + m.p(24.0 * 2.0 + 56.0 + 30.0) + br as i32;
            let bx = area.x + area.w / 2;
            let brect = Rect::new(bx - br as i32, by - br as i32, 2 * br as i32, 2 * br as i32);
            round_button(s, m, bx, by, br, "Start", Some(GREEN), enabled, self.hov(brect));
            if enabled {
                self.hits.push((brect, Hit::TStart));
            }
            let pr = m.f(28.0);
            let gap = m.p(14.0);
            let n = PRESETS.len() as i32;
            let avail = area.w - 2 * m.p(24.0);
            let step = ((avail - 2 * pr as i32) / (n - 1)).min(2 * pr as i32 + gap);
            let row_w = step * (n - 1) + 2 * pr as i32;
            let px0 = area.x + (area.w - row_w) / 2 + pr as i32;
            let head_y = by + br as i32 + m.p(30.0);
            let line_x = px0 - pr as i32;
            s.fill(Rect::new(line_x, head_y - m.p(14.0), row_w, 1), t.line);
            font::draw(s, line_x as f32, head_y + m.p(4.0), Face::Bold, m.small, "Presets", t.dim, clip);
            let py = head_y + m.p(16.0) + pr as i32;
            for (i, &secs) in PRESETS.iter().enumerate() {
                let pcx = px0 + i as i32 * step;
                let rr = Rect::new(pcx - pr as i32, py - pr as i32, 2 * pr as i32, 2 * pr as i32);
                let hot = self.hov(rr);
                s.circle(pcx as f32, py as f32, pr, if hot { mix(t.control, theme::accent(), 60) } else { t.control });
                let (num, unit) = preset_text(secs);
                draw_centered(s, pcx, py + m.p(2.0), Face::Bold, m.f(15.0), &num, t.text, clip);
                draw_centered(s, pcx, py + m.p(15.0), Face::Regular, m.f(10.0), unit, t.dim, clip);
                self.hits.push((rr, Hit::Preset(i)));
            }
            return;
        }
        let left = self.timer.remaining(now);
        let frac = if self.timer.total > 0 { left as f32 / self.timer.total as f32 } else { 0.0 };
        let r = ((area.h - m.p(56.0)) as f32 / 2.0).min(m.f(150.0));
        let cx = (area.x + area.w / 2) as f32;
        let cy = (area.y + area.h / 2) as f32;
        let w = m.f(9.0);
        ring(s, cx, cy, r, w, frac, ORANGE, t.control, t.window);
        let big = m.f(52.0);
        draw_tab_centered(s, cx as i32, digits_base(cy as i32, big), Face::Regular, big, &timer_text(left), t.text, clip);
        draw_centered(s, cx as i32, cy as i32 - m.p(44.0), Face::Regular, m.font, &duration_text(self.timer.total / 1_000_000), t.dim, clip);
        let end = now_ms() + (left / 1000) as i64;
        let el = (end / 1000 + self.tz * 60).rem_euclid(86_400);
        let ends = clock_text((el / 3600) as u32, (el / 60 % 60) as u32, self.h24);
        let paused = self.timer.state == Run::Paused;
        let ecol = if paused { t.faint } else { t.dim };
        let ew = measure_tab(Face::Regular, m.font, &ends);
        let ex = cx as i32 - (ew + m.p(16.0)) / 2 + m.p(16.0);
        let ey = cy as i32 + m.p(56.0);
        bell_glyph(s, (ex - m.p(10.0)) as f32, (ey - m.p(5.0)) as f32, m.f(6.0), ecol);
        draw_tab(s, ex, ey, Face::Regular, m.font, &ends, ecol, clip);
        let br = m.f(34.0);
        let by = (cy + r * 0.62) as i32;
        let lx = ((cx - r) as i32 - m.p(64.0)).max(area.x + m.p(24.0) + br as i32);
        let rx = ((cx + r) as i32 + m.p(64.0)).min(area.right() - m.p(24.0) - br as i32);
        let lrect = Rect::new(lx - br as i32, by - br as i32, 2 * br as i32, 2 * br as i32);
        let rrect = Rect::new(rx - br as i32, by - br as i32, 2 * br as i32, 2 * br as i32);
        round_button(s, m, lx, by, br, "Cancel", None, true, self.hov(lrect));
        let (label, color) = if paused { ("Resume", GREEN) } else { ("Pause", ORANGE) };
        round_button(s, m, rx, by, br, label, Some(color), true, self.hov(rrect));
        self.hits.push((lrect, Hit::TCancel));
        self.hits.push((rrect, Hit::TPause));
    }

    fn sheet_frame(&mut self, s: &mut Surface, m: &M, w: i32, h: i32, flash: Option<u32>) -> Rect {
        let t = theme::get();
        let b = s.bounds();
        let w = w.min(b.w - m.p(24.0));
        let h = h.min(b.h - m.p(24.0));
        let r = Rect::new((b.w - w) / 2, ((b.h - h) / 2 - m.p(10.0)).max(m.p(12.0)), w, h);
        let blur = m.p(14.0);
        let stale = !matches!(&self.shadow, Some((sw, sh, _)) if *sw == w && *sh == h);
        if stale {
            self.shadow = Some((w, h, Mask::shadow(w, h, m.f(12.0), blur, 120)));
        }
        if let Some((_, _, mask)) = &self.shadow {
            s.mask(mask, r.x - blur * 2, r.y - blur * 2 + m.p(6.0), rgb(0, 0, 0), b);
        }
        let bg = t.alert | 0xFF00_0000;
        s.rounded(r, m.f(12.0), match flash {
            Some(c) => mix(bg, c, 46),
            None => bg,
        });
        s.rounded_border(r, m.f(12.0), 1.0, t.menu_border);
        if let Some(c) = flash {
            s.rounded_border(r.grow(m.p(3.0)), m.f(15.0), m.f(3.0), c);
        }
        r
    }

    fn draw_ring(&mut self, s: &mut Surface, m: &M) {
        let t = theme::get();
        let clip = s.bounds();
        let phase = now_ms() / 500 % 2 == 0;
        let b = s.bounds();
        if phase {
            s.rounded_border(b, 0.0, m.f(4.0), with_alpha(ORANGE, 220));
        }
        let Some(ring) = self.rings.first() else { return };
        let (timer, snooze, title, time, sub) = (ring.timer, ring.snooze, ring.title.clone(), ring.time.clone(), ring.sub.clone());
        let r = self.sheet_frame(s, m, m.p(300.0), m.p(272.0), if phase { Some(ORANGE) } else { None });
        let bg = { let bg = t.alert | 0xFF00_0000; if phase { mix(bg, ORANGE, 46) } else { bg } };
        let icx = (r.x + r.w / 2) as f32;
        let icy = (r.y + m.p(52.0)) as f32;
        if timer {
            timer_icon(s, icx, icy + m.f(4.0), m.f(22.0), ORANGE, bg);
        } else {
            alarm_icon(s, icx, icy, m.f(22.0), ORANGE, bg);
        }
        let cx = r.x + r.w / 2;
        draw_centered(s, cx, r.y + m.p(104.0), Face::Bold, m.f(15.0), if timer { "Timer Done" } else { &title }, t.text, clip);
        draw_tab_centered(s, cx, r.y + m.p(150.0), Face::Regular, m.f(38.0), &time, t.text, clip);
        if !sub.is_empty() {
            draw_centered(s, cx, r.y + m.p(176.0), Face::Regular, m.small, &sub, t.dim, clip);
        }
        let bh = m.p(28.0);
        let by = r.bottom() - m.p(20.0) - bh;
        let inner = r.w - m.p(24.0) * 2;
        if snooze {
            let bw = (inner - m.p(10.0)) / 2;
            let left = Rect::new(r.x + m.p(24.0), by, bw, bh);
            let right = Rect::new(left.right() + m.p(10.0), by, bw, bh);
            push_button(s, m, left, if timer { "Repeat" } else { "Snooze" }, Style::Normal, self.hov(left));
            push_button(s, m, right, "Stop", Style::Primary, self.hov(right));
            self.hits.push((left, Hit::Snooze));
            self.hits.push((right, Hit::Stop));
        } else {
            let right = Rect::new(r.x + m.p(24.0), by, inner, bh);
            push_button(s, m, right, "Stop", Style::Primary, self.hov(right));
            self.hits.push((right, Hit::Stop));
        }
        self.hits.push((r, Hit::Sheet));
    }

    fn draw_city_sheet(&mut self, s: &mut Surface, m: &M, c: &mut CitySheet) {
        let t = theme::get();
        let clip = s.bounds();
        let r = self.sheet_frame(s, m, m.p(400.0), m.p(440.0), None);
        let pad = m.p(20.0);
        draw_centered(s, r.x + r.w / 2, r.y + m.p(30.0), Face::Bold, m.f(15.0), "Add a City", t.text, clip);
        let field = Rect::new(r.x + pad, r.y + m.p(46.0), r.w - 2 * pad, m.p(28.0));
        let caret = now_ms() / 530 % 2 == 0;
        text_field(s, m, field, &c.query, "Search cities", true, caret, m.p(28.0));
        magnifier(s, m, (field.x + m.p(14.0)) as f32, (field.y + field.h / 2) as f32, t.dim, t.field);
        self.hits.push((field, Hit::Search));
        let list = Rect::new(r.x + pad, field.bottom() + m.p(12.0), r.w - 2 * pad, r.bottom() - m.p(64.0) - field.bottom() - m.p(12.0));
        s.rounded(list, m.f(8.0), t.content);
        s.rounded_border(list, m.f(8.0), 1.0, t.card_border);
        let found = self.matches(&c.query);
        let row_h = m.p(36.0);
        if c.sel >= found.len() {
            c.sel = found.len().saturating_sub(1);
        }
        self.list_max = (found.len() as i32 * row_h - list.h + m.p(8.0)).max(0);
        let sel_top = c.sel as i32 * row_h;
        if sel_top < c.scroll {
            c.scroll = sel_top;
        } else if sel_top + row_h > c.scroll + list.h - m.p(8.0) {
            c.scroll = sel_top + row_h - list.h + m.p(8.0);
        }
        c.scroll = c.scroll.clamp(0, self.list_max);
        let inner = list.grow(-m.p(4.0));
        if found.is_empty() {
            draw_centered(s, list.x + list.w / 2, list.y + list.h / 2, Face::Regular, m.font, "No matching cities", t.faint, clip);
        }
        let utc = now_ms() / 1000;
        for (k, &ci) in found.iter().enumerate() {
            let y = inner.y + k as i32 * row_h - c.scroll;
            if y + row_h <= inner.y || y >= inner.bottom() {
                continue;
            }
            let rr = Rect::new(inner.x, y, inner.w, row_h);
            let lclip = rr.intersect(&inner);
            let sel = k == c.sel;
            if sel {
                s.rounded_in(rr, m.f(6.0), theme::accent(), inner);
            } else if self.hov(rr) {
                s.rounded_in(rr, m.f(6.0), t.hover, inner);
            }
            let city = &CITIES[ci];
            let (ink, dim) = if sel { (rgb(255, 255, 255), rgba(255, 255, 255, 200)) } else { (t.text, t.dim) };
            let mid = rr.y + rr.h / 2;
            font::draw(s, (rr.x + m.p(10.0)) as f32, mid - m.p(1.0), Face::Regular, m.font, city.name, ink, lclip);
            font::draw(s, (rr.x + m.p(10.0)) as f32, mid + m.p(12.0), Face::Regular, m.f(10.0), city.country, dim, lclip);
            let off = city_offset(city, utc);
            let local = (utc + off as i64 * 60).rem_euclid(86_400);
            let right = format!("{}  {}", clock_text((local / 3600) as u32, (local / 60 % 60) as u32, self.h24), utc_text(off));
            let rw = font::measure(Face::Regular, m.small, &right);
            font::draw(s, (rr.right() - m.p(10.0) - rw) as f32, text_base(Face::Regular, m.small, rr.y, rr.h), Face::Regular, m.small, &right, dim, lclip);
            self.hits.push((lclip, Hit::Row(k)));
        }
        let bh = m.p(28.0);
        let by = r.bottom() - m.p(18.0) - bh;
        let ok_w = button_w(m, "Add");
        let ok = Rect::new(r.right() - pad - ok_w, by, ok_w, bh);
        let cw = button_w(m, "Cancel");
        let cancel = Rect::new(ok.x - m.p(10.0) - cw, by, cw, bh);
        push_button(s, m, cancel, "Cancel", Style::Normal, self.hov(cancel));
        push_button(s, m, ok, "Add", Style::Primary, self.hov(ok));
        self.hits.push((cancel, Hit::Cancel));
        if !found.is_empty() {
            self.hits.push((ok, Hit::Ok));
        }
        self.hits.push((r, Hit::Sheet));
    }

    fn draw_alarm_sheet(&mut self, s: &mut Surface, m: &M, a: &AlarmSheet) {
        let t = theme::get();
        let clip = s.bounds();
        let r = self.sheet_frame(s, m, m.p(420.0), m.p(380.0), None);
        let pad = m.p(24.0);
        draw_centered(s, r.x + r.w / 2, r.y + m.p(30.0), Face::Bold, m.f(15.0), if a.edit.is_some() { "Edit Alarm" } else { "Add Alarm" }, t.text, clip);
        let mut segs = vec![
            Seg { text: if self.h24 { format!("{:02}", a.hour) } else { format!("{:02}", h12(a.hour)) }, focused: a.focus == Field::Seg(0), colon: true },
            Seg { text: format!("{:02}", a.minute), focused: a.focus == Field::Seg(1), colon: false },
        ];
        if !self.h24 {
            segs.push(Seg { text: String::from(ampm(a.hour)), focused: a.focus == Field::Seg(2), colon: false });
        }
        let seg_w = m.p(80.0);
        let pw = picker_width(m, &segs, seg_w);
        let top = r.y + m.p(46.0);
        let parts = picker(s, m, r.x + (r.w - pw) / 2, top, &segs, seg_w, m.f(38.0), self.hover);
        for (i, (b, up, down)) in parts.iter().enumerate() {
            self.hits.push((*up, Hit::AUp(i)));
            self.hits.push((*down, Hit::ADown(i)));
            self.hits.push((*b, Hit::ASeg(i)));
        }
        let lx = r.x + pad;
        let fx = lx + m.p(70.0);
        let label_y = top + m.p(24.0 * 2.0 + 56.0 + 18.0);
        let field = Rect::new(fx, label_y, r.right() - pad - fx, m.p(28.0));
        font::draw(s, lx as f32, text_base(Face::Regular, m.font, field.y, field.h), Face::Regular, m.font, "Label", t.text, clip);
        let caret = now_ms() / 530 % 2 == 0;
        text_field(s, m, field, &a.label, "Alarm", a.focus == Field::Label, caret, m.p(8.0));
        self.hits.push((field, Hit::Label));
        let rep_y = field.bottom() + m.p(16.0);
        let chip = m.f(15.0);
        let row_h = (2.0 * chip) as i32;
        font::draw(s, lx as f32, text_base(Face::Regular, m.font, rep_y, row_h), Face::Regular, m.font, "Repeat", t.text, clip);
        let step = ((field.w - row_h) / 6).min(m.p(40.0));
        for (i, letter) in DAY_LETTERS.iter().enumerate() {
            let ccx = fx + chip as i32 + i as i32 * step;
            let ccy = rep_y + row_h / 2;
            let on = a.days & (1 << i) != 0;
            let rr = Rect::new(ccx - chip as i32, rep_y, row_h, row_h);
            let hot = self.hov(rr);
            let bg = if on { theme::accent() } else if hot { mix(t.control, theme::accent(), 50) } else { t.control };
            s.circle(ccx as f32, ccy as f32, chip, bg);
            draw_centered(s, ccx, text_base(Face::Bold, m.small, rep_y, row_h), Face::Bold, m.small, letter, if on { rgb(255, 255, 255) } else { t.text }, clip);
            self.hits.push((rr, Hit::Day(i)));
        }
        let rt = repeat_text(a.days);
        let rt = if rt.is_empty() { String::from("Never — rings once") } else { format!("Repeats {rt}") };
        font::draw(s, fx as f32, rep_y + row_h + m.p(17.0), Face::Regular, m.small, &rt, t.dim, clip);
        let sn_y = rep_y + row_h + m.p(30.0);
        let sn_h = m.p(28.0);
        font::draw(s, lx as f32, text_base(Face::Regular, m.font, sn_y, sn_h), Face::Regular, m.font, "Snooze", t.text, clip);
        let tg = Rect::new(fx, sn_y + (sn_h - m.p(20.0)) / 2, m.p(34.0), m.p(20.0));
        ui::toggle(s, m, tg, a.snooze, true);
        let note = if a.snooze { "Snooze adds 9 minutes" } else { "No snooze button" };
        font::draw(s, (tg.right() + m.p(10.0)) as f32, text_base(Face::Regular, m.small, sn_y, sn_h), Face::Regular, m.small, note, t.dim, clip);
        self.hits.push((Rect::new(lx, sn_y, tg.right() - lx + m.p(4.0), sn_h), Hit::SnoozeToggle));
        let bh = m.p(28.0);
        let by = r.bottom() - m.p(20.0) - bh;
        let ok_w = button_w(m, "Save");
        let ok = Rect::new(r.right() - pad - ok_w, by, ok_w, bh);
        let cw = button_w(m, "Cancel");
        let cancel = Rect::new(ok.x - m.p(10.0) - cw, by, cw, bh);
        push_button(s, m, cancel, "Cancel", Style::Normal, self.hov(cancel));
        push_button(s, m, ok, "Save", Style::Primary, self.hov(ok));
        self.hits.push((cancel, Hit::Cancel));
        self.hits.push((ok, Hit::Ok));
        if a.edit.is_some() {
            let dw = button_w(m, "Delete");
            let del = Rect::new(r.x + pad, by, dw, bh);
            push_button(s, m, del, "Delete", Style::Danger, self.hov(del));
            self.hits.push((del, Hit::Delete));
        }
        self.hits.push((r, Hit::Sheet));
    }
}

fn menus(app: &App) -> Vec<Menu> {
    let free = app.sheet.is_none() && app.rings.is_empty();
    let sw_label = if app.tab == 3 {
        match app.timer.state {
            Run::Running => "Pause Timer",
            Run::Paused => "Resume Timer",
            Run::Idle => "Start Timer",
        }
    } else if app.sw.running {
        "Stop Stopwatch"
    } else {
        "Start Stopwatch"
    };
    vec![
        Menu::new("Clock", vec![MenuItem::new("Date & Time Settings…", MENU_SETTINGS)]),
        Menu::new("File", vec![MenuItem::key("New Alarm…", 'n').enabled(free), MenuItem::key("Add City…", 'N').enabled(free)]),
        Menu::new("Edit", vec![MenuItem::new("Remove City", MENU_DELETE).enabled(free && app.tab == 0 && app.sel_city.is_some())]),
        Menu::new(
            "View",
            vec![
                MenuItem::key("World Clock", '1').checked(app.tab == 0),
                MenuItem::key("Alarms", '2').checked(app.tab == 1),
                MenuItem::key("Stopwatch", '3').checked(app.tab == 2),
                MenuItem::key("Timers", '4').checked(app.tab == 3),
                MenuItem::separator(),
                MenuItem::new("24-Hour Time", MENU_H24).checked(app.h24),
            ],
        ),
        Menu::new(
            "Controls",
            vec![
                MenuItem::new(sw_label, MENU_START).enabled(free),
                MenuItem::new("Lap", MENU_LAP).enabled(free && app.sw.running),
                MenuItem::new("Reset Stopwatch", MENU_RESET).enabled(free && !app.sw.running && app.sw.base > 0),
            ],
        ),
    ]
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

fn main() {
    if !load_fonts() {
        eprintln!("clock: cannot load the system fonts");
        std::process::exit(1);
    }
    let mut win = match Window::open("Clock", 720, 548) {
        Ok(w) => w,
        Err(e) => {
            eprintln!("clock: cannot open a window ({e})");
            std::process::exit(1);
        }
    };
    let mut app = App::new();
    win.set_menus(&menus(&app));
    println!("clock: opened in window {} with {} cities and {} alarms", win.id, app.cities.len(), app.alarms.len());
    let mut title = String::from("Clock");
    draw(&mut win, &mut app);
    let mut dirty = false;
    while win.open {
        let ev = win.next(app.wake_ms());
        let redraw = match ev {
            None => false,
            Some(Event::Close) => break,
            Some(Event::Resize { .. } | Event::Focus(_)) => {
                app.read_desktop();
                true
            }
            Some(Event::Shown(on)) => {
                app.shown = on;
                app.read_desktop();
                true
            }
            Some(Event::Down { x, y, clicks, .. }) => app.click(x, y, clicks),
            Some(Event::Move { x, y, .. }) => app.hover_at(x, y),
            Some(Event::Wheel { dy, .. }) => app.wheel(dy),
            Some(Event::Menu(id)) if id >= MENU_SETTINGS => app.menu(id),
            Some(e @ Event::Menu(_)) => match e.shortcut() {
                Event::Key { key: Key::Char('w' | 'q'), mods } if mods & CMD != 0 => break,
                Event::Key { key, mods } if mods & CMD != 0 => app.command(key),
                _ => false,
            },
            Some(Event::Key { key: Key::Char('w' | 'q'), mods }) if mods & CMD != 0 => break,
            Some(Event::Key { key, mods }) if mods & CMD != 0 => app.command(key),
            Some(Event::Key { key, .. }) => app.key(key),
            Some(_) => false,
        };
        dirty |= redraw | app.tick();
        if dirty && app.shown && !win.more() {
            draw(&mut win, &mut app);
            win.set_menus(&menus(&app));
            dirty = false;
        }
        let want = app.title();
        if want != title {
            win.set_title(&want);
            title = want;
        }
    }
    win.close();
}
