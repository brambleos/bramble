use std::cell::RefCell;
use std::collections::BTreeMap;
use std::fs;
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::time::{Duration, Instant};

use bramble_draw::art::{self, Glyph, Wallpaper};
use bramble_draw::date::{self, DAY_NAMES, MONTH_NAMES};
use bramble_draw::keymap::{LAYOUTS, Layout};
use bramble_draw::metrics::{M, auto_scale, looks_like, scales_for};
use bramble_draw::ui::{self, Group, button, button_rect, chevron, draw_centered, human, mem_size, row};
use bramble_draw::{Face, Rect, Surface, font, mix, rgb, rgba, theme, with_alpha};
use bramble_gui::image;
use bramble_gui::sys::{now_seconds, syscall};
use bramble_gui::window::{self, CMD, Event, FULL, Key, Menu, MenuItem, Window};
use bramble_tz::places::{self, Place};
use bramble_tz::{Tz, ZONEINFO};

mod kiosk;
mod remote;
mod screen;
mod update;

const DESK_CTL: u64 = 1039;
const FONT_DIR: &str = "/System/Library/Fonts/";
const FONTS: [&str; 4] = ["UI-Regular.ttf", "UI-Bold.ttf", "Mono-Regular.ttf", "Mono-Bold.ttf"];
const PANES: [&str; 15] =
    ["Wi-Fi", "Network", "About", "Storage", "Date & Time", "Appearance", "Desktop & Dock", "Displays", "Wallpaper", "Keyboard", "Mouse", "Users & Groups", "Sound", "Bluetooth", "General"];
const PANE_KEYS: [&str; 15] = ["wifi", "network", "about", "storage", "time", "appearance", "dock", "displays", "wallpaper", "keyboard", "mouse", "users", "sound", "bluetooth", "general"];

// The Wyse 5070 has no card slot; Bramble lives on its disk there.
pub(crate) const CARD: &str = if cfg!(target_arch = "x86_64") { "disk" } else { "SD card" };
const KEYWORDS: [&str; 15] = [
    "wireless internet join password ssid hotspot",
    "ethernet ip address dhcp dns router ipv6 firewall remote login ssh port screen sharing vnc",
    "version memory board name uptime kernel",
    "disks sd card usb drives eject space",
    "clock time zone 24-hour date ntp",
    "dark mode light mode accent colour color theme",
    "dock size magnification dots disks desktop",
    "resolution interface scale size screen monitor text",
    "background desktop picture photo colour color",
    "layout key repeat british polish shortcuts typing",
    "tracking speed scrolling natural double-click pointer",
    "accounts password login items kiosk mode administrator",
    "volume mute alert output speakers audio headphones startup",
    "pair devices keyboard mouse wireless",
    "software update upgrade version restart",
];
const ORDER: [usize; 15] = [0, 13, 1, 12, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 14];
const BUSY_MS: u64 = 150;
const HEAD: u64 = 64 << 10;
const PANE_WIFI: usize = 0;
const PANE_NETWORK: usize = 1;
const PANE_ABOUT: usize = 2;
const PANE_STORAGE: usize = 3;
const PANE_TIME: usize = 4;
const PANE_APPEARANCE: usize = 5;
const PANE_DISPLAYS: usize = 7;
const PANE_WALLPAPER: usize = 8;
const PANE_KEYBOARD: usize = 9;
const PANE_USERS: usize = 11;
const PANE_SOUND: usize = 12;
const PANE_BLUETOOTH: usize = 13;
const PANE_GENERAL: usize = 14;
const NAME_MAX: usize = 32;
const SECRET_MAX: usize = 128;
const GAPS: [usize; 5] = [12, 2, 5, 9, 14];
const PANE_COLORS: [u32; 15] = [
    rgb(10, 132, 255),
    rgb(52, 120, 246),
    rgb(142, 142, 147),
    rgb(142, 142, 147),
    rgb(142, 142, 147),
    rgb(36, 36, 40),
    rgb(36, 36, 40),
    rgb(40, 120, 250),
    rgb(50, 173, 230),
    rgb(142, 142, 147),
    rgb(142, 142, 147),
    rgb(84, 112, 214),
    rgb(240, 64, 92),
    rgb(10, 132, 255),
    rgb(142, 142, 147),
];
const ACCENTS: [(&str, u32); 8] = [
    ("Blue", rgb(10, 106, 228)),
    ("Purple", rgb(140, 72, 196)),
    ("Pink", rgb(222, 56, 140)),
    ("Red", rgb(214, 48, 52)),
    ("Orange", rgb(236, 120, 20)),
    ("Yellow", rgb(226, 168, 0)),
    ("Green", rgb(52, 158, 70)),
    ("Graphite", rgb(124, 124, 130)),
];
const SIDEBAR: f32 = 206.0;
const RESCAN: Duration = Duration::from_secs(60);
const BT_RESCAN: Duration = Duration::from_secs(12);
const GREEN: u32 = rgb(52, 199, 89);
const AMBER: u32 = rgb(255, 159, 10);
const GREY: u32 = rgb(142, 142, 147);
const RED: u32 = rgb(215, 0, 21);
const QUERY_MAX: usize = 40;
const TRY_MAX: usize = 60;
const LAYOUT_NOTES: [&str; 4] = ["American keyboards", "PC keyboards sold in the UK", "Apple keyboards sold in the UK", "Polish letters with the right Alt key"];
const MAX_PICTURE: u64 = 48 << 20;
const MAX_FOUND: usize = 40;
const MENU_PANE: u32 = 100;
const NO_OUTPUT: &str = "No sound output was found. Plug in USB speakers, a USB headset or a USB sound adapter.";
const NET_LABELS: [&str; 4] = ["IP address", "Subnet mask", "Router", "DNS servers"];

fn ctl(req: &str) -> String {
    let mut cap = 8192usize;
    loop {
        let mut buf = vec![0u8; cap];
        let n = syscall(DESK_CTL, req.as_ptr() as u64, req.len() as u64, buf.as_mut_ptr() as u64, cap as u64);
        if n < 0 {
            return format!("error\tthe system refused the request ({n})");
        }
        if n as usize <= cap {
            buf.truncate(n as usize);
            return String::from_utf8_lossy(&buf).into_owned();
        }
        cap = n as usize;
    }
}

const WAYLAND_PREFS: &str = "Library/Preferences/Wayland.conf";

fn low_apps(home: &str) -> Vec<(String, bool)> {
    let text = std::fs::read_to_string(format!("{}/{WAYLAND_PREFS}", home.trim_end_matches('/'))).unwrap_or_default();
    let mut out: Vec<(String, bool)> = Vec::new();
    for id in text.lines().filter_map(|l| l.strip_prefix("seen=")) {
        if !id.is_empty() && !out.iter().any(|(o, _)| o == id) {
            out.push((id.to_string(), text.lines().any(|l| l.strip_prefix("low=") == Some(id))));
        }
    }
    out.sort_by_key(|(id, _)| app_name(id).to_lowercase());
    out
}

fn toggle_low(home: &str, id: &str) {
    let path = format!("{}/{WAYLAND_PREFS}", home.trim_end_matches('/'));
    let text = std::fs::read_to_string(&path).unwrap_or_default();
    let on = text.lines().any(|l| l.strip_prefix("low=") == Some(id));
    let mut lines: Vec<String> = text.lines().filter(|l| l.strip_prefix("low=") != Some(id)).map(String::from).collect();
    if !on {
        lines.push(format!("low={id}"));
    }
    let tmp = format!("{path}.new");
    let body = lines.join("\n") + "\n";
    if std::fs::write(&tmp, body).is_ok() {
        let _ = std::fs::rename(&tmp, &path);
    }
}

fn app_name(id: &str) -> String {
    let id = id.strip_suffix(".app").unwrap_or(id);
    let last = id.rsplit(['.', '/']).find(|s| !s.is_empty()).unwrap_or(id);
    let mut c = last.chars();
    match c.next() {
        Some(f) => f.to_uppercase().chain(c).collect(),
        None => String::new(),
    }
}

fn value<'a>(text: &'a str, key: &str) -> &'a str {
    text.lines().find_map(|l| l.strip_prefix(key).and_then(|r| r.strip_prefix('\t'))).unwrap_or("")
}

enum Reply {
    Ok(String),
    Retry(String),
    Error(String),
    Pending,
}

fn reply(r: &str) -> Reply {
    let (head, rest) = r.split_once('\t').unwrap_or((r.trim(), ""));
    let rest = rest.lines().next().unwrap_or("").to_string();
    match head {
        "ok" => Reply::Ok(rest),
        "pending" => Reply::Pending,
        "retry" => Reply::Retry(rest),
        _ => Reply::Error(if rest.is_empty() { r.trim().to_string() } else { rest }),
    }
}

fn capital(e: &str) -> String {
    let mut c = e.chars();
    c.next().map(|f| f.to_ascii_uppercase()).into_iter().chain(c).collect()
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

#[derive(Clone, PartialEq)]
struct Prefs {
    stamp: u64,
    wallpaper: Wallpaper,
    accent: usize,
    appearance: u8,
    /// Which material the desktop draws with. 0 is Classic, 1 Liquid Glass.
    style: u8,
    /// The wallpaper's name, so the Style thumbnails can be drawn on the
    /// desktop the person is actually looking at.
    wall: String,
    dock_size: f32,
    magnify: bool,
    magnify_size: f32,
    indicators: bool,
    show_drives: bool,
    tracking: f32,
    natural: bool,
    double_click: f32,
    repeat_rate: f32,
    repeat_delay: f32,
    clock_24h: bool,
    show_date: bool,
    zone: String,
    layout: Layout,
    scale: u16,
}

fn read_prefs() -> Prefs {
    let t = ctl("prefs");
    let f = |k: &str| value(&t, k).parse::<f32>().unwrap_or(0.5);
    let b = |k: &str| value(&t, k) == "1";
    let w = value(&t, "wallpaper");
    let wallpaper = match w.split_once(' ') {
        Some(("color", i)) => Wallpaper::Color(i.parse().unwrap_or(0)),
        Some(("picture", p)) => Wallpaper::Image(p.to_string()),
        Some((_, i)) => Wallpaper::Theme(i.parse().unwrap_or(0)),
        None => Wallpaper::Theme(0),
    };
    theme::set_dark(b("dark"));
    // The style, so this app's own chrome - its headings, its cards, the ring
    // round the chosen tile - is drawn in the material it is showing a picture of.
    theme::set_style(if value(&t, "style").trim() == "liquid glass" || value(&t, "style").trim() == "1" { bramble_draw::theme::Style::Glass } else { bramble_draw::theme::Style::Classic });
    theme::set_accent(u32::from_str_radix(value(&t, "accent_rgb"), 16).unwrap_or(0x000A_6AE4) | 0xFF00_0000);
    Prefs {
        stamp: value(&t, "gen").parse().unwrap_or(0),
        wallpaper,
        accent: value(&t, "accent").parse().unwrap_or(0),
        appearance: value(&t, "appearance").parse().unwrap_or(0),
        style: match value(&t, "style").trim() {
            "1" | "glass" | "liquid glass" => 1,
            _ => 0,
        },
        // The wallpaper's own name, as the desktop writes it, because the Style
        // thumbnails are pictures of this desktop and are drawn on this backdrop.
        wall: w.to_string(),
        dock_size: f("dock_size"),
        magnify: b("magnify"),
        magnify_size: f("magnify_size"),
        indicators: b("indicators"),
        show_drives: b("show_drives"),
        tracking: f("tracking"),
        natural: b("natural"),
        double_click: f("double_click"),
        repeat_rate: f("repeat_rate"),
        repeat_delay: f("repeat_delay"),
        clock_24h: b("clock_24h"),
        show_date: b("show_date"),
        zone: value(&t, "zone").to_string(),
        layout: Layout::from_id(value(&t, "layout")).unwrap_or(Layout::Us),
        scale: value(&t, "scale").parse().unwrap_or(0),
    }
}

fn hhmm(utc: u64, offset: i32, h24: bool) -> String {
    let c = date::civil((utc as i64 + offset as i64).max(0) as u64);
    if h24 { format!("{:02}:{:02}", c.hour, c.minute) } else { format!("{}:{:02} {}", (c.hour + 11) % 12 + 1, c.minute, if c.hour < 12 { "AM" } else { "PM" }) }
}

fn summer_note(city: &str, fixed: bool, tz: &Tz, utc: u64, h24: bool) -> String {
    let mut at = utc as i64;
    let change = loop {
        match tz.next_change(at) {
            Some(t) if t - (utc as i64) < 2 * 366 * 86_400 => {
                if tz.offset(t - 1) != tz.offset(t) {
                    break Some(t);
                }
                at = t;
            }
            _ => break None,
        }
    };
    let Some(at) = change else {
        return if fixed { format!("{city} never changes for summer time.") } else { format!("{city} does not use summer time, so the clock stays on {}.", tz.abbr(utc as i64)) };
    };
    let before = tz.offset(at - 1);
    let after = tz.offset(at);
    let c = date::civil((at + before as i64) as u64);
    let way = if after > before { "forward" } else { "back" };
    let amount = match (after - before).unsigned_abs() {
        3600 => String::from("an hour"),
        1800 => String::from("half an hour"),
        n if n.is_multiple_of(3600) => format!("{} hours", n / 3600),
        n => format!("{} minutes", n / 60),
    };
    format!(
        "Clocks in {city} go {way} {amount} on {} {} {} {} at {}, from {} to {}. Bramble changes the time by itself.",
        DAY_NAMES[c.weekday],
        c.day,
        MONTH_NAMES[(c.month - 1) as usize],
        c.year,
        hhmm(at as u64, before, h24),
        tz.abbr(at - 1),
        tz.abbr(at)
    )
}

fn read_places() -> Vec<Place> {
    let read = |f: &str| fs::read_to_string(format!("{ZONEINFO}/{f}")).unwrap_or_default();
    places::catalog(&read("zone.tab"), &read("iso3166.tab"))
}

#[derive(Clone, Default, PartialEq)]
struct Sound {
    raw: String,
    volume: f32,
    muted: bool,
    output: String,
    active: String,
    startup: bool,
    alert: usize,
    outputs: Vec<(String, String, u32)>,
    none: Option<String>,
    declined: Vec<String>,
}

fn read_sound() -> Sound {
    let t = ctl("sound");
    let outputs = t
        .lines()
        .filter_map(|l| {
            let f: Vec<&str> = l.split('\t').collect();
            (f[0] == "out" && f.len() >= 4).then(|| (f[1].to_string(), f[2].to_string(), f[3].parse().unwrap_or(0)))
        })
        .collect();
    let none = t.lines().find_map(|l| l.strip_prefix("none\t")).map(|r| r.replace('\t', " "));
    let declined = t.lines().filter_map(|l| l.strip_prefix("declined\t")).map(String::from).collect();
    Sound {
        none,
        declined,
        volume: value(&t, "volume").parse().unwrap_or(0.75),
        muted: value(&t, "muted") == "1",
        output: value(&t, "output").to_string(),
        active: value(&t, "active").to_string(),
        startup: value(&t, "startup") == "1",
        alert: value(&t, "alert").parse().unwrap_or(0),
        outputs,
        raw: t,
    }
}

fn output_kind(key: &str, rate: u32) -> String {
    let kind = if key.starts_with("usb") {
        "USB audio"
    } else if key.starts_with("dp") {
        "DisplayPort"
    } else if key.starts_with("hdmi") {
        "HDMI"
    } else if key == "headphones" {
        "Headphone jack"
    } else {
        "Built-in"
    };
    let khz = if rate.is_multiple_of(1000) { format!("{}", rate / 1000) } else { format!("{:.1}", rate as f32 / 1000.0) };
    format!("{kind}, {khz} kHz")
}

#[derive(Clone, PartialEq)]
struct Wifi {
    chip: String,
    mac: String,
    rssi: Option<i32>,
    network: Option<String>,
    joining: Option<String>,
}

fn read_wifi() -> Result<Wifi, String> {
    let t = ctl("wifi");
    if let Some(e) = t.strip_prefix("error\t") {
        return Err(capital(e.trim()));
    }
    let opt = |k: &str| Some(value(&t, k).to_string()).filter(|s| !s.is_empty());
    Ok(Wifi { chip: value(&t, "chip").to_string(), mac: value(&t, "mac").to_string(), rssi: value(&t, "rssi").parse().ok(), network: opt("network"), joining: opt("joining") })
}

#[derive(Clone, PartialEq)]
struct BtDev {
    addr: String,
    name: String,
    kind: String,
    paired: bool,
    connected: bool,
    busy: bool,
}

#[derive(Clone, PartialEq)]
struct BtAsk {
    kind: String,
    name: String,
    code: String,
}

#[derive(Clone, PartialEq)]
struct Bt {
    state: String,
    powered: bool,
    ready: bool,
    controller: String,
    address: String,
    searching: bool,
    message: String,
    ask: Option<BtAsk>,
    devices: Vec<BtDev>,
}

impl Bt {
    fn busy(&self) -> bool {
        self.searching || self.ask.is_some() || !self.ready || self.devices.iter().any(|d| d.busy)
    }
}

fn read_bt() -> Result<Bt, String> {
    let t = ctl("bt");
    if let Some(e) = t.strip_prefix("error\t") {
        return Err(capital(e.trim()));
    }
    let flag = |k: &str| value(&t, k) == "1";
    let mut b = Bt {
        state: value(&t, "state").to_string(),
        powered: flag("powered"),
        ready: flag("ready"),
        controller: value(&t, "controller").to_string(),
        address: value(&t, "address").to_string(),
        searching: flag("searching"),
        message: value(&t, "message").to_string(),
        ask: None,
        devices: Vec::new(),
    };
    for l in t.lines() {
        match l.split('\t').collect::<Vec<_>>().as_slice() {
            ["ask", kind, _, name, code] => b.ask = Some(BtAsk { kind: kind.to_string(), name: name.to_string(), code: code.to_string() }),
            ["dev", addr, name, kind, paired, connected, busy, ..] => b.devices.push(BtDev {
                addr: addr.to_string(),
                name: if name.is_empty() { addr.to_string() } else { name.to_string() },
                kind: kind.to_string(),
                paired: *paired == "1",
                connected: *connected == "1",
                busy: *busy == "1",
            }),
            _ => {}
        }
    }
    Ok(b)
}

fn bt_kind(kind: &str) -> &'static str {
    match kind {
        "keyboard" => "Keyboard",
        "mouse" => "Mouse",
        "keyboard+mouse" => "Keyboard and mouse",
        _ => "Device",
    }
}

struct Bss {
    ssid: String,
    rssi: i32,
    open: bool,
}

#[derive(Clone)]
struct Iface {
    name: String,
    up: bool,
    addr: Option<(String, u8)>,
    gateway: String,
    dns: String,
    mac: String,
    speed: String,
    rx: u64,
    tx: u64,
    manual: Option<[String; 4]>,
    addr6: Vec<String>,
    dns6: String,
}

#[derive(Clone, Default)]
struct FwService {
    spec: String,
    allow: bool,
    name: String,
    port: String,
}

#[derive(Clone, Default)]
struct Fw {
    enabled: bool,
    block_all: bool,
    stealth: bool,
    services: Vec<FwService>,
}

fn parse_fw(t: &str) -> Fw {
    let mut f = Fw::default();
    for l in t.lines() {
        let p: Vec<&str> = l.split('\t').collect();
        let get = |i: usize| p.get(i).copied().unwrap_or("").to_string();
        match p[0] {
            "enabled" => f.enabled = get(1) == "1",
            "blockall" => f.block_all = get(1) == "1",
            "stealth" => f.stealth = get(1) == "1",
            "service" => f.services.push(FwService { spec: get(1), allow: get(2) == "1", name: get(3), port: get(4) }),
            _ => {}
        }
    }
    f
}

fn split_addr(a: &str) -> Option<(String, u8)> {
    let (ip, p) = a.split_once('/')?;
    Some((ip.to_string(), p.parse().ok()?))
}

fn mask_text(prefix: u8) -> String {
    let v: u32 = if prefix == 0 { 0 } else { u32::MAX << (32 - prefix.min(32) as u32) };
    let b = v.to_be_bytes();
    format!("{}.{}.{}.{}", b[0], b[1], b[2], b[3])
}

fn parse_net(t: &str) -> Vec<Iface> {
    let mut out: Vec<Iface> = Vec::new();
    for l in t.lines() {
        let f: Vec<&str> = l.split('\t').collect();
        let get = |i: usize| f.get(i).copied().unwrap_or("").to_string();
        if f[0] == "iface" {
            out.push(Iface { name: get(1), up: false, addr: None, gateway: String::new(), dns: String::new(), mac: String::new(), speed: String::new(), rx: 0, tx: 0, manual: None, addr6: Vec::new(), dns6: String::new() });
            continue;
        }
        let Some(i) = out.last_mut() else { continue };
        match f[0] {
            "up" => i.up = get(1) == "1",
            "addr" => i.addr = split_addr(&get(1)),
            "gateway" => i.gateway = get(1),
            "dns" => i.dns = get(1),
            "mac" => i.mac = get(1),
            "speed" => i.speed = get(1),
            "addr6" => i.addr6.push(get(1)),
            "dns6" => i.dns6 = get(1),
            "stats" => {
                i.rx = get(1).parse().unwrap_or(0);
                i.tx = get(2).parse().unwrap_or(0);
            }
            "manual" => {
                let (ip, prefix) = split_addr(&get(1)).unwrap_or_default();
                i.manual = Some([ip, mask_text(prefix), get(2), get(3)]);
            }
            _ => {}
        }
    }
    out
}

