use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use crate::gfx::rgb;
use crate::sync::SpinLock;
use crate::{clock, println, timer, vfs};

const FILE: &str = "settings.txt";
const SAVE_DELAY_US: u64 = 1_500_000;

#[derive(Clone, PartialEq, Debug)]
pub enum Wallpaper {
    Theme(usize),
    Color(usize),
    Image(String),
}

#[derive(Clone, PartialEq, Debug)]
pub struct Prefs {
    pub wallpaper: Wallpaper,
    pub accent: usize,
    pub appearance: u8,
    pub dock_size: f32,
    pub magnify: bool,
    pub magnify_size: f32,
    pub indicators: bool,
    pub show_drives: bool,
    pub tracking: f32,
    pub natural: bool,
    pub double_click: f32,
    pub repeat_rate: f32,
    pub repeat_delay: f32,
    pub clock_24h: bool,
    pub show_date: bool,
    pub tz_minutes: i32,
    pub british: bool,
    pub term_scheme: usize,
    pub term_opacity: f32,
    pub term_font: usize,
    pub term_size: f32,
    pub open_with: Vec<(String, String)>,
}

pub const TERM_OPACITY_MIN: f32 = 0.3;
pub const TERM_SIZE_MIN: f32 = 9.0;
pub const TERM_SIZE_MAX: f32 = 24.0;

pub const ACCENTS: [(&str, u32); 8] = [
    ("Blue", rgb(10, 106, 228)),
    ("Purple", rgb(140, 72, 196)),
    ("Pink", rgb(222, 56, 140)),
    ("Red", rgb(214, 48, 52)),
    ("Orange", rgb(236, 120, 20)),
    ("Yellow", rgb(226, 168, 0)),
    ("Green", rgb(52, 158, 70)),
    ("Graphite", rgb(124, 124, 130)),
];

const DEFAULT: Prefs = Prefs {
    wallpaper: Wallpaper::Theme(0),
    accent: 0,
    appearance: 0,
    dock_size: 0.5,
    magnify: false,
    magnify_size: 0.5,
    indicators: true,
    show_drives: true,
    tracking: 0.5,
    natural: false,
    double_click: 0.6,
    repeat_rate: 0.83,
    repeat_delay: 0.5,
    clock_24h: true,
    show_date: true,
    tz_minutes: 0,
    british: false,
    term_scheme: 0,
    term_opacity: 1.0,
    term_font: 0,
    term_size: 12.0,
    open_with: Vec::new(),
};

static PREFS: SpinLock<Prefs> = SpinLock::new(DEFAULT);
static GEN: AtomicU64 = AtomicU64::new(0);
static ACCENT: AtomicU32 = AtomicU32::new(ACCENTS[0].1);
static SAVE: SpinLock<Saving> = SpinLock::new(Saving { saved: 0, seen: 0, due: 0, failed: false });

struct Saving {
    saved: u64,
    seen: u64,
    due: u64,
    failed: bool,
}

pub fn get() -> Prefs {
    PREFS.lock().clone()
}

pub fn defaults() -> Prefs {
    DEFAULT
}

pub fn update(f: impl FnOnce(&mut Prefs)) {
    let mut p = PREFS.lock();
    let before = p.clone();
    f(&mut p);
    clamp(&mut p);
    if *p != before {
        ACCENT.store(ACCENTS[p.accent].1, Ordering::Relaxed);
        GEN.fetch_add(1, Ordering::AcqRel);
    }
}

fn clamp(p: &mut Prefs) {
    p.accent = p.accent.min(ACCENTS.len() - 1);
    p.appearance = p.appearance.min(2);
    let q = &mut *p;
    for v in [&mut q.dock_size, &mut q.magnify_size, &mut q.tracking, &mut q.double_click, &mut q.repeat_rate, &mut q.repeat_delay] {
        *v = v.clamp(0.0, 1.0);
    }
    p.tz_minutes = p.tz_minutes.clamp(-12 * 60, 14 * 60);
    p.term_scheme = p.term_scheme.min(super::term::SCHEMES.len() - 1);
    p.term_font = p.term_font.min(super::term::FONTS.len() - 1);
    p.term_opacity = p.term_opacity.clamp(TERM_OPACITY_MIN, 1.0);
    p.term_size = whole(p.term_size.clamp(TERM_SIZE_MIN, TERM_SIZE_MAX));
    match &mut p.wallpaper {
        Wallpaper::Theme(i) => *i = (*i).min(super::art::THEMES.len() - 1),
        Wallpaper::Color(i) => *i = (*i).min(super::art::COLORS.len() - 1),
        Wallpaper::Image(_) => {}
    }
}

fn whole(v: f32) -> f32 {
    (v + 0.5) as i32 as f32
}

