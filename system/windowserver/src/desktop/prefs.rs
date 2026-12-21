use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicI64, AtomicU64, Ordering};

use crate::gfx::rgb;
use crate::sync::SpinLock;



pub use bramble_draw::art::Wallpaper;
pub use bramble_draw::keymap::Layout;
pub use bramble_draw::theme::Style;

#[derive(Clone, PartialEq, Debug)]
pub struct Prefs {
    pub wallpaper: Wallpaper,
    pub accent: usize,
    pub appearance: u8,
    /// Which material the desktop draws. The kernel owns the file; this is the
    /// window server's copy of it, and both write the same lines.
    pub style: Style,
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
    pub layout: Layout,
    pub open_with: Vec<(String, String)>,
    pub dock_order: Vec<String>,
    pub dock_keep: Vec<String>,
    pub dock_hidden: Vec<String>,
    pub dock_items: Vec<String>,
    pub launchpad: String,
    pub volume: f32,
    pub muted: bool,
    pub output: String,
    pub startup_sound: bool,
    pub alert: usize,
    pub scale: u16,
}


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
    style: Style::Classic,
    dock_size: 0.5,
    magnify: true,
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
    layout: Layout::Us,
    open_with: Vec::new(),
    dock_order: Vec::new(),
    dock_keep: Vec::new(),
    dock_hidden: Vec::new(),
    dock_items: Vec::new(),
    launchpad: String::new(),
    volume: 0.75,
    muted: false,
    output: String::new(),
    startup_sound: true,
    alert: 0,
    scale: 0,
};

static CACHE: SpinLock<Option<(u64, Prefs)>> = SpinLock::new(None);
static OFFSET: AtomicI64 = AtomicI64::new(0);

static ABBR: SpinLock<String> = SpinLock::new(String::new());
static FETCHED: AtomicU64 = AtomicU64::new(0);

fn fetch(g: u64) -> Prefs {
    let text = crate::sys::text(crate::sys::WS_HELLO, crate::sys::H_PREFS, [1, 0, 0]).unwrap_or_default();
    let (p, _) = from_text(&text);
    if let Some(o) = text.lines().find_map(|l| l.strip_prefix("local offset = ")).and_then(|v| v.trim().parse().ok()) {
        OFFSET.store(o, Ordering::Relaxed);
    }
    if let Some(a) = text.lines().find_map(|l| l.strip_prefix("local abbr = ")) {
        *ABBR.lock() = String::from(a.trim());
    }
    FETCHED.store(crate::timer::now(), Ordering::Relaxed);
    bramble_draw::theme::set_accent(ACCENTS[p.accent].1);
    bramble_draw::theme::set_style(p.style);
    *CACHE.lock() = Some((g, p.clone()));
    p
}

pub fn get() -> Prefs {
    let g = generation();
    if let Some((seen, p)) = &*CACHE.lock()
        && *seen == g
    {
        return p.clone();
    }
    fetch(g)
}

pub fn tz_abbr() -> String {
    ABBR.lock().clone()
}

pub fn defaults() -> Prefs {
    DEFAULT
}

pub fn update(f: impl FnOnce(&mut Prefs)) {
    let mut p = get();
    let before = p.clone();
    f(&mut p);
    clamp(&mut p);
    if p != before {
        crate::sys::send_text(crate::sys::WS_HELLO, crate::sys::H_SET_PREFS, &to_text(&p, crate::clock::now()));
    }
}

fn clamp(p: &mut Prefs) {
    p.accent = p.accent.min(ACCENTS.len() - 1);
    p.appearance = p.appearance.min(2);
    let q = &mut *p;
    for v in [&mut q.dock_size, &mut q.magnify_size, &mut q.tracking, &mut q.double_click, &mut q.repeat_rate, &mut q.repeat_delay, &mut q.volume] {
        *v = v.clamp(0.0, 1.0);
    }
    p.alert = p.alert.min(crate::sound::synth::ALERTS.len() - 1);
    if p.scale != 0 && !bramble_draw::metrics::offered(p.scale) {
        p.scale = 0;
    }
    if p.output.len() > 64 || p.output.contains(['\n', '\r']) {
        p.output.clear();
    }
    match &mut p.wallpaper {
        Wallpaper::Theme(i) => *i = (*i).min(super::art::THEMES.len() - 1),
        Wallpaper::Color(i) => *i = (*i).min(super::art::COLORS.len() - 1),
        Wallpaper::Image(_) => {}
    }
}

fn on(b: bool) -> &'static str {
    if b { "on" } else { "off" }
}

fn dock_line(key: &str, names: &[String]) -> String {
    let names: Vec<&str> = names.iter().map(|n| n.as_str()).filter(|n| !n.is_empty() && n.len() <= 40 && !n.contains(['\n', '\r', ','])).collect();
    if names.is_empty() {
        return String::new();
    }
    format!("{key} = {}\n", names.join(","))
}

pub fn dock_item_ok(path: &str) -> bool {
    path.starts_with('/') && path.len() <= 255 && !path.contains(['\n', '\r', ','])
}

fn items_line(paths: &[String]) -> String {
    let paths: Vec<&str> = paths.iter().map(|n| n.as_str()).filter(|n| dock_item_ok(n)).take(32).collect();
    if paths.is_empty() {
        return String::new();
    }
    format!("dock items = {}\n", paths.join(","))
}