/// The interface report without the moving byte counters, for a change test.
fn strip_stats(raw: &str) -> String {
    raw.lines().filter(|l| !l.starts_with("stats\t")).collect::<Vec<_>>().join("\n")
}

fn iface_title(name: &str) -> String {
    if name.starts_with("wlan") {
        format!("Wi-Fi ({name})")
    } else if name.starts_with("eth") {
        format!("Ethernet ({name})")
    } else {
        name.to_string()
    }
}

#[derive(Clone)]
struct Volume {
    id: usize,
    system: bool,
    read_only: bool,
    total: u64,
    free: u64,
    kind: String,
    model: String,
    health: Option<String>,
    name: String,
    path: String,
    /// The block device the volume sits on, matched to `Disk.name` the way
    /// Disk Utility matches them.
    device: String,
}

/// A raw block device from the kernel's block registry: the same list Disk
/// Utility reads, so the two panes see the same disks.
#[derive(Clone)]
struct Disk {
    name: String,
    model: String,
    removable: bool,
    system: bool,
    block_size: u64,
    blocks: u64,
}

struct Disks {
    stamp: u64,
    used: u64,
    quota: u64,
    volumes: Vec<Volume>,
    disks: Vec<Disk>,
}

fn read_disks() -> Disks {
    let t = ctl("disks");
    let mut d = Disks { stamp: value(&t, "gen").parse().unwrap_or(0), used: 0, quota: 0, volumes: Vec::new(), disks: Vec::new() };
    for l in t.lines() {
        let f: Vec<&str> = l.split('\t').collect();
        let get = |i: usize| f.get(i).copied().unwrap_or("");
        match f[0] {
            "memory" => {
                d.used = get(1).parse().unwrap_or(0);
                d.quota = get(2).parse().unwrap_or(0);
            }
            "disk" => d.disks.push(Disk {
                name: get(2).to_string(),
                model: get(3).to_string(),
                removable: get(4) == "1",
                system: get(5) == "1",
                block_size: get(6).parse().unwrap_or(0),
                blocks: get(7).parse().unwrap_or(0),
            }),
            "vol" => d.volumes.push(Volume {
                id: get(1).parse().unwrap_or(usize::MAX),
                system: get(2) == "1",
                read_only: get(3) == "1",
                total: get(4).parse().unwrap_or(0),
                free: get(5).parse().unwrap_or(0),
                kind: get(6).to_string(),
                model: get(7).to_string(),
                health: Some(get(8).to_string()).filter(|h| !h.is_empty()),
                name: get(9).to_string(),
                path: get(10).to_string(),
                device: get(11).to_string(),
            }),
            _ => {}
        }
    }
    d
}

/// A mounted volume's line: its name, what it is and has left, used, total, and the id to eject it by.
fn volume_row(v: &Volume) -> (String, String, u64, u64, Option<usize>) {
    let mut sub = format!("{} · {} available of {}", v.kind, human(v.free), human(v.total));
    if !v.model.is_empty() {
        sub = format!("{} · {sub}", v.model);
    }
    match &v.health {
        Some(h) => {
            sub.push_str(" · ");
            sub.push_str(h);
        }
        None if v.read_only => sub.push_str(" · read only"),
        None => {}
    }
    (v.name.clone(), sub, v.total.saturating_sub(v.free), v.total, Some(v.id))
}

/// The row of the volume that holds this system and the home folders.
fn system_row(name: String, v: &Volume) -> (String, String, u64, u64, Option<usize>) {
    let mut sub = format!("Your home folder and settings · {} available of {}", human(v.free), human(v.total));
    match &v.health {
        Some(h) => {
            sub.push_str(" · ");
            sub.push_str(h);
        }
        None if v.read_only => sub.push_str(" · read only"),
        None => {}
    }
    (name, sub, v.total.saturating_sub(v.free), v.total, Some(v.id))
}

/// The split the pane and Disk Utility both make: anything removable that is
/// not the system volume is external, the rest is built-in.
fn external(d: &Disk) -> bool {
    d.removable && !d.system
}

struct User {
    name: String,
    uid: u32,
    home: String,
}

type Apps = Vec<(String, String)>;

struct Users {
    list: Vec<User>,
    can_save: bool,
    items: Apps,
    apps: Apps,
}

fn read_login_items() -> (Apps, Apps) {
    let t = ctl("loginitems");
    let pick = |kind: &str| -> Apps {
        t.lines()
            .filter_map(|l| {
                let f: Vec<&str> = l.split('\t').collect();
                (f.len() >= 3 && f[0] == kind).then(|| (f[1].to_string(), f[2].to_string()))
            })
            .collect()
    };
    (pick("item"), pick("app"))
}

fn read_users() -> Users {
    let (items, apps) = read_login_items();
    let t = ctl("users");
    let list = t
        .lines()
        .filter_map(|l| {
            let f: Vec<&str> = l.split('\t').collect();
            (f[0] == "user" && f.len() >= 4).then(|| User { name: f[1].to_string(), uid: f[2].parse().unwrap_or(u32::MAX), home: f[3].to_string() })
        })
        .collect();
    Users { list, can_save: value(&t, "cansave") == "1", items, apps }
}

struct Me {
    name: String,
    home: String,
    admin: bool,
}

fn signal(rssi: i32) -> u32 {
    match rssi {
        r if r >= -60 => 3,
        r if r >= -72 => 2,
        _ => 1,
    }
}

fn wipe(s: String) {
    let mut v = s.into_bytes();
    for b in v.iter_mut() {
        unsafe { std::ptr::write_volatile(b, 0) };
    }
}

fn is_image(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    [".png", ".jpg", ".jpeg", ".bmp", ".gif"].iter().any(|e| lower.ends_with(e)) && !name.starts_with("._")
}

fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

fn find_pictures(home: &str, volumes: &[Volume]) -> Vec<String> {
    let mut dirs: Vec<String> = ["Pictures", "Desktop", "Downloads"].iter().map(|d| format!("{}/{d}", home.trim_end_matches('/'))).collect();
    for v in volumes.iter().filter(|v| !v.system && !v.path.is_empty()) {
        dirs.push(v.path.clone());
        dirs.push(format!("{}/Pictures", v.path));
        dirs.push(format!("{}/Wallpapers", v.path));
        let dcim = format!("{}/DCIM", v.path);
        if let Ok(rd) = fs::read_dir(&dcim) {
            let mut subs: Vec<String> = rd.flatten().filter(|e| e.file_type().is_ok_and(|t| t.is_dir())).map(|e| format!("{dcim}/{}", e.file_name().to_string_lossy())).collect();
            subs.sort();
            dirs.extend(subs.into_iter().take(8));
        }
    }
    let mut out = Vec::new();
    for d in dirs {
        let Ok(rd) = fs::read_dir(&d) else { continue };
        let mut found: Vec<String> = rd
            .flatten()
            .filter(|e| e.metadata().is_ok_and(|m| m.is_file() && m.len() > 0 && m.len() <= MAX_PICTURE))
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| is_image(n))
            .map(|n| format!("{d}/{n}"))
            .collect();
        found.sort();
        for p in found {
            if !out.contains(&p) {
                out.push(p);
            }
            if out.len() >= MAX_FOUND {
                return out;
            }
        }
    }
    out
}

fn cover(src: &Surface, w: i32, h: i32) -> Surface {
    let (sw, sh) = (src.w, src.h);
    let (cw, ch) = if sw as i64 * h as i64 > sh as i64 * w as i64 { ((sh as i64 * w as i64 / h as i64) as i32, sh) } else { (sw, (sw as i64 * h as i64 / w as i64) as i32) };
    let (cw, ch) = (cw.clamp(1, sw), ch.clamp(1, sh));
    let (x0, y0) = ((sw - cw) / 2, (sh - ch) / 2);
    let mut crop = Surface::new(cw, ch, 0);
    for y in 0..ch {
        let from = ((y0 + y) * sw + x0) as usize;
        crop.px[(y * cw) as usize..((y + 1) * cw) as usize].copy_from_slice(&src.px[from..from + cw as usize]);
    }
    art::scale(&crop, w, h)
}

fn round_corners(s: &mut Surface, r: f32) {
    let k = (r.ceil() as i32).min(s.w / 2).min(s.h / 2);
    for y in (0..k).chain(s.h - k..s.h) {
        for x in (0..k).chain(s.w - k..s.w) {
            let c = (bramble_draw::rounded_coverage(s.w, s.h, r, x, y) * 255.0) as u32;
            if c < 255 {
                let p = s.at(x, y);
                let scale = |v: u32| (v & 0xFF) * c / 255;
                *p = scale(*p >> 24) << 24 | scale(*p >> 16) << 16 | scale(*p >> 8) << 8 | scale(*p);
            }
        }
    }
}