fn on(b: bool) -> &'static str {
    if b { "on" } else { "off" }
}

pub fn to_text(p: &Prefs, now: u64) -> String {
    let wallpaper = match &p.wallpaper {
        Wallpaper::Theme(i) => format!("theme {i}"),
        Wallpaper::Color(i) => format!("color {i}"),
        Wallpaper::Image(path) if !path.contains(['\n', '\r']) => format!("picture {path}"),
        Wallpaper::Image(_) => String::from("theme 0"),
    };
    let appearance = ["light", "dark", "auto"][p.appearance.min(2) as usize];
    format!(
        "# Bramble settings. Bramble rewrites this file when you change a setting.\n\
         wallpaper = {wallpaper}\n\
         accent = {}\n\
         appearance = {appearance}\n\
         dock size = {:.3}\n\
         magnify = {}\n\
         magnify size = {:.3}\n\
         indicators = {}\n\
         show drives = {}\n\
         tracking = {:.3}\n\
         natural scrolling = {}\n\
         double click = {:.3}\n\
         key repeat rate = {:.3}\n\
         key repeat delay = {:.3}\n\
         keyboard layout = {}\n\
         24-hour clock = {}\n\
         show date = {}\n\
         time zone minutes = {}\n\
         terminal scheme = {}\n\
         terminal opacity = {:.2}\n\
         terminal font = {}\n\
         terminal font size = {}\n\
         {}\
         last time = {now}\n\
         end\n",
        ACCENTS[p.accent.min(ACCENTS.len() - 1)].0.to_ascii_lowercase(),
        p.dock_size,
        on(p.magnify),
        p.magnify_size,
        on(p.indicators),
        on(p.show_drives),
        p.tracking,
        on(p.natural),
        p.double_click,
        p.repeat_rate,
        p.repeat_delay,
        if p.british { "british" } else { "us" },
        on(p.clock_24h),
        on(p.show_date),
        p.tz_minutes,
        super::term::SCHEMES[p.term_scheme.min(super::term::SCHEMES.len() - 1)].name.to_ascii_lowercase(),
        p.term_opacity,
        super::term::FONTS[p.term_font.min(super::term::FONTS.len() - 1)].0.to_ascii_lowercase(),
        p.term_size as i32,
        p.open_with.iter().filter(|(e, a)| !e.is_empty() && a.starts_with('/') && !a.contains(['\n', '\r'])).map(|(e, a)| format!("open with {e} = {a}\n")).collect::<String>(),
    )
}

fn complete(data: &[u8]) -> bool {
    core::str::from_utf8(data).is_ok_and(|t| t.lines().any(|l| l.trim() == "end"))
}

pub fn from_text(text: &str) -> (Prefs, Option<u64>) {
    let mut kv = BTreeMap::new();
    for line in text.lines() {
        let line = line.trim();
        if line == "end" {
            break;
        }
        if line.starts_with('#') {
            continue;
        }
        if let Some((k, v)) = line.split_once('=') {
            kv.insert(k.trim().to_ascii_lowercase(), v.trim());
        }
    }
    let mut p = DEFAULT;
    let get = |k: &str| kv.get(k).copied();
    let num = |k: &str| get(k).and_then(|v| v.parse::<f32>().ok()).filter(|v| v.is_finite());
    let flag = |k: &str| get(k).and_then(|v| match v { "on" | "yes" | "true" => Some(true), "off" | "no" | "false" => Some(false), _ => None });
    if let Some(v) = get("wallpaper") {
        let (kind, rest) = v.split_once(' ').unwrap_or((v, ""));
        let index = rest.trim().parse::<usize>().ok();
        match (kind, index) {
            ("theme", Some(i)) => p.wallpaper = Wallpaper::Theme(i),
            ("color", Some(i)) => p.wallpaper = Wallpaper::Color(i),
            ("picture", _) if rest.starts_with('/') => p.wallpaper = Wallpaper::Image(String::from(rest)),
            _ => {}
        }
    }
    if let Some(i) = get("accent").and_then(|v| ACCENTS.iter().position(|a| a.0.eq_ignore_ascii_case(v))) {
        p.accent = i;
    }
    if let Some(i) = get("appearance").and_then(|v| ["light", "dark", "auto"].iter().position(|a| a.eq_ignore_ascii_case(v))) {
        p.appearance = i as u8;
    }
    for (k, slot) in [
        ("dock size", &mut p.dock_size),
        ("magnify size", &mut p.magnify_size),
        ("tracking", &mut p.tracking),
        ("double click", &mut p.double_click),
        ("key repeat rate", &mut p.repeat_rate),
        ("key repeat delay", &mut p.repeat_delay),
    ] {
        if let Some(v) = num(k) {
            *slot = v;
        }
    }
    for (k, slot) in [
        ("magnify", &mut p.magnify),
        ("indicators", &mut p.indicators),
        ("show drives", &mut p.show_drives),
        ("natural scrolling", &mut p.natural),
        ("24-hour clock", &mut p.clock_24h),
        ("show date", &mut p.show_date),
    ] {
        if let Some(v) = flag(k) {
            *slot = v;
        }
    }
    if let Some(v) = get("keyboard layout") {
        p.british = v.eq_ignore_ascii_case("british");
    }
    if let Some(v) = get("time zone minutes").and_then(|v| v.parse().ok()) {
        p.tz_minutes = v;
    }
    if let Some(i) = get("terminal scheme").and_then(|v| super::term::SCHEMES.iter().position(|s| s.name.eq_ignore_ascii_case(v))) {
        p.term_scheme = i;
    }
    if let Some(i) = get("terminal font").and_then(|v| super::term::FONTS.iter().position(|f| f.0.eq_ignore_ascii_case(v))) {
        p.term_font = i;
    }
    if let Some(v) = num("terminal opacity") {
        p.term_opacity = v;
    }
    if let Some(v) = num("terminal font size") {
        p.term_size = v;
    }
    for (k, v) in &kv {
        if let Some(e) = k.strip_prefix("open with ")
            && !e.is_empty()
            && e.len() <= 10
            && v.starts_with('/')
            && p.open_with.len() < 64
        {
            p.open_with.push((String::from(e), String::from(*v)));
        }
    }
    clamp(&mut p);
    (p, get("last time").and_then(|v| v.parse().ok()))
}