pub fn to_text(p: &Prefs, now: u64) -> String {
    let wallpaper = match &p.wallpaper {
        Wallpaper::Theme(i) => format!("theme {i}"),
        Wallpaper::Color(i) => format!("color {i}"),
        Wallpaper::Image(path) if !path.contains(['\n', '\r']) => format!("picture {path}"),
        Wallpaper::Image(_) => String::from("theme 0"),
    };
    let appearance = ["light", "dark", "auto"][p.appearance.min(2) as usize];
    let style = p.style.name();
    let dock_order = dock_line("dock order", &p.dock_order);
    let dock_keep = dock_line("dock keep", &p.dock_keep);
    let dock_hidden = dock_line("dock hidden", &p.dock_hidden);
    let dock_items = items_line(&p.dock_items);
    let output = if p.output.is_empty() || p.output.contains(['\n', '\r']) { String::new() } else { format!("sound output = {}\n", p.output) };
    let launchpad = if p.launchpad.is_empty() || p.launchpad.contains(['\n', '\r']) || p.launchpad.len() > 4000 { String::new() } else { format!("launchpad = {}\n", p.launchpad) };
    format!(
        "# Bramble settings. Bramble rewrites this file when you change a setting.\n\
         wallpaper = {wallpaper}\n\
         accent = {}\n\
         appearance = {appearance}\n\
         style = {style}\n\
         dock size = {:.3}\n\
         magnification = {}\n\
         magnification size = {:.3}\n\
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
         volume = {:.3}\n\
         mute = {}\n\
         {output}\
         startup sound = {}\n\
         alert sound = {}\n\
         interface scale = {}\n\
         {}\
         {dock_order}{dock_keep}{dock_hidden}{dock_items}{launchpad}         last time = {now}\n\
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
        p.layout.id(),
        on(p.clock_24h),
        on(p.show_date),
        p.volume,
        on(p.muted),
        on(p.startup_sound),
        crate::sound::synth::ALERTS[p.alert.min(crate::sound::synth::ALERTS.len() - 1)].to_ascii_lowercase(),
        if p.scale == 0 { String::from("default") } else { format!("{}", p.scale) },
        p.open_with.iter().filter(|(e, a)| !e.is_empty() && a.starts_with('/') && !a.contains(['\n', '\r'])).map(|(e, a)| format!("open with {e} = {a}\n")).collect::<String>(),
    )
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
    if let Some(v) = get("style") {
        // As in the kernel: the number and the name both land.
        p.style = match v {
            "1" => Style::Glass,
            "0" => Style::Classic,
            v if v.eq_ignore_ascii_case(Style::Glass.name()) => Style::Glass,
            v if v.eq_ignore_ascii_case(Style::Classic.name()) => Style::Classic,
            _ => p.style,
        };
    }
    for (k, slot) in [
        ("dock size", &mut p.dock_size),
        ("magnification size", &mut p.magnify_size),
        ("tracking", &mut p.tracking),
        ("double click", &mut p.double_click),
        ("key repeat rate", &mut p.repeat_rate),
        ("key repeat delay", &mut p.repeat_delay),
        ("volume", &mut p.volume),
    ] {
        if let Some(v) = num(k) {
            *slot = v;
        }
    }
    for (k, slot) in [
        ("magnification", &mut p.magnify),
        ("indicators", &mut p.indicators),
        ("show drives", &mut p.show_drives),
        ("natural scrolling", &mut p.natural),
        ("24-hour clock", &mut p.clock_24h),
        ("show date", &mut p.show_date),
        ("mute", &mut p.muted),
        ("startup sound", &mut p.startup_sound),
    ] {
        if let Some(v) = flag(k) {
            *slot = v;
        }
    }
    if let Some(l) = get("keyboard layout").and_then(Layout::from_id) {
        p.layout = l;
    }
    let names = |v: &str| -> Vec<String> {
        v.split(',').map(str::trim).filter(|s| !s.is_empty() && !s.contains(['\n', '\r'])).take(64).map(String::from).collect()
    };
    if let Some(v) = get("dock order") {
        p.dock_order = names(v);
    }
    if let Some(v) = get("dock keep") {
        p.dock_keep = names(v);
    }
    if let Some(v) = get("dock hidden") {
        p.dock_hidden = names(v);
    }
    if let Some(v) = get("dock items") {
        p.dock_items = v.split(',').map(str::trim).filter(|s| dock_item_ok(s)).take(32).map(String::from).collect();
    }
    if let Some(v) = get("sound output").filter(|v| v.len() <= 64) {
        p.output = String::from(v);
    }
    if let Some(i) = get("alert sound").and_then(|v| crate::sound::synth::ALERTS.iter().position(|a| a.eq_ignore_ascii_case(v))) {
        p.alert = i;
    }
    if let Some(v) = get("interface scale").and_then(|v| v.parse().ok()) {
        p.scale = v;
    }
    if let Some(v) = get("launchpad").filter(|v| v.len() <= 4000) {
        p.launchpad = String::from(v);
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

pub fn generation() -> u64 {
    crate::sys::call(crate::sys::WS_HELLO, [crate::sys::H_PREFS, 0, 0, 0, 0, 0]).max(0) as u64
}

pub fn accent() -> u32 {
    ACCENTS[get().accent].1
}

pub fn double_click_us(p: &Prefs) -> u64 {
    750_000 - (p.double_click as f64 * 500_000.0) as u64
}

pub fn tracking_gain(p: &Prefs) -> f32 {
    0.5 + p.tracking
}


pub fn local(now: u64) -> u64 {
    if crate::timer::now().saturating_sub(FETCHED.load(Ordering::Relaxed)) > 60_000_000 {
        fetch(generation());
    }
    now.saturating_add_signed(OFFSET.load(Ordering::Relaxed))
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