fn thumbnail(path: &str, w: i32, h: i32) -> Option<Surface> {
    let mut head = Vec::new();
    std::io::Read::read_to_end(&mut std::io::Read::take(fs::File::open(path).ok()?, HEAD), &mut head).ok()?;
    if let Some(small) = image::preview(&head, w.max(h) as u32, w.max(h) as u32) {
        let shot = bramble_gui::Screen::from_image(&small, rgb(255, 255, 255));
        return Some(cover(&Surface { w: shot.w, h: shot.h, px: shot.px }, w, h));
    }
    let data = fs::read(path).ok()?;
    let (_, iw, ih) = image::probe(&data)?;
    let max = (w.max(h) as u32 * 3).max(64);
    let (ww, wh) = if iw > max || ih > max {
        let k = iw.min(ih).div_ceil(max).max(1);
        (iw / k, ih / k)
    } else {
        (0, 0)
    };
    let decoded = image::decode(&data, ww, wh).ok()?;
    let shot = bramble_gui::Screen::from_image(&decoded, rgb(255, 255, 255));
    Some(cover(&Surface { w: shot.w, h: shot.h, px: shot.px }, w, h))
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Pref {
    DockSize,
    MagnifySize,
    Tracking,
    DoubleClick,
    RepeatRate,
    RepeatDelay,
    Volume,
}

impl Pref {
    fn key(self) -> &'static str {
        match self {
            Pref::DockSize => "dock_size",
            Pref::MagnifySize => "magnify_size",
            Pref::Tracking => "tracking",
            Pref::DoubleClick => "double_click",
            Pref::RepeatRate => "repeat_rate",
            Pref::RepeatDelay => "repeat_delay",
            Pref::Volume => "volume",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Switch {
    Magnify,
    Indicators,
    Drives,
    Natural,
    Clock24,
    ShowDate,
    Mute,
    Startup,
}

#[derive(Clone, PartialEq)]
enum Hit {
    LowRes(String),
    Network(String),
    Join,
    Cancel,
    Disconnect,
    Switch(Switch),
    Slider(Pref, Rect),
    Accent(usize),
    Mode(u8),
    Style(u8),
    Theme(usize),
    Color(usize),
    Picture(String),
    ZonePick(String),
    ZoneClear,
    Layout(usize),
    Clock(i64),
    Eject(usize),
    UserPassword(String),
    UserDelete(String),
    UserAdd,
    UserField(usize),
    UserOk,
    UserCancel,
    LoginItemAdd,
    LoginItemPick(String),
    LoginItemRemove(String),
    NetMode(String, bool),
    NetField(usize),
    NetApply,
    NetCancel,
    Output(String),
    Alert(usize),
    Scale(u16),
    Resolution(bool),
    Hat,
    BtPower,
    BtConnect(String),
    BtDisconnect(String),
    BtForget(String),
    BtAnswer(bool),
    Update(update::Act),
    Firewall(&'static str),
    FirewallAllow(String),
    Remote(remote::Act),
    Screen(screen::Act),
    Kiosk(kiosk::Act),
}

#[derive(Clone, PartialEq)]
enum UserTask {
    Password { name: String, own: bool },
    Add,
    Delete(String),
}

struct UserForm {
    task: UserTask,
    fields: [String; 3],
    focus: usize,
}

impl UserForm {
    fn new(task: UserTask) -> Self {
        Self { task, fields: [String::new(), String::new(), String::new()], focus: 0 }
    }

    fn labels(&self) -> &'static [&'static str] {
        match self.task {
            UserTask::Password { own: true, .. } => &["Current password", "New password", "Type it again"],
            UserTask::Password { own: false, .. } => &["New password", "Type it again"],
            UserTask::Add => &["User name", "Password", "Type it again"],
            UserTask::Delete(_) => &[],
        }
    }

    fn secret(&self, i: usize) -> bool {
        !(self.task == UserTask::Add && i == 0)
    }

    fn clear(&mut self) {
        for f in self.fields.iter_mut() {
            wipe(std::mem::take(f));
        }
    }
}

struct NetForm {
    iface: String,
    fields: [String; 4],
    focus: usize,
    logged: bool,
}

type Thumbing = (String, (i32, i32), Receiver<Option<Surface>>);

struct Picture {
    path: String,
    thumb: Option<Surface>,
    failed: bool,
}

struct Settings {
    pane: usize,
    me: Me,
    prefs: Prefs,
    wifi: Option<Result<Wifi, String>>,
    networks: Vec<Bss>,
    scanning: bool,
    scan_at: Instant,
    poll_at: Instant,
    joining: Option<String>,
    asking: Option<String>,
    password: String,
    error: Option<String>,
    hits: Vec<(Rect, Hit)>,
    announce: bool,
    scroll: i32,
    /// How far the sidebar list is scrolled: the search field stays put and
    /// the panes below it move, like macOS. Zero is the top.
    side_scroll: i32,
    /// Set when the selection moves by a means that does not click a visible
    /// row (keys, Spotlight, the menu bar): the sidebar scrolls to show it.
    want_side_follow: bool,
    content_h: i32,
    view_h: i32,
    dragging: Option<(Pref, Rect)>,
    themes: Vec<Surface>,
    /// Reused offscreen buffer for the sidebar list, so scrolled rows clip
    /// at the list edges instead of painting over the search field.
    side_buf: Option<Surface>,
    thumb: (i32, i32),
    /// The two Style pictures, and what they were drawn for. See
    /// [`App::style_thumb`].
    style_thumb: Option<Vec<Surface>>,
    style_key: (String, i32, i32),
    thumb_r: f32,
    pictures: Vec<Picture>,
    thumbing: Option<Thumbing>,
    pictures_gen: u64,
    disks: Disks,
    net: Vec<Iface>,
    net_raw: String,
    users: Users,
    about: String,
    display: String,
    display_error: Option<String>,
    hat: String,
    hat_error: Option<String>,
    low_apps: Vec<(String, bool)>,
    minute: u64,
    storage_error: Option<String>,
    picture_error: Option<String>,
    wanted: Option<(String, u64)>,
    form: Option<UserForm>,
    users_note: Option<(bool, String)>,
    choosing: bool,
    net_form: Option<NetForm>,
    net_note: Option<(bool, String)>,
    fw: Fw,
    fw_raw: String,
    fw_note: Option<String>,
    fw_logged: String,
    zone_query: String,
    zone_sel: Option<usize>,
    places: Vec<Place>,
    zones: RefCell<BTreeMap<String, Option<Tz>>>,
    try_text: String,
    follow: Option<(i32, i32)>,
    want_follow: bool,
    shown_logged: bool,
    scale_logged: String,
    panes_logged: bool,
    query: String,
    searching: bool,
    history: Vec<usize>,
    back: usize,
    full: bool,
    logged_size: (i32, i32),
    sound: Sound,
    bt: Option<Result<Bt, String>>,
    bt_listed: bool,
    bt_code: String,
    bt_note: Option<String>,
    bt_poll_at: Instant,
    bt_scan_at: Instant,
    su: update::Pane,
    rl: remote::Pane,
    sc: screen::Pane,
    kiosk: kiosk::Pane,
}

fn search_rect(m: &M) -> Rect {
    Rect::new(m.p(10.0), m.toolbar_h - m.p(6.0), m.p(SIDEBAR) - m.p(20.0), m.p(28.0))
}

fn nav_rects(m: &M) -> (Rect, Rect) {
    let side = m.p(SIDEBAR);
    if theme::glass() {
        let a = Rect::new(side + m.p(12.0), (m.toolbar_h - m.p(36.0)) / 2, m.p(36.0), m.p(36.0));
        return (a, a.offset(a.w, 0));
    }
    let (w, h) = (m.p(26.0), m.p(28.0));
    let y = (m.toolbar_h - h) / 2;
    (Rect::new(side + m.p(10.0), y, w, h), Rect::new(side + m.p(10.0) + w + m.p(2.0), y, w, h))
}

fn pane_rects(m: &M, panes: &[usize], all: bool, side_scroll: i32) -> Vec<(usize, Rect)> {
    let side = m.p(SIDEBAR);
    let h = m.p(28.0);
    let mut y = search_rect(m).bottom() + m.p(12.0) - side_scroll;
    let mut out = Vec::new();
    for &i in panes {
        if all && GAPS.contains(&i) {
            y += m.p(10.0);
        }
        out.push((i, Rect::new(m.p(10.0), y, side - m.p(20.0), h - m.p(2.0))));
        y += h;
    }
    out
}

fn pane_icon(s: &mut Surface, m: &M, ic: Rect, i: usize) {
    let bg = PANE_COLORS[i];
    s.rounded(ic, m.f(5.0), bg);
    if theme::get().dark && (bg >> 8 & 0xFF) < 64 {
        s.rounded_border(ic, m.f(5.0), 1.0, rgba(255, 255, 255, 56));
    }
    let (cx, cy) = ((ic.x + ic.w / 2) as f32, (ic.y + ic.h / 2) as f32);
    let size = ic.w as f32 * 0.56;
    let white = rgb(255, 255, 255);
    let g = match i {
        0 => {
            art::wifi(s, cx, ic.y as f32 + ic.h as f32 * 0.78, ic.w as f32 * 0.55, 3, white, white);
            return;
        }
        2 => {
            art::mark(s, ic.x as f32 + ic.w as f32 * 0.12, ic.y as f32 + ic.h as f32 * 0.08, ic.w as f32 * 0.78, art::Look::Mono(white));
            return;
        }
        1 => Glyph::Globe,
        3 => Glyph::Drive,
        4 => Glyph::Clock,
        5 => Glyph::Appearance,
        6 => Glyph::Dock,
        7 => Glyph::Display,
        8 => Glyph::Picture,
        9 => Glyph::Keyboard,
        10 => Glyph::Mouse,
        12 => Glyph::Speaker,
        14 => Glyph::Gear,
        13 => {
            art::bluetooth(s, cx, cy, ic.h as f32 * 0.62, white);
            return;
        }
        _ => Glyph::Person,
    };
    art::glyph(s, g, cx, cy, size, white, bg);
}

fn lock_glyph(s: &mut Surface, cx: f32, cy: f32, size: f32, color: u32) {
    let (bw, bh) = (size * 0.72, size * 0.56);
    let (sw, sh) = (size * 0.46, size * 0.62);
    let shackle = Rect::new((cx - sw / 2.0) as i32, (cy - size / 2.0) as i32, sw as i32, sh as i32);
    s.rounded_border(shackle, sw / 2.0, (size * 0.12).max(1.0), color);
    let body = Rect::new((cx - bw / 2.0) as i32, (cy + size / 2.0 - bh) as i32, bw as i32, bh as i32);
    s.rounded(body, size * 0.1, color);
}

fn ring(s: &mut Surface, m: &M, r: Rect, radius: f32) {
    let k = m.p(4.0);
    s.rounded_border(r.grow(k), radius + k as f32, m.f(2.5), theme::accent());
}

fn stepper(g: &mut Group, r: Rect) -> (Rect, Rect) {
    let m = g.m;
    let bw = m.p(26.0);
    let plus = Rect::new(r.right() - m.p(12.0) - bw, r.y + (r.h - m.p(22.0)) / 2, bw, m.p(22.0));
    let minus = plus.offset(-bw - m.p(6.0), 0);
    button(g.s, m, minus, "−", false);
    button(g.s, m, plus, "+", false);
    (minus, plus)
}

fn text_field(g: &mut Group, field: Rect, text: &str, focused: bool, secret: bool) {
    ui::text_field(g.s, g.m, field, text, "", focused, secret);
}

fn fit_rows(g: &mut Group, rows: &[(String, String, Option<u32>)]) {
    let m = g.m;
    let fitted: Vec<(String, String, Option<u32>)> = rows
        .iter()
        .map(|(label, value, dot)| {
            let room = g.w - m.p(44.0) - font::measure(Face::Regular, m.font, label) - if dot.is_some() { m.p(16.0) } else { 0 };
            (label.clone(), ui::ellipsize(Face::Regular, m.font, value, room.max(m.p(40.0))), *dot)
        })
        .collect();
    g.rows(&fitted);
}

fn uptime(s: u64) -> String {
    let (d, h, m) = (s / 86_400, s / 3600 % 24, s / 60 % 60);
    match (d, h) {
        (0, 0) => format!("{m} min"),
        (0, _) => format!("{h} h {m} min"),
        _ => format!("{d} d {h} h"),
    }
}

impl Settings {
    fn new() -> Self {
        let who = ctl("whoami");
        let me = Me { name: value(&who, "name").to_string(), home: value(&who, "home").to_string(), admin: value(&who, "admin") == "1" };
        let now = Instant::now();
        Settings {
            pane: 0,
            me,
            prefs: read_prefs(),
            wifi: None,
            networks: Vec::new(),
            scanning: false,
            scan_at: now,
            poll_at: now,
            joining: None,
            asking: None,
            password: String::new(),
            error: None,
            hits: Vec::new(),
            announce: false,
            scroll: 0,
            side_scroll: 0,
            want_side_follow: false,
            content_h: 0,
            view_h: 0,
            dragging: None,
            themes: Vec::new(),
            side_buf: None,
            thumb: (0, 0),
            style_thumb: None,
            style_key: (String::new(), 0, 0),
            thumb_r: 4.0,
            pictures: Vec::new(),
            thumbing: None,
            pictures_gen: u64::MAX,
            disks: Disks { stamp: u64::MAX, used: 0, quota: 0, volumes: Vec::new(), disks: Vec::new() },
            net: Vec::new(),
            net_raw: String::new(),
            users: Users { list: Vec::new(), can_save: false, items: Vec::new(), apps: Vec::new() },
            about: String::new(),
            display: String::new(),
            hat: String::new(),
            hat_error: None,
            display_error: None,
            low_apps: Vec::new(),
            minute: 0,
            storage_error: None,
            picture_error: None,
            wanted: None,
            form: None,
            users_note: None,
            choosing: false,
            net_form: None,
            net_note: None,
            fw: Fw::default(),
            fw_raw: String::new(),
            fw_note: None,
            fw_logged: String::new(),
            zone_query: String::new(),
            zone_sel: None,
            places: read_places(),
            zones: RefCell::new(BTreeMap::new()),
            try_text: String::new(),
            follow: None,
            want_follow: false,
            shown_logged: false,
            scale_logged: String::new(),
            panes_logged: false,
            query: String::new(),
            searching: false,
            history: Vec::new(),
            back: 0,
            full: false,
            logged_size: (0, 0),
            sound: Sound::default(),
            bt: None,
            bt_listed: !ctl("bt").starts_with("error"),
            bt_code: String::new(),
            bt_note: None,
            bt_poll_at: now,
            bt_scan_at: now,
            su: update::Pane::default(),
            rl: remote::Pane::default(),
            sc: screen::Pane::default(),
            kiosk: kiosk::Pane::default(),
        }
    }

    fn show(&mut self, pane: usize) {
        let pane = pane.min(PANES.len() - 1);
        if self.history.last() != Some(&pane) || self.back > 0 {
            self.history.truncate(self.history.len() - self.back.min(self.history.len()));
            self.history.push(pane);
            self.back = 0;
        }
        self.visit(pane);
    }

    fn go_back(&mut self, by: isize) -> bool {
        let n = self.history.len() as isize;
        let at = n - 1 - self.back as isize - by;
        if at < 0 || at >= n {
            return false;
        }
        self.back = (n - 1 - at) as usize;
        let pane = self.history[at as usize];
        self.visit(pane);
        true
    }

    fn order(&self) -> Vec<usize> {
        ORDER.iter().copied().filter(|&i| i != PANE_BLUETOOTH || self.bt_listed || self.pane == PANE_BLUETOOTH).collect()
    }

    fn visible_panes(&self) -> Vec<usize> {
        let q = self.query.to_lowercase();
        let at_word = format!(" {}", q.trim());
        let named = |i: &usize| q.is_empty() || PANES[*i].to_lowercase().contains(&q);
        let (mut found, more): (Vec<usize>, Vec<usize>) = self.order().into_iter().filter(|i| named(i) || format!(" {}", KEYWORDS[*i]).contains(&at_word)).partition(named);
        found.extend(more);
        found
    }

    fn visit(&mut self, pane: usize) {
        if pane != self.pane {
            self.want_side_follow = true;
            self.cancel();
            self.close_form();
            self.users_note = None;
            self.choosing = false;
            self.kiosk.leave();
            self.scroll = 0;
            self.dragging = None;
            self.zone_query.clear();
            self.zone_sel = None;
            self.try_text.clear();
            self.bt_code.clear();
            self.bt_note = None;
        }
        self.pane = pane;
        self.poll_at = Instant::now();
        self.bt_poll_at = self.poll_at;
        self.bt_scan_at = self.poll_at;
        self.shown_logged = false;
        self.read_prefs();
        self.refresh();
        println!("settings: pane {}", PANES[pane]);
    }

    fn refresh(&mut self) {
        match self.pane {
            PANE_NETWORK => {
                self.net_raw = ctl("net");
                self.net = parse_net(&self.net_raw);
                self.read_firewall();
                self.rl.refresh();
                self.sc.refresh();
            }
            PANE_ABOUT | PANE_TIME => self.about = ctl("about"),
            PANE_DISPLAYS => {
                self.about = ctl("about");
                self.display = ctl("display");
                self.hat = ctl("hat");
                self.low_apps = low_apps(&self.me.home);
            }
            PANE_STORAGE | PANE_WALLPAPER => self.disks = read_disks(),
            PANE_USERS => {
                self.users = read_users();
                self.kiosk.refresh();
            }
            PANE_SOUND => self.sound = read_sound(),
            PANE_GENERAL => {
                self.su.refresh();
                self.about = ctl("about");
            }
            _ => {}
        }
    }

    fn busy(&self) -> bool {
        self.scanning || self.joining.is_some() || self.su.busy() || (self.pane == PANE_NETWORK && (self.rl.busy() || self.sc.busy())) || (self.pane == PANE_BLUETOOTH && matches!(&self.bt, Some(Ok(b)) if b.busy())) || (self.pane == PANE_WALLPAPER && self.thumb.0 > 0 && self.pictures.iter().any(|p| p.thumb.is_none() && !p.failed))
    }

    fn set(&mut self, key: &str, v: &str) {
        if let Reply::Ok(stamp) = reply(&ctl(&format!("set {key} {v}")))
            && key == "wallpaper"
            && let Some(p) = v.strip_prefix("picture ")
        {
            self.wanted = Some((p.to_string(), stamp.parse().unwrap_or(0)));
        }
        self.read_prefs();
        if self.pane == PANE_SOUND {
            self.sound = read_sound();
        }
    }

    fn read_prefs(&mut self) -> bool {
        let p = read_prefs();
        if let Some((path, stamp)) = &self.wanted
            && p.stamp > *stamp
        {
            if p.wallpaper != Wallpaper::Image(path.clone()) {
                self.picture_error = Some("That picture can't be used.".to_string());
            }
            self.wanted = None;
        }
        let changed = p != self.prefs;
        self.prefs = p;
        changed
    }

    fn tick(&mut self) -> bool {
        let mut changed = (PANE_TIME..=PANE_KEYBOARD + 1).contains(&self.pane) && self.read_prefs();
        match self.pane {
            PANE_STORAGE | PANE_WALLPAPER => {
                let d = read_disks();
                if d.stamp != self.disks.stamp {
                    self.disks = d;
                    changed = true;
                }
                if self.pane == PANE_WALLPAPER {
                    changed |= self.load_pictures();
                }
            }
            PANE_TIME => {
                let minute = now_seconds() / 60;
                if minute != self.minute {
                    self.minute = minute;
                    self.about = ctl("about");
                    changed = true;
                }
            }
            PANE_ABOUT => {
                let a = ctl("about");
                changed |= a != self.about;
                self.about = a;
            }
            PANE_SOUND => {
                let s = read_sound();
                if s.raw != self.sound.raw {
                    self.sound = s;
                    changed = true;
                }
            }
            PANE_NETWORK => {
                let raw = ctl("net");
                if raw != self.net_raw {
                    self.net = parse_net(&raw);
                    let stats_only = strip_stats(&raw) == strip_stats(&self.net_raw);
                    self.net_raw = raw;
                    // The byte counters moving is traffic, not a change: the
                    // pane does not show them, so redrawing because they moved
                    // would keep the screen redrawing and the Screen Sharing
                    // picture chasing its own tail.
                    changed |= !stats_only;
                }
                changed |= self.read_firewall();
                changed |= self.rl.refresh();
                changed |= self.sc.refresh();
            }
            PANE_USERS => changed |= self.kiosk.refresh(),
            _ => {}
        }
        changed | self.tick_wifi() | self.tick_bt() | self.su.tick()
    }

    fn tick_bt(&mut self) -> bool {
        let now = Instant::now();
        if self.pane != PANE_BLUETOOTH || now < self.bt_poll_at {
            return false;
        }
        let st = read_bt();
        let busy = matches!(&st, Ok(b) if b.busy());
        self.bt_poll_at = now + Duration::from_millis(if busy { 400 } else { 1500 });
        if let Ok(b) = &st
            && b.ready
            && b.powered
            && !b.searching
            && now >= self.bt_scan_at
        {
            self.bt_scan_at = now + BT_RESCAN;
            if let Reply::Error(e) = reply(&ctl("btscan")) {
                self.bt_note = Some(e);
            }
            self.bt_poll_at = now + Duration::from_millis(150);
        }
        if !matches!(&st, Ok(b) if b.ask.as_ref().is_some_and(|a| a.kind == "enter")) {
            self.bt_code.clear();
        }
        let changed = self.bt.as_ref() != Some(&st);
        self.bt = Some(st);
        changed
    }

    fn bt_do(&mut self, req: String) {
        self.bt_note = match reply(&ctl(&req)) {
            Reply::Error(e) | Reply::Retry(e) => Some(e),
            _ => None,
        };
        self.bt_poll_at = Instant::now();
        self.tick_bt();
    }

    fn bt_answer(&mut self, yes: bool) {
        let entering = matches!(&self.bt, Some(Ok(b)) if b.ask.as_ref().is_some_and(|a| a.kind == "enter"));
        let text = if !yes {
            "no".to_string()
        } else if entering {
            if self.bt_code.is_empty() {
                return;
            }
            std::mem::take(&mut self.bt_code)
        } else {
            "yes".to_string()
        };
        self.bt_do(format!("btanswer {text}"));
    }

    fn bt_key(&mut self, k: Key) -> bool {
        let Some(Ok(b)) = &self.bt else { return false };
        let Some(ask) = &b.ask else { return false };
        let entering = ask.kind == "enter";
        match k {
            Key::Enter => self.bt_answer(true),
            Key::Esc => self.bt_answer(false),
            Key::Back if entering => {
                self.bt_code.pop();
            }
            Key::Char(c) if entering && c.is_ascii_digit() && self.bt_code.len() < 6 => self.bt_code.push(c),
            _ => return false,
        }
        true
    }

    fn load_pictures(&mut self) -> bool {
        if self.disks.stamp != self.pictures_gen {
            self.pictures_gen = self.disks.stamp;
            let found = find_pictures(&self.me.home, &self.disks.volumes);
            let mut next: Vec<Picture> = Vec::new();
            for path in found {
                match self.pictures.iter().position(|p| p.path == path) {
                    Some(i) => next.push(self.pictures.swap_remove(i)),
                    None => next.push(Picture { path, thumb: None, failed: false }),
                }
            }
            self.pictures = next;
            return true;
        }
        let (tw, th) = self.thumb;
        if tw == 0 {
            return false;
        }
        if let Some((path, size, rx)) = &self.thumbing {
            let got = match rx.try_recv() {
                Err(TryRecvError::Empty) => return false,
                Ok(s) => s,
                Err(TryRecvError::Disconnected) => None,
            };
            if let Some(p) = self.pictures.iter_mut().find(|p| p.path == *path && p.thumb.is_none())
                && *size == (tw, th)
            {
                p.failed = got.is_none();
                let r = self.thumb_r;
                p.thumb = got.map(|mut t| {
                    round_corners(&mut t, r);
                    t
                });
            }
            self.thumbing = None;
            return true;
        }
        if let Some(p) = self.pictures.iter_mut().find(|p| p.thumb.is_none() && !p.failed) {
            let (tx, rx) = channel();
            let path = p.path.clone();
            match std::thread::Builder::new().spawn(move || tx.send(thumbnail(&path, tw, th))) {
                Ok(_) => self.thumbing = Some((p.path.clone(), (tw, th), rx)),
                Err(_) => {
                    p.failed = true;
                    return true;
                }
            }
        }
        false
    }

    fn tick_wifi(&mut self) -> bool {
        let now = Instant::now();
        let watching = self.pane == PANE_WIFI;
        if !(watching || self.joining.is_some()) || now < self.poll_at {
            return false;
        }
        let busy = self.scanning || self.joining.is_some();
        self.poll_at = now + Duration::from_millis(if busy { 150 } else { 2000 });
        let mut changed = false;
        if self.joining.is_some() {
            match reply(&ctl("joined")) {
                Reply::Pending => {}
                Reply::Ok(_) => {
                    self.joining = None;
                    changed = true;
                }
                Reply::Error(e) | Reply::Retry(e) => {
                    self.error = Some(e);
                    self.joining = None;
                    changed = true;
                }
            }
        }
        let status = read_wifi();
        let present = status.is_ok();
        if self.wifi.as_ref() != Some(&status) {
            self.wifi = Some(status);
            changed = true;
        }
        if self.scanning {
            let r = ctl("scanned");
            if !r.starts_with("pending") {
                self.scanning = false;
                self.scan_at = now + RESCAN;
                if r.starts_with("ok") {
                    let mut seen: Vec<Bss> = Vec::new();
                    for l in r.lines().skip(1) {
                        let f: Vec<&str> = l.split('\t').collect();
                        if f.len() < 4 || f[1].is_empty() || f[1].bytes().all(|c| c == 0) || seen.iter().any(|s| s.ssid == f[1]) {
                            continue;
                        }
                        seen.push(Bss { ssid: f[1].to_string(), rssi: f[2].parse().unwrap_or(-90), open: f[3] == "1" });
                    }
                    self.networks = seen;
                    self.announce = true;
                }
                changed = true;
            }
        } else if watching && present && now >= self.scan_at {
            if matches!(reply(&ctl("scan")), Reply::Ok(_)) {
                self.scanning = true;
                self.poll_at = now + Duration::from_millis(150);
                changed = true;
            } else {
                self.scan_at = now + RESCAN;
            }
        }
        changed
    }

    fn submit(&mut self, ssid: &str, password: Option<&str>) {
        self.error = None;
        let req = match password {
            Some(p) => format!("join {ssid}\n{p}"),
            None => format!("join {ssid}"),
        };
        let r = reply(&ctl(&req));
        wipe(req);
        match r {
            Reply::Ok(_) | Reply::Pending => {
                self.joining = Some(ssid.to_string());
                self.poll_at = Instant::now();
            }
            Reply::Error(e) | Reply::Retry(e) => self.error = Some(e),
        }
    }

    fn join(&mut self) {
        let Some(ssid) = self.asking.take() else { return };
        let password = std::mem::take(&mut self.password);
        self.submit(&ssid, Some(&password));
        wipe(password);
    }

    fn cancel(&mut self) {
        self.asking = None;
        wipe(std::mem::take(&mut self.password));
    }

    fn close_form(&mut self) {
        if let Some(mut f) = self.form.take() {
            f.clear();
        }
    }

    fn open_form(&mut self, task: UserTask) {
        self.close_form();
        self.users_note = None;
        self.form = Some(UserForm::new(task));
    }

    fn net_mode(&mut self, name: &str, manual: bool) {
        self.net_note = None;
        let Some(info) = self.net.iter().find(|i| i.name == name).cloned() else { return };
        if !manual {
            self.net_form = None;
            if info.manual.is_some() {
                self.net_note = Some(match reply(&ctl(&format!("dhcp {name}"))) {
                    Reply::Ok(t) => (true, t),
                    Reply::Error(e) | Reply::Retry(e) => (false, e),
                    Reply::Pending => (false, String::new()),
                });
                self.refresh();
            }
            return;
        }
        let fields = match &info.manual {
            Some(m) => m.clone(),
            None => [info.addr.as_ref().map(|a| a.0.clone()).unwrap_or_default(), mask_text(info.addr.as_ref().map_or(24, |a| a.1)), info.gateway.clone(), info.dns.clone()],
        };
        self.net_form = Some(NetForm { iface: name.to_string(), fields, focus: 0, logged: false });
        println!("settings: network form for {name}");
    }

    fn read_firewall(&mut self) -> bool {
        let raw = ctl("firewall");
        if raw == self.fw_raw {
            return false;
        }
        self.fw = parse_fw(&raw);
        self.fw_raw = raw;
        true
    }

    fn firewall(&mut self, req: &str) {
        self.fw_note = match reply(&ctl(req)) {
            Reply::Ok(t) if !t.is_empty() => Some(t),
            Reply::Ok(_) | Reply::Pending => None,
            Reply::Retry(e) | Reply::Error(e) => Some(e),
        };
        self.read_firewall();
        println!("settings: firewall {} block all {} stealth {}", u8::from(self.fw.enabled), u8::from(self.fw.block_all), u8::from(self.fw.stealth));
    }

    fn net_apply(&mut self) {
        let Some(f) = &self.net_form else { return };
        let req = format!("manual {}\n{}", f.iface, f.fields.join("\n"));
        match reply(&ctl(&req)) {
            Reply::Ok(t) => {
                self.net_form = None;
                self.net_note = Some((true, t));
                self.refresh();
            }
            Reply::Retry(e) | Reply::Error(e) => self.net_note = Some((false, e)),
            Reply::Pending => {}
        }
    }

    fn net_key(&mut self, k: Key) -> bool {
        let Some(f) = self.net_form.as_mut() else { return false };
        match k {
            Key::Enter => self.net_apply(),
            Key::Esc => self.net_form = None,
            Key::Tab | Key::Down => f.focus = (f.focus + 1) % NET_LABELS.len(),
            Key::Up => f.focus = (f.focus + NET_LABELS.len() - 1) % NET_LABELS.len(),
            Key::Back => {
                f.fields[f.focus].pop();
            }
            Key::Char(c) if (c.is_ascii_digit() || matches!(c, '.' | ',' | ' ' | '/')) && f.fields[f.focus].len() < 48 => f.fields[f.focus].push(c),
            _ => return false,
        }
        true
    }

    fn form_key(&mut self, k: Key) -> bool {
        let Some(f) = self.form.as_mut() else { return false };
        let count = f.labels().len();
        match k {
            Key::Enter => self.submit_form(),
            Key::Esc => self.close_form(),
            Key::Tab | Key::Down if count > 0 => f.focus = (f.focus + 1) % count,
            Key::Up if count > 0 => f.focus = (f.focus + count - 1) % count,
            Key::Back if count > 0 => {
                f.fields[f.focus].pop();
            }
            Key::Char(c) if count > 0 && (' '..='~').contains(&c) => {
                let limit = if f.secret(f.focus) { SECRET_MAX } else { NAME_MAX };
                if f.fields[f.focus].len() < limit {
                    f.fields[f.focus].push(c);
                }
            }
            _ => return false,
        }
        true
    }

    fn submit_form(&mut self) {
        let Some(mut f) = self.form.take() else { return };
        let differ = |a: &str, b: &str| a != b;
        let req = match &f.task {
            UserTask::Password { name, own: true } if !differ(&f.fields[1], &f.fields[2]) => format!("passwd {name}\n{}\n{}", f.fields[0], f.fields[1]),
            UserTask::Password { name, own: false } if !differ(&f.fields[0], &f.fields[1]) => format!("passwd {name}\n\n{}", f.fields[0]),
            UserTask::Add if !differ(&f.fields[1], &f.fields[2]) => format!("useradd {}\n{}", f.fields[0].trim(), f.fields[1]),
            UserTask::Delete(name) => format!("userdel {name}"),
            _ => String::new(),
        };
        let result = if req.is_empty() { Reply::Retry("The two new passwords differ.".to_string()) } else { reply(&ctl(&req)) };
        wipe(req);
        match result {
            Reply::Ok(done) => {
                f.clear();
                self.users_note = Some((true, done));
            }
            Reply::Retry(why) => {
                self.users_note = Some((false, why));
                let keep_name = f.task == UserTask::Add;
                for (i, field) in f.fields.iter_mut().enumerate() {
                    if !(keep_name && i == 0) {
                        wipe(std::mem::take(field));
                    }
                }
                f.focus = usize::from(keep_name);
                self.form = Some(f);
            }
            Reply::Error(why) => {
                f.clear();
                self.users_note = Some((false, why));
            }
            Reply::Pending => f.clear(),
        }
        self.users = read_users();
    }

    fn key(&mut self, k: Key) -> bool {
        if !self.searching {
            if self.pane == PANE_USERS && self.form.is_some() {
                return self.form_key(k);
            }
            if self.pane == PANE_NETWORK && self.net_form.is_some() {
                return self.net_key(k);
            }
            if self.pane == PANE_USERS && self.kiosk.key(k) {
                return true;
            }
            if self.pane == PANE_NETWORK && self.rl.key(k) {
                return true;
            }
            if self.pane == PANE_NETWORK && self.sc.key(k) {
                return true;
            }
            if self.pane == PANE_GENERAL && self.su.key(k) {
                return true;
            }
            if (self.pane == PANE_TIME && self.zone_key(k)) || (self.pane == PANE_KEYBOARD && self.try_key(k)) || (self.pane == PANE_BLUETOOTH && self.bt_key(k)) {
                return true;
            }
        }
        // The arrow keys move between panes, so Page Up and Page Down scroll
        // the pane's content instead; a page is most of the visible rows.
        if !self.searching && (self.pane != PANE_WIFI || self.asking.is_none()) && self.content_h > self.view_h {
            let max = (self.content_h - self.view_h).max(0);
            let page = (self.view_h * 3) / 4;
            if k == Key::PageUp && self.scroll > 0 {
                self.scroll = (self.scroll - page).max(0);
                println!("settings: pane scroll up to {}", self.scroll);
                return true;
            }
            if k == Key::PageDown && self.scroll < max {
                self.scroll = (self.scroll + page).min(max);
                println!("settings: pane scroll down to {}", self.scroll);
                return true;
            }
        }
        if self.searching || self.pane != PANE_WIFI || self.asking.is_none() {
            if self.searching {
                match k {
                    Key::Char(c) if !c.is_control() && self.query.chars().count() < 32 => {
                        self.query.push(c);
                        return true;
                    }
                    Key::Back => {
                        self.query.pop();
                        return true;
                    }
                    Key::Esc => {
                        self.query.clear();
                        self.searching = false;
                        return true;
                    }
                    Key::Enter => {
                        if let Some(&p) = self.visible_panes().first() {
                            self.show(p);
                        }
                        return true;
                    }
                    _ => {}
                }
            }
            let order = self.order();
            let slot = order.iter().position(|&p| p == self.pane).unwrap_or(0);
            let next = match k {
                Key::Up => slot.checked_sub(1),
                Key::Down => Some(slot + 1).filter(|p| *p < order.len()),
                _ => None,
            }
            .map(|slot| order[slot]);
            if let Some(p) = next {
                self.show(p);
                return true;
            }
            return false;
        }
        match k {
            Key::Enter => self.join(),
            Key::Esc => self.cancel(),
            Key::Back => {
                self.password.pop();
            }
            Key::Char(c) if (' '..='~').contains(&c) && self.password.len() < 64 => self.password.push(c),
            _ => return false,
        }
        true
    }

    fn zone_now(&self, id: &str, utc: u64) -> Option<(i32, String)> {
        let mut cache = self.zones.borrow_mut();
        let tz = cache.entry(id.to_string()).or_insert_with(|| bramble_tz::load(id).or_else(|| (id == "UTC").then(Tz::utc)));
        tz.as_ref().map(|z| (z.offset(utc as i64), z.abbr(utc as i64).to_string()))
    }

    fn zone_tz(&self, id: &str) -> Option<Tz> {
        self.zone_now(id, 0)?;
        self.zones.borrow().get(id).cloned().flatten()
    }

    fn zone_key(&mut self, k: Key) -> bool {
        let n = places::search(&self.places, &self.zone_query).len();
        match k {
            Key::Char(c) if !c.is_control() && self.zone_query.chars().count() < QUERY_MAX => {
                if c == ' ' && self.zone_query.is_empty() {
                    return false;
                }
                self.zone_query.push(c);
                self.zone_sel = Some(0);
            }
            Key::Back if !self.zone_query.is_empty() => {
                self.zone_query.pop();
                self.zone_sel = (!self.zone_query.is_empty()).then_some(0);
            }
            Key::Esc if !self.zone_query.is_empty() || self.zone_sel.is_some() => {
                self.zone_query.clear();
                self.zone_sel = None;
            }
            Key::Down if n > 0 && self.zone_sel.is_some() => self.zone_sel = self.zone_sel.map(|i| (i + 1).min(n - 1)),
            Key::Up if n > 0 && self.zone_sel.is_some() => self.zone_sel = self.zone_sel.map(|i| i.saturating_sub(1)),
            Key::Enter => {
                let list = places::search(&self.places, &self.zone_query);
                let Some(z) = self.zone_sel.and_then(|i| list.get(i)).or(if self.zone_query.is_empty() { None } else { list.first() }) else { return false };
                let id = z.id.clone();
                self.pick_zone(&id);
            }
            _ => return false,
        }
        if matches!(k, Key::Char(_) | Key::Back) {
            let list = places::search(&self.places, &self.zone_query);
            println!("settings: zone search {:?} finds {} first {}", self.zone_query, list.len(), list.first().map_or("none", |p| p.id.as_str()));
        }
        self.want_follow = true;
        true
    }

    fn pick_zone(&mut self, id: &str) {
        self.set("zone", id);
        println!("settings: time zone {}", self.prefs.zone);
    }

    fn try_key(&mut self, k: Key) -> bool {
        match k {
            Key::Char(c) if !c.is_control() && self.try_text.chars().count() < TRY_MAX => self.try_text.push(c),
            Key::Back if !self.try_text.is_empty() => {
                self.try_text.pop();
            }
            Key::Esc if !self.try_text.is_empty() => self.try_text.clear(),
            _ => return false,
        }
        true
    }

    /// How far the sidebar list may scroll: its bottom edge against the
    /// bottom of the window.
    fn side_max(&self, m: &M, bottom: i32) -> i32 {
        let last = pane_rects(m, &self.visible_panes(), self.query.is_empty(), 0).last().map_or(0, |(_, r)| r.bottom());
        (last - bottom).max(0)
    }

    fn wheel(&mut self, m: &M, x: i32, y: i32, d: i32) -> bool {
        // Over the sidebar, below the search field: the list scrolls, like
        // macOS; the search field and the panes above it stay put.
        if x < m.p(SIDEBAR) && y >= search_rect(m).bottom() {
            let max = self.side_max(m, self.view_h + m.toolbar_h);
            let next = (self.side_scroll - d * m.p(28.0)).clamp(0, max);
            if next != self.side_scroll {
                self.side_scroll = next;
                return true;
            }
            return false;
        }
        let max = (self.content_h - self.view_h).max(0);
        let next = (self.scroll - d * m.p(36.0)).clamp(0, max);
        if next != self.scroll {
            self.scroll = next;
            return true;
        }
        false
    }

    fn in_band(&self, m: &M, x: i32, y: i32) -> bool {
        let (b, f) = nav_rects(m);
        y < search_rect(m).y.min(m.toolbar_h) || (x >= m.p(SIDEBAR) && y < m.toolbar_h && !b.contains(x, y) && !f.contains(x, y))
    }

    fn click(&mut self, m: &M, x: i32, y: i32) -> bool {
        let was = self.searching;
        self.searching = search_rect(m).contains(x, y);
        if self.searching {
            return true;
        }
        if x < m.p(SIDEBAR) {
            if let Some(&(i, _)) = pane_rects(m, &self.visible_panes(), self.query.is_empty(), self.side_scroll).iter().find(|(_, r)| r.grow(m.p(1.0)).contains(x, y))
                && i != self.pane
            {
                self.show(i);
                return true;
            }
            return was;
        }
        if y < m.toolbar_h {
            let (b, f) = nav_rects(m);
            return (b.contains(x, y) && self.go_back(1)) || (f.contains(x, y) && self.go_back(-1)) || was;
        }
        let Some(hit) = self.hits.iter().rev().find(|(r, _)| r.contains(x, y)).map(|(_, h)| h.clone()) else { return false };
        match hit {
            Hit::Network(ssid) => {
                if self.asking.as_deref() == Some(ssid.as_str()) || self.joining.as_deref() == Some(ssid.as_str()) {
                    return false;
                }
                self.cancel();
                self.error = None;
                match self.networks.iter().find(|b| b.ssid == ssid).map(|b| b.open) {
                    Some(true) => self.submit(&ssid, None),
                    _ => self.asking = Some(ssid),
                }
            }
            Hit::Join => self.join(),
            Hit::Cancel => self.cancel(),
            Hit::Disconnect => {
                if let Reply::Error(e) = reply(&ctl("disconnect")) {
                    self.error = Some(e);
                }
                self.poll_at = Instant::now();
            }
            Hit::Switch(sw) => {
                let p = &self.prefs;
                let (key, on) = match sw {
                    Switch::Magnify => ("magnify", p.magnify),
                    Switch::Indicators => ("indicators", p.indicators),
                    Switch::Drives => ("show_drives", p.show_drives),
                    Switch::Natural => ("natural", p.natural),
                    Switch::Clock24 => ("clock_24h", p.clock_24h),
                    Switch::ShowDate => ("show_date", p.show_date),
                    Switch::Mute => ("mute", self.sound.muted),
                    Switch::Startup => ("startup_sound", self.sound.startup),
                };
                self.set(key, if on { "0" } else { "1" });
            }
            Hit::Slider(pref, track) => {
                if pref == Pref::MagnifySize && !self.prefs.magnify {
                    return false;
                }
                self.dragging = Some((pref, track));
                self.set(pref.key(), &format!("{:.3}", ui::slider_value(track, x)));
            }
            Hit::Accent(i) => self.set("accent", &i.to_string()),
            Hit::Mode(i) => self.set("appearance", &i.to_string()),
            Hit::Style(i) => self.set("style", &i.to_string()),
            Hit::Theme(i) => self.set("wallpaper", &format!("theme {i}")),
            Hit::Color(i) => self.set("wallpaper", &format!("color {i}")),
            Hit::Picture(path) => {
                self.picture_error = None;
                self.set("wallpaper", &format!("picture {path}"));
            }
            Hit::ZonePick(id) => self.pick_zone(&id),
            Hit::ZoneClear => {
                self.zone_query.clear();
                self.zone_sel = None;
            }
            Hit::Layout(i) => self.set("layout", Layout::from_index(i).id()),
            Hit::Clock(d) => {
                ctl(&format!("clock {d}"));
                self.minute = 0;
            }
            Hit::UserPassword(name) => {
                let own = self.me.name == name;
                self.open_form(UserTask::Password { name, own });
            }
            Hit::UserDelete(name) => self.open_form(UserTask::Delete(name)),
            Hit::UserAdd => self.open_form(UserTask::Add),
            Hit::UserField(i) => {
                if let Some(f) = self.form.as_mut() {
                    f.focus = i;
                }
            }
            Hit::UserOk => self.submit_form(),
            Hit::UserCancel => self.close_form(),
            Hit::LoginItemAdd => {
                self.choosing = !self.choosing;
                self.shown_logged = false;
            }
            Hit::LoginItemPick(path) => self.login_item("add", &path),
            Hit::LoginItemRemove(path) => self.login_item("remove", &path),
            Hit::NetMode(name, manual) => self.net_mode(&name, manual),
            Hit::NetField(i) => {
                if let Some(f) = self.net_form.as_mut() {
                    f.focus = i;
                }
            }
            Hit::NetApply => self.net_apply(),
            Hit::Firewall(key) => {
                let on = match key {
                    "enabled" => self.fw.enabled,
                    "blockall" => self.fw.block_all,
                    _ => self.fw.stealth,
                };
                self.firewall(&format!("fwset {key} {}", u8::from(!on)));
            }
            Hit::FirewallAllow(spec) => {
                let on = self.fw.services.iter().any(|s| s.spec == spec && s.allow);
                self.firewall(&format!("fwset allow {spec} {}", u8::from(!on)));
            }
            Hit::NetCancel => self.net_form = None,
            Hit::Kiosk(a) => self.kiosk_act(a),
            Hit::Remote(a) => {
                if a == remote::Act::Port {
                    self.net_form = None;
                }
                self.rl.act(a);
            }
            Hit::Screen(a) => {
                if a == screen::Act::Port {
                    self.net_form = None;
                }
                self.sc.act(a);
            }
            Hit::Output(key) => self.set("sound_output", if key.is_empty() { "auto" } else { &key }),
            Hit::Scale(v) => self.set("scale", &v.to_string()),
            Hit::LowRes(id) => {
                toggle_low(&self.me.home, &id);
                self.low_apps = low_apps(&self.me.home);
            }
            Hit::Hat => {
                let on = value(&self.hat, "on") == "1";
                let r = reply(&ctl(&format!("hatset {}", if on { "off" } else { "on" })));
                self.hat_error = match r {
                    Reply::Error(e) => Some(e),
                    _ => None,
                };
                self.hat = ctl("hat");
            }
            Hit::Resolution(native) => {
                let r = reply(&ctl(&format!("displayset {}", if native { "native" } else { "1080p" })));
                self.display_error = match r {
                    Reply::Error(e) => Some(e),
                    _ => None,
                };
                self.display = ctl("display");
            }
            Hit::Alert(i) => {
                self.set("alert", &i.to_string());
                bramble_gui::sound::alert_named(i);
            }
            Hit::BtPower => {
                let on = matches!(&self.bt, Some(Ok(b)) if b.powered);
                self.bt_scan_at = Instant::now();
                self.bt_do(format!("btpower {}", if on { 0 } else { 1 }));
            }
            Hit::BtConnect(a) => self.bt_do(format!("btconnect {a}")),
            Hit::BtDisconnect(a) => self.bt_do(format!("btdisconnect {a}")),
            Hit::BtForget(a) => self.bt_do(format!("btforget {a}")),
            Hit::BtAnswer(yes) => self.bt_answer(yes),
            Hit::Update(a) => self.su.act(a, self.me.name == "root"),
            Hit::Eject(id) => {
                self.storage_error = match reply(&ctl(&format!("eject {id}"))) {
                    Reply::Error(e) | Reply::Retry(e) => Some(e),
                    _ => None,
                };
                self.disks = read_disks();
            }
        }
        true
    }

    fn drag(&mut self, x: i32) -> bool {
        let Some((pref, track)) = self.dragging else { return false };
        self.set(pref.key(), &format!("{:.3}", ui::slider_value(track, x)));
        true
    }

    fn draw(&mut self, s: &mut Surface, m: &M, active: bool) {
        let side = m.p(SIDEBAR);
        let b = s.bounds();
        let t = theme::get();
        let lift = if self.full { m.title_h } else { 0 };
        let tb = m.toolbar_h;
        s.fill(b, t.window);
        let cx = side + m.p(24.0);
        let cw = b.w - side - m.p(48.0);
        let top = tb + m.p(8.0);
        self.hits.clear();
        self.view_h = b.h - tb;
        let p = self.prefs.clone();
        let mut g = Group { s, m, x: cx, w: cw, y: top - self.scroll };
        match self.pane {
            0 => self.draw_wifi(&mut g, b.h),
            1 => self.draw_network(&mut g),
            2 => self.draw_about(&mut g),
            3 => self.draw_storage(&mut g),
            4 => self.draw_time(&mut g, &p),
            5 => self.draw_appearance(&mut g, &p),
            6 => self.draw_dock(&mut g, &p),
            PANE_DISPLAYS => self.draw_displays(&mut g, &p),
            8 => self.draw_wallpaper(&mut g, &p),
            9 => self.draw_keyboard(&mut g, &p),
            10 => self.draw_mouse(&mut g, &p),
            PANE_SOUND => self.draw_sound(&mut g),
            PANE_BLUETOOTH => self.draw_bluetooth(&mut g),
            PANE_GENERAL => self.draw_general(&mut g),
            _ => self.draw_users(&mut g),
        }
        self.content_h = g.y + self.scroll - top + m.p(16.0);
        let max = (self.content_h - self.view_h).max(0);
        if self.scroll > max {
            self.scroll = max;
        }
        if std::mem::take(&mut self.want_follow)
            && let Some((a, z)) = self.follow.take()
        {
            let room = self.view_h - m.p(28.0);
            let target = if a < self.scroll { Some(a - m.p(8.0)) } else if z > self.scroll + room { Some(z - room) } else { None };
            if let Some(t) = target.map(|t| t.clamp(0, max))
                && t != self.scroll
            {
                self.scroll = t;
                return self.draw(s, m, active);
            }
        }
        s.fill(Rect::new(side, 0, b.w - side, tb), t.window);
        let clip = s.bounds();
        let (back, fwd) = nav_rects(m);
        let n = self.history.len();
        let can_back = n > 1 + self.back;
        let can_fwd = self.back > 0;
        if theme::glass() {
            ui::capsule(s, m, back.union(&fwd));
        }
        for (r, ok, dir) in [(back, can_back, 0), (fwd, can_fwd, 1)] {
            chevron(s, m, (r.x + r.w / 2) as f32, (r.y + r.h / 2) as f32, m.f(11.0), dir, if ok { t.glyph } else { t.faint });
        }
        let (tasc, tdesc) = font::metrics(Face::Bold, m.f(15.0));
        font::draw(s, (fwd.right() + m.p(10.0)) as f32, (tb + tasc - tdesc) / 2, Face::Bold, m.f(15.0), PANES[self.pane], if active { t.text } else { t.dim }, clip);
        if self.scroll > 0 {
            s.fill(Rect::new(side, tb - 1, b.w - side, 1), t.line);
        }
        if max > 0 {
            let track = b.h - tb - m.p(8.0);
            let len = (track * self.view_h / self.content_h.max(1)).max(m.p(30.0));
            let pos = tb + m.p(4.0) + (track - len) * self.scroll / max;
            s.rounded(Rect::new(b.w - m.p(9.0), pos, m.p(6.0), len), m.f(3.0), if t.dark { rgba(255, 255, 255, 80) } else { rgba(0, 0, 0, 80) });
        }
        let side_bg = if active { t.sidebar } else { t.sidebar_off };
        s.fill(Rect::new(0, 0, side, b.h), side_bg);
        s.fill(Rect::new(side - 1, 0, 1, b.h), t.divider);
        let (asc, desc) = font::metrics(Face::Regular, m.font);
        let list_top = search_rect(m).bottom();
        let smax = self.side_max(m, b.h);
        if std::mem::take(&mut self.want_side_follow) {
            if let Some((_, r)) = pane_rects(m, &self.visible_panes(), self.query.is_empty(), self.side_scroll).iter().find(|(i, _)| *i == self.pane) {
                if r.y < list_top {
                    self.side_scroll = (self.side_scroll + list_top - r.y).clamp(0, smax);
                } else if r.bottom() > b.h {
                    self.side_scroll = (self.side_scroll + r.bottom() - b.h).clamp(0, smax);
                }
            }
        }
        self.side_scroll = self.side_scroll.clamp(0, smax);
        let rects = pane_rects(m, &self.visible_panes(), self.query.is_empty(), self.side_scroll);
        // The list scrolls between its top edge (below the search field) and
        // the bottom of the window. It is drawn into a reused offscreen
        // buffer first so that rows clipped at either edge cannot paint over
        // the search field or the title bar.
        let view = Rect::new(0, list_top, side, b.h - list_top);
        if view.h > 0 {
            if self.side_buf.as_ref().map_or(true, |buf| buf.w != view.w || buf.h != view.h) {
                self.side_buf = Some(Surface::new(view.w, view.h, side_bg));
            }
            let buf = self.side_buf.as_mut().unwrap();
            // The buffer is reused, so clear it: the previous frame's
            // selection pill would otherwise linger on the rows that are no
            // longer selected.
            buf.fill(buf.bounds(), side_bg);
            let bclip = buf.bounds();
            for &(i, r) in &rects {
                let rr = Rect::new(r.x, r.y - list_top, r.w, r.h);
                let selected = i == self.pane;
                if selected {
                    ui::sidebar_pill(buf, m, rr, active);
                }
                let ic = Rect::new(rr.x + m.p(6.0), rr.y + (rr.h - m.p(20.0)) / 2, m.p(20.0), m.p(20.0));
                pane_icon(buf, m, ic, i);
                let color = if selected { ui::picked_ink(active) } else { t.text };
                font::draw(buf, (ic.right() + m.p(8.0)) as f32, rr.y + (rr.h + asc - desc) / 2, Face::Regular, m.font, PANES[i], color, bclip);
            }
            if rects.is_empty() {
                draw_centered(buf, side / 2, m.p(30.0), Face::Regular, m.font, "No results", t.dim, bclip);
            }
            s.blit_part(buf, bclip, 0, list_top, view);
        }
        ui::search_field(s, m, search_rect(m), &self.query, self.searching);
        let size = (b.w, b.h - lift);
        if (!self.panes_logged || self.logged_size != size) && self.query.is_empty() {
            self.panes_logged = true;
            self.logged_size = size;
            let ys: Vec<String> = rects.iter().map(|(_, r)| (r.y + r.h / 2 - lift).to_string()).collect();
            println!("settings: content {}x{}", size.0, size.1);
            println!("settings: panes at {} {}", rects[0].1.x + rects[0].1.w / 2, ys.join(" "));
            println!("settings: pane order {}", rects.iter().map(|&(i, _)| PANES[i]).collect::<Vec<_>>().join("|"));
        }
        if core::mem::take(&mut self.announce) {
            for (r, h) in &self.hits {
                if let Hit::Network(n) = h {
                    println!("settings: wifi network {n} at {} {}", r.x + r.w / 2, r.y + r.h / 2 - lift);
                }
            }
        }
        if self.pane == PANE_DISPLAYS {
            let ys: Vec<String> = self.hits.iter().filter(|(_, h)| matches!(h, Hit::Scale(_))).map(|(r, _)| (r.y + r.h / 2 - lift).to_string()).collect();
            let x = self.hits.iter().find(|(_, h)| matches!(h, Hit::Scale(_))).map_or(0, |(r, _)| r.x + r.w / 2);
            let chosen = if p.scale == 0 { "default".to_string() } else { format!("{}%", p.scale) };
            let line = format!("settings: interface scale {chosen}, choices at {x} {}", ys.join(" "));
            if line != self.scale_logged {
                let w = value(&self.about, "screen").split('\t').next().and_then(|v| v.parse().ok()).unwrap_or(0);
                println!("settings: scales offered {}", scales_for(w).iter().map(|v| v.to_string()).collect::<Vec<_>>().join(" "));
                println!("{line}");
                self.scale_logged = line;
            }
        }
        if !self.shown_logged {
            self.shown_logged = true;
            if self.pane == PANE_APPEARANCE {
                let tiles: Vec<String> = self.hits.iter().filter(|(_, h)| matches!(h, Hit::Mode(_))).map(|(r, _)| format!("{} {}", r.x + r.w / 2, r.y + r.h / 3 - lift)).collect();
                println!("settings: appearance tiles at {}", tiles.join(" "));
            }
            if self.pane == PANE_KEYBOARD {
                let rows: Vec<&Rect> = self.hits.iter().filter(|(_, h)| matches!(h, Hit::Layout(_))).map(|(r, _)| r).collect();
                let ys: Vec<String> = rows.iter().map(|r| (r.y + r.h / 2).to_string()).collect();
                println!("settings: layouts at {} {}", rows.first().map_or(0, |r| r.x + r.w / 2), ys.join(" "));
            }
            if self.pane == PANE_SOUND {
                if let Some(none) = &self.sound.none {
                    println!("settings: no sound output: {none}");
                }
                let at = |f: &dyn Fn(&Hit) -> bool| -> Vec<String> { self.hits.iter().filter(|(_, h)| f(h)).map(|(r, _)| format!("{} {}", r.x + r.w / 2, r.y + r.h / 2)).collect() };
                let track = self.hits.iter().find_map(|(_, h)| if let Hit::Slider(Pref::Volume, t) = h { Some(*t) } else { None }).unwrap_or_default();
                println!(
                    "settings: sound outputs at {}; volume track {} {} {}; mute at {}; alerts at {}; startup at {}",
                    at(&|h| matches!(h, Hit::Output(_))).join(", "),
                    track.x,
                    track.y + track.h / 2,
                    track.w,
                    at(&|h| *h == Hit::Switch(Switch::Mute)).join(", "),
                    at(&|h| matches!(h, Hit::Alert(_))).join(", "),
                    at(&|h| *h == Hit::Switch(Switch::Startup)).join(", ")
                );
            }
            if self.pane == PANE_USERS {
                for (r, h) in &self.hits {
                    let (x, y) = (r.x + r.w / 2, r.y + r.h / 2 - lift);
                    match h {
                        Hit::LoginItemAdd => println!("settings: login items add at {x} {y}"),
                        Hit::LoginItemPick(p) => println!("settings: login item choice {} at {x} {y}", file_name(p)),
                        Hit::LoginItemRemove(p) => println!("settings: login item {} remove at {x} {y}", file_name(p)),
                        _ => {}
                    }
                }
            }
            if self.pane == PANE_NETWORK {
                for (r, h) in &self.hits {
                    if let Hit::NetMode(n, true) = h {
                        println!("settings: network {n} manual at {} {}", r.x + r.w / 2, r.y + r.h / 2 - lift);
                    }
                }
            }
        }
        if self.pane == PANE_NETWORK {
            let mut spots = String::new();
            for (r, h) in &self.hits {
                let name = match h {
                    Hit::Firewall(key) => key.to_string(),
                    Hit::FirewallAllow(spec) => format!("allow {spec}"),
                    _ => continue,
                };
                spots += &format!("settings: firewall {name} at {} {}\n", r.right() - m.p(28.0), r.y + r.h / 2 - lift);
            }
            if spots != self.fw_logged {
                for line in spots.lines() {
                    println!("{line}");
                }
                self.fw_logged = spots;
            }
            self.log_remote(m, lift);
            self.log_screen(m, lift);
        }
        if self.pane == PANE_USERS {
            self.log_kiosk(m, lift);
        }
    }

    fn draw_wifi(&mut self, g: &mut Group, bottom: i32) {
        let m = g.m;
        let row_h = m.p(34.0);
        let clip = g.s.bounds();
        let (asc, desc) = font::metrics(Face::Regular, m.font);
        let base = |top: i32| top + (row_h + asc - desc) / 2;
        let t = theme::get();
        let st = match &self.wifi {
            None => Err("Checking…".to_string()),
            Some(Err(e)) => Err(e.clone()),
            Some(Ok(st)) => Ok(st.clone()),
        };
        let st = match st {
            Err(e) => {
                // read_wifi capitalised the ctl error, which already names the
                // subsystem; drop the prefix and re-capitalise so the row does
                // not read "Wi-Fi Wifi: ..." and starts like the other rows.
                let e = capital(e.trim_start_matches("Wifi: "));
                fit_rows(g, &[("Wi-Fi".to_string(), e, Some(GREY))]);
                if cfg!(target_arch = "x86_64") {
                    g.note("This computer has no Wi-Fi yet.");
                } else {
                    g.heading("Supported");
                    fit_rows(g, &[row("Raspberry Pi 3 Model B", "built-in Wi-Fi"), row("Raspberry Pi 5", "built-in Wi-Fi")]);
                }
                return;
            }
            Ok(st) => st,
        };
        let connected = st.network.clone();
        let (text, color) = match (&connected, &self.joining.clone().or(st.joining.clone())) {
            (_, Some(n)) => (format!("Connecting to {n}…"), AMBER),
            (Some(_), None) => ("Connected".to_string(), GREEN),
            (None, None) => ("Not connected".to_string(), GREY),
        };
        let rows = if connected.is_some() { 2 } else { 1 };
        let r = Rect::new(g.x, g.y, g.w, row_h * rows);
        g.s.rounded(r, ui::card_radius(m), t.card);
        g.s.rounded_border(r, ui::card_radius(m), 1.0, t.card_border);
        font::draw(g.s, (g.x + m.p(12.0)) as f32, base(g.y), Face::Regular, m.font, "Wi-Fi", t.text, clip);
        let vw = font::measure(Face::Regular, m.font, &text);
        let vx = g.x + g.w - m.p(12.0) - vw;
        font::draw(g.s, vx as f32, base(g.y), Face::Regular, m.font, &text, t.dim, clip);
        g.s.circle((vx - m.p(10.0)) as f32, (g.y + row_h / 2) as f32, m.f(4.0), color);
        if let Some(n) = &connected {
            let top = g.y + row_h;
            g.s.fill(Rect::new(g.x + m.p(12.0), top, g.w - m.p(24.0), 1), t.line);
            let br = button_rect(m, g.x + g.w - m.p(12.0), top, row_h, "Disconnect");
            let shown = ui::ellipsize(Face::Bold, m.font, n, br.x - m.p(40.0) - g.x);
            font::draw(g.s, (g.x + m.p(12.0)) as f32, base(top), Face::Bold, m.font, &shown, t.text, clip);
            button(g.s, m, br, "Disconnect", false);
            self.hits.push((br, Hit::Disconnect));
            let icon = m.f(15.0);
            art::wifi(g.s, (br.x - m.p(18.0)) as f32, (top + row_h / 2) as f32 + icon * 0.42, icon, st.rssi.map_or(3, signal), t.text, t.faint);
        }
        g.y += r.h + m.p(8.0);
        if let Some(e) = &self.error {
            font::draw(g.s, (g.x + m.p(4.0)) as f32, g.y + m.p(10.0), Face::Regular, m.small, &capital(e), RED, clip);
            g.y += m.p(16.0);
        }
        g.y += m.p(6.0);
        let heading_y = g.y;
        g.heading(if connected.is_some() { "Other networks" } else { "Networks" });
        let list: Vec<&Bss> = self.networks.iter().filter(|b| Some(&b.ssid) != connected.as_ref()).collect();
        if self.scanning && !list.is_empty() {
            let s = "Searching…";
            let tw = font::measure(Face::Regular, m.small, s);
            font::draw(g.s, (g.x + g.w - m.p(4.0) - tw) as f32, heading_y + m.p(18.0), Face::Regular, m.small, s, t.dim, clip);
        }
        let footer = m.p(22.0);
        let room = ((bottom - footer - g.y) / row_h).max(1) as usize;
        let extra = usize::from(self.asking.is_some());
        let shown = list.len().min(room.saturating_sub(extra)).max(usize::from(!list.is_empty()));
        let total = if list.is_empty() { 1 } else { shown + extra };
        let r = Rect::new(g.x, g.y, g.w, row_h * total as i32);
        g.s.rounded(r, ui::card_radius(m), t.card);
        g.s.rounded_border(r, ui::card_radius(m), 1.0, t.card_border);
        if list.is_empty() {
            let s = if self.scanning || self.wifi.is_none() { "Searching…" } else { "No networks found" };
            font::draw(g.s, (g.x + m.p(12.0)) as f32, base(g.y), Face::Regular, m.font, s, t.dim, clip);
        }
        let mut top = g.y;
        let mut hits = Vec::new();
        for (i, b) in list.iter().take(shown).enumerate() {
            if i > 0 {
                g.s.fill(Rect::new(g.x + m.p(12.0), top, g.w - m.p(24.0), 1), t.line);
            }
            hits.push((Rect::new(g.x, top, g.w, row_h), Hit::Network(b.ssid.clone())));
            let icon = m.f(15.0);
            let ix = g.x + g.w - m.p(22.0);
            art::wifi(g.s, ix as f32, (top + row_h / 2) as f32 + icon * 0.42, icon, signal(b.rssi), t.text, t.faint);
            let mut right = ix - m.p(18.0);
            if !b.open {
                lock_glyph(g.s, (right - m.p(4.0)) as f32, (top + row_h / 2) as f32, m.f(11.0), t.dim);
                right -= m.p(18.0);
            }
            if self.joining.as_deref() == Some(b.ssid.as_str()) {
                let s = "Connecting…";
                let tw = font::measure(Face::Regular, m.font, s);
                font::draw(g.s, (right - tw) as f32, base(top), Face::Regular, m.font, s, t.dim, clip);
                right -= tw + m.p(8.0);
            }
            let name = ui::ellipsize(Face::Regular, m.font, &b.ssid, right - m.p(8.0) - g.x - m.p(12.0));
            font::draw(g.s, (g.x + m.p(12.0)) as f32, base(top), Face::Regular, m.font, &name, t.text, clip);
            top += row_h;
            if self.asking.as_deref() == Some(b.ssid.as_str()) {
                let join = button_rect(m, g.x + g.w - m.p(12.0), top, row_h, "Join");
                let cancel = button_rect(m, join.x - m.p(8.0), top, row_h, "Cancel");
                button(g.s, m, join, "Join", true);
                button(g.s, m, cancel, "Cancel", false);
                hits.push((join, Hit::Join));
                hits.push((cancel, Hit::Cancel));
                let field = Rect::new(g.x + m.p(12.0), join.y, cancel.x - m.p(12.0) - (g.x + m.p(12.0)), join.h);
                ui::text_field(g.s, m, field, &self.password, &format!("Password for {}", b.ssid), true, true);
                top += row_h;
            }
        }
        self.hits.extend(hits);
        g.y += r.h;
        let foot = format!("{} chip · hardware address {}", st.chip, st.mac);
        font::draw(g.s, (g.x + m.p(4.0)) as f32, bottom - m.p(8.0), Face::Regular, m.small, &foot, t.dim, clip);
    }

    fn note(g: &mut Group, good: bool, text: &str) {
        let m = g.m;
        let clip = g.s.bounds();
        for line in ui::wrap(text, Face::Regular, m.small, g.w - m.p(8.0)) {
            font::draw(g.s, (g.x + m.p(4.0)) as f32, g.y + m.p(11.0), Face::Regular, m.small, &line, if good { GREEN } else { RED }, clip);
            g.y += m.p(15.0);
        }
        g.y += m.p(8.0);
    }

    fn draw_network(&mut self, g: &mut Group) {
        let m = g.m;
        if self.net.is_empty() {
            fit_rows(g, &[row("No network interfaces", "")]);
        }
        let admin = self.me.admin;
        let mut apply_at = None;
        let ifs = self.net.clone();
        for i in ifs.iter().take(3) {
            g.heading(&iface_title(&i.name));
            let global6 = i.addr6.iter().any(|a| !a.starts_with("fe80:"));
            let (status, color) = match (i.up, &i.addr) {
                (true, Some(_)) => ("Connected", rgb(52, 199, 89)),
                (true, None) if global6 => ("Connected", rgb(52, 199, 89)),
                (true, None) => ("Waiting for an address", rgb(255, 204, 0)),
                _ if i.name.starts_with("wlan") => ("Not connected", rgb(255, 69, 58)),
                _ => ("Cable or link down", rgb(255, 69, 58)),
            };
            let editing = self.net_form.as_ref().filter(|f| f.iface == i.name).is_some();
            let manual = i.manual.is_some() || editing;
            let rects = g.card(2);
            g.label(rects[0], "Status", true);
            let vx = g.value(rects[0], status);
            g.s.circle((vx - m.p(10.0)) as f32, (rects[0].y + rects[0].h / 2) as f32, m.f(4.0), color);
            g.label(rects[1], "Configure IPv4", true);
            if admin {
                let seg = Rect::new(rects[1].right() - m.p(12.0) - m.p(200.0), rects[1].y + m.p(5.0), m.p(200.0), rects[1].h - m.p(10.0));
                let parts = ui::segmented(g.s, m, seg, &["Using DHCP", "Manually"], usize::from(manual));
                self.hits.push((parts[0], Hit::NetMode(i.name.clone(), false)));
                self.hits.push((parts[1], Hit::NetMode(i.name.clone(), true)));
            } else {
                g.value(rects[1], if manual { "Manually" } else { "Using DHCP" });
            }
            if editing {
                let rects = g.card(NET_LABELS.len());
                let (fields, focus) = self.net_form.as_ref().map(|f| (f.fields.clone(), f.focus)).unwrap_or_default();
                for (k, (label, r)) in NET_LABELS.iter().zip(rects).enumerate() {
                    g.label(r, label, true);
                    let field = Rect::new(r.x + m.p(150.0), r.y + m.p(5.0), r.w - m.p(162.0), r.h - m.p(10.0));
                    text_field(g, field, &fields[k], k == focus, false);
                    self.hits.push((field, Hit::NetField(k)));
                }
                let row_h = m.p(30.0);
                let ok = button_rect(m, g.x + g.w, g.y, row_h, "Apply");
                let cancel = button_rect(m, ok.x - m.p(8.0), g.y, row_h, "Cancel");
                button(g.s, m, ok, "Apply", true);
                button(g.s, m, cancel, "Cancel", false);
                self.hits.push((ok, Hit::NetApply));
                self.hits.push((cancel, Hit::NetCancel));
                apply_at = Some((ok.x + ok.w / 2, ok.y + ok.h / 2 - if self.full { m.title_h } else { 0 }));
                g.y += row_h + m.p(10.0);
            } else {
                let dash = |s: &str| if s.is_empty() { "—".to_string() } else { s.to_string() };
                fit_rows(g, &[
                    row("IP address", i.addr.as_ref().map_or("—".to_string(), |a| a.0.clone())),
                    row("Subnet mask", i.addr.as_ref().map_or("—".to_string(), |a| mask_text(a.1))),
                    row("Router", dash(&i.gateway)),
                    row("DNS", dash(&i.dns)),
                ]);
            }
            if let Some((good, text)) = self.net_note.clone().filter(|_| editing || self.net_form.is_none()) {
                Self::note(g, good, &text);
            }
            if !i.addr6.is_empty() || !i.dns6.is_empty() {
                let mut rows: Vec<_> = i.addr6.iter().take(3).map(|a| row(if a.starts_with("fe80:") { "Link-local IPv6" } else { "IPv6 address" }, a.clone())).collect();
                if !i.dns6.is_empty() {
                    rows.push(row("IPv6 DNS", i.dns6.clone()));
                }
                fit_rows(g, &rows);
            }
            if !i.speed.is_empty() {
                fit_rows(g, &[row("Speed", i.speed.clone())]);
            }
            fit_rows(g, &[row("Hardware address", i.mac.clone()), row("Received / sent", format!("{} / {}", human(i.rx), human(i.tx)))]);
        }
        if !admin {
            g.note("Only an administrator can change how this computer gets its address.");
        }
        // Screen Sharing beside Remote Login: it comes first, so its rows
        // reach the top of the pane where the hand can find them.
        self.draw_screen(g);
        self.draw_remote(g);
        self.draw_firewall(g);
        if let Some((x, y)) = apply_at
            && let Some(f) = self.net_form.as_mut()
            && !f.logged
        {
            f.logged = true;
            println!("settings: network apply at {x} {y}");
        }
    }

    fn firewall_row(&mut self, g: &mut Group, r: Rect, on: bool, hit: Hit) {
        let m = g.m;
        let admin = self.me.admin;
        ui::toggle(g.s, m, ui::toggle_rect(m, r), on, admin);
        if admin {
            self.hits.push((r, hit));
        }
    }

    fn draw_firewall(&mut self, g: &mut Group) {
        let m = g.m;
        let fw = self.fw.clone();
        g.heading("Firewall");
        let r = g.card(1)[0];
        g.label(r, "Firewall", true);
        self.firewall_row(g, r, fw.enabled, Hit::Firewall("enabled"));
        g.note(if fw.enabled {
            "Incoming connections are blocked, except to the services allowed below. Replies to connections this computer makes, DHCP, IPv6 router and neighbour messages and local connections always get through."
        } else {
            "The firewall is off. Turn it on to block incoming connections to this computer, except to the services you allow."
        });
        if fw.enabled {
            let r = g.card(1)[0];
            g.label(r, "Block all incoming connections", true);
            self.firewall_row(g, r, fw.block_all, Hit::Firewall("blockall"));
            g.note("Blocks every incoming connection, even to the services below, except what basic network services need, such as DHCP and Bonjour.");
            if !fw.services.is_empty() {
                let heights: Vec<i32> = fw.services.iter().map(|_| m.p(46.0)).collect();
                let rows = g.card_rows(&heights);
                for (s, r) in fw.services.iter().zip(rows) {
                    let allowed = s.allow && !fw.block_all;
                    g.label2(r, &s.name, &format!("{} · {}", s.port, if allowed { "Allow incoming connections" } else { "Block incoming connections" }));
                    self.firewall_row(g, r, s.allow, Hit::FirewallAllow(s.spec.clone()));
                }
            }
            let r = g.card(1)[0];
            g.label(r, "Enable stealth mode", true);
            self.firewall_row(g, r, fw.stealth, Hit::Firewall("stealth"));
            g.note("This computer does not answer pings, or connection attempts to ports that nothing is listening on.");
        }
        if let Some(e) = self.fw_note.clone() {
            Self::note(g, false, &e);
        }
        if !self.me.admin {
            g.note("Only an administrator can change the firewall.");
        }
    }

    fn draw_users(&mut self, g: &mut Group) {
        let m = g.m;
        let admin = self.me.admin;
        let clip = g.s.bounds();
        let heights: Vec<i32> = self.users.list.iter().map(|_| m.p(56.0)).collect();
        let rows = g.card_rows(&heights);
        for (a, r) in self.users.list.iter().zip(rows) {
            let av = art::avatar(m.p(36.0), &a.name);
            g.s.blit(&av, r.x + m.p(12.0), r.y + (r.h - av.h) / 2, clip);
            let tx = r.x + m.p(60.0);
            let is_admin = a.uid == 0;
            let own = self.me.name == a.name;
            let role = if is_admin { "Administrator" } else { "Standard" };
            let you = if own { " · you" } else { "" };
            let mut right = r.right() - m.p(12.0);
            if admin && !own && !is_admin {
                let del = button_rect(m, right, r.y, r.h, "Delete…");
                button(g.s, m, del, "Delete…", false);
                self.hits.push((del, Hit::UserDelete(a.name.clone())));
                right = del.x - m.p(8.0);
            }
            if own || admin {
                let text = if own { "Change Password…" } else { "Reset Password…" };
                let b = button_rect(m, right, r.y, r.h, text);
                button(g.s, m, b, text, false);
                self.hits.push((b, Hit::UserPassword(a.name.clone())));
                right = b.x - m.p(8.0);
            }
            let room = right - m.p(4.0) - tx;
            font::draw(g.s, tx as f32, r.y + m.p(24.0), Face::Bold, m.font, &ui::ellipsize(Face::Bold, m.font, &a.name, room), theme::get().text, clip);
            let sub = format!("{role}{you} · uid {} · {}", a.uid, a.home);
            font::draw(g.s, tx as f32, r.y + m.p(41.0), Face::Regular, m.small, &ui::ellipsize(Face::Regular, m.small, &sub, room), theme::get().dim, clip);
        }
        if admin && self.form.is_none() {
            let row_h = m.p(30.0);
            let add = button_rect(m, g.x + g.w, g.y, row_h, "Add User…");
            button(g.s, m, add, "Add User…", false);
            self.hits.push((add, Hit::UserAdd));
            g.y += row_h + m.p(10.0);
        }
        if let Some(f) = &self.form {
            let title = match &f.task {
                UserTask::Password { name, own: true } => format!("Change the password for {name}"),
                UserTask::Password { name, own: false } => format!("Set a new password for {name}"),
                UserTask::Add => "New user".to_string(),
                UserTask::Delete(name) => format!("Delete {name}?"),
            };
            g.heading(&title);
            let labels = f.labels();
            if labels.is_empty() {
                g.note(&format!("The account is removed. Their home folder stays on the {CARD}, so nothing in it is lost."));
            } else {
                let rects = g.card(labels.len());
                for (i, (label, r)) in labels.iter().zip(rects).enumerate() {
                    g.label(r, label, true);
                    let field = Rect::new(r.x + m.p(150.0), r.y + m.p(5.0), r.w - m.p(162.0), r.h - m.p(10.0));
                    text_field(g, field, &f.fields[i], i == f.focus, f.secret(i));
                    self.hits.push((field, Hit::UserField(i)));
                }
            }
            let row_h = m.p(30.0);
            let ok_text = match f.task {
                UserTask::Password { .. } => "Change Password",
                UserTask::Add => "Add User",
                UserTask::Delete(_) => "Delete",
            };
            let ok = button_rect(m, g.x + g.w, g.y, row_h, ok_text);
            let cancel = button_rect(m, ok.x - m.p(8.0), g.y, row_h, "Cancel");
            button(g.s, m, ok, ok_text, true);
            button(g.s, m, cancel, "Cancel", false);
            self.hits.push((ok, Hit::UserOk));
            self.hits.push((cancel, Hit::UserCancel));
            g.y += row_h + m.p(10.0);
        }
        if let Some((good, text)) = self.users_note.clone() {
            Self::note(g, good, &text);
        }
        self.draw_login_items(g);
        self.draw_kiosk(g);
        let saving = if self.users.can_save {
            format!("Users and passwords are kept on the {CARD} in bramble/accounts. To go back to the accounts built into the kernel, delete that file on another computer.")
        } else {
            format!("There is no {CARD}, so changes to users last until the next restart.")
        };
        g.note(&saving);
        if !admin {
            g.note("Log in as root to add or delete users.");
        }
    }

    fn login_item(&mut self, verb: &str, path: &str) {
        let title = self.users.apps.iter().chain(&self.users.items).find(|(p, _)| p == path).map_or_else(|| file_name(path).to_string(), |(_, t)| t.clone());
        self.users_note = match reply(&ctl(&format!("loginitem {verb} {path}"))) {
            Reply::Ok(_) if verb == "add" => Some((true, format!("{title} will open when you log in."))),
            Reply::Ok(_) => Some((true, format!("{title} will no longer open when you log in."))),
            Reply::Error(why) | Reply::Retry(why) => Some((false, capital(&why))),
            Reply::Pending => None,
        };
        println!("settings: login item {verb} {path}");
        self.choosing = false;
        (self.users.items, self.users.apps) = read_login_items();
        self.shown_logged = false;
    }

    fn draw_login_items(&mut self, g: &mut Group) {
        let m = g.m;
        g.heading("Login items");
        g.note("These apps open in their own windows each time you log in to the desktop.");
        let items = self.users.items.clone();
        let rows = g.card(items.len().max(1));
        if items.is_empty() {
            g.label(rows[0], "No apps open at login", false);
        }
        for ((path, title), r) in items.iter().zip(rows) {
            g.label(r, title, true);
            let b = button_rect(m, r.right() - m.p(12.0), r.y, r.h, "Remove");
            button(g.s, m, b, "Remove", false);
            self.hits.push((b, Hit::LoginItemRemove(path.clone())));
        }
        let row_h = m.p(30.0);
        let text = if self.choosing { "Done" } else { "Add Login Item…" };
        let add = button_rect(m, g.x + g.w, g.y, row_h, text);
        button(g.s, m, add, text, false);
        self.hits.push((add, Hit::LoginItemAdd));
        g.y += row_h + m.p(10.0);
        if !self.choosing {
            return;
        }
        let choices: Vec<(String, String)> = self.users.apps.iter().filter(|(p, _)| !items.iter().any(|(q, _)| q == p)).cloned().collect();
        if choices.is_empty() {
            g.note("Every app with windows already opens at login.");
            return;
        }
        let (mut x, gap) = (g.x, m.p(8.0));
        let h = m.p(26.0);
        for (path, title) in choices {
            let w = font::measure(Face::Regular, m.font, &title) + m.p(24.0);
            if x + w > g.x + g.w && x > g.x {
                x = g.x;
                g.y += h + gap;
            }
            let r = Rect::new(x, g.y, w, h);
            button(g.s, m, r, &title, false);
            self.hits.push((r, Hit::LoginItemPick(path)));
            x += w + gap;
        }
        g.y += h + m.p(14.0);
    }

    fn usage_bar(g: &mut Group, r: Rect, used: u64, total: u64) {
        g.s.rounded(r, r.h as f32 / 2.0, theme::get().track);
        if total > 0 && used > 0 {
            let w = ((r.w as u64 * used.min(total)) / total).max(r.h as u64) as i32;
            let full = used * 100 / total > 90;
            g.s.rounded(Rect::new(r.x, r.y, w, r.h), r.h as f32 / 2.0, if full { RED } else { theme::accent() });
        }
    }

    fn draw_storage(&mut self, g: &mut Group) {
        let m = g.m;
        let (used, quota) = (self.disks.used, self.disks.quota);
        let card = self.disks.volumes.iter().find(|v| v.system).cloned();

        // Built-in: the memory disk, the system disk, and every other
        // non-removable disk, shown whether or not it carries a file system,
        // the same list and the same split Disk Utility makes.
        let mut built_in: Vec<(String, String, u64, u64, Option<usize>)> =
            vec![("Bramble".to_string(), format!("Memory disk · {} of {} used · cleared at restart", human(used), human(quota)), used, quota, None)];
        let mut rest: Vec<&Disk> = Vec::new();
        for d in &self.disks.disks {
            if !external(d) {
                rest.push(d);
            }
        }
        // The system disk leads, the others follow in the block registry's order.
        rest.sort_by_key(|d| !card.as_ref().is_some_and(|c| c.device == d.name));
        for d in rest {
            let vols: Vec<&Volume> = self.disks.volumes.iter().filter(|v| v.device == d.name).collect();
            if let Some(c) = vols.iter().find(|v| v.system) {
                let title = if cfg!(target_arch = "x86_64") { "Disk" } else { "SD card" };
                let name = if c.model.is_empty() { title.to_string() } else { format!("{title} {}", c.model) };
                built_in.push(system_row(name, c));
            } else if let Some(v) = vols.first() {
                let mut sub = format!("{} · {} available of {}", v.kind, human(v.free), human(v.total));
                if !v.model.is_empty() {
                    sub = format!("{} · {sub}", v.model);
                }
                built_in.push((v.name.clone(), sub, v.total.saturating_sub(v.free), v.total, Some(v.id)));
            } else {
                let name = if d.model.is_empty() { d.name.clone() } else { d.model.clone() };
                let raw = human(d.blocks.saturating_mul(d.block_size));
                built_in.push((name, format!("{} · No file system Bramble can read", raw), 0, 0, None));
            }
        }
        g.heading("Built-in");
        let rows = g.card_rows(&vec![m.p(62.0); built_in.len()]);
        let icon = art::drive_icon(m.p(36.0), false);
        for (r, (name, sub, used, total, _)) in rows.into_iter().zip(&built_in) {
            let clip = g.s.bounds();
            g.s.blit(&icon, r.x + m.p(10.0), r.y + (r.h - icon.h) / 2, clip);
            let tx = r.x + m.p(56.0);
            font::draw(g.s, tx as f32, r.y + m.p(20.0), Face::Bold, m.font, &name, theme::get().text, clip);
            let sub = ui::ellipsize(Face::Regular, m.small, &sub, r.right() - m.p(14.0) - tx);
            font::draw(g.s, tx as f32, r.y + m.p(36.0), Face::Regular, m.small, &sub, theme::get().dim, clip);
            if *total > 0 {
                Self::usage_bar(g, Rect::new(tx, r.y + m.p(45.0), r.right() - m.p(14.0) - tx, m.p(6.0)), *used, *total);
            }
        }
        if card.is_none() {
            g.note(&format!("Bramble did not find its {CARD}, so your settings and the files in your home folder last only until restart."));
        }

        // External disks: every removable disk that is not the system volume,
        // one card per disk, with its volumes beneath the capacity bar.
        let externals: Vec<&Disk> = self.disks.disks.iter().filter(|d| external(d)).collect();
        // A network share is a volume that sits on none of the disks.
        let shares: Vec<&Volume> = self.disks.volumes.iter().filter(|v| !v.system && !self.disks.disks.iter().any(|d| d.name == v.device)).collect();
        g.heading(if shares.is_empty() { "External disks" } else { "External disks and network shares" });
        if externals.is_empty() && shares.is_empty() {
            let r = g.card(1)[0];
            g.label(r, "No external disks connected", false);
            g.note("Connect a USB drive. It opens in Files and shows on the desktop. Eject it here or in Files before you pull it out.");
        } else {
            let mut rows: Vec<(String, String, u64, u64, Option<usize>)> = Vec::new();
            for d in externals {
                let vols: Vec<&Volume> = self.disks.volumes.iter().filter(|v| v.device == d.name && !v.system).collect();
                if let Some(c) = self.disks.volumes.iter().find(|v| v.device == d.name && v.system) {
                    // The stick this system started from. It has no Eject button:
                    // everything that is open reads its files.
                    let name = if d.model.is_empty() { d.name.clone() } else { d.model.clone() };
                    let (name, sub, used, total, _) = system_row(name, c);
                    rows.push((name, sub, used, total, None));
                } else if vols.is_empty() {
                    // The disk is there but nothing on it is mounted: say so
                    // instead of letting the pane pretend the disk is absent.
                    let name = if d.model.is_empty() { d.name.clone() } else { d.model.clone() };
                    let raw = human(d.blocks.saturating_mul(d.block_size));
                    rows.push((name, format!("{} · No file system Bramble can read", raw), 0, 0, None));
                    continue;
                }
                rows.extend(vols.into_iter().map(volume_row));
            }
            rows.extend(shares.into_iter().map(volume_row));
            let heights: Vec<i32> = rows.iter().map(|_| m.p(66.0)).collect();
            let card_rows = g.card_rows(&heights);
            let icon = art::drive_icon(m.p(36.0), true);
            for ((name, sub, used, total, vol), r) in rows.iter().zip(card_rows) {
                let clip = g.s.bounds();
                g.s.blit(&icon, r.x + m.p(10.0), r.y + (r.h - icon.h) / 2, clip);
                let tx = r.x + m.p(56.0);
                let has_eject = vol.is_some();
                let br = button_rect(m, r.right() - m.p(12.0), r.y, m.p(40.0), "Eject");
                if has_eject {
                    button(g.s, m, br, "Eject", false);
                    self.hits.push((br, Hit::Eject(vol.unwrap())));
                }
                let room = if has_eject { br.x - tx - m.p(10.0) } else { r.right() - m.p(14.0) - tx };
                let name = ui::ellipsize(Face::Bold, m.font, name, room);
                font::draw(g.s, tx as f32, r.y + m.p(21.0), Face::Bold, m.font, &name, theme::get().text, clip);
                let sub = ui::ellipsize(Face::Regular, m.small, sub, room);
                font::draw(g.s, tx as f32, r.y + m.p(37.0), Face::Regular, m.small, &sub, theme::get().dim, clip);
                if *total > 0 {
                    Self::usage_bar(g, Rect::new(tx, r.y + m.p(47.0), r.right() - m.p(14.0) - tx, m.p(6.0)), *used, *total);
                }
            }
        }
        if let Some(e) = &self.storage_error {
            let clip = g.s.bounds();
            font::draw(g.s, (g.x + m.p(4.0)) as f32, g.y + m.p(10.0), Face::Regular, m.small, e, RED, clip);
            g.y += m.p(20.0);
        }
    }

    fn draw_time(&mut self, g: &mut Group, p: &Prefs) {
        let m = g.m;
        let utc = now_seconds();
        let (off, abbr) = self.zone_now(&p.zone, utc).unwrap_or((0, String::from("UTC")));
        let c = date::civil((utc as i64 + off as i64).max(0) as u64);
        let clip = g.s.bounds();
        let top = m.toolbar_h + m.p(14.0);
        let t = theme::get();
        font::draw(g.s, (g.x + m.p(4.0)) as f32, g.y + m.p(34.0), Face::Bold, m.f(34.0), &hhmm(utc, off, p.clock_24h), t.text, clip);
        let date = format!("{} {} {} {} · {abbr}", DAY_NAMES[c.weekday], c.day, MONTH_NAMES[(c.month - 1) as usize], c.year);
        font::draw(g.s, (g.x + m.p(4.0)) as f32, g.y + m.p(56.0), Face::Regular, m.font, &date, t.dim, clip);
        g.y += m.p(72.0);
        let rows = g.card(3);
        g.label(rows[0], "24-hour time", true);
        let tr = ui::toggle_rect(m, rows[0]);
        ui::toggle(g.s, m, tr, p.clock_24h, true);
        self.hits.push((tr.grow(m.p(4.0)), Hit::Switch(Switch::Clock24)));
        g.label(rows[1], "Show the date in the menu bar", true);
        let tr = ui::toggle_rect(m, rows[1]);
        ui::toggle(g.s, m, tr, p.show_date, true);
        self.hits.push((tr.grow(m.p(4.0)), Hit::Switch(Switch::ShowDate)));
        g.label(rows[2], "Time zone", true);
        let (asc, desc) = font::metrics(Face::Regular, m.font);
        let place = places::find(&self.places, &p.zone);
        let (label, city, fixed) = place.map_or_else(|| (p.zone.clone(), p.zone.clone(), p.zone == "UTC"), |z| (z.label(), z.city.clone(), z.fixed()));
        let text = if fixed {
            label
        } else if abbr.starts_with(['+', '-']) {
            format!("{label} ({})", places::fixed_label(off))
        } else {
            format!("{label} · {abbr} ({})", places::fixed_label(off))
        };
        let room = rows[2].w - m.p(36.0) - font::measure(Face::Regular, m.font, "Time zone");
        g.value(rows[2], &ui::ellipsize(Face::Regular, m.font, &text, room));
        match self.zone_tz(&p.zone) {
            Some(tz) => g.note(&summer_note(&city, fixed, &tz, utc, p.clock_24h)),
            None => g.note(&format!("The time zone files are missing from {ZONEINFO}, so Bramble uses UTC.")),
        }
        g.heading("Set the clock");
        let rows = g.card(3);
        for (i, (label, step)) in [("Day", 86_400i64), ("Hour", 3_600), ("Minute", 60)].iter().enumerate() {
            g.label(rows[i], label, true);
            let (minus, plus) = stepper(g, rows[i]);
            self.hits.push((minus, Hit::Clock(-step)));
            self.hits.push((plus, Hit::Clock(*step)));
        }
        let from = value(&self.about, "sntp");
        let note = if from.is_empty() {
            format!(
                "When Bramble is online it sets the time from {}. Until then it uses the last time it saw. You can also set the clock here or with the date command in Terminal.",
                value(&self.about, "sntp_default")
            )
        } else {
            format!("Bramble set the time from {from} and checks it again every 6 hours while it is online.")
        };
        g.note(&note);
        let heading_at = g.y + self.scroll - top;
        g.heading("Choose a time zone");
        let row_h = m.p(34.0);
        let r = g.card_rows(&[row_h])[0];
        let clear = (!self.zone_query.is_empty()).then(|| button_rect(m, r.right() - m.p(10.0), r.y, row_h, "Clear"));
        let field = Rect::new(r.x + m.p(10.0), r.y + m.p(5.0), clear.map_or(r.right() - m.p(10.0), |b| b.x - m.p(8.0)) - r.x - m.p(10.0), r.h - m.p(10.0));
        ui::text_field(g.s, m, field, &self.zone_query, "Type a city, country or region", !self.searching, false);
        if let Some(b) = clear {
            button(g.s, m, b, "Clear", false);
            self.hits.push((b, Hit::ZoneClear));
        }
        let list = places::search(&self.places, &self.zone_query);
        if self.zone_sel.is_some_and(|i| i >= list.len()) {
            self.zone_sel = list.len().checked_sub(1);
        }
        if list.is_empty() {
            g.note("No place matches. Try another spelling or the country's name, or clear the search.");
            self.follow = Some((heading_at, g.y + self.scroll - top));
            return;
        }
        let searching = !self.zone_query.is_empty();
        let mut index = 0;
        let mut follow = None;
        let groups: Vec<(&str, Vec<&Place>)> = if searching {
            vec![("", list)]
        } else {
            places::REGIONS.iter().map(|r| (*r, list.iter().copied().filter(|z| z.region == *r).collect::<Vec<_>>())).filter(|(_, v)| !v.is_empty()).collect()
        };
        for (region, zones) in groups {
            if !region.is_empty() {
                g.heading(region);
            }
            let rects = g.card_rows(&vec![row_h; zones.len()]);
            for (z, r) in zones.iter().zip(rects.iter()) {
                let chosen = p.zone == z.id;
                if self.zone_sel == Some(index) {
                    g.s.rounded(r.grow(-m.p(3.0)), m.f(6.0), with_alpha(theme::accent(), 70));
                    follow = Some((r.y + self.scroll - top, r.bottom() + self.scroll - top));
                }
                self.hits.push((*r, Hit::ZonePick(z.id.clone())));
                index += 1;
                if r.bottom() < 0 || r.y > clip.h {
                    continue;
                }
                let base = r.y + (r.h + asc - desc) / 2;
                if chosen {
                    font::draw(g.s, (r.x + m.p(12.0)) as f32, base, Face::Bold, m.font, "✓", theme::accent(), clip);
                }
                let end = font::draw(g.s, (r.x + m.p(30.0)) as f32, base, if chosen { Face::Bold } else { Face::Regular }, m.font, &z.city, t.text, clip);
                let right = match self.zone_now(&z.id, utc) {
                    Some((o, a)) if a.starts_with(['+', '-']) || z.fixed() => hhmm(utc, o, p.clock_24h),
                    Some((o, a)) => format!("{}  {a}", hhmm(utc, o, p.clock_24h)),
                    None => String::new(),
                };
                let rx = r.right() - m.p(12.0) - font::measure(Face::Regular, m.font, &right);
                font::draw(g.s, rx as f32, base, Face::Regular, m.font, &right, t.dim, clip);
                let country = if z.detail.is_empty() { z.country.clone() } else { format!("{} · {}", z.country, z.detail) };
                if z.country != z.city {
                    let cx = end as i32 + m.p(8.0);
                    let country = ui::ellipsize(Face::Regular, m.small, &country, rx - m.p(12.0) - cx);
                    font::draw(g.s, cx as f32, base, Face::Regular, m.small, &country, t.dim, clip);
                }
            }
        }
        self.follow = follow.or(searching.then_some((heading_at, heading_at + row_h * 5)));
    }

    fn draw_appearance(&mut self, g: &mut Group, p: &Prefs) {
        let m = g.m;
        g.heading("Light or dark");
        let tile_w = m.p(96.0);
        let tile_h = m.p(62.0);
        let rows = g.card_rows(&[tile_h + m.p(48.0)]);
        let r = rows[0];
        let gap = ((r.w - 3 * tile_w) / 4).max(m.p(8.0));
        let clip = g.s.bounds();
        for (i, name) in ["Light", "Dark", "Auto"].iter().enumerate() {
            let tr = Rect::new(r.x + gap + i as i32 * (tile_w + gap), r.y + m.p(14.0), tile_w, tile_h);
            let paint = |s: &mut Surface, area: Rect, pal: &theme::Palette| {
                let win = Rect::new(tr.x + m.p(10.0), tr.y + m.p(10.0), tr.w - m.p(20.0), tr.h - m.p(18.0));
                // Every fill is a rounded shape clipped to `area`: square
                // fills show their corners through the tile's rounded
                // border. For Auto, the clip is the half, so the outer
                // corners follow the border while the seam stays a hard line.
                s.rounded_in(tr, m.f(6.0), pal.window, area);
                s.rounded_in(win, m.f(3.0), pal.card, area);
                s.rounded_in(Rect::new(win.x, win.y, win.w, m.p(8.0)), m.f(3.0), pal.title, area);
                s.fill(Rect::new(win.x + m.p(6.0), win.y + m.p(16.0), win.w / 2, m.p(3.0)).intersect(&area), pal.text);
                s.fill(Rect::new(win.x + m.p(6.0), win.y + m.p(24.0), win.w / 3, m.p(3.0)).intersect(&area), pal.dim);
                s.fill(Rect::new(win.x + m.p(6.0), win.y + m.p(32.0), win.w / 4, m.p(5.0)).intersect(&area), theme::accent());
            };
            match i {
                0 => paint(g.s, tr, &theme::LIGHT),
                1 => paint(g.s, tr, &theme::DARK),
                _ => {
                    paint(g.s, Rect::new(tr.x, tr.y, tr.w / 2, tr.h), &theme::LIGHT);
                    paint(g.s, Rect::new(tr.x + tr.w / 2, tr.y, tr.w - tr.w / 2, tr.h), &theme::DARK);
                }
            }
            g.s.rounded_border(tr, m.f(6.0), 1.0, if theme::get().dark { rgba(255, 255, 255, 30) } else { rgba(0, 0, 0, 26) });
            if p.appearance == i as u8 {
                ring(g.s, m, tr, m.f(6.0));
            }
            draw_centered(g.s, tr.x + tr.w / 2, tr.bottom() + m.p(20.0), Face::Regular, m.small, name, theme::get().text, clip);
            self.hits.push((Rect::new(tr.x, tr.y, tr.w, tr.h + m.p(26.0)), Hit::Mode(i as u8)));
        }
        if p.appearance == 2 {
            g.note("Auto uses Dark from 7 pm to 7 am, in your time zone.");
        }
        g.heading("Style");
        let styles = [
            ("Classic", "The desktop as it has always been drawn: frosted bands, flat panels, solid windows.", 0u8),
            ("Liquid Glass", "Surfaces become sheets of glass that gather, bend and refract what is behind them.", 1),
        ];
        // The card has the height of the Light-or-dark card's layout: picture,
        // caption, then the card ends, then the explanation. r is the card's
        // rect and g.y has already moved past it when the captions are drawn;
        // the card must reach the caption's descenders, which means the same
        // tile_h + 48 as the Light-or-dark card above.
        let rows = g.card_rows(&[tile_h + m.p(48.0)]);
        let r = rows[0];
        let mut marks = Vec::new();
        // One pair of pictures, both of the wallpaper on the desktop, one in
        // each material. They cost a redraw of both when the wallpaper or the
        // size changes, which is what the wallpaper pane already does. The
        // thumbnail is tile_h + 4 tall: a picture of the desktop, not of the
        // Style card, its top and bottom corners alike.
        let tw_thumb = tile_w + m.p(16.0);
        let key = (format!("{}|{}", p.wall, p.appearance), tw_thumb, tile_h + m.p(4.0));
        if self.style_thumb.is_none() || self.style_key != key {
            self.style_key = key.clone();
            self.style_thumb = Some(styles.iter().map(|(_, _, k)| style_thumb(*k, &p.wall, key.1, key.2)).collect::<Vec<_>>());
        }
        let gap = ((r.w - 2 * tw_thumb) / 3).max(m.p(10.0));
        for (i, (name, note, kind)) in styles.iter().enumerate() {
            let tr = Rect::new(r.x + gap + i as i32 * (tw_thumb + gap), r.y + m.p(14.0), tw_thumb, tile_h + m.p(4.0));
            if let Some(t) = self.style_thumb.as_ref().and_then(|t| t.get(i)) {
                g.s.blit(t, tr.x, tr.y, g.s.bounds());
            }
            g.s.rounded_border(tr, m.f(8.0), 1.0, if theme::get().dark { rgba(255, 255, 255, 30) } else { rgba(0, 0, 0, 26) });
            if p.style == *kind {
                ring(g.s, m, tr, m.f(8.0));
            }
            // Caption inside the card, as on the Light-or-dark card: the card
            // is tile_h + 48 tall, the picture starts 14 down, and the caption
            // sits below it with the same 20 px baseline as its neighbour.
            draw_centered(g.s, tr.x + tr.w / 2, tr.bottom() + m.p(20.0), Face::Regular, m.small, name, theme::get().text, g.s.bounds());
            marks.push((Rect::new(tr.x, tr.y, tr.w, tr.h + m.p(22.0)), *kind));
            let _ = note;
        }
        for (r, kind) in marks {
            self.hits.push((r, Hit::Style(kind)));
        }
        g.note(if p.style == 1 { "Sheets of glass: the bar, the Dock, menus, tiles, Spotlight and the Apps view all take their colour and their shape from what is behind them." } else { "Classic is the default. Everything keeps the flat fills and the frosted bands it has always had." });
        g.heading("Accent colour");
        let rows = g.card_rows(&[m.p(70.0)]);
        let r = rows[0];
        let n = ACCENTS.len() as i32;
        let gap = ((r.w - m.p(40.0)) / n).min(m.p(44.0));
        let x0 = r.x + m.p(20.0) + gap / 2;
        let cy = r.y + m.p(28.0);
        for (i, (name, c)) in ACCENTS.iter().enumerate() {
            let cx = x0 + i as i32 * gap;
            g.s.circle(cx as f32, cy as f32, m.f(10.0), mix(*c, rgb(0, 0, 0), 30));
            g.s.circle(cx as f32, cy as f32, m.f(9.0), *c);
            if i == p.accent {
                g.s.circle(cx as f32, cy as f32, m.f(3.5), rgb(255, 255, 255));
                draw_centered(g.s, cx, r.y + m.p(56.0), Face::Regular, m.small, name, theme::get().dim, clip);
            }
            self.hits.push((Rect::new(cx - gap / 2, r.y, gap, r.h), Hit::Accent(i)));
        }
        g.heading("Preview");
        let rows = g.card_rows(&[m.p(56.0)]);
        let r = rows[0];
        let b = Rect::new(r.x + m.p(14.0), r.y + (r.h - m.p(24.0)) / 2, m.p(110.0), m.p(24.0));
        button(g.s, m, b, "Default", true);
        let t = Rect::new(b.right() + m.p(18.0), r.y + (r.h - m.p(20.0)) / 2, m.p(34.0), m.p(20.0));
        ui::toggle(g.s, m, t, true, true);
        let track = Rect::new(t.right() + m.p(22.0), r.y + r.h / 2 - m.p(2.0), (r.right() - m.p(24.0) - t.right() - m.p(22.0)).max(m.p(40.0)), m.p(4.0));
        ui::slider(g.s, m, track, 0.62, None, true);
        g.note("Buttons, switches, sliders, selected items and menus use the accent colour.");
    }

    #[allow(clippy::too_many_arguments)]
    fn slider_row(&mut self, g: &mut Group, r: Rect, label: &str, pref: Pref, value: f32, ends: (&str, &str), enabled: bool) {
        let m = g.m;
        let lw = font::measure(Face::Regular, m.font, label);
        g.label(Rect::new(r.x, r.y, r.w, r.h - m.p(10.0)), label, enabled);
        let track = ui::slider_track(m, Rect::new(r.x, r.y, r.w, r.h - m.p(12.0)), (r.x + m.p(30.0) + lw).max(r.x + r.w * 2 / 5));
        ui::slider(g.s, m, track, value, Some(ends), enabled);
        if enabled {
            self.hits.push((Rect::new(track.x - m.p(10.0), track.y - m.p(12.0), track.w + m.p(20.0), track.h + m.p(24.0)), Hit::Slider(pref, track)));
        }
    }

    fn switch_row(&mut self, g: &mut Group, r: Rect, label: &str, sw: Switch, on: bool) {
        let m = g.m;
        g.label(r, label, true);
        let t = ui::toggle_rect(m, r);
        ui::toggle(g.s, m, t, on, true);
        self.hits.push((Rect::new(r.x, r.y, r.w, r.h), Hit::Switch(sw)));
    }

    fn draw_dock(&mut self, g: &mut Group, p: &Prefs) {
        let m = g.m;
        g.heading("Dock");
        let (sl, row) = (m.p(50.0), m.p(36.0));
        let rows = g.card_rows(&[sl, row, sl, row]);
        self.slider_row(g, rows[0], "Size", Pref::DockSize, p.dock_size, ("Small", "Large"), true);
        self.switch_row(g, rows[1], "Magnification", Switch::Magnify, p.magnify);
        self.slider_row(g, rows[2], "Magnified size", Pref::MagnifySize, p.magnify_size, ("Small", "Large"), p.magnify);
        self.switch_row(g, rows[3], "Show dots under open applications", Switch::Indicators, p.indicators);
        g.heading("Desktop");
        let rows = g.card(1);
        self.switch_row(g, rows[0], "Show external disks on the desktop", Switch::Drives, p.show_drives);
    }

    fn draw_keyboard(&mut self, g: &mut Group, p: &Prefs) {
        let m = g.m;
        let clip = g.s.bounds();
        let (asc, desc) = font::metrics(Face::Regular, m.font);
        let sl = m.p(50.0);
        let rows = g.card_rows(&[sl, sl]);
        self.slider_row(g, rows[0], "Key repeat rate", Pref::RepeatRate, p.repeat_rate, ("Slow", "Fast"), true);
        self.slider_row(g, rows[1], "Delay until repeat", Pref::RepeatDelay, p.repeat_delay, ("Long", "Short"), true);
        g.heading("Keyboard layout");
        let rects = g.card_rows(&[m.p(44.0); LAYOUTS.len()]);
        for ((l, r), sub) in LAYOUTS.iter().zip(rects).zip(LAYOUT_NOTES) {
            if *l == p.layout {
                font::draw(g.s, (r.right() - m.p(26.0)) as f32, r.y + (r.h + asc - desc) / 2, Face::Bold, m.font, "✓", theme::accent(), clip);
            }
            g.label2(r, l.name(), sub);
            self.hits.push((r, Hit::Layout(l.index())));
        }
        g.heading(&format!("Special characters in {}", p.layout.name()));
        let summary: Vec<(String, String, Option<u32>)> = p.layout.summary().iter().map(|(k, v)| row(k, *v)).collect();
        fit_rows(g, &summary);
        g.note(if p.layout.both_alts() {
            "Either Option (Alt) key types these. With other keys Option still works as Alt, for shortcuts in Terminal apps."
        } else {
            "Only the right Alt key (AltGr) types these; the left Alt key does not."
        });
        g.heading("Try it");
        let r = g.card_rows(&[m.p(34.0)])[0];
        let field = Rect::new(r.x + m.p(10.0), r.y + m.p(5.0), r.w - m.p(20.0), r.h - m.p(10.0));
        ui::text_field(g.s, m, field, &self.try_text, "Type here to try the layout", !self.searching, false);
        g.heading("Keyboard shortcuts");
        fit_rows(g, &[
            row("New window", "⌘N"),
            row("Close window", "⌘W"),
            row("Quit application", "⌘Q"),
            row("Switch window", "⌘`"),
            row("System Settings", "⌘,"),
            row("Log out", "⇧⌘Q"),
            row("Copy and paste", "⌘C  ⌘V"),
            row("Files: icons or list", "⌘1  ⌘2"),
            row("Files: delete", "⌘⌫"),
            row("Files: new folder", "⇧⌘N"),
        ]);
        g.note("The Command key is the Windows key on most PC keyboards. Control+Shift also works.");
    }

    fn draw_mouse(&mut self, g: &mut Group, p: &Prefs) {
        let m = g.m;
        let sl = m.p(50.0);
        let rows = g.card_rows(&[sl, m.p(48.0), sl]);
        self.slider_row(g, rows[0], "Tracking speed", Pref::Tracking, p.tracking, ("Slow", "Fast"), true);
        g.label2(rows[1], "Natural scrolling", "Content follows the wheel");
        let t = ui::toggle_rect(m, rows[1]);
        ui::toggle(g.s, m, t, p.natural, true);
        self.hits.push((rows[1], Hit::Switch(Switch::Natural)));
        self.slider_row(g, rows[2], "Double-click speed", Pref::DoubleClick, p.double_click, ("Slow", "Fast"), true);
    }

    fn draw_bluetooth(&mut self, g: &mut Group) {
        let m = g.m;
        let clip = g.s.bounds();
        let t = theme::get();
        let (asc, desc) = font::metrics(Face::Regular, m.font);
        let b = match &self.bt {
            None => Err("Checking…".to_string()),
            Some(r) => r.clone(),
        };
        let b = match b {
            Err(e) => {
                // read_bluetooth capitalised the ctl error, which already names
                // the subsystem; drop the prefix and re-capitalise so the row
                // does not read "Bluetooth Bluetooth: ...".
                let e = capital(e.trim_start_matches("Bluetooth: "));
                fit_rows(g, &[("Bluetooth".to_string(), e, Some(GREY))]);
                if cfg!(target_arch = "x86_64") {
                    g.note("This computer has no Bluetooth yet.");
                } else {
                    g.heading("Supported");
                    fit_rows(g, &[row("Raspberry Pi 3 Model B", "built-in Bluetooth"), row("Raspberry Pi 5", "built-in Bluetooth")]);
                }
                return;
            }
            Ok(b) => b,
        };
        let rows = g.card_rows(&[m.p(44.0)]);
        let sub = match b.state.as_str() {
            "on" => "On",
            "off" => "Off",
            "loading firmware" => "Loading the controller firmware…",
            _ => "Starting…",
        };
        g.label2(rows[0], "Bluetooth", sub);
        ui::toggle(g.s, m, ui::toggle_rect(m, rows[0]), b.powered, b.ready);
        if b.ready {
            self.hits.push((rows[0], Hit::BtPower));
        }
        for e in [self.bt_note.clone(), Some(b.message.clone()).filter(|s| !s.is_empty())].into_iter().flatten() {
            Self::note(g, false, &capital(&e));
        }
        if let Some(ask) = &b.ask {
            let rows = g.card_rows(&[m.p(48.0), m.p(40.0)]);
            let (title, sub) = match ask.kind.as_str() {
                "type" => (format!("Type {} on {}", ask.code, ask.name), "Then press Return on that keyboard.".to_string()),
                "enter" => (format!("Enter the passkey shown on {}", ask.name), "Type the 6 digits, then press Return.".to_string()),
                _ => (format!("Does {} show {}?", ask.name, ask.code), "Pair only if both numbers match.".to_string()),
            };
            g.label2(rows[0], &title, &sub);
            let r = rows[1];
            let mut right = r.right() - m.p(12.0);
            if ask.kind != "type" {
                let pair = button_rect(m, right, r.y, r.h, "Pair");
                button(g.s, m, pair, "Pair", true);
                self.hits.push((pair, Hit::BtAnswer(true)));
                right = pair.x - m.p(8.0);
            }
            let cancel = button_rect(m, right, r.y, r.h, "Cancel");
            button(g.s, m, cancel, "Cancel", false);
            self.hits.push((cancel, Hit::BtAnswer(false)));
            if ask.kind == "enter" {
                let field = Rect::new(r.x + m.p(12.0), cancel.y, cancel.x - m.p(12.0) - (r.x + m.p(12.0)), cancel.h);
                ui::text_field(g.s, m, field, &self.bt_code, "Passkey", true, false);
            } else {
                let face = Face::Bold;
                let size = m.f(18.0);
                let (a2, d2) = font::metrics(face, size);
                font::draw(g.s, (r.x + m.p(12.0)) as f32, r.y + (r.h + a2 - d2) / 2, face, size, &ask.code, t.text, clip);
            }
        }
        let mine: Vec<BtDev> = b.devices.iter().filter(|d| d.paired).cloned().collect();
        let near: Vec<BtDev> = b.devices.iter().filter(|d| !d.paired).take(MAX_FOUND).cloned().collect();
        let row_h = m.p(44.0);
        if !mine.is_empty() {
            g.heading("My devices");
            let rows = g.card_rows(&vec![row_h; mine.len()]);
            for (d, r) in mine.iter().zip(rows) {
                let state = if d.busy {
                    "Connecting…"
                } else if d.connected {
                    "Connected"
                } else {
                    "Not connected"
                };
                let forget = button_rect(m, r.right() - m.p(12.0), r.y, r.h, "Forget");
                button(g.s, m, forget, "Forget", false);
                self.hits.push((forget, Hit::BtForget(d.addr.clone())));
                let mut left = forget.x;
                if b.powered && !d.busy {
                    let text = if d.connected { "Disconnect" } else { "Connect" };
                    let act = button_rect(m, forget.x - m.p(8.0), r.y, r.h, text);
                    button(g.s, m, act, text, false);
                    self.hits.push((act, if d.connected { Hit::BtDisconnect(d.addr.clone()) } else { Hit::BtConnect(d.addr.clone()) }));
                    left = act.x;
                }
                let room = left - m.p(8.0) - r.x - m.p(12.0);
                g.label2(r, &ui::ellipsize(Face::Regular, m.font, &d.name, room), &ui::ellipsize(Face::Regular, m.small, &format!("{} · {state}", bt_kind(&d.kind)), room));
            }
        }
        let heading_y = g.y;
        g.heading("Nearby devices");
        if b.searching && b.powered && !near.is_empty() {
            let s = "Searching…";
            let tw = font::measure(Face::Regular, m.small, s);
            font::draw(g.s, (g.x + g.w - m.p(4.0) - tw) as f32, heading_y + m.p(18.0), Face::Regular, m.small, s, t.dim, clip);
        }
        if near.is_empty() || !b.powered {
            let rows = g.card(1);
            let s = if !b.powered {
                "Turn Bluetooth on to find keyboards and mice."
            } else if b.searching {
                "Searching…"
            } else {
                "No devices found"
            };
            font::draw(g.s, (rows[0].x + m.p(12.0)) as f32, rows[0].y + (rows[0].h + asc - desc) / 2, Face::Regular, m.font, s, t.dim, clip);
        } else {
            let rows = g.card_rows(&vec![row_h; near.len()]);
            for (d, r) in near.iter().zip(rows) {
                let left = if d.busy {
                    g.value(r, "Connecting…")
                } else {
                    let act = button_rect(m, r.right() - m.p(12.0), r.y, r.h, "Connect");
                    button(g.s, m, act, "Connect", false);
                    self.hits.push((act, Hit::BtConnect(d.addr.clone())));
                    act.x
                };
                g.label2(r, &ui::ellipsize(Face::Regular, m.font, &d.name, left - m.p(8.0) - r.x - m.p(12.0)), bt_kind(&d.kind));
            }
        }
        g.note("Bramble pairs Bluetooth keyboards and mice. To pair, put the device in pairing mode, then choose Connect.");
        if !b.address.is_empty() {
            g.note(&format!("{} · Bluetooth address {}", b.controller, b.address));
        }
    }

    fn draw_sound(&mut self, g: &mut Group) {
        let m = g.m;
        let clip = g.s.bounds();
        let (asc, desc) = font::metrics(Face::Regular, m.font);
        let snd = self.sound.clone();
        let tick = |g: &mut Group, r: Rect| font::draw(g.s, (r.right() - m.p(26.0)) as f32, r.y + (r.h + asc - desc) / 2, Face::Bold, m.font, "✓", theme::accent(), clip);
        if snd.outputs.is_empty() {
            g.heading("Output");
            let body = snd.none.clone().unwrap_or_else(|| NO_OUTPUT.to_string());
            let lines = ui::wrap(&body, Face::Regular, m.font, g.w - m.p(24.0));
            let line_h = m.p(19.0);
            let rows = g.card_rows(&[m.p(44.0) + line_h * lines.len() as i32]);
            let r = rows[0];
            font::draw(g.s, (r.x + m.p(12.0)) as f32, r.y + m.p(25.0), Face::Bold, m.font, "No sound output", theme::get().text, clip);
            for (i, line) in lines.iter().enumerate() {
                font::draw(g.s, (r.x + m.p(12.0)) as f32, r.y + m.p(47.0) + line_h * i as i32, Face::Regular, m.font, line, theme::get().dim, clip);
            }
            for d in &snd.declined {
                g.note(d);
            }
            g.note("Sound moves to the device as soon as it's plugged in. Until then apps still play, but nothing is heard.");
        } else {
            g.heading("Play sound through");
            let rows = g.card_rows(&vec![m.p(44.0); snd.outputs.len() + 1]);
            let active = snd.outputs.iter().find(|o| o.0 == snd.active).map(|o| o.1.clone());
            let auto_note = match &active {
                Some(name) if snd.output.is_empty() => format!("Picks USB sound when plugged in; now {name}"),
                _ => "Picks USB sound when plugged in, else the built-in output".to_string(),
            };
            g.label2(rows[0], "Automatic", &auto_note);
            if snd.output.is_empty() {
                tick(g, rows[0]);
            }
            self.hits.push((rows[0], Hit::Output(String::new())));
            for ((key, name, rate), r) in snd.outputs.iter().zip(&rows[1..]) {
                let kind = output_kind(key, *rate);
                let sub = if *key == snd.active { format!("{kind} · playing now") } else { kind };
                g.label2(*r, name, &sub);
                if !snd.output.is_empty() && *key == snd.output {
                    tick(g, *r);
                }
                self.hits.push((*r, Hit::Output(key.clone())));
            }
            if !snd.output.is_empty() && snd.active != snd.output {
                g.note("The chosen output is not connected, so Bramble is using another one.");
            } else {
                g.note("Click an output to play sound through it.");
            }
            for d in &snd.declined {
                g.note(d);
            }
        }
        g.heading("Volume");
        let rows = g.card_rows(&[m.p(50.0), m.p(36.0)]);
        self.slider_row(g, rows[0], "Output volume", Pref::Volume, snd.volume, ("Quiet", "Loud"), true);
        self.switch_row(g, rows[1], "Mute", Switch::Mute, snd.muted);
        g.heading("Alert sound");
        let rows = g.card_rows(&vec![m.p(36.0); bramble_gui::sound::ALERTS.len()]);
        for (i, (name, r)) in bramble_gui::sound::ALERTS.iter().zip(rows).enumerate() {
            g.label(r, name, true);
            if i == snd.alert {
                tick(g, r);
            }
            self.hits.push((r, Hit::Alert(i)));
        }
        g.note("Choosing a sound plays it. Clock uses it for alarms and timers.");
        g.heading("Sound effects");
        let rows = g.card(1);
        self.switch_row(g, rows[0], "Play sound on startup", Switch::Startup, snd.startup);
    }

    fn draw_wallpaper(&mut self, g: &mut Group, p: &Prefs) {
        let m = g.m;
        let gap = m.p(12.0);
        let cols = ((g.w + gap) / (m.p(118.0) + gap)).max(2);
        let tw = (g.w - (cols - 1) * gap) / cols;
        let th = tw * 10 / 16;
        if self.thumb != (tw, th) {
            self.thumb = (tw, th);
            self.thumb_r = m.f(4.0);
            self.themes.clear();
            for p in &mut self.pictures {
                p.thumb = None;
                p.failed = false;
            }
        }
        if self.themes.len() != art::THEMES.len() {
            self.themes = (0..art::THEMES.len())
                .map(|i| {
                    let mut t = art::theme_thumb(i, tw, th);
                    round_corners(&mut t, self.thumb_r);
                    t
                })
                .collect();
        }
        let name = match &p.wallpaper {
            Wallpaper::Theme(i) => format!("{} wallpaper", art::THEMES[(*i).min(art::THEMES.len() - 1)].name),
            Wallpaper::Color(i) => format!("{} colour", art::COLORS[(*i).min(art::COLORS.len() - 1)].0),
            Wallpaper::Image(path) => file_name(path).to_string(),
        };
        let clip = g.s.bounds();
        let rows = g.card_rows(&[th + m.p(24.0)]);
        let r = rows[0];
        let pv = Rect::new(r.x + m.p(12.0), r.y + m.p(12.0), tw, th);
        match &p.wallpaper {
            Wallpaper::Theme(i) => g.s.blit(&self.themes[(*i).min(self.themes.len() - 1)], pv.x, pv.y, clip),
            Wallpaper::Color(i) => g.s.rounded(pv, m.f(4.0), art::COLORS[(*i).min(art::COLORS.len() - 1)].1 | 0xFF00_0000),
            Wallpaper::Image(path) => match self.pictures.iter().find(|q| &q.path == path).and_then(|q| q.thumb.as_ref()) {
                Some(t) => g.s.blit(t, pv.x, pv.y, clip),
                None => g.s.rounded(pv, m.f(4.0), theme::get().control),
            },
        }
        g.s.rounded_border(pv, m.f(4.0), 1.0, rgba(0, 0, 0, 40));
        let tx = pv.right() + m.p(16.0);
        let nm = ui::ellipsize(Face::Bold, m.font, &name, r.right() - tx - m.p(12.0));
        font::draw(g.s, tx as f32, pv.y + m.p(18.0), Face::Bold, m.font, &nm, theme::get().text, clip);
        font::draw(g.s, tx as f32, pv.y + m.p(36.0), Face::Regular, m.small, "Fills the screen", theme::get().dim, clip);
        if let Some(e) = &self.picture_error {
            let e = ui::ellipsize(Face::Regular, m.small, e, r.right() - tx - m.p(12.0));
            font::draw(g.s, tx as f32, pv.y + m.p(54.0), Face::Regular, m.small, &e, RED, clip);
        }
        g.heading("Bramble wallpapers");
        let mut x = g.x;
        let mut y = g.y;
        for (i, t) in art::THEMES.iter().enumerate() {
            if i > 0 && i as i32 % cols == 0 {
                x = g.x;
                y += th + m.p(30.0);
            }
            let rr = Rect::new(x, y, tw, th);
            g.s.blit(&self.themes[i], rr.x, rr.y, clip);
            g.s.rounded_border(rr, m.f(4.0), 1.0, rgba(0, 0, 0, 30));
            if p.wallpaper == Wallpaper::Theme(i) {
                ring(g.s, m, rr, m.f(4.0));
            }
            draw_centered(g.s, rr.x + rr.w / 2, rr.bottom() + m.p(16.0), Face::Regular, m.small, t.name, theme::get().text, clip);
            self.hits.push((Rect::new(rr.x, rr.y, rr.w, rr.h + m.p(20.0)), Hit::Theme(i)));
            x += tw + gap;
        }
        g.y = y + th + m.p(30.0);
        g.heading("Colours");
        let sw = m.p(40.0);
        let sgap = ((g.w - art::COLORS.len() as i32 * sw) / (art::COLORS.len() as i32 - 1).max(1)).clamp(m.p(6.0), m.p(16.0));
        for (i, (_, c)) in art::COLORS.iter().enumerate() {
            let rr = Rect::new(g.x + i as i32 * (sw + sgap), g.y, sw, sw);
            g.s.rounded(rr, m.f(8.0), *c | 0xFF00_0000);
            g.s.rounded_border(rr, m.f(8.0), 1.0, if theme::get().dark { rgba(255, 255, 255, 40) } else { rgba(0, 0, 0, 30) });
            if p.wallpaper == Wallpaper::Color(i) {
                ring(g.s, m, rr, m.f(8.0));
            }
            self.hits.push((rr, Hit::Color(i)));
        }
        g.y += sw + m.p(16.0);
        g.heading("Your pictures");
        if self.pictures.is_empty() {
            g.note("Put PNG, JPEG, BMP or GIF pictures in Pictures in your home folder, or on a USB drive (at the top, or in Pictures, Wallpapers or DCIM). They show up here.");
            return;
        }
        let mut x = g.x;
        let mut y = g.y;
        for (i, pic) in self.pictures.iter().enumerate() {
            if i > 0 && i as i32 % cols == 0 {
                x = g.x;
                y += th + m.p(30.0);
            }
            let rr = Rect::new(x, y, tw, th);
            match &pic.thumb {
                Some(t) => g.s.blit(t, rr.x, rr.y, clip),
                None => {
                    g.s.rounded(rr, m.f(4.0), theme::get().control);
                    let msg = if pic.failed { "Can't open" } else { "Loading…" };
                    draw_centered(g.s, rr.x + rr.w / 2, rr.y + rr.h / 2 + m.p(4.0), Face::Regular, m.small, msg, theme::get().dim, clip);
                }
            }
            g.s.rounded_border(rr, m.f(4.0), 1.0, rgba(0, 0, 0, 30));
            if p.wallpaper == Wallpaper::Image(pic.path.clone()) {
                ring(g.s, m, rr, m.f(4.0));
            }
            let label = ui::ellipsize(Face::Regular, m.small, file_name(&pic.path), tw);
            draw_centered(g.s, rr.x + rr.w / 2, rr.bottom() + m.p(16.0), Face::Regular, m.small, &label, theme::get().text, clip);
            if !pic.failed {
                self.hits.push((Rect::new(rr.x, rr.y, rr.w, rr.h + m.p(20.0)), Hit::Picture(pic.path.clone())));
            }
            x += tw + gap;
        }
        g.y = y + th + m.p(34.0);
    }

    fn draw_about(&mut self, g: &mut Group) {
        let a = &self.about;
        let ram: u64 = value(a, "ram").parse().unwrap_or(0);
        let up: u64 = value(a, "uptime").parse().unwrap_or(0);
        let heap: Vec<u64> = value(a, "heap").split('\t').map(|v| v.parse().unwrap_or(0)).collect();
        fit_rows(g, &[
            row("Name", value(a, "name")),
            row("Board", value(a, "board")),
            row("Memory", mem_size(ram)),
            row("Bramble version", value(a, "version")),
            row("Up for", uptime(up)),
        ]);
        g.heading("Kernel memory");
        fit_rows(g, &[row("In use", format!("{} of {}", mem_size(heap.first().copied().unwrap_or(0)), mem_size(heap.get(1).copied().unwrap_or(0))))]);
    }

    fn draw_displays(&mut self, g: &mut Group, p: &Prefs) {
        let m = g.m;
        let clip = g.s.bounds();
        let (asc, desc) = font::metrics(Face::Regular, m.font);
        let pair = |key: &str| {
            let v: Vec<i32> = value(&self.display, key).split('\t').take(2).filter_map(|x| x.parse().ok()).collect();
            if v.len() == 2 && v[0] > 0 && v[1] > 0 { Some((v[0], v[1])) } else { None }
        };
        let about = |i: usize| value(&self.about, "screen").split('\t').nth(i).and_then(|v| v.parse().ok()).unwrap_or(0);
        let (sw, sh) = pair("screen").unwrap_or((about(0), about(1)));
        fit_rows(g, &[row("Resolution", format!("{sw} × {sh}")), row("Colour depth", "32-bit")]);
        if let Some((nw, nh)) = pair("native").filter(|&(w, h)| w > 1920 || h > 1080) {
            g.heading("Resolution when Bramble starts");
            let next = pair("next");
            let rows = g.card_rows(&[m.p(44.0), m.p(44.0)]);
            let choices = [(true, "Native".to_string(), format!("{nw} × {nh}, the sharpest picture"), (nw, nh)), (false, "1920 × 1080".to_string(), "Fewer pixels to draw; for slower screens or cables".to_string(), (1920, 1080))];
            for (r, (native, title, sub, size)) in rows.iter().zip(choices) {
                g.label2(*r, &title, &sub);
                if next == Some(size) {
                    font::draw(g.s, (r.right() - m.p(26.0)) as f32, r.y + (r.h + asc - desc) / 2, Face::Bold, m.font, "✓", theme::accent(), clip);
                }
                self.hits.push((*r, Hit::Resolution(native)));
            }
            let card = value(&self.display, "card");
            match (&self.display_error, next) {
                (Some(e), _) => g.note(e),
                (None, None) if !card.is_empty() => g.note(&format!("The resolution can't be changed here: {card}.")),
                (None, Some((w, h))) if (w, h) != (sw, sh) => g.note(&format!("Bramble changes to {w} × {h} when it starts again.")),
                _ => g.note("A new resolution is used when Bramble starts again."),
            }
        }
        if value(&self.hat, "supported") == "1" {
            g.heading("Other screens");
            let rows = g.card_rows(&[m.p(44.0)]);
            let on = value(&self.hat, "on") == "1";
            g.label2(rows[0], "3.5-inch screen on the GPIO pins", "Shows Glance full-screen on a 480 × 320 touch screen plugged onto the pins");
            if on {
                font::draw(g.s, (rows[0].right() - m.p(26.0)) as f32, rows[0].y + (rows[0].h + asc - desc) / 2, Face::Bold, m.font, "✓", theme::accent(), clip);
            }
            self.hits.push((rows[0], Hit::Hat));
            let failure = value(&self.hat, "failure");
            match &self.hat_error {
                Some(e) => g.note(e),
                None if on && !failure.is_empty() => g.note(&format!("The screen did not start: {failure}.")),
                None if on => g.note("Glance is showing on it. Click this row to turn it off."),
                None => g.note("Bramble can't tell whether the screen is plugged in, so turn this on only when it is."),
            }
        }
        g.heading("Interface scale");
        let scales = scales_for(sw);
        let auto = (auto_scale(sw, sh) * 100.0 + 0.5) as u32;
        let mut heights = vec![m.p(44.0)];
        heights.extend(scales.iter().map(|_| m.p(36.0)));
        let rows = g.card_rows(&heights);
        for (r, v) in rows.iter().zip([0].iter().chain(scales.iter())) {
            if *v == 0 {
                // The exact scale, not the rounded percentage: 139% of
                // 1920 × 1200 is 1381 × 863, but the scale it comes from
                // makes the window look like 1382 × 864.
                let (lw, lh) = looks_like(sw, sh, auto_scale(sw, sh));
                g.label2(*r, "Default", &format!("{auto}% for this screen, looks like {lw} × {lh}"));
            } else {
                g.label(*r, &format!("{v}%"), true);
                let (lw, lh) = looks_like(sw, sh, *v as f32 / 100.0);
                font::draw(g.s, (r.x + m.p(76.0)) as f32, r.y + (r.h + asc - desc) / 2, Face::Regular, m.font, &format!("looks like {lw} × {lh}"), theme::get().dim, clip);
            }
            if p.scale == *v {
                font::draw(g.s, (r.right() - m.p(26.0)) as f32, r.y + (r.h + asc - desc) / 2, Face::Bold, m.font, "✓", theme::accent(), clip);
            }
            self.hits.push((*r, Hit::Scale(*v)));
        }
        g.note("Menus, windows and text change size straight away. Bigger is easier to read; smaller fits more on the screen.");
        if !self.low_apps.is_empty() {
            g.heading("Open in low resolution");
            let rows = g.card_rows(&vec![m.p(44.0); self.low_apps.len()]);
            for (r, (id, on)) in rows.iter().zip(self.low_apps.clone()) {
                g.label2(*r, &app_name(&id), "Draws at 100% and is enlarged: smoother, less sharp");
                if on {
                    font::draw(g.s, (r.right() - m.p(26.0)) as f32, r.y + (r.h + asc - desc) / 2, Face::Bold, m.font, "✓", theme::accent(), clip);
                }
                self.hits.push((*r, Hit::LowRes(id)));
            }
            g.note("Apps from other systems, such as Firefox, draw at full resolution unless they are ticked. A change applies the next time the app opens.");
        }
        g.heading("Text size in Terminal");
        fit_rows(g, &[row("Bigger / smaller", "⌘+  /  ⌘−")]);
    }
}

fn menus() -> Vec<Menu> {
    let panes = PANES.iter().enumerate().map(|(i, p)| MenuItem::new(p, MENU_PANE + i as u32)).collect();
    vec![Menu::new("View", panes)]
}

fn pane_from(arg: &str) -> Option<usize> {
    let key = arg.trim().strip_prefix("settings:").unwrap_or(arg.trim());
    PANE_KEYS.iter().position(|k| *k == key)
}

fn draw(win: &mut Window, st: &mut Settings, active: bool) {
    if win.screen.w <= 1 || win.screen.h <= 1 {
        return;
    }
    let m = M::scaled(win.scale);
    let mut s = Surface { w: win.screen.w, h: win.screen.h, px: std::mem::take(&mut win.screen.px) };
    st.draw(&mut s, &m, active);
    win.screen.px = s.px;
    win.present();
}

fn main() {
    if !load_fonts() {
        eprintln!("settings: cannot load the system fonts");
        std::process::exit(1);
    }
    let mut win = match Window::open("System Settings", 720, 520) {
        Ok(w) => w,
        Err(e) => {
            eprintln!("settings: cannot open a window ({e})");
            std::process::exit(1);
        }
    };
    win.set_menus(&menus());
    win.set_style(FULL);
    let mut st = Settings::new();
    st.full = win.full();
    st.show(std::env::args().nth(1).as_deref().and_then(pane_from).unwrap_or(PANE_WIFI));
    st.tick();
    let mut active = true;
    let mut last_tick = Instant::now();
    let mut drawn = Instant::now();
    let mut dirty = false;
    while win.open {
        let wait = if st.busy() { BUSY_MS } else { 1000 };
        let Some(e) = win.next(wait as i64) else {
            last_tick = Instant::now();
            if st.tick() || dirty {
                draw(&mut win, &mut st, active);
                dirty = false;
                drawn = Instant::now();
            }
            continue;
        };
        let m = M::scaled(win.scale);
        let redraw = match e {
            Event::Close => break,
            Event::Resize { .. } => {
                st.tick();
                true
            }
            Event::Focus(f) => {
                active = f;
                st.read_prefs();
                true
            }
            Event::Open => {
                while let Some(arg) = window::opened() {
                    if let Some(p) = pane_from(&arg) {
                        st.show(p);
                    }
                }
                true
            }
            Event::Down { x, y, clicks, .. } if st.in_band(&m, x, y) => {
                if clicks >= 2 {
                    win.zoom();
                } else {
                    win.begin_move();
                }
                false
            }
            Event::Down { x, y, .. } => st.click(&m, x, y),
            Event::Move { x, held: true, .. } => st.drag(x),
            Event::Up { .. } => {
                st.dragging = None;
                false
            }
            Event::Wheel { x, y, dy } => st.wheel(&m, x, y, dy),
            Event::Menu(id) if id >= MENU_PANE && id < MENU_PANE + PANES.len() as u32 => {
                st.show((id - MENU_PANE) as usize);
                true
            }
            Event::Menu(_) => match e.shortcut() {
                Event::Key { key: Key::Char('w' | 'q'), mods } if mods & CMD != 0 => break,
                _ => false,
            },
            Event::Key { key: Key::Char('w' | 'q'), mods } if mods & CMD != 0 => break,
            Event::Key { key, mods } if mods & CMD == 0 => st.key(key),
            _ => false,
        };
        if last_tick.elapsed() >= Duration::from_millis(if st.busy() { BUSY_MS } else { 1000 }) {
            last_tick = Instant::now();
            dirty |= st.tick();
        }
        dirty |= redraw || (st.busy() && drawn.elapsed() >= Duration::from_millis(BUSY_MS));
        if dirty && !win.more() {
            draw(&mut win, &mut st, active);
            dirty = false;
            drawn = Instant::now();
        }
    }
    win.close();
}

/// A thumbnail for the Style row: one little desktop, drawn twice, so the row
/// can be read before anything is switched. Both pictures show the wallpaper the
/// desktop is using, the bar along the top, the Spotlight capsule, and the Apps
/// view with its panel and its grid - the four surfaces the style changes. The
/// Classic picture is the desktop of today: a frosted band across the top, a flat
/// field for the search, a grey panel for the apps. The Liquid Glass picture is
/// drawn with the same sheet the windowserver lays, from [`bramble_draw::glass`],
/// over the same wallpaper gathered small and grown back - which is the trick the
/// desktop's own plates are blurred by, at a quarter of this size.
fn style_thumb(kind: u8, wall: &str, w: i32, h: i32) -> Surface {
    let m = M::scaled(1.0);
    let full = ui::wallpaper_backdrop(w, h, wall);
    let bar = (h / 9).max(m.p(12.0));
    let cap = Rect::new((w - m.p(80.0)).max(8) / 2, bar + m.p(5.0), m.p(80.0).min(w - 8), m.p(15.0));
    let top = cap.bottom() + m.p(6.0);
    let panel = Rect::new(w / 14, top, w - w / 7, (h - top - m.p(8.0)).max(m.p(30.0)));
    let mut s = Surface::new(w, h, 0xFF00_0000);
    s.copy_from(&full, 0, 0, s.bounds());
    // The desktop picture is itself a rounded card: the wallpaper is painted
    // inside one rounded rectangle and nothing outside it, so all four corners
    // are the same curve the border draws (no square bottom corners, and in
    // glass no piece of the wallpaper left outside the sheets).
    let rad = m.f(8.0);
    let mut masked = Surface::new(w, h, 0);
    if kind == 0 {
        masked.copy_from(&full, 0, 0, masked.bounds());
        masked.fill(Rect::new(0, 0, w, bar), rgba(255, 255, 255, 196));
        masked.fill(Rect::new(0, bar - 1, w, 1), rgba(0, 0, 0, 46));
        masked.rounded(cap, cap.h as f32 / 2.0, rgba(255, 255, 255, 54));
        masked.rounded_border(cap, cap.h as f32 / 2.0, 1.0, rgba(255, 255, 255, 74));
        masked.rounded(panel, m.f(12.0), rgba(30, 32, 38, 156));
        masked.rounded_border(panel, m.f(12.0), 1.0, rgba(255, 255, 255, 56));
    } else {
        let small = art::scale(&full, (w / 4).max(1), (h / 4).max(1));
        let gathered = art::scale(&small, w, h);
        masked.copy_from(&gathered, 0, 0, masked.bounds());
        let ink = ui::glass_ink();
        ui::glass_sheet(&mut masked, Rect::new(0, 0, w, bar), 0.0, &ink, &m);
        ui::glass_sheet(&mut masked, panel, ui::glass_radius(&m, 18.0), &ink, &m);
        ui::glass_sheet(&mut masked, cap, ui::glass_radius(&m, cap.h as f32), &ink, &m);
    }
    // Cut the rounded card out of the painted picture, then put the apps on
    // it: the icons and the hairline sit inside the same rounded shape.
    for y in 0..h {
        for x in 0..w {
            let cov = crate::rounded_coverage(w, h, rad, x, y);
            let i = (y * w + x) as usize;
            s.px[i] = if cov >= 1.0 { masked.px[i] } else if cov <= 0.0 { 0 } else { with_alpha(masked.px[i], (cov * 255.0) as u32) };
        }
    }
    // The apps grid on the cut-out picture: the straight part of the picture,
    // inside the corners.
    let (cols, rows) = (4i32, 2i32);
    let cell = ((panel.w - m.p(12.0)) / cols).min((panel.h - m.p(12.0)) / rows);
    if cell > m.p(8.0) {
        let left = panel.x + (panel.w - cols * cell) / 2;
        let top2 = panel.y + (panel.h - rows * cell) / 2 - cell / 10;
        for n in 0..cols * rows {
            let (cx, cy) = (left + (n % cols) * cell + cell / 2, top2 + (n / cols) * cell + cell / 2);
            let size = cell * 2 / 5;
            let r = Rect::new(cx - size / 2, cy - size / 2, size, size);
            // Draw onto a copy so the rounded icon is clipped to the card too.
            if r.grow(4).intersect(&Rect::new(rad as i32, rad as i32, w - 2 * rad as i32, h - 2 * rad as i32)) == r {
                s.rounded(r, size as f32 * 0.22, GRID_ICON[(n % 8) as usize] | 0xFF00_0000);
            }
        }
    }
    s.rounded_border(s.bounds(), rad, 1.0, rgba(0, 0, 0, 50));
    // Anything the border put outside the rounded shape is cleared: the icon
    // pass draws inside, the border is a ring, and the corners stay transparent.
    for y in 0..h {
        for x in 0..w {
            let cov = crate::rounded_coverage(w, h, rad, x, y);
            if cov <= 0.0 {
                s.px[(y * w + x) as usize] = 0;
            }
        }
    }
    s
}

/// The scaling of the M type is `M::scaled(1.0)`; the rounded coverage of a pixel
/// is the crate-level function the toolkit draws with.
use bramble_draw::rounded_coverage;
const GRID_ICON: [u32; 8] = [0x3E8EF0, 0x8B63FF, 0xF0608F, 0xFFA36B, 0x4FB477, 0x2FC3E6, 0xF5E28A, 0x7D8597];