pub fn load() {
    let Some(data) = vfs::with(|v| v.load_saved(FILE, complete)).flatten() else {
        let mut s = SAVE.lock();
        s.saved = generation();
        s.seen = s.saved;
        return;
    };
    let (p, last) = from_text(core::str::from_utf8(&data).unwrap_or(""));
    if let Some(t) = last
        && t > clock::now()
    {
        clock::set(t);
    }
    update(|q| *q = p);
    let mut s = SAVE.lock();
    s.saved = generation();
    s.seen = s.saved;
    println!("settings: loaded from the SD card");
}

pub fn autosave(now: u64) {
    let g = generation();
    {
        let mut s = SAVE.lock();
        if g == s.saved {
            return;
        }
        if g != s.seen {
            s.seen = g;
            s.due = now.saturating_add(timer::us_to_ticks(SAVE_DELAY_US));
            return;
        }
        if now < s.due {
            return;
        }
    }
    save_now();
}

pub fn save_at_exit() {
    save(true);
}

fn save_now() {
    save(false);
}

fn save(always: bool) {
    let g = generation();
    if SAVE.lock().saved == g && !always {
        return;
    }
    if !vfs::with(|v| v.can_save()).unwrap_or(false) {
        SAVE.lock().saved = g;
        return;
    }
    let text = to_text(&get(), clock::now());
    let result = vfs::with(|v| v.save(FILE, text.as_bytes())).unwrap_or(Err(vfs::Error::Busy));
    let mut s = SAVE.lock();
    s.saved = g;
    match result {
        Ok(()) => {
            if s.failed {
                println!("settings: saved again");
            }
            s.failed = false;
        }
        Err(e) => {
            if !s.failed {
                println!("settings: could not save to the SD card: {}", e.text());
            }
            s.failed = true;
        }
    }
}

pub fn generation() -> u64 {
    GEN.load(Ordering::Acquire)
}

pub fn accent() -> u32 {
    ACCENT.load(Ordering::Relaxed)
}

pub fn double_click_us(p: &Prefs) -> u64 {
    750_000 - (p.double_click as f64 * 500_000.0) as u64
}

pub fn tracking_gain(p: &Prefs) -> f32 {
    0.5 + p.tracking
}

pub fn repeat(p: &Prefs) -> (u64, u64) {
    let delay = 900_000.0 - p.repeat_delay as f64 * 750_000.0;
    let rate = 120_000.0 - p.repeat_rate as f64 * 105_000.0;
    (delay as u64, rate as u64)
}

pub fn local(now: u64) -> u64 {
    let tz = PREFS.lock().tz_minutes as i64 * 60;
    (now as i64 + tz).max(0) as u64
}

pub fn zone(minutes: i32) -> alloc::string::String {
    let sign = if minutes < 0 { '−' } else { '+' };
    let a = minutes.unsigned_abs();
    alloc::format!("UTC{sign}{:02}:{:02}", a / 60, a % 60)
}

pub fn wants_dark(p: &Prefs, now: u64) -> bool {
    match p.appearance {
        1 => true,
        2 => {
            let h = local(now) / 3600 % 24;
            !(7..19).contains(&h)
        }
        _ => false,
    }
}
