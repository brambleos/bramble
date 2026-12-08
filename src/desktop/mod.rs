mod apps;
mod assoc;
pub mod art;
mod calendar;
mod disks;
mod client;
mod files;
mod picture;
pub mod prefs;
mod settings;
mod launchpad;
mod spotlight;
mod tabs;
pub mod term;
mod info;
mod thumbs;
pub mod theme;
mod ui;
mod viewer;

use alloc::boxed::Box;
use alloc::collections::VecDeque;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;

use crate::accounts::{self, Account};
use crate::framebuffer::Framebuffer;
use crate::gfx::{self, Face, Mask, Rect, Surface, blend, font, rgb, rgba, with_alpha};
use crate::input::{self, Mouse};
use crate::shell::proc::{self as procs, Event, Proc};
use crate::shell::{self, Action, Poll, Session, Want};
use crate::{clock, console, net, power, timer, uart, usb, vfs};
use calendar::Calendar;
use files::Files;
use settings::Settings;
use term::{Layout, Term};
use ui::Key;
use viewer::Viewer;

const FRAME_US: u64 = 16_667;
const INPUT_MAX: usize = 4096;
const SERIAL_MAX: usize = 256;
const FAIL_DELAY_US: u64 = 2_000_000;
const LOCKOUT_US: u64 = 30_000_000;
const LOCKOUT_AFTER: u32 = 5;
const SHAKE_US: u64 = 450_000;
const PASSWORD_MAX: usize = 128;
const TERM_COLS: usize = 80;
const TERM_ROWS: usize = 24;

pub const TEXT_ON_LIGHT: u32 = rgb(29, 29, 31);
const WHITE: u32 = rgb(255, 255, 255);

#[derive(Clone, Copy)]
pub struct M {
    pub s: f32,
    pub menu_h: i32,
    pub title_h: i32,
    pub radius: f32,
    pub font: f32,
    pub small: f32,
    pub mono: f32,
    pub icon: i32,
}

impl M {
    fn new(h: i32) -> Self {
        let s = (h as f32 / 864.0).clamp(1.0, 2.5);
        let p = |v: f32| gfx::round(v * s);
        Self { s, menu_h: p(24.0), title_h: p(28.0), radius: 10.0 * s, font: 13.0 * s, small: 11.0 * s, mono: 12.0 * s, icon: p(56.0) }
    }

    pub fn p(&self, v: f32) -> i32 {
        gfx::round(v * self.s)
    }

    pub fn f(&self, v: f32) -> f32 {
        v * self.s
    }
}

pub struct SysInfo {
    pub board: &'static str,
    pub ram: u64,
    pub boot: u64,
    pub width: u32,
    pub height: u32,
}

struct Shadow {
    mask: Mask,
    half: i32,
    pad: i32,
    dy: i32,
}

impl Shadow {
    fn new(radius: f32, blur: i32, strength: u32, dy: i32) -> Self {
        let pad = blur * 2;
        let k = gfx::ceil(radius) as i32 + pad + 2;
        Self { mask: Mask::shadow(2 * k, 2 * k, radius, blur, strength), half: k + pad, pad, dy }
    }

    fn bounds(&self, frame: Rect) -> Rect {
        Rect::new(frame.x - self.pad, frame.y - self.pad + self.dy, frame.w + 2 * self.pad, frame.h + 2 * self.pad)
    }

    fn draw(&self, dst: &mut Surface, frame: Rect, clip: Rect, ri: i32, opaque: bool) {
        let outer = self.bounds(frame);
        let area = outer.intersect(&clip).intersect(&dst.bounds());
        if area.is_empty() {
            return;
        }
        let msz = self.mask.w;
        let map = |i: i32, total: i32| -> i32 {
            if i < self.half {
                i
            } else if i >= total - self.half {
                i - (total - msz)
            } else {
                self.half - 1
            }
        };
        for y in area.y..area.bottom() {
            let my = map(y - outer.y, outer.h).clamp(0, msz - 1);
            let (skip0, skip1) = if (!opaque || y >= frame.y + ri) && y >= frame.y && y < frame.bottom() && (!opaque || y < frame.bottom() - ri) {
                (frame.x, frame.right())
            } else if y >= frame.y && y < frame.bottom() {
                (frame.x + ri, frame.right() - ri)
            } else {
                (0, 0)
            };
            let row = (y * dst.w) as usize;
            let mrow = (my * msz) as usize;
            for (x0, x1) in [(area.x, area.right().min(skip0.max(area.x))), (skip1.max(area.x).min(area.right()), area.right())] {
                if skip1 <= skip0 && x0 != area.x {
                    continue;
                }
                for x in x0..x1 {
                    let mx = map(x - outer.x, outer.w).clamp(0, msz - 1);
                    let a = self.mask.a[mrow + mx as usize] as u32;
                    if a != 0 {
                        let p = &mut dst.px[row + x as usize];
                        *p = blend(*p, a << 24);
                    }
                }
            }
        }
    }
}

struct Corners {
    size: i32,
    a: Vec<u8>,
}

impl Corners {
    fn new(radius: f32) -> Self {
        let size = gfx::ceil(radius) as i32;
        let big = size * 4 + 4;
        let mut a = vec![0u8; (size * size) as usize];
        for y in 0..size {
            for x in 0..size {
                a[(y * size + x) as usize] = (gfx::rounded_coverage(big, big, radius, x, y) * 255.0 + 0.5) as u8;
            }
        }
        Self { size, a }
    }

    fn blit(&self, dst: &mut Surface, src: &Surface, frame: Rect, clip: Rect, opaque: bool) {
        let area = frame.intersect(&clip).intersect(&dst.bounds());
        if area.is_empty() {
            return;
        }
        let ri = self.size;
        for y in area.y..area.bottom() {
            let ly = y - frame.y;
            let srow = (ly * src.w) as usize;
            let drow = (y * dst.w) as usize;
            let (sx0, sx1) = ((area.x - frame.x) as usize, (area.right() - frame.x) as usize);
            let cy = if ly < ri {
                ly
            } else if ly >= frame.h - ri {
                frame.h - 1 - ly
            } else if opaque {
                dst.px[drow + area.x as usize..drow + area.right() as usize].copy_from_slice(&src.px[srow + sx0..srow + sx1]);
                continue;
            } else {
                for (d, &sp) in dst.px[drow + area.x as usize..drow + area.right() as usize].iter_mut().zip(&src.px[srow + sx0..srow + sx1]) {
                    *d = blend(*d, sp);
                }
                continue;
            };
            for x in area.x..area.right() {
                let lx = x - frame.x;
                let cx = if lx < ri {
                    lx
                } else if lx >= frame.w - ri {
                    frame.w - 1 - lx
                } else {
                    let d = &mut dst.px[drow + x as usize];
                    *d = if opaque { src.px[srow + lx as usize] } else { blend(*d, src.px[srow + lx as usize]) };
                    continue;
                };
                let a = self.a[(cy * ri + cx) as usize] as u32;
                let d = &mut dst.px[drow + x as usize];
                if a == 255 {
                    *d = if opaque { src.px[srow + lx as usize] } else { blend(*d, src.px[srow + lx as usize]) };
                } else if a > 0 {
                    *d = blend(*d, with_alpha(src.px[srow + lx as usize], a));
                }
            }
        }
    }
}

#[derive(Default)]
struct Damage {
    rects: Vec<Rect>,
}

impl Damage {
    fn add(&mut self, r: Rect, screen: Rect) {
        let r = r.intersect(&screen);
        if r.is_empty() {
            return;
        }
        for e in self.rects.iter_mut() {
            let u = e.union(&r);
            if u.area() <= e.area() + r.area() + (u.area() / 4) {
                *e = u;
                return;
            }
        }
        self.rects.push(r);
        if self.rects.len() > 16 {
            let u = self.rects.iter().fold(Rect::default(), |a, b| a.union(b));
            self.rects = vec![u];
        }
    }

    fn take(&mut self) -> Vec<Rect> {
        let mut rects = core::mem::take(&mut self.rects);
        let mut i = 0;
        while i < rects.len() {
            let mut j = i + 1;
            let mut merged = false;
            while j < rects.len() {
                if rects[i].intersect(&rects[j]).area() > 0 {
                    let r = rects.swap_remove(j);
                    rects[i] = rects[i].union(&r);
                    merged = true;
                } else {
                    j += 1;
                }
            }
            if !merged {
                i += 1;
            }
        }
        rects
    }

    fn is_empty(&self) -> bool {
        self.rects.is_empty()
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Files,
    Terminal,
    Calendar,
    Monitor,
    Disks,
    Settings,
    About,
    Viewer,
    Info,
    Client,
    Launchpad,
}

const DOCK: [Kind; 6] = [Kind::Files, Kind::Launchpad, Kind::Terminal, Kind::Calendar, Kind::Monitor, Kind::Settings];
const PINNED: [&str; 2] = ["TextEdit", "Preview"];

#[derive(Clone, PartialEq, Debug)]
enum Slot {
    Kind(Kind),
    App { path: String, title: String },
    Bin,
}

fn base_slots() -> Vec<Slot> {
    DOCK.iter().map(|k| Slot::Kind(*k)).chain([Slot::Bin]).collect()
}
const SEPARATOR: f32 = 13.0;
const BIN_CHECK_US: u64 = 1_500_000;

fn kind_name(k: Kind) -> &'static str {
    match k {
        Kind::Files => "Files",
        Kind::Terminal => "Terminal",
        Kind::Calendar => "Calendar",
        Kind::Monitor => "Monitor",
        Kind::Disks => "Disk Utility",
        Kind::Settings => "System Settings",
        Kind::About => "Bramble",
        Kind::Viewer => "Viewer",
        Kind::Info => "Files",
        Kind::Client => "App",
        Kind::Launchpad => "Launchpad",
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum FileCmd {
    DeskOpen,
    DeskBin,
    DeskNewFolder,
    NewWindow,
    NewFolder,
    Open,
    OpenWith(u8),
    AlwaysWith(u8),
    Rename,
    Delete,
    ConfirmDelete,
    MoveToBin,
    PutBack,
    EmptyBin,
    ConfirmEmptyBin,
    Bin,
    OpenBin,
    Eject,
    EjectVolume(usize),
    GetInfo,
    Copy,
    Paste,
    SelectAll,
    Icons,
    List,
    Back,
    Forward,
    Up,
    Home,
    Computer,
    Documents,
    Downloads,
    Pictures,
    SetWallpaper,
    OpenDrive(usize),
    ShowWallpapers,
}

struct DriveIcon {
    id: usize,
    name: String,
    path: String,
    kind: files::EntryKind,
    rect: Rect,
    surface: Surface,
}

struct Ghost {
    surface: Surface,
    dx: i32,
    dy: i32,
    rect: Rect,
}

const DESK: u32 = u32::MAX;

struct TermWin {
    term: Term,
    lay: Layout,
    session: Option<Session>,
    slot: usize,
    input: VecDeque<u8>,
    interrupt: bool,
    closing: bool,
    zoom: i32,
    label: String,
}

impl TermWin {
    fn note_folder(&mut self) {
        if let Some(s) = &self.session {
            let (folder, home) = (s.folder(), s.home_folder());
            self.label = if folder == home && !home.is_empty() {
                "~".to_string()
            } else {
                folder.rsplit('/').find(|p| !p.is_empty()).unwrap_or("/").to_string()
            };
        }
    }

    fn tab_title(&self) -> String {
        if !self.term.title.is_empty() {
            return self.term.title.clone();
        }
        format!("{} — sh", self.label)
    }
}

enum App {
    Files(Box<Files>),
    Terminal(Box<TermWin>),
    Calendar(Box<Calendar>),
    Monitor(Box<apps::Monitor>),
    Disks(Box<disks::Disks>),
    Settings(Box<Settings>),
    Viewer(Box<Viewer>),
    Info(Box<info::Info>),
    Client(Box<client::Client>),
    About,
}

impl App {
    fn kind(&self) -> Kind {
        match self {
            App::Files(_) => Kind::Files,
            App::Terminal(_) => Kind::Terminal,
            App::Calendar(_) => Kind::Calendar,
            App::Monitor(_) => Kind::Monitor,
            App::Disks(_) => Kind::Disks,
            App::Settings(_) => Kind::Settings,
            App::Viewer(_) => Kind::Viewer,
            App::Info(_) => Kind::Info,
            App::Client(_) => Kind::Client,
            App::About => Kind::About,
        }
    }
}

struct Window {
    id: u32,
    app: App,
    frame: Rect,
    surface: Surface,
    minimized: bool,
    restore: Option<Rect>,
    redraw: bool,
    hover: bool,
    pressed: Option<usize>,
    tab_hidden: bool,
    tab_hover: Option<tabs::Hit>,
    tab_titles: Vec<String>,
}

impl Window {
    fn hidden(&self) -> bool {
        self.minimized || self.tab_hidden
    }

    fn opaque(&self) -> bool {
        !matches!(&self.app, App::Terminal(t) if !t.lay.opaque())
    }

    fn tab_title(&self, user: Option<Account>) -> String {
        match &self.app {
            App::Terminal(t) => t.tab_title(),
            _ => window_title(self, user),
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Origin {
    Serial,
    Term(u32),
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Cmd {
    About,
    Settings,
    Restart,
    ShutDown,
    LogOut,
    NewTerminal,
    NewTab,
    NextTab,
    PrevTab,
    SelectTab(usize),
    MoveTabToWindow,
    MergeWindows,
    Monitor,
    Disks,
    Close,
    Minimize,
    Zoom,
    BringAll,
    Copy,
    Paste,
    SelectAll,
    ClearScrollback,
    Bigger,
    Smaller,
    ActualSize,
    Focus(u32),
    Quit,
    Help,
    ConfirmRestart,
    ConfirmShutDown,
    ConfirmLogOut,
    File(FileCmd),
    Pane(usize),
    Layout(bool),
    Dark,
    WifiOff,
    Nothing,
}

const STATUS: usize = 1000;

struct Item {
    label: String,
    keys: &'static str,
    cmd: Cmd,
    enabled: bool,
    check: bool,
}

fn item(label: &str, keys: &'static str, cmd: Cmd, enabled: bool) -> Item {
    Item { label: label.to_string(), keys, cmd, enabled, check: false }
}

fn sep() -> Item {
    Item { label: String::new(), keys: "", cmd: Cmd::Nothing, enabled: false, check: false }
}

struct OpenMenu {
    index: usize,
    rect: Rect,
    surface: Surface,
    shadow: Mask,
    items: Vec<Item>,
    rows: Vec<Rect>,
    hover: Option<usize>,
    fresh: bool,
    tiles: bool,
}

struct Alert {
    rect: Rect,
    surface: Surface,
    shadow: Mask,
    buttons: [Rect; 2],
    confirm: Cmd,
    title: String,
    message: String,
    ok: &'static str,
    hover: Option<usize>,
    single: bool,
}

#[derive(Clone, Copy)]
enum Drag {
    Move { id: u32, dx: i32, dy: i32 },
    Resize { id: u32, edges: u8, start: Rect, mx: i32, my: i32 },
    Light { id: u32, which: usize },
    Select { id: u32, anchor: (usize, usize) },
    Dock(usize),
    Content(u32),
    Desk { x: i32, y: i32, moving: bool },
}

#[derive(Clone, Copy, PartialEq)]
enum CursorKind {
    Arrow,
    Ibeam,
    Ew,
    Ns,
    Nwse,
    Nesw,
}

struct Login {
    accounts_gen: u64,
    accounts: Vec<Account>,
    avatars: Vec<Surface>,
    selected: usize,
    field: String,
    message: Option<String>,
    failures: u32,
    wait_until: u64,
    shake_start: u64,
    shaking: bool,
    pressed: Option<usize>,
}

impl Login {
    fn clear_field(&mut self) {
        unsafe { self.field.as_bytes_mut().fill(0) };
        self.field.clear();
    }
}

enum Mode {
    Login(Box<Login>),
    Desktop,
}

pub struct Desktop {
    fb: Framebuffer,
    screen: Rect,
    m: M,
    info: SysInfo,
    back: Surface,
    walls: art::Wallpapers,
    cursors: art::Cursors,
    shadow_active: Shadow,
    shadow_inactive: Shadow,
    corners: Corners,
    icons: Vec<Surface>,
    mode: Mode,
    user: Option<Account>,
    windows: Vec<Window>,
    next_id: u32,
    menubar: Surface,
    menubar_dirty: bool,
    titles: Vec<Rect>,
    minute: u64,
    wifi_level: (u32, bool),
    wifi_check: u64,
    wifi_icon: Rect,
    status_rects: [Rect; 3],
    spot_icon: Rect,
    spot: Option<spotlight::Spotlight>,
    pad: Option<launchpad::Launchpad>,
    dock: Rect,
    dock_surface: Surface,
    dock_dirty: bool,
    dock_hover: Option<usize>,
    dock_pressed: Option<usize>,
    mx: f32,
    my: f32,
    buttons: u8,
    cursor: CursorKind,
    cursor_rect: Rect,
    drag: Option<Drag>,
    menu: Option<OpenMenu>,
    alert: Option<Alert>,
    damage: Damage,
    next_frame: u64,
    clipboard: String,
    busy: Option<Origin>,
    serial_queue: VecDeque<u8>,
    serial_interrupt: bool,
    tab_groups: Vec<Vec<u32>>,
    action: Option<Action>,
    deferred: Vec<Cmd>,
    last_click: (u64, i32, i32),
    esc: u8,
    scratch_mouse: Vec<Mouse>,
    scratch_keys: Vec<u8>,
    tooltip: Option<(Rect, Surface)>,
    frames: u64,
    prefs: prefs::Prefs,
    prefs_gen: u64,
    wall_missing: bool,
    dock_area: Rect,
    dock_slots: Vec<Rect>,
    dock_logged: Vec<i32>,
    bin_full: bool,
    bin_check: u64,
    dock_big: Vec<Surface>,
    dock_size: i32,
    drives: Vec<DriveIcon>,
    drives_gen: u64,
    desk_sel: Option<String>,
    desk: Option<Box<Files>>,
    ghost: Option<Ghost>,
    icons_log: String,
    file_clip: Vec<String>,
    banner: Option<(Rect, Surface, u64)>,
    app_esc: u8,
    app_num: u16,
    app_mod: bool,
    app_utf8: (u32, u8),
    pending_delete: Option<(u32, Vec<String>)>,
    context_at: (i32, i32),
    clock_rect: Rect,
    icon_day: u64,
    procs: Vec<Proc>,
    next_proc: u32,
    open_choices: Vec<String>,
    slots: Vec<Slot>,
    pinned: Vec<(String, String)>,
    dock_sync: bool,
    focus_sent: Option<u32>,
}

const LOG_AFTER_US: u64 = 15_000_000;

pub fn run(fb: Framebuffer, serial: &mut Session, info: SysInfo) -> Action {
    console::detach_screen();
    input::set_desktop(true);
    let started = timer::now();
    prefs::load();
    let mut d = Desktop::new(fb, info);
    crate::println!(
        "desktop: {}x{} at scale {:.2}, ready in {} ms",
        fb.width,
        fb.height,
        d.m.s,
        timer::ticks_to_us(timer::now() - started) / 1000
    );
    serial.start();
    let mut log_saved = false;
    let action = loop {
        let now = timer::now();
        d.service(now);
        d.run_serial(serial);
        d.run_terminals();
        prefs::autosave(now);
        if !log_saved && timer::ticks_to_us(now.saturating_sub(started)) > LOG_AFTER_US {
            log_saved = true;
            crate::save_log();
        }
        if let Some(a) = d.action.take() {
            prefs::save_at_exit();
            crate::save_log();
            break a;
        }
        d.apply_deferred();
        let mut wake = now.saturating_add(timer::us_to_ticks(1_000_000));
        if let Some(t) = serial.next_deadline() {
            wake = wake.min(t);
        }
        if d.wants_frame() {
            wake = wake.min(d.next_frame);
        }
        if let Some(t) = d.next_tick(now) {
            wake = wake.min(t);
        }
        crate::idle(now, wake);
    };
    input::set_desktop(false);
    d.fb.fill(0);
    console::restore_screen();
    action
}

impl Desktop {
    fn new(fb: Framebuffer, info: SysInfo) -> Self {
        let (w, h) = (fb.width as i32, fb.height as i32);
        let m = M::new(h);
        let p = prefs::defaults();
        let walls = art::wallpapers(w, h, &p.wallpaper);
        let accounts = {
            let mut v = Vec::new();
            accounts::each(|a| v.push(*a));
            v
        };
        let avatar = m.p(76.0);
        let login = Login {
            accounts_gen: accounts::generation(),
            avatars: accounts.iter().map(|a| art::avatar(avatar, a.name)).collect(),
            accounts,
            selected: 0,
            field: String::new(),
            message: None,
            failures: 0,
            wait_until: 0,
            shake_start: 0,
            shaking: false,
            pressed: None,
        };
        let dock_size = dock_icon_size(&m, &p);
        let slots = base_slots();
        let icons = dock_icons(&slots, dock_size);
        let screen = Rect::new(0, 0, w, h);
        let mut d = Self {
            fb,
            screen,
            m,
            info,
            back: Surface::new(w, h, 0),
            walls,
            cursors: art::cursors(m.s),
            shadow_active: Shadow::new(m.radius, m.p(14.0), 120, m.p(10.0)),
            shadow_inactive: Shadow::new(m.radius, m.p(8.0), 70, m.p(5.0)),
            corners: Corners::new(m.radius),
            icons,
            mode: Mode::Login(Box::new(login)),
            user: None,
            windows: Vec::new(),
            next_id: 1,
            menubar: Surface::new(1, 1, 0),
            menubar_dirty: true,
            titles: Vec::new(),
            minute: u64::MAX,
            wifi_level: (0, false),
            wifi_check: 0,
            wifi_icon: Rect::new(0, 0, 0, 0),
            status_rects: [Rect::default(); 3],
            spot_icon: Rect::default(),
            spot: None,
            pad: None,
            dock: Rect::default(),
            dock_surface: Surface::new(1, 1, 0),
            dock_dirty: true,
            dock_hover: None,
            dock_pressed: None,
            mx: (w / 2) as f32,
            my: (h / 2) as f32,
            buttons: 0,
            cursor: CursorKind::Arrow,
            cursor_rect: Rect::default(),
            drag: None,
            menu: None,
            alert: None,
            damage: Damage::default(),
            next_frame: 0,
            clipboard: String::new(),
            busy: None,
            serial_queue: VecDeque::new(),
            serial_interrupt: false,
            tab_groups: Vec::new(),
            action: None,
            deferred: Vec::new(),
            last_click: (0, 0, 0),
            esc: 0,
            scratch_mouse: Vec::new(),
            scratch_keys: Vec::new(),
            tooltip: None,
            frames: 0,
            prefs: p,
            prefs_gen: u64::MAX,
            wall_missing: false,
            dock_area: Rect::default(),
            dock_slots: Vec::new(),
            dock_logged: Vec::new(),
            bin_full: false,
            bin_check: 0,
            dock_big: Vec::new(),
            dock_size,
            drives: Vec::new(),
            drives_gen: u64::MAX,
            desk_sel: None,
            desk: None,
            ghost: None,
            icons_log: String::new(),
            file_clip: Vec::new(),
            banner: None,
            app_esc: 0,
            app_num: 0,
            app_mod: false,
            app_utf8: (0, 0),
            pending_delete: None,
            context_at: (0, 0),
            clock_rect: Rect::default(),
            icon_day: prefs::local(clock::now()) / 86_400,
            procs: Vec::new(),
            next_proc: 1,
            open_choices: Vec::new(),
            slots,
            pinned: Vec::new(),
            dock_sync: false,
            focus_sent: None,
        };
        theme::set_dark(prefs::wants_dark(&d.prefs, clock::now()));
        d.dock = d.dock_rect();
        d.dock_area = d.dock;
        d.full_damage();
        d
    }

    fn bin_slot(&self) -> usize {
        self.slots.len().saturating_sub(1)
    }

    fn wanted_slots(&self) -> Vec<Slot> {
        let mut v: Vec<Slot> = DOCK.iter().map(|k| Slot::Kind(*k)).collect();
        for (title, path) in &self.pinned {
            v.push(Slot::App { path: path.clone(), title: title.clone() });
        }
        for p in self.procs.iter().filter(|p| p.exited.is_none() && !p.windows.is_empty()) {
            if !v.iter().any(|s| matches!(s, Slot::App { path, .. } if *path == p.path)) {
                v.push(Slot::App { path: p.path.clone(), title: p.display.clone() });
            }
        }
        v.push(Slot::Bin);
        v
    }

    fn refresh_pinned(&mut self) {
        let home = self.user.map(|u| u.home);
        let all = assoc::apps(home);
        let pinned: Vec<(String, String)> = PINNED.iter().filter_map(|t| all.iter().find(|a| a.title == *t && a.window).map(|a| (a.title.clone(), a.path.clone()))).collect();
        if pinned != self.pinned {
            self.pinned = pinned;
            self.sync_dock();
        }
    }

    fn sync_dock(&mut self) {
        let want = self.wanted_slots();
        if want == self.slots {
            return;
        }
        self.slots = want;
        self.icons = dock_icons(&self.slots, self.dock_size);
        self.dock_big = if self.prefs.magnify { dock_icons(&self.slots, magnified_size(&self.m, &self.prefs, self.dock_size)) } else { Vec::new() };
        self.dock_hover = None;
        self.dock_pressed = None;
        self.dock_dirty = true;
    }

    fn slot_running(&self, i: usize) -> bool {
        match self.slots.get(i) {
            Some(Slot::Kind(k)) => self.windows.iter().any(|w| w.app.kind() == *k),
            Some(Slot::App { path, .. }) => self.procs.iter().any(|p| p.path == *path && p.exited.is_none()),
            _ => false,
        }
    }

    fn slot_name(&self, i: usize) -> String {
        match self.slots.get(i) {
            Some(Slot::Kind(k)) => String::from(kind_name(*k)),
            Some(Slot::App { title, .. }) => title.clone(),
            _ => String::from("Bin"),
        }
    }

    fn open_slot(&mut self, i: usize) {
        match self.slots.get(i).cloned() {
            Some(Slot::Kind(k)) => self.open_app(k),
            Some(Slot::App { path, .. }) => {
                let win = self.procs.iter().find(|p| p.path == path && p.exited.is_none()).and_then(|p| p.windows.first().copied());
                if let Some(w) = win {
                    if let Some(j) = self.index(w) {
                        self.windows[j].minimized = false;
                    }
                    self.raise(w);
                } else if let Some(user) = self.user {
                    crate::println!("desktop: opening {path}");
                    self.launch(&path, &[], user);
                }
            }
            Some(Slot::Bin) => self.file_command(FileCmd::OpenBin),
            None => {}
        }
    }

    fn dock_rect(&self) -> Rect {
        let m = self.m;
        let pad = m.p(6.0);
        let gap = m.p(4.0);
        let n = self.slots.len() as i32;
        let icon = self.dock_size;
        let w = n * icon + (n - 1) * gap + 2 * pad + m.p(SEPARATOR);
        let h = icon + 2 * pad;
        Rect::new((self.screen.w - w) / 2, self.screen.h - h - m.p(4.0), w, h)
    }

    fn dock_sizes(&self) -> Vec<i32> {
        let base = self.dock_size;
        let n = self.slots.len();
        let bin = self.bin_slot();
        if !self.prefs.magnify || self.dock_big.is_empty() || !matches!(self.mode, Mode::Desktop) {
            return vec![base; n];
        }
        let big = self.dock_big[0].w;
        let (x, y) = (self.mx, self.my);
        let rest = self.dock_rect();
        let reach = base as f32 * 2.2;
        if self.drag.is_some() || self.menu.is_some() || self.alert.is_some() || y < (rest.y - (big - base)) as f32 || x < rest.x as f32 - reach || x > rest.right() as f32 + reach {
            return vec![base; n];
        }
        let pad = self.m.p(6.0);
        let gap = self.m.p(4.0);
        (0..n)
            .map(|i| {
                let sep = if i >= bin { self.m.p(SEPARATOR) } else { 0 };
                let c = rest.x as f32 + pad as f32 + sep as f32 + i as f32 * (base + gap) as f32 + base as f32 / 2.0;
                let d = gfx::abs(x - c) / reach;
                let f = (1.0 - d * d).max(0.0);
                base + ((big - base) as f32 * f) as i32
            })
            .collect()
    }

    fn full_damage(&mut self) {
        self.damage.add(self.screen, self.screen);
    }

    fn add_damage(&mut self, r: Rect) {
        self.damage.add(r, self.screen);
    }

    fn wants_frame(&self) -> bool {
        !self.damage.is_empty() || self.menubar_dirty || self.dock_dirty || self.windows.iter().any(|w| w.redraw || matches!(&w.app, App::Terminal(t) if t.term.needs_render()))
    }

    fn apply_prefs(&mut self) {
        let current = prefs::generation();
        if current == self.prefs_gen {
            return;
        }
        let first = self.prefs_gen == u64::MAX;
        self.prefs_gen = current;
        let old = core::mem::replace(&mut self.prefs, prefs::get());
        let p = self.prefs.clone();
        let (delay, rate) = prefs::repeat(&p);
        input::set_repeat(delay, rate);
        input::set_british(p.british);
        if old.british != p.british {
            self.menubar_dirty = true;
            crate::println!("desktop: keyboard layout {}", if p.british { "British" } else { "U.S." });
        }
        if old.wallpaper != p.wallpaper {
            match self.show_wallpaper(&p.wallpaper) {
                Ok(()) => self.wall_missing = false,
                Err(why) if first => {
                    crate::println!("desktop: wallpaper {:?} not shown yet: {why}", p.wallpaper);
                    self.wall_missing = true;
                }
                Err(why) => {
                    crate::println!("desktop: wallpaper {:?} failed: {why}", p.wallpaper);
                    for w in &mut self.windows {
                        if let App::Settings(st) = &mut w.app {
                            st.wallpaper_failed(format!("That picture can't be used: {why}."));
                            w.redraw = true;
                        }
                    }
                    let back = old.wallpaper.clone();
                    prefs::update(|q| q.wallpaper = back);
                    self.prefs.wallpaper = old.wallpaper.clone();
                    self.prefs_gen = prefs::generation();
                }
            }
            self.full_damage();
            self.drives_gen = u64::MAX;
        }
        if (old.term_scheme, old.term_font, old.term_opacity, old.term_size) != (p.term_scheme, p.term_font, p.term_opacity, p.term_size) {
            self.restyle_terminals();
            if !first {
                crate::println!(
                    "desktop: terminal style {}, {}, {} pt, {}% opaque",
                    term::SCHEMES[p.term_scheme].name,
                    term::FONTS[p.term_font].0,
                    p.term_size as i32,
                    (p.term_opacity * 100.0 + 0.5) as i32
                );
            }
        }
        let size = dock_icon_size(&self.m, &p);
        if size != self.dock_size || old.magnify_size != p.magnify_size || old.magnify != p.magnify {
            self.dock_size = size;
            self.icons = dock_icons(&self.slots, size);
            self.dock_big = if p.magnify { dock_icons(&self.slots, magnified_size(&self.m, &p, size)) } else { Vec::new() };
        }
        if old.accent != p.accent {
            for w in &mut self.windows {
                w.redraw = true;
            }
        }
        if theme::set_dark(prefs::wants_dark(&p, clock::now())) || old.appearance != p.appearance {
            self.restyle();
        }
        if old.tz_minutes != p.tz_minutes {
            self.icon_day = u64::MAX;
            self.minute = u64::MAX;
        }
        if old.show_drives != p.show_drives {
            self.drives_gen = u64::MAX;
        }
        self.menubar_dirty = true;
        self.dock_dirty = true;
        self.full_damage();
    }

    fn show_wallpaper(&mut self, choice: &prefs::Wallpaper) -> Result<(), String> {
        let started = timer::now();
        let (w, h) = (self.screen.w, self.screen.h);
        self.walls = match choice {
            prefs::Wallpaper::Image(path) => picture::load(path, w, h, true).map(art::wallpapers_from)?,
            other => art::wallpapers(w, h, other),
        };
        crate::println!("desktop: wallpaper {choice:?} in {} ms", timer::ticks_to_us(timer::now() - started) / 1000);
        Ok(())
    }

    fn restyle(&mut self) {
        for w in &mut self.windows {
            w.redraw = true;
        }
        if let Some(a) = &mut self.alert {
            let m = self.m;
            render_alert(a, &m);
        }
        self.redraw_menu();
        self.dock_dirty = true;
        self.menubar_dirty = true;
        self.full_damage();
    }

    fn refresh_drives(&mut self) {
        let current = vfs::generation();
        if self.wall_missing && current != self.drives_gen {
            let choice = self.prefs.wallpaper.clone();
            if self.show_wallpaper(&choice).is_ok() {
                self.wall_missing = false;
                self.full_damage();
            }
        }
        if current == self.drives_gen || !matches!(self.mode, Mode::Desktop) {
            return;
        }
        self.drives_gen = current;
        for d in &self.drives {
            self.damage.add(d.rect, self.screen);
        }
        let vols = if self.prefs.show_drives { vfs::with(|fs| fs.volumes()).unwrap_or_default() } else { Vec::new() };
        let mut items: Vec<(usize, String, String, files::EntryKind, u64)> = vols.into_iter().filter(|v| !v.system).map(|v| (v.id, v.name, v.path, files::EntryKind::Drive, 0)).collect();
        if let Some(d) = &self.desk {
            items.extend(d.entries().iter().map(|e| (usize::MAX, e.name.clone(), e.path.clone(), e.kind, e.mtime)));
        }
        let mut made = 0;
        let mut waiting = false;
        let m = self.m;
        let (cw, ch) = (m.p(96.0), m.p(92.0));
        let size = m.p(56.0);
        let mut icons: Vec<(files::EntryKind, Surface)> = Vec::new();
        let top = m.menu_h + m.p(14.0);
        let bottom = self.dock.y.min(self.screen.h) - m.p(6.0);
        let mut x = self.screen.w - m.p(18.0) - cw;
        let mut y = top;
        let mut out = Vec::new();
        for (id, name, path, kind, mtime) in items {
            if y + ch > bottom && y > top {
                y = top;
                x -= cw + m.p(8.0);
            }
            let app;
            let icon = if path.ends_with(".app") {
                app = art::app_icon_for(size, &path, name.trim_end_matches(".app"));
                &app
            } else {
                if !icons.iter().any(|(k, _)| *k == kind) {
                    icons.push((kind, desk_icon(kind, size)));
                }
                &icons.iter().find(|(k, _)| *k == kind).expect("icon").1
            };
            let rect = Rect::new(x, y, cw, ch);
            let mut s = Surface::new(cw, ch, 0);
            let clip = s.bounds();
            let selected = self.desk_sel.as_deref() == Some(path.as_str());
            if selected {
                s.rounded(Rect::new((cw - icon.w) / 2 - m.p(4.0), 0, icon.w + m.p(8.0), icon.h + m.p(4.0)), m.f(6.0), rgba(0, 0, 0, 70));
            }
            let mut look = thumbs::Look::Failed;
            if kind == files::EntryKind::Image {
                if thumbs::draw(&path, mtime, size, |_| {}) == thumbs::Look::Missing && made < 2 {
                    thumbs::make(&path, mtime, size);
                    made += 1;
                }
                look = thumbs::draw(&path, mtime, size, |t| s.blit(t, (cw - t.w) / 2, m.p(2.0) + (size - t.h) / 2, clip));
                waiting |= look == thumbs::Look::Missing;
            }
            if look != thumbs::Look::Drawn {
                s.blit(icon, (cw - icon.w) / 2, m.p(2.0), clip);
            }
            let label = ui::ellipsize(Face::Bold, m.small, &name, cw - m.p(8.0));
            let tw = font::measure(Face::Bold, m.small, &label);
            let ty = icon.h + m.p(18.0);
            if selected {
                s.rounded(Rect::new((cw - tw) / 2 - m.p(5.0), ty - m.p(12.0), tw + m.p(10.0), m.p(17.0)), m.f(4.0), prefs::accent());
            } else {
                font::draw(&mut s, ((cw - tw) / 2) as f32 + m.f(0.8), ty + m.p(1.0), Face::Bold, m.small, &label, rgba(0, 0, 0, 160), clip);
            }
            font::draw(&mut s, ((cw - tw) / 2) as f32, ty, Face::Bold, m.small, &label, WHITE, clip);
            self.damage.add(rect, self.screen);
            out.push(DriveIcon { id, name, path, kind, rect, surface: s });
            y += ch + m.p(6.0);
        }
        let log: Vec<String> = out.iter().map(|d| format!("{}@{},{},{},{}", d.name, d.rect.x, d.rect.y, d.rect.w, d.rect.h)).collect();
        let log = log.join("|");
        if log != self.icons_log {
            crate::println!("desktop: icons {log}");
            self.icons_log = log;
        }
        if waiting {
            self.drives_gen = u64::MAX;
        }
        self.drives = out;
    }

    fn show_banner(&mut self, title: &str, message: &str) {
        let m = self.m;
        let w = m.p(340.0);
        let pad = m.p(12.0);
        let icon = art::drive_icon(m.p(36.0), true);
        let lines = wrap(message, Face::Regular, m.small, w - icon.w - 3 * pad);
        let h = (pad * 2 + m.p(18.0) + lines.len() as i32 * m.p(15.0)).max(icon.h + 2 * pad);
        let rect = Rect::new(self.screen.w - w - m.p(10.0), m.menu_h + m.p(10.0), w, h);
        let mut s = Surface::new(w, h, 0);
        s.rounded(s.bounds(), m.f(12.0), theme::get().alert);
        s.rounded_border(s.bounds(), m.f(12.0), 1.0, theme::get().menu_border);
        let clip = s.bounds();
        s.blit(&icon, pad, (h - icon.h) / 2, clip);
        let tx = pad * 2 + icon.w;
        font::draw(&mut s, tx as f32, pad + m.p(12.0), Face::Bold, m.font, title, theme::get().text, clip);
        let mut y = pad + m.p(30.0);
        for l in lines {
            font::draw(&mut s, tx as f32, y, Face::Regular, m.small, &l, theme::get().text, clip);
            y += m.p(15.0);
        }
        if let Some((old, _, _)) = self.banner.take() {
            self.add_damage(old.grow(m.p(4.0)));
        }
        self.add_damage(rect.grow(m.p(4.0)));
        self.banner = Some((rect, s, timer::now() + timer::us_to_ticks(8_000_000)));
    }

    fn handle_requests(&mut self) {
        let mut reqs = Vec::new();
        if let Some(d) = &mut self.desk {
            for r in d.take_requests() {
                reqs.push((DESK, r));
            }
        }
        for w in &mut self.windows {
            if let App::Files(f) = &mut w.app {
                for r in f.take_requests() {
                    reqs.push((w.id, r));
                }
            }
        }
        for (id, r) in reqs {
            match r {
                files::Request::Open(path, kind) => self.open_file(&path, kind),
                files::Request::Delete(paths) => {
                    let title = if paths.len() == 1 {
                        format!("Are you sure you want to delete “{}”?", picture::file_name(&paths[0]))
                    } else {
                        format!("Are you sure you want to delete these {} items?", paths.len())
                    };
                    self.pending_delete = Some((id, paths));
                    self.ask(Cmd::File(FileCmd::ConfirmDelete), &title, "This can't be undone.", "Delete");
                }
                files::Request::DeleteNow(paths) => {
                    let title = if paths.len() == 1 {
                        format!("“{}” will be deleted immediately.", picture::file_name(&paths[0]))
                    } else {
                        format!("These {} items will be deleted immediately.", paths.len())
                    };
                    self.pending_delete = Some((id, paths));
                    self.ask(Cmd::File(FileCmd::ConfirmDelete), &title, "They are on another disk, so they can't go in the Bin. This can't be undone.", "Delete");
                }
                files::Request::EmptyBin => self.file_command(FileCmd::EmptyBin),
                files::Request::QuickLook(path, kind) => self.quick_look(&path, kind),
                files::Request::Alert(title, message) => self.inform(&title, &message),
                files::Request::Activity => {}
            }
            if let Some(i) = self.index(id) {
                self.windows[i].redraw = true;
            }
        }
    }

    fn next_tick(&self, now: u64) -> Option<u64> {
        let second = timer::us_to_ticks(1_000_000);
        let mut t = None;
        if let Mode::Login(l) = &self.mode {
            if l.shaking {
                t = Some(now);
            }
            if l.wait_until > now {
                t = Some(t.map_or(l.wait_until, |v: u64| v.min(l.wait_until)).min(now + second));
            }
        }
        if self.windows.iter().any(|w| matches!(w.app, App::Monitor(_) | App::Disks(_)) && !w.hidden()) {
            t = Some(t.map_or(now + second, |v| v.min(now + second)));
        }
        if let Some(d) = self.desk.as_ref().filter(|_| matches!(self.mode, Mode::Desktop)).and_then(|d| d.deadline(now)) {
            t = Some(t.map_or(d, |v| v.min(d)));
        }
        for w in &self.windows {
            let d = match &w.app {
                App::Files(f) if f.busy() || !w.hidden() => f.deadline(now),
                App::Settings(st) if st.busy() && !w.hidden() => Some(now),
                App::Settings(_) if !w.hidden() => Some(now + second),
                _ => None,
            };
            if let Some(d) = d {
                t = Some(t.map_or(d, |v| v.min(d)));
            }
        }
        for p in &self.procs {
            if let Some(d) = p.wake_at() {
                let d = d.max(now);
                t = Some(t.map_or(d, |v: u64| v.min(d)));
            }
        }
        for w in &self.windows {
            if let App::Client(c) = &w.app
                && let Some(d) = c.closing
            {
                t = Some(t.map_or(d, |v: u64| v.min(d)));
            }
        }
        if let Some((_, _, until)) = &self.banner {
            t = Some(t.map_or(*until, |v| v.min(*until)));
        }
        t
    }

    fn service(&mut self, now: u64) {
        usb::poll(now);
        input::tick(now);
        net::poll(now);
        #[cfg(feature = "pi5")]
        crate::fan::poll(now);
        crate::health::poll(now);
        vfs::poll();
        power::watchdog_pet(crate::WATCHDOG_SECONDS);
        self.poll_input(now);
        if !matches!(self.mode, Mode::Login(_))
            && let Some((title, text)) = crate::health::take_notice()
        {
            self.show_banner(&title, &text);
        }
        self.drain_outputs();
        self.run_procs();
        self.tick_ui(now);
        self.handle_requests();
        self.check_bin(now);
        self.frame(now);
    }

    fn check_bin(&mut self, now: u64) {
        if now < self.bin_check || !matches!(self.mode, Mode::Desktop) {
            return;
        }
        self.bin_check = now + timer::us_to_ticks(BIN_CHECK_US);
        let full = self.user.is_some_and(|u| Files::bin_count(u.home) > 0);
        if full != self.bin_full {
            self.bin_full = full;
            self.dock_dirty = true;
        }
    }

    fn origin_queue(&mut self, origin: Origin) -> Option<&mut VecDeque<u8>> {
        match origin {
            Origin::Serial => Some(&mut self.serial_queue),
            Origin::Term(id) => self.term_mut(id).map(|t| &mut t.input),
        }
    }

    fn take_interrupt(&mut self, origin: Origin) -> bool {
        match origin {
            Origin::Serial => core::mem::take(&mut self.serial_interrupt),
            Origin::Term(id) => match self.term_mut(id) {
                Some(t) if t.interrupt || t.closing => {
                    t.interrupt = false;
                    t.input.clear();
                    true
                }
                Some(_) => false,
                None => true,
            },
        }
    }

    fn pump(&mut self, origin: Origin, until: Option<u64>, want: Want) -> Poll {
        let sink = console::to_log();
        let result = loop {
            if self.take_interrupt(origin) {
                break Poll::Hangup;
            }
            if let Some(p) = self.origin_queue(origin).and_then(|q| shell::from_queue(q, want)) {
                break p;
            }
            let now = timer::now();
            self.service(now);
            if self.take_interrupt(origin) {
                break Poll::Hangup;
            }
            if let Some(p) = self.origin_queue(origin).and_then(|q| shell::from_queue(q, want)) {
                break p;
            }
            match until {
                Some(t) if timer::now() < t => {
                    let mut wake = t.min(now.saturating_add(timer::us_to_ticks(1_000_000)));
                    if self.wants_frame() {
                        wake = wake.min(self.next_frame);
                    }
                    if let Some(x) = self.next_tick(now) {
                        wake = wake.min(x);
                    }
                    crate::idle(now, wake);
                }
                _ => break Poll::Idle,
            }
        };
        console::restore_sink(sink);
        result
    }

    fn run_serial(&mut self, serial: &mut Session) {
        serial.tick(timer::now());
        while let Some(b) = self.serial_queue.pop_front() {
            self.busy = Some(Origin::Serial);
            let action = serial.feed(b, timer::now(), &mut |until, want| self.pump(Origin::Serial, until, want));
            self.busy = None;
            if !matches!(action, Action::None) {
                self.action = Some(action);
                return;
            }
        }
    }

    fn run_terminals(&mut self) {
        let ids: Vec<u32> = self
            .windows
            .iter()
            .filter_map(|w| match &w.app {
                App::Terminal(t) if !t.input.is_empty() && t.session.is_some() => Some(w.id),
                _ => None,
            })
            .collect();
        for id in ids {
            self.run_terminal(id);
            if self.action.is_some() {
                return;
            }
        }
    }

    fn run_terminal(&mut self, id: u32) {
        let Some(t) = self.term_mut(id) else { return };
        let Some(mut session) = t.session.take() else { return };
        let slot = t.slot;
        self.busy = Some(Origin::Term(id));
        let prev = console::to_terminal(slot);
        while let Some(b) = self.term_mut(id).and_then(|t| if t.closing { None } else { t.input.pop_front() }) {
            let action = session.feed(b, timer::now(), &mut |until, want| self.pump(Origin::Term(id), until, want));
            if !matches!(action, Action::None) {
                self.action = Some(action);
                break;
            }
            if session.closed() {
                break;
            }
        }
        console::restore_sink(prev);
        self.busy = None;
        self.drain_outputs();
        match self.term_mut(id) {
            Some(t) if !t.closing && !session.closed() => {
                t.session = Some(session);
                t.note_folder();
            }
            Some(_) => self.remove_window(id),
            None => {}
        }
    }

    fn drain_outputs(&mut self) {
        for w in &mut self.windows {
            if let App::Terminal(t) = &mut w.app
                && let Some(data) = console::take_output(t.slot)
            {
                t.term.feed(&data);
            }
        }
    }

    fn term_mut(&mut self, id: u32) -> Option<&mut TermWin> {
        self.windows.iter_mut().find(|w| w.id == id).and_then(|w| match &mut w.app {
            App::Terminal(t) => Some(t.as_mut()),
            _ => None,
        })
    }

    fn index(&self, id: u32) -> Option<usize> {
        self.windows.iter().position(|w| w.id == id)
    }

    fn focused(&self) -> Option<u32> {
        if !matches!(self.mode, Mode::Desktop) {
            return None;
        }
        self.windows.iter().rev().find(|w| !w.hidden()).map(|w| w.id)
    }

    fn active_kind(&self) -> Option<Kind> {
        let id = self.focused()?;
        self.windows.iter().find(|w| w.id == id).map(|w| w.app.kind())
    }

    fn tick_ui(&mut self, now: u64) {
        let avatar = self.m.p(76.0);
        if let Mode::Login(l) = &mut self.mode
            && l.accounts_gen != accounts::generation()
        {
            l.accounts_gen = accounts::generation();
            let list = accounts::list();
            if l.accounts != list {
                l.avatars = list.iter().map(|a| art::avatar(avatar, a.name)).collect();
                l.selected = l.selected.min(list.len().saturating_sub(1));
                l.accounts = list;
                l.clear_field();
                self.full_damage();
            }
        }
        let minute = clock::now() / 60;
        if minute != self.minute {
            self.minute = minute;
            self.menubar_dirty = true;
            if theme::set_dark(prefs::wants_dark(&self.prefs, clock::now())) {
                self.restyle();
            }
            let day = prefs::local(clock::now()) / 86_400;
            if day != self.icon_day {
                self.icon_day = day;
                self.icons = dock_icons(&self.slots, self.dock_size);
                if self.prefs.magnify {
                    self.dock_big = dock_icons(&self.slots, magnified_size(&self.m, &self.prefs, self.dock_size));
                }
                self.dock_dirty = true;
            }
            if matches!(self.mode, Mode::Login(_)) {
                self.full_damage();
            }
        }
        let mut login_damage = false;
        if let Mode::Login(l) = &mut self.mode {
            if l.shaking {
                if now.saturating_sub(l.shake_start) > timer::us_to_ticks(SHAKE_US) {
                    l.shaking = false;
                }
                login_damage = true;
            }
            if l.wait_until != 0 {
                if now >= l.wait_until {
                    l.wait_until = 0;
                    l.message = None;
                } else if l.failures >= LOCKOUT_AFTER {
                    let left = timer::ticks_to_us(l.wait_until - now) / 1_000_000 + 1;
                    let text = format!("Try again in {left} s");
                    if l.message.as_deref() != Some(&text) {
                        l.message = Some(text);
                    }
                }
                login_damage = true;
            }
        }
        if login_damage {
            let r = self.login_field_band();
            self.add_damage(r);
        }
        self.apply_prefs();
        self.refresh_drives();
        if matches!(self.mode, Mode::Desktop) {
            for name in vfs::take_pulled() {
                self.show_banner("Disk not ejected properly", &format!("Eject “{name}” before you unplug it or switch it off."));
            }
        }
        if let Some((r, _, until)) = &self.banner
            && now >= *until
        {
            let r = r.grow(self.m.p(4.0));
            self.banner = None;
            self.add_damage(r);
        }
        if matches!(self.mode, Mode::Desktop)
            && let Some(d) = &mut self.desk
            && d.tick(now, true)
        {
            self.drives_gen = u64::MAX;
        }
        for w in &mut self.windows {
            let shown = !w.hidden();
            let redraw = match &mut w.app {
                App::Monitor(mon) => mon.sample(now) && shown,
                App::Disks(d) => d.refresh(now) && shown,
                App::Settings(st) => st.tick(now, shown),
                App::Files(f) => f.tick(now, shown) && shown,
                App::Info(x) => x.tick(now, shown),
                App::Calendar(c) => c.tick() && shown,
                _ => false,
            };
            w.redraw |= redraw;
        }
        if matches!(self.mode, Mode::Desktop) && now >= self.wifi_check {
            self.wifi_check = now + timer::us_to_ticks(3_000_000);
            let level = settings::wifi_bars();
            if level != self.wifi_level {
                self.wifi_level = level;
                self.menubar_dirty = true;
            }
        }
    }

    fn apply_deferred(&mut self) {
        if self.busy.is_some() {
            return;
        }
        for cmd in core::mem::take(&mut self.deferred) {
            self.command(cmd);
        }
    }

    fn frame(&mut self, now: u64) {
        if now < self.next_frame || !self.wants_frame() {
            return;
        }
        self.update_surfaces();
        self.update_cursor();
        let rects = self.damage.take();
        if rects.is_empty() {
            return;
        }
        let bands = bands(&rects, crate::smp::online());
        let mut back = core::mem::replace(&mut self.back, Surface::new(0, 0, 0));
        {
            let me = Shared(self as *const Desktop);
            let out = Shared(&mut back as *mut Surface as *const Surface);
            crate::smp::parallel(bands.len(), &|i| unsafe { (*me.get()).compose(&mut *(out.get() as *mut Surface), bands[i]) });
        }
        self.back = back;
        let me = Shared(self as *const Desktop);
        crate::smp::parallel(bands.len(), &|i| unsafe { (*me.get()).present(bands[i]) });
        self.frames += 1;
        self.next_frame = timer::now() + timer::us_to_ticks(FRAME_US);
    }

    fn present(&self, r: Rect) {
        let fb = &self.fb;
        for y in r.y..r.bottom() {
            let src = &self.back.px[(y * self.back.w + r.x) as usize..(y * self.back.w + r.right()) as usize];
            let dst = (fb.base + y as usize * fb.pitch as usize + r.x as usize * 4) as *mut u32;
            if fb.swap_rb {
                for (i, &p) in src.iter().enumerate() {
                    let p = (p & 0x0000_FF00) | (p >> 16 & 0xFF) | (p & 0xFF) << 16;
                    unsafe { dst.add(i).write_volatile(p) };
                }
            } else {
                unsafe { core::ptr::copy_nonoverlapping(src.as_ptr(), dst, src.len()) };
            }
        }
    }

    fn update_surfaces(&mut self) {
        if self.menubar_dirty && matches!(self.mode, Mode::Desktop) {
            self.render_menubar();
        }
        self.menubar_dirty = false;
        if self.dock_dirty && matches!(self.mode, Mode::Desktop) {
            self.render_dock();
        }
        self.dock_dirty = false;
        let focused = self.focused();
        let m = self.m;
        let mut damage = Vec::new();
        let mut bars = Vec::new();
        for g in 0..self.tab_groups.len() {
            let Some(v) = self.visible_tab(g) else { continue };
            let Some(i) = self.index(v) else { continue };
            let Some(rect) = self.tab_bar_rect(i) else { continue };
            let titles: Vec<String> = self.tab_groups[g].iter().filter_map(|&t| self.index(t)).map(|k| self.windows[k].tab_title(self.user)).collect();
            let at = self.tab_groups[g].iter().position(|&t| t == v).unwrap_or(0);
            bars.push((v, rect, at, titles));
        }
        for w in &mut self.windows {
            if w.hidden() {
                continue;
            }
            let active = Some(w.id) == focused;
            let bar = bars.iter_mut().find(|b| b.0 == w.id);
            match &bar {
                Some(b) if b.3 != w.tab_titles => {
                    w.tab_titles = core::mem::take(&mut bar.unwrap().3);
                    w.redraw = true;
                }
                None if !w.tab_titles.is_empty() => w.tab_titles.clear(),
                _ => {}
            }
            let bar = bars.iter().find(|b| b.0 == w.id).map(|b| (b.1, b.2));
            if w.surface.w != w.frame.w || w.surface.h != w.frame.h {
                w.surface = Surface::new(w.frame.w, w.frame.h, WHITE);
                w.redraw = true;
            }
            if w.redraw {
                w.redraw = false;
                draw_window(w, &m, active, &self.info, self.user, bar);
                damage.push(w.frame);
                #[cfg(feature = "qemu")]
                if let App::Settings(st) = &mut w.app {
                    for (name, r) in st.take_announced() {
                        crate::println!("desktop: wifi network {name} at {} {}", w.frame.x + r.x + r.w / 2, w.frame.y + r.y + r.h / 2);
                    }
                }
            } else if let App::Terminal(t) = &mut w.app
                && t.term.needs_render()
                && let Some(r) = t.term.render(&mut w.surface, &t.lay, active, false)
            {
                damage.push(r.offset(w.frame.x, w.frame.y));
            }
        }
        for r in damage {
            self.add_damage(r);
        }
    }

    fn cursor_surface(&self) -> &art::Cursor {
        cursor_of(&self.cursors, self.cursor)
    }

    fn update_cursor(&mut self) {
        let c = self.cursor_surface();
        let r = Rect::new(self.mx as i32 - c.hot.0, self.my as i32 - c.hot.1, c.surface.w, c.surface.h);
        if r != self.cursor_rect {
            let old = self.cursor_rect;
            self.add_damage(old);
            self.add_damage(r);
            self.cursor_rect = r;
        }
    }

    fn compose(&self, back: &mut Surface, r: Rect) {
        match &self.mode {
            Mode::Login(l) => {
                back.copy_from(&self.walls.dim, 0, 0, r);
                draw_login(back, &self.m, l, r, timer::now());
            }
            Mode::Desktop => {
                let ri = self.corners.size;
                let inside = |a: Rect| a.intersect(&r) == r;
                let covered = self.windows.iter().rposition(|w| {
                    let f = w.frame;
                    !w.hidden() && w.opaque() && (inside(Rect::new(f.x, f.y + ri, f.w, f.h - 2 * ri)) || inside(Rect::new(f.x + ri, f.y, f.w - 2 * ri, f.h)))
                });
                if covered.is_none() {
                    back.copy_from(&self.walls.sharp, 0, 0, r);
                    for d in &self.drives {
                        if !d.rect.intersect(&r).is_empty() {
                            back.blit(&d.surface, d.rect.x, d.rect.y, r);
                        }
                    }
                }
                let focused = self.windows.iter().rev().find(|w| !w.hidden()).map(|w| w.id);
                for w in &self.windows[covered.unwrap_or(0)..] {
                    if w.hidden() {
                        continue;
                    }
                    let shadow = if Some(w.id) == focused { &self.shadow_active } else { &self.shadow_inactive };
                    if covered.is_none_or(|c| self.windows[c].id != w.id) {
                        shadow.draw(back, w.frame, r, self.corners.size, w.opaque());
                    }
                    self.corners.blit(back, &w.surface, w.frame, r, w.opaque());
                }
                if let Some(lp) = &self.pad {
                    back.copy_from(&lp.surface, 0, 0, r);
                }
                back.blit(&self.dock_surface, self.dock_area.x, self.dock_area.y, r);
                if let Some((rect, s, _)) = &self.banner {
                    let blur = self.m.p(8.0);
                    if !rect.grow(2 * blur).intersect(&r).is_empty() {
                        back.blend_fill(Rect::new(rect.x + self.m.p(2.0), rect.bottom(), rect.w - self.m.p(4.0), self.m.p(2.0)).intersect(&r), rgba(0, 0, 0, 30));
                        back.blit(s, rect.x, rect.y, r);
                    }
                }
                if let Some((rect, s)) = &self.tooltip {
                    back.blit(s, rect.x, rect.y, r);
                }
                if self.pad.is_none() {
                    back.copy_from(&self.menubar, 0, 0, r);
                }
                if let Some(menu) = &self.menu {
                    let blur = self.m.p(9.0);
                    back.mask(&menu.shadow, menu.rect.x - 2 * blur, menu.rect.y - 2 * blur + self.m.p(4.0), rgb(0, 0, 0), r);
                    back.blit(&menu.surface, menu.rect.x, menu.rect.y, r);
                }
                if let Some(sp) = &self.spot {
                    let blur = self.m.p(16.0);
                    back.mask(&sp.shadow, sp.rect.x - 2 * blur, sp.rect.y - 2 * blur + self.m.p(8.0), rgb(0, 0, 0), r);
                    back.blit(&sp.surface, sp.rect.x, sp.rect.y, r);
                }
                if let Some(alert) = &self.alert {
                    let blur = self.m.p(16.0);
                    back.mask(&alert.shadow, alert.rect.x - 2 * blur, alert.rect.y - 2 * blur + self.m.p(8.0), rgb(0, 0, 0), r);
                    back.blit(&alert.surface, alert.rect.x, alert.rect.y, r);
                }
                if let Some(g) = &self.ghost {
                    back.blit(&g.surface, g.rect.x, g.rect.y, r);
                }
            }
        }
        let c = cursor_of(&self.cursors, self.cursor);
        back.blit(&c.surface, self.cursor_rect.x, self.cursor_rect.y, r);
    }

    fn poll_input(&mut self, now: u64) {
        while let Some(b) = uart::read_byte() {
            shell::queue_key(&mut self.serial_queue, b, SERIAL_MAX);
        }
        while let Some(b) = input::read_byte() {
            self.key(b, now);
        }
        if self.esc == 1 {
            self.esc = 0;
            self.escape_key();
        }
        if self.app_esc == 1 {
            self.app_esc = 0;
            self.app_key(Key::Esc);
        }
        let mut keys = core::mem::take(&mut self.scratch_keys);
        input::take_shortcuts(&mut keys);
        for &c in &keys {
            self.shortcut(c);
        }
        keys.clear();
        self.scratch_keys = keys;
        let mut events = core::mem::take(&mut self.scratch_mouse);
        input::take_mouse(&mut events);
        for &e in &events {
            self.mouse(e, now);
        }
        events.clear();
        self.scratch_mouse = events;
    }

    fn escape_key(&mut self) {
        if self.alert.is_some() {
            self.close_alert();
        } else if self.menu.is_some() {
            self.close_menu();
        } else if self.pad.is_some() {
            self.pad_key(Key::Esc);
        }
    }

    fn modal_key(&mut self, b: u8) -> bool {
        if self.alert.is_none() && self.menu.is_none() {
            return false;
        }
        match (self.esc, b) {
            (0, 0x1B) => self.esc = 1,
            (1, b'[') | (1, b'O') => self.esc = 2,
            (1, _) => {
                self.esc = 0;
                self.escape_key();
                return self.modal_key(b);
            }
            (2, 0x40..=0x7E) => {
                self.esc = 0;
                if let Some(menu) = &mut self.menu
                    && (b == b'A' || b == b'B')
                {
                    let n = menu.items.len();
                    let mut i = menu.hover.unwrap_or(if b == b'A' { 0 } else { n - 1 });
                    for _ in 0..n {
                        i = if b == b'A' { (i + n - 1) % n } else { (i + 1) % n };
                        if menu.items[i].enabled {
                            break;
                        }
                    }
                    menu.hover = Some(i);
                    self.redraw_menu();
                }
            }
            (2, _) => {}
            (_, b'\r') => {
                if let Some(alert) = &self.alert {
                    let cmd = alert.confirm;
                    self.close_alert();
                    self.command(cmd);
                } else if let Some(menu) = &self.menu {
                    let cmd = menu.hover.map(|i| (menu.items[i].cmd, menu.items[i].enabled));
                    self.close_menu();
                    if let Some((cmd, true)) = cmd {
                        self.command(cmd);
                    }
                }
            }
            _ => {}
        }
        true
    }

    fn key(&mut self, b: u8, now: u64) {
        if matches!(self.mode, Mode::Login(_)) {
            self.login_key(b, now);
            return;
        }
        if self.spot.is_some() || self.pad.is_some() {
            if let Some(k) = self.decode_key(b) {
                self.app_key(k);
            }
            return;
        }
        if self.modal_key(b) {
            return;
        }
        let Some(id) = self.focused() else { return };
        let Some(i) = self.index(id) else { return };
        if let App::Client(c) = &self.windows[i].app
            && self.app_esc == 0
            && (1..=26).contains(&b)
            && !matches!(b, 8 | 9 | 10 | 13)
        {
            let pid = c.proc;
            self.send(pid, Event { kind: procs::EV_KEY, window: id, b: client::mods(), c: (b'a' + b - 1) as u32, ..Event::default() });
            return;
        }
        match &mut self.windows[i].app {
            App::Terminal(t) => {
                shell::queue_key(&mut t.input, b, INPUT_MAX);
                t.term.scroll_to_bottom();
            }
            _ => {
                if let Some(k) = self.decode_key(b) {
                    self.app_key(k);
                }
            }
        }
    }

    fn decode_key(&mut self, b: u8) -> Option<Key> {
        if self.app_esc == 0 && b >= 0x80 {
            let (code, left) = self.app_utf8;
            self.app_utf8 = match b {
                0x80..=0xBF if left > 0 => (code << 6 | (b & 0x3F) as u32, left - 1),
                0xC2..=0xDF => ((b & 0x1F) as u32, 1),
                0xE0..=0xEF => ((b & 0x0F) as u32, 2),
                0xF0..=0xF4 => ((b & 0x07) as u32, 3),
                _ => (0, 0),
            };
            return match self.app_utf8 {
                (code, 0) if b & 0xC0 == 0x80 && left == 1 => char::from_u32(code).map(Key::Char),
                _ => None,
            };
        }
        self.app_utf8 = (0, 0);
        match (self.app_esc, b) {
            (0, 0x1B) => {
                self.app_esc = 1;
                None
            }
            (1, b'[') | (1, b'O') => {
                self.app_esc = 2;
                self.app_num = 0;
                self.app_mod = false;
                None
            }
            (1, 0x20..=0x7E) => {
                self.app_esc = 0;
                None
            }
            (1, _) => {
                self.app_esc = 0;
                self.app_key(Key::Esc);
                self.decode_key(b)
            }
            (2, b';') => {
                self.app_mod = true;
                None
            }
            (2, b'0'..=b'9') if self.app_mod => None,
            (2, b'0'..=b'9') => {
                self.app_num = self.app_num.saturating_mul(10).saturating_add((b - b'0') as u16);
                None
            }
            (2, _) => {
                self.app_esc = 0;
                match (b, self.app_num) {
                    (b'A', _) => Some(Key::Up),
                    (b'B', _) => Some(Key::Down),
                    (b'C', _) => Some(Key::Right),
                    (b'D', _) => Some(Key::Left),
                    (b'H', _) | (b'~', 1) | (b'~', 7) => Some(Key::Home),
                    (b'F', _) | (b'~', 4) | (b'~', 8) => Some(Key::End),
                    (b'~', 3) => Some(Key::Delete),
                    (b'~', 5) => Some(Key::PageUp),
                    (b'~', 6) => Some(Key::PageDown),
                    _ => None,
                }
            }
            (_, b'\r') | (_, b'\n') => Some(Key::Enter),
            (_, 0x7F) | (_, 0x08) => Some(Key::Back),
            (_, b'\t') => Some(Key::Tab),
            (_, 0x20..=0x7E) => Some(Key::Char(b as char)),
            _ => None,
        }
    }

    fn app_key(&mut self, k: Key) {
        if self.pad.is_some() {
            self.pad_key(k);
            return;
        }
        if self.spot.is_some() {
            self.spot_key(k);
            return;
        }
        if self.alert.is_some() || self.menu.is_some() || !matches!(self.mode, Mode::Desktop) {
            return;
        }
        let Some(id) = self.focused() else { return };
        let Some(i) = self.index(id) else { return };
        let m = self.m;
        if let App::Client(c) = &self.windows[i].app {
            let pid = c.proc;
            self.send(pid, client::key_event(id, k));
            return;
        }
        if matches!(k, Key::Esc | Key::Char(' ')) && matches!(&self.windows[i].app, App::Viewer(v) if v.quick) || k == Key::Esc && matches!(self.windows[i].app, App::Info(_)) {
            self.close_window(id);
            return;
        }
        if let App::Disks(d) = &mut self.windows[i].app {
            let a = d.key(k);
            self.disks_action(id, a);
            return;
        }
        let changed = match &mut self.windows[i].app {
            App::Settings(s) => s.key(k),
            App::Files(f) => f.key(&m, k),
            App::Calendar(c) => c.key(k),
            App::Viewer(v) => v.key(&m, k),
            _ => false,
        };
        if changed {
            self.windows[i].redraw = true;
            self.menubar_dirty = true;
        }
    }

    fn disks_action(&mut self, id: u32, a: disks::Action) {
        let Some(i) = self.index(id) else { return };
        match a {
            disks::Action::None => return,
            disks::Action::Redraw => {}
            disks::Action::FirstAid(vol, name) => {
                let r = vfs::with(|fs| fs.first_aid(vol)).unwrap_or_else(|| Err(String::from("the disks are busy; try again")));
                let text = match r {
                    Ok(s) if s == "checking" || s == "already checking" => format!("First Aid is checking “{name}”…"),
                    Ok(s) => format!("First Aid on “{name}”: {s}"),
                    Err(e) => {
                        self.inform(&format!("First Aid found a problem on “{name}”."), &e);
                        format!("First Aid: {e}")
                    }
                };
                if let App::Disks(d) = &mut self.windows[i].app {
                    d.status = text;
                    d.refresh(u64::MAX);
                }
            }
            disks::Action::Eject(vol) => self.file_command(FileCmd::EjectVolume(vol)),
            disks::Action::Open(path) => {
                self.new_files(&path);
                return;
            }
        }
        if let Some(i) = self.index(id) {
            self.windows[i].redraw = true;
        }
    }

    fn files_shortcut(&mut self, c: u8) -> bool {
        if self.active_kind() != Some(Kind::Files) {
            return false;
        }
        let f = match c {
            b'n' => FileCmd::NewWindow,
            b'N' => FileCmd::NewFolder,
            b'o' | input::KEY_DOWN => FileCmd::Open,
            input::KEY_UP => FileCmd::Up,
            b'[' => FileCmd::Back,
            b']' => FileCmd::Forward,
            input::KEY_SHIFT_DELETE => FileCmd::EmptyBin,
            input::KEY_ALT_DELETE => FileCmd::Delete,
            0x7F => FileCmd::MoveToBin,
            b'e' => FileCmd::Eject,
            b'i' => FileCmd::GetInfo,
            b'1' => FileCmd::Icons,
            b'2' => FileCmd::List,
            b'H' => FileCmd::Home,
            b'C' => FileCmd::Computer,
            b'c' => FileCmd::Copy,
            b'v' => FileCmd::Paste,
            b'a' => FileCmd::SelectAll,
            _ => return false,
        };
        self.command(Cmd::File(f));
        true
    }

    fn shortcut(&mut self, c: u8) {
        if !matches!(self.mode, Mode::Desktop) || self.alert.is_some() {
            return;
        }
        if c == b' ' {
            self.close_menu();
            self.toggle_spotlight();
            return;
        }
        self.close_spotlight();
        self.close_menu();
        if let Some(p) = self.desk_sel.clone() {
            match c {
                b'o' | input::KEY_DOWN => return self.open_desk(&p),
                0x7F => {
                    self.desk_sel = None;
                    return self.bin_paths(&[p]);
                }
                _ => {}
            }
        }
        if self.client_shortcut(c) {
            return;
        }
        if self.files_shortcut(c) {
            return;
        }
        let cmd = match c {
            b'n' => Cmd::NewTerminal,
            b't' => Cmd::NewTab,
            b'{' | input::KEY_PREV_TAB => Cmd::PrevTab,
            b'}' | input::KEY_NEXT_TAB => Cmd::NextTab,
            b'1'..=b'9' if self.active_kind() == Some(Kind::Terminal) => Cmd::SelectTab((c - b'1') as usize),
            b'w' => Cmd::Close,
            b'm' => Cmd::Minimize,
            b'q' => Cmd::Quit,
            b'Q' => Cmd::LogOut,
            b'c' | b'C' => Cmd::Copy,
            b'v' | b'V' => Cmd::Paste,
            b'a' => Cmd::SelectAll,
            b'k' => Cmd::ClearScrollback,
            b'=' | b'+' => Cmd::Bigger,
            b'-' => Cmd::Smaller,
            b'0' => Cmd::ActualSize,
            b',' => Cmd::Settings,
            b'\t' | b'`' => {
                self.cycle_windows();
                return;
            }
            _ => return,
        };
        self.command(cmd);
    }

    fn cycle_windows(&mut self) {
        let visible: Vec<u32> = self.windows.iter().filter(|w| !w.hidden()).map(|w| w.id).collect();
        if visible.len() > 1 {
            self.raise(visible[0]);
        }
    }

    fn command(&mut self, cmd: Cmd) {
        let busy = self.busy.is_some();
        if busy && matches!(cmd, Cmd::LogOut | Cmd::ConfirmLogOut | Cmd::ConfirmRestart | Cmd::ConfirmShutDown) {
            for w in &mut self.windows {
                if let App::Terminal(t) = &mut w.app {
                    t.interrupt = true;
                }
            }
            self.serial_interrupt = true;
            self.deferred.push(cmd);
            return;
        }
        let focused = self.focused();
        match cmd {
            Cmd::About => self.open_app(Kind::About),
            Cmd::Pane(i) => self.open_settings(i),
            Cmd::Layout(b) => prefs::update(|p| p.british = b),
            Cmd::Dark => {
                let dark = theme::get().dark;
                prefs::update(|p| p.appearance = if dark { 0 } else { 1 });
            }
            Cmd::WifiOff => {
                let _ = crate::wifi::disconnect();
                self.wifi_check = 0;
            }
            Cmd::Settings if self.active_kind() == Some(Kind::Terminal) => self.open_settings(settings::PANE_TERMINAL),
            Cmd::Settings => self.open_app(Kind::Settings),
            Cmd::Monitor => self.open_app(Kind::Monitor),
            Cmd::Disks => self.open_app(Kind::Disks),
            Cmd::NewTerminal => {
                self.new_terminal();
            }
            Cmd::NewTab => self.new_tab(),
            Cmd::NextTab => self.step_tab(true),
            Cmd::PrevTab => self.step_tab(false),
            Cmd::SelectTab(k) => self.select_tab_number(k),
            Cmd::MoveTabToWindow => self.move_tab_out(),
            Cmd::MergeWindows => self.merge_windows(),
            Cmd::Restart => self.ask(Cmd::ConfirmRestart, "Are you sure you want to restart now?", "Open terminals will close.", "Restart"),
            Cmd::ShutDown => self.ask(Cmd::ConfirmShutDown, "Are you sure you want to shut down now?", "Open terminals will close.", "Shut Down"),
            Cmd::LogOut => {
                let name = self.user.map_or("", |u| u.name);
                let title = format!("Are you sure you want to log out {name}?");
                self.ask(Cmd::ConfirmLogOut, &title, "Open terminals will close.", "Log Out")
            }
            Cmd::ConfirmRestart => self.action = Some(Action::Reboot),
            Cmd::ConfirmShutDown => self.action = Some(Action::PowerOff),
            Cmd::ConfirmLogOut => self.log_out(),
            Cmd::Close => {
                if let Some(id) = focused {
                    self.close_window(id);
                }
            }
            Cmd::Quit => {
                if let Some(pid) = self.focused_proc() {
                    self.quit_proc(pid);
                } else if let Some(kind) = self.active_kind() {
                    let ids: Vec<u32> = self.windows.iter().filter(|w| w.app.kind() == kind).map(|w| w.id).collect();
                    for id in ids {
                        self.close_window(id);
                    }
                }
            }
            Cmd::Minimize => {
                if let Some(id) = focused {
                    self.minimize(id);
                }
            }
            Cmd::Zoom => {
                if let Some(id) = focused {
                    self.zoom(id);
                }
            }
            Cmd::BringAll => {
                for w in &mut self.windows {
                    if w.minimized {
                        w.minimized = false;
                        w.redraw = true;
                    }
                }
                self.full_damage();
            }
            Cmd::Focus(id) => {
                if let Some(i) = self.index(id) {
                    if self.windows[i].tab_hidden {
                        self.select_tab(id);
                    } else {
                        self.windows[i].minimized = false;
                        self.raise(id);
                    }
                }
            }
            Cmd::Copy => {
                if let Some(id) = focused
                    && let Some(t) = self.term_mut(id)
                {
                    let text = t.term.selected_text();
                    if !text.is_empty() {
                        self.clipboard = text;
                    }
                }
            }
            Cmd::Paste => {
                let text = self.clipboard.clone();
                if let Some(id) = focused
                    && let Some(t) = self.term_mut(id)
                {
                    for b in text.bytes() {
                        if t.input.len() < INPUT_MAX {
                            t.input.push_back(if b == b'\n' { b'\r' } else { b });
                        }
                    }
                    t.term.scroll_to_bottom();
                }
            }
            Cmd::SelectAll => {
                if let Some(id) = focused
                    && let Some(t) = self.term_mut(id)
                {
                    t.term.select_all();
                }
            }
            Cmd::ClearScrollback => {
                if let Some(id) = focused
                    && let Some(t) = self.term_mut(id)
                {
                    t.term.clear_scrollback();
                }
            }
            Cmd::Bigger | Cmd::Smaller | Cmd::ActualSize => {
                if let Some(id) = focused {
                    self.zoom_text(id, cmd);
                }
            }
            Cmd::File(f) => self.file_command(f),
            Cmd::Help => {
                if self.active_kind() != Some(Kind::Terminal) {
                    self.new_terminal();
                }
                if let Some(id) = self.focused()
                    && let Some(t) = self.term_mut(id)
                {
                    for &b in b"help\r" {
                        t.input.push_back(b);
                    }
                }
            }
            Cmd::Nothing => {}
        }
        self.menubar_dirty = true;
    }

    fn focused_files(&mut self) -> Option<&mut Files> {
        let id = self.focused()?;
        let i = self.index(id)?;
        match &mut self.windows[i].app {
            App::Files(f) => Some(f.as_mut()),
            _ => None,
        }
    }

    fn file_command(&mut self, f: FileCmd) {
        let m = self.m;
        match f {
            FileCmd::NewWindow => {
                let path = self.focused_files().map(|x| x.path.clone()).unwrap_or_else(|| self.user.map_or("/", |u| u.home).to_string());
                self.new_files(&path);
                return;
            }
            FileCmd::OpenDrive(id) => {
                if let Some(d) = self.drives.iter().find(|d| d.id == id) {
                    let path = d.path.clone();
                    self.new_files(&path);
                }
                return;
            }
            FileCmd::DeskOpen => {
                if let Some(p) = self.desk_sel.clone() {
                    self.open_desk(&p);
                }
                return;
            }
            FileCmd::DeskBin => {
                if let Some(p) = self.desk_sel.take() {
                    self.bin_paths(&[p]);
                }
                return;
            }
            FileCmd::DeskNewFolder => {
                if let Some(d) = &mut self.desk {
                    d.new_folder();
                    d.stop_rename();
                    self.desk_sel = d.selection().first().cloned();
                }
                self.drives_gen = u64::MAX;
                return;
            }
            FileCmd::EjectVolume(id) => {
                match vfs::with(|fs| fs.eject(id)) {
                    Some(Ok(_)) => {}
                    Some(Err(e)) => self.inform("The disk couldn't be ejected.", &format!("It failed because {}. Close files on it and try again.", files::why(e))),
                    None => self.inform("The disk couldn't be ejected.", "It is busy. Wait for copying to finish and try again."),
                }
                self.desk_sel = None;
                return;
            }
            FileCmd::ShowWallpapers => {
                self.open_settings(settings::PANE_WALLPAPER);
                return;
            }
            FileCmd::OpenBin => {
                let Some(user) = self.user else { return };
                let bin = files::bin_of(user.home);
                let open = self.windows.iter().find(|w| matches!(&w.app, App::Files(f) if f.in_bin())).map(|w| w.id);
                match open {
                    Some(id) => self.command(Cmd::Focus(id)),
                    None => {
                        if let Some(id) = self.new_files(&bin)
                            && let Some(i) = self.index(id)
                            && let App::Files(x) = &mut self.windows[i].app
                        {
                            x.go(&bin, false);
                        }
                    }
                }
                return;
            }
            FileCmd::EmptyBin => {
                let Some(user) = self.user else { return };
                let n = Files::bin_count(user.home);
                if n == 0 {
                    return;
                }
                let title = if n == 1 { "Are you sure you want to permanently erase the item in the Bin?".to_string() } else { format!("Are you sure you want to permanently erase the {n} items in the Bin?") };
                self.ask(Cmd::File(FileCmd::ConfirmEmptyBin), &title, "This can't be undone.", "Empty Bin");
                return;
            }
            FileCmd::ConfirmEmptyBin => {
                let Some(user) = self.user else { return };
                let focused = self.focused().filter(|id| self.index(*id).is_some_and(|i| matches!(self.windows[i].app, App::Files(_))));
                let any = self.windows.iter().find(|w| matches!(&w.app, App::Files(f) if !f.busy())).map(|w| w.id);
                let id = match focused.or(any) {
                    Some(id) => Some(id),
                    None => self.new_files(&files::bin_of(user.home)),
                };
                if let Some(i) = id.and_then(|id| self.index(id))
                    && let App::Files(x) = &mut self.windows[i].app
                {
                    x.empty_bin();
                    self.windows[i].redraw = true;
                }
                self.bin_check = 0;
                return;
            }
            FileCmd::ConfirmDelete => {
                if let Some((DESK, paths)) = &self.pending_delete
                    && let Some(d) = &mut self.desk
                {
                    d.delete(paths);
                    self.pending_delete = None;
                    self.drives_gen = u64::MAX;
                    return;
                }
                if let Some((id, paths)) = self.pending_delete.take()
                    && let Some(i) = self.index(id)
                    && let App::Files(x) = &mut self.windows[i].app
                {
                    x.delete(&paths);
                    self.windows[i].redraw = true;
                }
                return;
            }
            FileCmd::Copy => {
                if let Some(x) = self.focused_files() {
                    let sel = x.selection();
                    if !sel.is_empty() {
                        self.file_clip = sel;
                    }
                }
                return;
            }
            FileCmd::GetInfo => {
                let Some(x) = self.focused_files() else { return };
                let mut items: Vec<(String, files::EntryKind)> = x.selected_entries().into_iter().take(10).collect();
                if items.is_empty() {
                    items.push((x.path.clone(), files::EntryKind::Folder));
                }
                for (path, kind) in items {
                    self.open_info(&path, kind);
                }
                return;
            }
            FileCmd::OpenWith(n) | FileCmd::AlwaysWith(n) => {
                let paths: Vec<(String, files::EntryKind)> = self.focused_files().map(|x| x.selected_entries()).unwrap_or_default();
                let Some(choice) = self.open_choices.get(n as usize).cloned() else { return };
                for (path, kind) in paths {
                    if kind == files::EntryKind::Folder || kind == files::EntryKind::Drive {
                        continue;
                    }
                    if matches!(f, FileCmd::AlwaysWith(_)) {
                        assoc::remember(&assoc::ext(&path), &choice);
                        crate::println!("desktop: .{} files now open with {choice}", assoc::ext(&path));
                    }
                    if choice.is_empty() {
                        self.open_viewer(&path, kind);
                    } else {
                        self.open_with_app(&choice, &path);
                    }
                }
                return;
            }
            FileCmd::SetWallpaper => {
                let path = self.focused_files().and_then(|x| x.selected_entry().filter(|e| e.kind == files::EntryKind::Image).map(|e| e.path.clone()));
                if let Some(path) = path {
                    prefs::update(|p| p.wallpaper = prefs::Wallpaper::Image(path));
                }
                return;
            }
            _ => {}
        }
        let clip = self.file_clip.clone();
        let Some(id) = self.focused() else { return };
        let Some(i) = self.index(id) else { return };
        let App::Files(x) = &mut self.windows[i].app else { return };
        match f {
            FileCmd::NewFolder => x.new_folder(),
            FileCmd::Open => x.open_selected(),
            FileCmd::Rename => x.start_rename(),
            FileCmd::Delete => x.ask_delete(),
            FileCmd::MoveToBin => x.trash_selected(),
            FileCmd::PutBack => x.put_back_selected(),
            FileCmd::Bin => {
                let bin = x.bin();
                x.go(&bin, true);
            }
            FileCmd::Eject => {
                if let Some(v) = x.can_eject() {
                    x.eject(v);
                }
            }
            FileCmd::Paste => {
                if !clip.is_empty() {
                    x.paste(&clip);
                }
            }
            FileCmd::SelectAll => x.select_all(),
            FileCmd::Icons => x.set_view(files::View::Icons),
            FileCmd::List => x.set_view(files::View::List),
            FileCmd::Back => x.go_back(),
            FileCmd::Forward => x.go_forward(),
            FileCmd::Up => x.go_up(),
            FileCmd::Home => x.go_home(),
            FileCmd::Computer => x.go("/", true),
            FileCmd::Documents => x.go_named("Documents"),
            FileCmd::Downloads => x.go_named("Downloads"),
            FileCmd::Pictures => x.go_named("Pictures"),
            _ => {}
        }
        let _ = m;
        self.windows[i].redraw = true;
    }

    fn inform(&mut self, title: &str, message: &str) {
        self.ask(Cmd::Nothing, title, message, "OK");
        if let Some(a) = &mut self.alert {
            a.single = true;
            let w = a.rect.w;
            let pad = self.m.p(16.0);
            let b = a.buttons[1];
            a.buttons[1] = Rect::new(pad, b.y, w - 2 * pad, b.h);
            let m = self.m;
            render_alert(a, &m);
        }
    }

    fn ask(&mut self, confirm: Cmd, title: &str, message: &str, ok: &'static str) {
        let m = self.m;
        let w = m.p(260.0);
        let pad = m.p(16.0);
        let icon = m.p(56.0);
        let lines = wrap(title, Face::Bold, m.font, w - 2 * pad);
        let msg = wrap(message, Face::Regular, m.small, w - 2 * pad);
        let line_h = m.p(17.0);
        let small_h = m.p(15.0);
        let button_h = m.p(28.0);
        let h = pad + icon + m.p(14.0) + lines.len() as i32 * line_h + m.p(6.0) + msg.len() as i32 * small_h + m.p(18.0) + button_h + pad;
        let rect = Rect::new((self.screen.w - w) / 2, (self.screen.h - h) / 2 - self.screen.h / 10, w, h);
        let bw = (w - 2 * pad - m.p(8.0)) / 2;
        let by = h - pad - button_h;
        let buttons = [Rect::new(pad, by, bw, button_h), Rect::new(w - pad - bw, by, bw, button_h)];
        let blur = m.p(16.0);
        let mut alert = Alert {
            rect,
            surface: Surface::new(w, h, 0),
            shadow: Mask::shadow(w, h, m.f(12.0), blur, 90),
            buttons,
            confirm,
            title: title.to_string(),
            message: message.to_string(),
            ok,
            hover: None,
            single: false,
        };
        render_alert(&mut alert, &m);
        self.close_menu();
        let r = Rect::new(rect.x - 2 * blur, rect.y - 2 * blur, rect.w + 4 * blur, rect.h + 4 * blur + m.p(8.0));
        self.alert = Some(alert);
        self.add_damage(r);
    }

    fn close_alert(&mut self) {
        if let Some(a) = self.alert.take() {
            let blur = self.m.p(16.0);
            self.add_damage(Rect::new(a.rect.x - 2 * blur, a.rect.y - 2 * blur, a.rect.w + 4 * blur, a.rect.h + 4 * blur + self.m.p(8.0)));
        }
    }

    fn log_out(&mut self) {
        let ids: Vec<u32> = self.windows.iter().map(|w| w.id).collect();
        for id in ids {
            self.remove_window(id);
        }
        self.dock_sync = true;
        self.desk = None;
        self.desk_sel = None;
        self.ghost = None;
        self.drives_gen = u64::MAX;
        if let Some(user) = self.user.take() {
            crate::println!("desktop: {} logged out", user.name);
        }
        let mut accounts = Vec::new();
        accounts::each(|a| accounts.push(*a));
        let avatar = self.m.p(76.0);
        self.mode = Mode::Login(Box::new(Login {
            accounts_gen: accounts::generation(),
            avatars: accounts.iter().map(|a| art::avatar(avatar, a.name)).collect(),
            accounts,
            selected: 0,
            field: String::new(),
            message: None,
            failures: 0,
            wait_until: 0,
            shake_start: 0,
            shaking: false,
            pressed: None,
        }));
        self.menu = None;
        self.alert = None;
        self.tooltip = None;
        self.drag = None;
        self.full_damage();
    }

    fn visible_area(&self) -> Rect {
        let top = self.m.menu_h;
        let bottom = self.dock.y.min(self.screen.h) - self.m.p(4.0);
        Rect::new(0, top, self.screen.w, (bottom - top).max(100))
    }

    fn place(&self, w: i32, h: i32) -> Rect {
        let area = self.visible_area();
        let n = self.windows.iter().filter(|w| !w.hidden()).count() as i32;
        let step = self.m.p(24.0);
        let w = w.min(area.w - self.m.p(20.0));
        let h = h.min(area.h - self.m.p(20.0));
        let x = area.x + (area.w - w) / 2 + (n % 6) * step - self.m.p(60.0);
        let y = area.y + ((area.h - h) / 3).max(self.m.p(8.0)) + (n % 6) * step;
        Rect::new(x.clamp(0, (self.screen.w - w).max(0)), y.clamp(area.y, (area.bottom() - h).max(area.y)), w, h)
    }

    fn term_size_for(&self, lay: &Layout, cols: usize, rows: usize) -> (i32, i32) {
        let pad = self.m.p(6.0);
        (cols as i32 * lay.cell_w + 2 * pad, self.m.title_h + rows as i32 * lay.cell_h + pad * 2)
    }

    fn new_terminal(&mut self) -> Option<u32> {
        let user = self.user?;
        let used: Vec<usize> = self
            .windows
            .iter()
            .filter_map(|w| match &w.app {
                App::Terminal(t) => Some(t.slot),
                _ => None,
            })
            .collect();
        let slot = (0..console::TERMINALS).find(|s| !used.contains(s))?;
        let lay = self.term_layout(0);
        let (w, h) = self.term_size_for(&lay, TERM_COLS, TERM_ROWS);
        let frame = self.place(w, h);
        console::discard_output(slot);
        let mut tw = Box::new(TermWin {
            term: Term::new(TERM_COLS, TERM_ROWS),
            lay,
            session: None,
            slot,
            input: VecDeque::new(),
            interrupt: false,
            closing: false,
            zoom: 0,
            label: String::new(),
        });
        layout_terminal(&mut tw, frame, &self.m, 0);
        let prev = console::to_terminal(slot);
        tw.session = Some(Session::windowed(self.info.board, self.info.ram, self.info.boot, user));
        console::restore_sink(prev);
        tw.note_folder();
        tw.term.feed(&console::take_output(slot).unwrap_or_default());
        let id = self.add_window(App::Terminal(tw), frame);
        crate::println!("desktop: terminal {id} opened");
        Some(id)
    }

    fn add_window(&mut self, app: App, frame: Rect) -> u32 {
        let id = self.next_id;
        self.next_id += 1;
        self.windows.push(Window {
            id,
            app,
            frame,
            surface: Surface::new(frame.w, frame.h, WHITE),
            minimized: false,
            restore: None,
            redraw: true,
            hover: false,
            pressed: None,
            tab_hidden: false,
            tab_hover: None,
            tab_titles: Vec::new(),
        });
        self.focus_changed();
        id
    }

    fn new_files(&mut self, path: &str) -> Option<u32> {
        let user = self.user?;
        let m = self.m;
        let f = Files::new(&m, path, user.home, user.uid, user.gid);
        let frame = self.place(m.p(780.0), m.p(480.0));
        let id = self.add_window(App::Files(Box::new(f)), frame);
        crate::println!("desktop: Files {id} opened at {path}");
        crate::println!("desktop: Files {id} at {path} frame {} {} {} {}", frame.x, frame.y, frame.w, frame.h);
        Some(id)
    }

    fn open_viewer(&mut self, path: &str, kind: files::EntryKind) {
        if let Some(id) = self.windows.iter().find(|w| matches!(&w.app, App::Viewer(v) if v.path == path)).map(|w| w.id) {
            if let Some(i) = self.index(id) {
                self.windows[i].minimized = false;
            }
            self.raise(id);
            return;
        }
        let m = self.m;
        let area = self.visible_area();
        let v = Viewer::open(path, kind, area);
        let (w, h) = match v.image_size() {
            Some((iw, ih)) => {
                let k = ((area.w - m.p(80.0)) as f32 / iw as f32).min((area.h - m.p(60.0) - m.title_h) as f32 / ih as f32).min(1.0);
                (((iw as f32 * k) as i32).max(m.p(240.0)), ((ih as f32 * k) as i32 + m.title_h).max(m.p(160.0)))
            }
            None => (m.p(640.0), m.p(480.0)),
        };
        let frame = self.place(w, h);
        let id = self.add_window(App::Viewer(Box::new(v)), frame);
        crate::println!("desktop: viewer {id} opened {path}");
    }

    fn quick_look(&mut self, path: &str, kind: files::EntryKind) {
        if let Some(id) = self.windows.iter().find(|w| matches!(&w.app, App::Viewer(v) if v.path == path && v.quick)).map(|w| w.id) {
            self.close_window(id);
            return;
        }
        let before = self.next_id;
        self.open_viewer(path, kind);
        if self.next_id != before
            && let Some(i) = self.index(before)
            && let App::Viewer(v) = &mut self.windows[i].app
        {
            v.quick = true;
            crate::println!("desktop: quick look {path}");
        }
    }

    fn open_info(&mut self, path: &str, kind: files::EntryKind) {
        if let Some(id) = self.windows.iter().find(|w| matches!(&w.app, App::Info(x) if x.path == path)).map(|w| w.id) {
            if let Some(i) = self.index(id) {
                self.windows[i].minimized = false;
            }
            self.raise(id);
            return;
        }
        let Some(user) = self.user else { return };
        let m = self.m;
        let x = info::Info::new(path, kind, user.uid);
        let (w, h) = (info::Info::width(&m), x.height(&m).min(self.visible_area().h));
        let frame = self.place(w, h);
        let id = self.add_window(App::Info(Box::new(x)), frame);
        crate::println!("desktop: info window {id} at {} {} {}x{}", frame.x, frame.y, frame.w, frame.h);
    }

    fn open_settings(&mut self, pane: usize) {
        self.open_app(Kind::Settings);
        if let Some(w) = self.windows.iter_mut().find(|w| w.app.kind() == Kind::Settings)
            && let App::Settings(s) = &mut w.app
        {
            s.show(pane);
            w.redraw = true;
            crate::println!("desktop: settings pane {} in window at {} {}", settings::PANES[s.pane], w.frame.x, w.frame.y);
        }
    }

    fn open_app(&mut self, kind: Kind) {
        if kind == Kind::Launchpad {
            self.toggle_launchpad();
            return;
        }
        self.close_launchpad();
        if kind == Kind::Terminal {
            let existing = self.windows.iter().rev().find(|w| w.app.kind() == Kind::Terminal && !w.tab_hidden).map(|w| w.id);
            match existing {
                Some(id) => {
                    for w in &mut self.windows {
                        if w.app.kind() == Kind::Terminal && w.minimized {
                            w.minimized = false;
                            w.redraw = true;
                        }
                    }
                    self.raise(id);
                }
                None => {
                    self.new_terminal();
                }
            }
            return;
        }
        if let Some(id) = self.windows.iter().rev().find(|w| w.app.kind() == kind && !w.tab_hidden).map(|w| w.id) {
            if let Some(i) = self.index(id) {
                self.windows[i].minimized = false;
                self.windows[i].redraw = true;
            }
            self.raise(id);
            return;
        }
        if kind == Kind::Files {
            let home = self.user.map_or("/", |u| u.home).to_string();
            self.new_files(&home);
            return;
        }
        let m = self.m;
        let home = self.user.map_or("/", |u| u.home);
        let (app, w, h) = match kind {
            Kind::Settings => (App::Settings(Box::new(Settings::new(home, self.user))), m.p(720.0), m.p(520.0)),
            Kind::Monitor => (App::Monitor(Box::new(apps::Monitor::new(timer::now()))), m.p(520.0), m.p(400.0)),
            Kind::Disks => (App::Disks(Box::new(disks::Disks::new())), m.p(700.0), m.p(460.0)),
            Kind::Calendar => (App::Calendar(Box::new(Calendar::new())), m.p(600.0), m.p(470.0)),
            _ => (App::About, m.p(290.0), m.p(350.0)),
        };
        let frame = self.place(w, h);
        self.add_window(app, frame);
        crate::println!("desktop: {} opened at {} {} {}x{}", kind_name(kind), frame.x, frame.y, frame.w, frame.h);
    }

    fn raise(&mut self, id: u32) {
        let Some(i) = self.index(id) else { return };
        if i + 1 == self.windows.len() && !self.windows[i].hidden() {
            return;
        }
        let w = self.windows.remove(i);
        self.windows.push(w);
        self.focus_changed();
    }

    fn focus_changed(&mut self) {
        let focused = self.focused();
        for w in &mut self.windows {
            let _ = focused;
            w.redraw = true;
        }
        self.menubar_dirty = true;
        self.dock_dirty = true;
        let frames: Vec<Rect> = self.windows.iter().filter(|w| !w.hidden()).map(|w| self.shadow_active.bounds(w.frame).union(&w.frame)).collect();
        for f in frames {
            self.add_damage(f);
        }
    }

    fn window_damage(&mut self, frame: Rect) {
        let r = self.shadow_active.bounds(frame).union(&self.shadow_inactive.bounds(frame)).union(&frame);
        self.add_damage(r);
    }

    fn close_window(&mut self, id: u32) {
        if self.close_client(id) {
            return;
        }
        self.leave_group(id);
        if self.busy == Some(Origin::Term(id)) {
            if let Some(t) = self.term_mut(id) {
                t.closing = true;
                t.interrupt = true;
            }
            if let Some(i) = self.index(id) {
                self.windows[i].minimized = true;
                let f = self.windows[i].frame;
                self.window_damage(f);
                self.focus_changed();
            }
            return;
        }
        self.remove_window(id);
    }

    fn remove_window(&mut self, id: u32) {
        self.leave_group(id);
        let Some(i) = self.index(id) else { return };
        let w = self.windows.remove(i);
        if let App::Terminal(t) = &w.app {
            console::discard_output(t.slot);
            crate::println!("desktop: terminal {id} closed");
        }
        if let Some(Drag::Move { id: d, .. } | Drag::Resize { id: d, .. } | Drag::Light { id: d, .. } | Drag::Select { id: d, .. } | Drag::Content(d)) = self.drag
            && d == id
        {
            self.drag = None;
        }
        self.window_damage(w.frame);
        self.focus_changed();
    }

    fn minimize(&mut self, id: u32) {
        let Some(i) = self.index(id) else { return };
        self.windows[i].minimized = true;
        let f = self.windows[i].frame;
        let w = self.windows.remove(i);
        self.windows.insert(0, w);
        self.window_damage(f);
        self.focus_changed();
    }

    fn zoom(&mut self, id: u32) {
        let area = self.visible_area().grow(-self.m.p(4.0));
        let Some(i) = self.index(id) else { return };
        let w = &mut self.windows[i];
        let old = w.frame;
        let new = match w.restore.take() {
            Some(r) => r,
            None => {
                w.restore = Some(old);
                area
            }
        };
        self.set_frame(id, new);
        self.window_damage(old);
    }

    fn term_layout(&self, zoom: i32) -> Layout {
        let p = &self.prefs;
        let size = self.m.mono * p.term_size / 12.0 * (1.0 + 0.125 * zoom as f32);
        Layout::new(size, p.term_font, p.term_scheme, (p.term_opacity * 255.0 + 0.5) as u8)
    }

    fn restyle_terminals(&mut self) {
        let m = self.m;
        let ids: Vec<(u32, i32)> = self.windows.iter().filter_map(|w| if let App::Terminal(t) = &w.app { Some((w.id, t.zoom)) } else { None }).collect();
        for (id, zoom) in ids {
            let lay = self.term_layout(zoom);
            let tab_h = self.tab_h(id);
            let Some(i) = self.index(id) else { continue };
            let frame = self.windows[i].frame;
            if let App::Terminal(t) = &mut self.windows[i].app {
                t.lay = lay;
                layout_terminal(t, frame, &m, tab_h);
            }
            self.windows[i].redraw = true;
            self.window_damage(frame);
        }
    }

    fn zoom_text(&mut self, id: u32, cmd: Cmd) {
        let m = self.m;
        let tab_h = self.tab_h(id);
        let Some(i) = self.index(id) else { return };
        let frame = self.windows[i].frame;
        let App::Terminal(t) = &mut self.windows[i].app else { return };
        let zoom = match cmd {
            Cmd::Bigger => (t.zoom + 1).min(8),
            Cmd::Smaller => (t.zoom - 1).max(-4),
            _ => 0,
        };
        let lay = self.term_layout(zoom);
        let App::Terminal(t) = &mut self.windows[i].app else { return };
        t.zoom = zoom;
        t.lay = lay;
        let (cols, rows) = (t.term.cols, t.term.rows);
        let pad = m.p(6.0);
        let (w, h) = (cols as i32 * t.lay.cell_w + 2 * pad, m.title_h + tab_h + rows as i32 * t.lay.cell_h + 2 * pad);
        let new = Rect::new(frame.x, frame.y, w.min(self.screen.w), h.min(self.screen.h - m.menu_h));
        self.set_frame(id, new);
        self.window_damage(frame);
    }

    fn set_frame(&mut self, id: u32, frame: Rect) {
        let m = self.m;
        let tab_h = self.tab_h(id);
        let Some(i) = self.index(id) else { return };
        let w = &mut self.windows[i];
        let resized = w.frame.w != frame.w || w.frame.h != frame.h;
        w.frame = frame;
        if resized {
            w.surface = Surface::new(frame.w, frame.h, WHITE);
            w.redraw = true;
            if let App::Terminal(t) = &mut w.app {
                layout_terminal(t, frame, &m, tab_h);
            }
        }
        let client = match &w.app {
            App::Client(c) if resized => Some(c.proc),
            _ => None,
        };
        self.window_damage(frame);
        if let Some(pid) = client {
            let e = Event { kind: procs::EV_RESIZE, window: id, a: frame.w as u32, b: (frame.h - m.title_h).max(1) as u32, c: (m.s * 100.0) as u32, ..Event::default() };
            self.send(pid, e);
        }
    }

    fn group_index(&self, id: u32) -> Option<usize> {
        self.tab_groups.iter().position(|g| g.contains(&id))
    }

    fn tab_h(&self, id: u32) -> i32 {
        if self.group_index(id).is_some() { tabs::height(&self.m) } else { 0 }
    }

    fn tab_bar_rect(&self, i: usize) -> Option<Rect> {
        let w = &self.windows[i];
        let h = self.tab_h(w.id);
        if h == 0 {
            return None;
        }
        match &w.app {
            App::Terminal(_) => Some(Rect::new(0, self.m.title_h, w.frame.w, h)),
            App::Files(_) => Some(files::tab_bar(&self.m, w.frame.w, h)),
            _ => None,
        }
    }

    fn relayout(&mut self, id: u32) {
        let m = self.m;
        let tab_h = self.tab_h(id);
        let Some(i) = self.index(id) else { return };
        let w = &mut self.windows[i];
        let frame = w.frame;
        match &mut w.app {
            App::Terminal(t) => layout_terminal(t, frame, &m, tab_h),
            App::Files(f) => f.tabs_h = tab_h,
            _ => {}
        }
        w.redraw = true;
        self.window_damage(frame);
    }

    fn visible_tab(&self, g: usize) -> Option<u32> {
        self.tab_groups[g].iter().copied().find(|&t| self.index(t).is_some_and(|i| !self.windows[i].tab_hidden))
    }

    fn hide_tab(&mut self, id: u32) {
        let Some(i) = self.index(id) else { return };
        let w = &mut self.windows[i];
        let f = w.frame;
        w.tab_hidden = true;
        w.tab_hover = None;
        w.hover = false;
        w.surface = Surface::new(1, 1, WHITE);
        self.window_damage(f);
    }

    fn show_tab(&mut self, id: u32, frame: Option<Rect>) {
        if let Some(i) = self.index(id) {
            let w = &mut self.windows[i];
            w.tab_hidden = false;
            w.minimized = false;
            if let Some(f) = frame {
                w.frame = f;
            }
            w.surface = Surface::new(w.frame.w, w.frame.h, WHITE);
            w.redraw = true;
        }
        self.relayout(id);
        self.raise(id);
        self.focus_changed();
        crate::println!("desktop: tab {id} shown");
    }

    fn select_tab(&mut self, id: u32) {
        let Some(g) = self.group_index(id) else {
            self.raise(id);
            return;
        };
        let current = self.visible_tab(g);
        if current == Some(id) {
            self.raise(id);
            return;
        }
        let frame = current.and_then(|c| self.index(c)).map(|i| self.windows[i].frame);
        if let Some(c) = current {
            self.hide_tab(c);
        }
        self.show_tab(id, frame);
    }

    fn step_tab(&mut self, forward: bool) {
        let Some(id) = self.focused() else { return };
        let Some(g) = self.group_index(id) else { return };
        let group = &self.tab_groups[g];
        let n = group.len();
        let at = group.iter().position(|&t| t == id).unwrap_or(0);
        let next = group[if forward { (at + 1) % n } else { (at + n - 1) % n }];
        self.select_tab(next);
    }

    fn select_tab_number(&mut self, k: usize) {
        let Some(id) = self.focused() else { return };
        let Some(g) = self.group_index(id) else { return };
        if let Some(&t) = self.tab_groups[g].get(k) {
            self.select_tab(t);
        }
    }

    fn new_tab(&mut self) {
        let Some(id) = self.focused() else {
            self.new_terminal();
            return;
        };
        let Some(i) = self.index(id) else { return };
        let frame = self.windows[i].frame;
        let made = match &self.windows[i].app {
            App::Terminal(_) => self.new_terminal(),
            App::Files(f) => {
                let path = f.path.clone();
                self.new_files(&path)
            }
            _ => return,
        };
        let Some(new) = made else { return };
        match self.group_index(id) {
            Some(g) if self.tab_groups[g].len() >= tabs::MAX => {
                self.tab_groups[g].retain(|&t| t != new);
                return;
            }
            Some(g) => {
                let at = self.tab_groups[g].iter().position(|&t| t == id).map_or(self.tab_groups[g].len(), |p| p + 1);
                self.tab_groups[g].insert(at, new);
            }
            None => self.tab_groups.push(vec![id, new]),
        }
        self.hide_tab(id);
        self.show_tab(new, Some(frame));
    }

    fn leave_group(&mut self, id: u32) {
        let Some(g) = self.group_index(id) else { return };
        let at = self.tab_groups[g].iter().position(|&t| t == id).unwrap_or(0);
        let was_visible = self.index(id).is_some_and(|i| !self.windows[i].tab_hidden);
        let frame = self.index(id).map(|i| self.windows[i].frame);
        self.tab_groups[g].remove(at);
        let rest = self.tab_groups[g].clone();
        if rest.len() < 2 {
            self.tab_groups.remove(g);
        }
        if let Some(&next) = rest.get(at.min(rest.len().saturating_sub(1)))
            && was_visible
        {
            self.show_tab(next, frame);
        }
        for t in rest {
            self.relayout(t);
        }
        if let Some(i) = self.index(id) {
            self.windows[i].tab_hidden = false;
        }
        self.relayout(id);
    }

    fn move_tab_out(&mut self) {
        let Some(id) = self.focused() else { return };
        if self.group_index(id).is_none() {
            return;
        }
        self.leave_group(id);
        let step = self.m.p(24.0);
        if let Some(i) = self.index(id) {
            let f = self.windows[i].frame;
            let area = self.visible_area();
            let moved = Rect::new((f.x + step).min(area.right() - f.w).max(area.x), (f.y + step).min(area.bottom() - f.h).max(area.y), f.w, f.h);
            self.windows[i].surface = Surface::new(f.w, f.h, WHITE);
            self.set_frame(id, moved);
            self.windows[i].redraw = true;
        }
        self.raise(id);
        self.focus_changed();
    }

    fn merge_windows(&mut self) {
        let Some(id) = self.focused() else { return };
        let Some(i) = self.index(id) else { return };
        let kind = self.windows[i].app.kind();
        if !matches!(kind, Kind::Terminal | Kind::Files) {
            return;
        }
        let frame = self.windows[i].frame;
        let mut members: Vec<u32> = match self.group_index(id) {
            Some(g) => self.tab_groups.remove(g),
            None => vec![id],
        };
        let others: Vec<u32> = self.windows.iter().filter(|w| w.app.kind() == kind && !w.minimized && !members.contains(&w.id)).map(|w| w.id).collect();
        for o in others {
            if members.contains(&o) {
                continue;
            }
            match self.group_index(o) {
                Some(g) => members.extend(self.tab_groups.remove(g)),
                None => members.push(o),
            }
        }
        members.truncate(tabs::MAX);
        if members.len() < 2 {
            if members.len() == 1 {
                self.relayout(members[0]);
            }
            return;
        }
        for &t in &members {
            if t != id && self.index(t).is_some_and(|k| !self.windows[k].tab_hidden) {
                self.hide_tab(t);
            }
        }
        self.tab_groups.push(members.clone());
        for &t in &members {
            if let Some(k) = self.index(t) {
                self.windows[k].frame = frame;
            }
            self.relayout(t);
        }
        self.show_tab(id, Some(frame));
    }

    fn tab_click(&mut self, i: usize, x: i32, y: i32) -> bool {
        let Some(bar) = self.tab_bar_rect(i) else { return false };
        let w = &self.windows[i];
        let Some(g) = self.group_index(w.id) else { return false };
        let group = self.tab_groups[g].clone();
        let m = self.m;
        match tabs::hit(&m, bar, group.len(), x - w.frame.x, y - w.frame.y) {
            Some(tabs::Hit::Tab(k)) => self.select_tab(group[k]),
            Some(tabs::Hit::Close(k)) => self.close_window(group[k]),
            Some(tabs::Hit::New) => self.new_tab(),
            None => return false,
        }
        true
    }

    fn login_key(&mut self, b: u8, now: u64) {
        let Mode::Login(l) = &mut self.mode else { return };
        match (self.esc, b) {
            (0, 0x1B) => {
                self.esc = 1;
                return;
            }
            (1, b'[') | (1, b'O') => {
                self.esc = 2;
                return;
            }
            (2, 0x40..=0x7E) => {
                self.esc = 0;
                if (b == b'C' || b == b'D') && l.accounts.len() > 1 {
                    let n = l.accounts.len();
                    l.selected = if b == b'C' { (l.selected + 1) % n } else { (l.selected + n - 1) % n };
                    l.clear_field();
                    self.full_damage();
                }
                return;
            }
            (2, _) => return,
            _ => self.esc = 0,
        }
        if l.wait_until > now || l.accounts.is_empty() {
            return;
        }
        match b {
            b'\r' | b'\n' => {
                self.submit_login(now);
                return;
            }
            0x7F | 0x08 => {
                l.field.pop();
            }
            0x15 => l.clear_field(),
            0x20..=0x7E if l.field.len() < PASSWORD_MAX => l.field.push(b as char),
            _ => return,
        }
        l.message = None;
        let r = self.login_field_band();
        self.add_damage(r);
    }

    fn submit_login(&mut self, now: u64) {
        let Mode::Login(l) = &mut self.mode else { return };
        let Some(account) = l.accounts.get(l.selected).copied() else { return };
        let ok = accounts::login(account.name, l.field.as_bytes());
        l.clear_field();
        match ok {
            Some(user) => {
                crate::println!("desktop: {} logged in", user.name);
                self.user = Some(user);
                let desktop = format!("{}/Desktop", user.home.trim_end_matches('/'));
                vfs::with(|fs| {
                    if fs.resolve(vfs::ROOT, &desktop).is_err() {
                        let _ = fs.mkdir_all(&desktop, user.uid, user.gid);
                    }
                });
                self.desk = Some(Box::new(Files::new(&self.m, &desktop, user.home, user.uid, user.gid)));
                self.drives_gen = u64::MAX;
                self.mode = Mode::Desktop;
                self.menubar_dirty = true;
                self.dock_dirty = true;
                self.full_damage();
                self.refresh_pinned();
                self.new_terminal();
            }
            None => {
                crate::println!("desktop: login failed for {}", account.name);
                l.failures += 1;
                let delay = if l.failures >= LOCKOUT_AFTER { LOCKOUT_US } else { FAIL_DELAY_US };
                l.wait_until = timer::now() + timer::us_to_ticks(delay);
                l.shake_start = now;
                l.shaking = true;
                l.message = Some("Incorrect password".to_string());
                let r = self.login_field_band();
                self.add_damage(r);
            }
        }
    }

    fn login_field_band(&self) -> Rect {
        let lay = login_layout(&self.m, self.screen, 1);
        Rect::new(0, lay.field.y - self.m.p(6.0), self.screen.w, lay.field.h + self.m.p(40.0))
    }

    fn mouse(&mut self, e: Mouse, now: u64) {
        if e.dx != 0 || e.dy != 0 {
            let (dx, dy) = (e.dx as f32, e.dy as f32);
            let gain = if cfg!(feature = "qemu") {
                1.0
            } else {
                let speed = gfx::sqrt(dx * dx + dy * dy);
                (0.8 + speed * 0.09).min(3.0) * self.m.s * prefs::tracking_gain(&self.prefs)
            };
            self.mx = (self.mx + dx * gain).clamp(0.0, (self.screen.w - 1) as f32);
            self.my = (self.my + dy * gain).clamp(0.0, (self.screen.h - 1) as f32);
            self.on_move();
            self.update_cursor();
            self.client_hover();
        }
        if e.wheel != 0 {
            self.on_wheel(if self.prefs.natural { -e.wheel } else { e.wheel });
        }
        let changed = e.buttons ^ self.buttons;
        self.buttons = e.buttons;
        let ctrl = input::modifiers() & input::CTRL != 0;
        if changed & 2 != 0 && e.buttons & 2 != 0 {
            self.on_context();
        }
        if changed & 1 != 0 {
            if e.buttons & 1 != 0 {
                if ctrl && matches!(self.mode, Mode::Desktop) && self.menu.is_none() && self.alert.is_none() {
                    self.on_context();
                } else {
                    self.on_down(now);
                }
            } else {
                self.on_up();
            }
            self.update_cursor();
        }
        #[cfg(feature = "qemu")]
        if changed != 0 {
            crate::println!("desktop: mouse {} {} buttons {}", self.mx as i32, self.my as i32, e.buttons);
        }
    }

    fn hit_window(&self, x: i32, y: i32) -> Option<usize> {
        let edge = self.m.p(4.0);
        self.windows.iter().rposition(|w| !w.hidden() && w.frame.grow(edge).contains(x, y))
    }

    fn edges(&self, w: &Window, x: i32, y: i32) -> u8 {
        if matches!(w.app, App::About) {
            return 0;
        }
        let e = self.m.p(4.0);
        let corner = self.m.p(12.0);
        let f = w.frame;
        let mut edges = 0;
        if x < f.x + e {
            edges |= 1;
        }
        if x >= f.right() - e {
            edges |= 2;
        }
        if y < f.y + e.min(2) {
            edges |= 4;
        }
        if y >= f.bottom() - e {
            edges |= 8;
        }
        if edges & 3 != 0 && (y < f.y + corner) {
            edges |= 4;
        }
        if edges & 3 != 0 && y >= f.bottom() - corner {
            edges |= 8;
        }
        if edges & 12 != 0 && x < f.x + corner {
            edges |= 1;
        }
        if edges & 12 != 0 && x >= f.right() - corner {
            edges |= 2;
        }
        if !f.contains(x, y) && edges == 0 {
            return 0;
        }
        edges
    }

    fn light_at(&self, w: &Window, x: i32, y: i32) -> Option<usize> {
        let (lx, ly) = (x - w.frame.x, y - w.frame.y);
        let cy = self.m.title_h / 2;
        (0..3).find(|&i| {
            let cx = self.m.p(14.0 + 20.0 * i as f32);
            let r = self.m.p(7.0);
            (lx - cx) * (lx - cx) + (ly - cy) * (ly - cy) <= r * r
        })
    }

    fn lights_rect(&self, w: &Window) -> Rect {
        Rect::new(w.frame.x + self.m.p(4.0), w.frame.y, self.m.p(66.0), self.m.title_h)
    }

    fn on_move(&mut self) {
        let (x, y) = (self.mx as i32, self.my as i32);
        let mut cursor = CursorKind::Arrow;
        if let Mode::Login(l) = &mut self.mode {
            let _ = l;
            self.cursor = cursor;
            return;
        }
        match self.drag {
            Some(Drag::Move { id, dx, dy }) => {
                if let Some(i) = self.index(id) {
                    let f = self.windows[i].frame;
                    let nx = (x - dx).clamp(-(f.w - self.m.p(80.0)), self.screen.w - self.m.p(80.0));
                    let ny = (y - dy).clamp(self.m.menu_h, self.screen.h - self.m.title_h);
                    if nx != f.x || ny != f.y {
                        self.windows[i].frame = Rect::new(nx, ny, f.w, f.h);
                        self.windows[i].restore = None;
                        self.window_damage(f);
                        self.window_damage(self.windows[i].frame);
                    }
                }
            }
            Some(Drag::Resize { id, edges, start, mx, my }) => {
                let (dx, dy) = (x - mx, y - my);
                let min_w = self.m.p(240.0).max(2 * (self.shadow_active.half + 1));
                let min_h = self.m.p(140.0).max(2 * (self.shadow_active.half + 1));
                let mut f = start;
                if edges & 1 != 0 {
                    let nx = (start.x + dx).min(start.right() - min_w);
                    f.w = start.right() - nx;
                    f.x = nx;
                }
                if edges & 2 != 0 {
                    f.w = (start.w + dx).max(min_w);
                }
                if edges & 4 != 0 {
                    let ny = (start.y + dy).clamp(self.m.menu_h, start.bottom() - min_h);
                    f.h = start.bottom() - ny;
                    f.y = ny;
                }
                if edges & 8 != 0 {
                    f.h = (start.h + dy).max(min_h);
                }
                if let Some(i) = self.index(id)
                    && self.windows[i].frame != f
                {
                    let old = self.windows[i].frame;
                    self.windows[i].restore = None;
                    self.set_frame(id, f);
                    self.window_damage(old);
                }
                cursor = edge_cursor(edges);
            }
            Some(Drag::Select { id, anchor }) => {
                if let Some(i) = self.index(id) {
                    let f = self.windows[i].frame;
                    if let App::Terminal(t) = &mut self.windows[i].app {
                        let cell = t.term.cell_at(&t.lay, x - f.x, y - f.y);
                        t.term.select(anchor, cell);
                    }
                }
                cursor = CursorKind::Ibeam;
            }
            Some(Drag::Light { id, which }) => {
                if let Some(i) = self.index(id) {
                    let over = self.light_at(&self.windows[i], x, y);
                    let pressed = (over == Some(which)).then_some(which);
                    if self.windows[i].pressed != pressed {
                        self.windows[i].pressed = pressed;
                        self.windows[i].redraw = true;
                    }
                }
            }
            Some(Drag::Dock(_)) => {}
            Some(Drag::Desk { x: ox, y: oy, moving }) => {
                let far = (x - ox).abs() > self.m.p(5.0) || (y - oy).abs() > self.m.p(5.0);
                if !moving && far {
                    if let Some(d) = self.desk_sel.as_ref().and_then(|p| self.drives.iter().find(|d| d.path == *p)) {
                        self.ghost = Some(Ghost { surface: faded(&d.surface, 160), dx: ox - d.rect.x, dy: oy - d.rect.y, rect: Rect::default() });
                    }
                    self.drag = Some(Drag::Desk { x: ox, y: oy, moving: true });
                }
                if moving || far {
                    self.move_ghost(x, y);
                }
            }
            Some(Drag::Content(id)) => {
                let m = self.m;
                if let Some(i) = self.index(id)
                    && let App::Client(c) = &self.windows[i].app
                {
                    let (f, pid) = (self.windows[i].frame, c.proc);
                    self.send(pid, Event { kind: procs::EV_MOVE, window: id, x: x - f.x, y: y - f.y - m.title_h, a: 1, ..Event::default() });
                } else if let Some(i) = self.index(id) {
                    let f = self.windows[i].frame;
                    let mut out = None;
                    let redraw = match &mut self.windows[i].app {
                        App::Settings(s) => s.drag(x - f.x, y - f.y),
                        App::Files(fl) => {
                            let r = fl.drag(&m, x - f.x, y - f.y);
                            if !f.contains(x, y) {
                                out = fl.dragged();
                            }
                            r
                        }
                        _ => false,
                    };
                    self.windows[i].redraw |= redraw;
                    match out {
                        Some((n, kind)) => {
                            if self.ghost.is_none() {
                                self.ghost = Some(drag_ghost(&m, n, kind));
                            }
                            self.move_ghost(x, y);
                        }
                        None => self.clear_ghost(),
                    }
                }
            }
            None => {
                if let Some(lp) = self.pad.as_mut().filter(|_| !self.dock.contains(x, y)) {
                    let m = self.m;
                    if lp.hover(&m, x, y) {
                        self.pad_damage();
                    }
                } else if let Some(sp) = self.spot.as_mut().filter(|s| s.rect.contains(x, y)) {
                    let m = self.m;
                    if sp.hover(&m, x, y) {
                        let r = sp.rect;
                        self.add_damage(r);
                    }
                } else if let Some(menu) = &self.menu {
                    let hover = menu.rows.iter().position(|r| r.offset(menu.rect.x, menu.rect.y).contains(x, y)).filter(|&i| menu.items[i].enabled);
                    if hover != menu.hover {
                        self.menu.as_mut().unwrap().hover = hover;
                        self.redraw_menu();
                    }
                    if y < self.m.menu_h
                        && self.menu.as_ref().is_some_and(|mm| mm.index != usize::MAX)
                        && let Some(t) = self.titles.iter().position(|r| r.contains(x, y))
                        && t != self.menu.as_ref().map_or(usize::MAX, |m| m.index)
                    {
                        self.open_menu(t);
                    }
                } else if let Some(alert) = &self.alert {
                    let hover = alert.buttons.iter().position(|b| b.offset(alert.rect.x, alert.rect.y).contains(x, y));
                    if hover != alert.hover {
                        let alert = self.alert.as_mut().unwrap();
                        alert.hover = hover;
                        let r = alert.rect;
                        render_alert(alert, &self.m);
                        self.add_damage(r);
                    }
                } else if let Some(i) = self.hit_window(x, y) {
                    let edges = self.edges(&self.windows[i], x, y);
                    let f = self.windows[i].frame;
                    if edges != 0 {
                        cursor = edge_cursor(edges);
                    } else if matches!(self.windows[i].app, App::Terminal(_)) && y >= f.y + self.m.title_h + self.tab_h(self.windows[i].id) {
                        cursor = CursorKind::Ibeam;
                    }
                }
            }
        }
        let mut hovered = None;
        let mut tab_over = None;
        if self.menu.is_none() && self.alert.is_none() && self.drag.is_none() {
            let under = self.windows.iter().rposition(|w| !w.hidden() && w.frame.contains(x, y));
            hovered = under.filter(|&i| self.lights_rect(&self.windows[i]).contains(x, y));
            tab_over = under.and_then(|i| {
                let bar = self.tab_bar_rect(i)?;
                let w = &self.windows[i];
                let n = self.tab_groups[self.group_index(w.id)?].len();
                tabs::hit(&self.m, bar, n, x - w.frame.x, y - w.frame.y).map(|h| (i, h))
            });
        }
        for (i, w) in self.windows.iter_mut().enumerate() {
            let h = hovered == Some(i);
            if w.hover != h {
                w.hover = h;
                w.redraw = true;
            }
            let t = tab_over.filter(|o: &(usize, tabs::Hit)| o.0 == i).map(|o| o.1);
            if w.tab_hover != t {
                w.tab_hover = t;
                w.redraw = true;
            }
        }
        let dock_hover = if self.drag.is_none() && self.menu.is_none() && self.alert.is_none() { self.dock_item_at(x, y) } else { None };
        if self.prefs.magnify && matches!(self.mode, Mode::Desktop) {
            let sizes = self.dock_sizes();
            let current: Vec<i32> = self.dock_slots.iter().map(|r| r.w).collect();
            if sizes != current {
                self.dock_dirty = true;
            }
        }
        if dock_hover != self.dock_hover {
            self.dock_hover = dock_hover;
            self.update_tooltip();
        }
        self.cursor = cursor;
    }

    fn bar_at(&self, i: usize, x: i32, y: i32) -> Option<bool> {
        let w = &self.windows[i];
        let f = w.frame;
        let custom = apps::draggable(&self.m, &w.app.kind(), f, x - f.x, y - f.y);
        match &w.app {
            App::Files(_) => custom.then_some(true),
            App::Terminal(_) => (y < f.y + self.m.title_h).then_some(true),
            _ if y < f.y + self.m.title_h => Some(true),
            _ => custom.then_some(false),
        }
    }

    fn on_context(&mut self) {
        let (x, y) = (self.mx as i32, self.my as i32);
        if !matches!(self.mode, Mode::Desktop) || self.alert.is_some() {
            return;
        }
        self.close_menu();
        if self.client_right_click(x, y) {
            return;
        }
        if self.dock_item_at(x, y) == Some(self.bin_slot()) && self.user.is_some() {
            self.context_at = (x, y);
            let items = vec![item("Open", "", Cmd::File(FileCmd::OpenBin), true), sep(), item("Empty Bin", "", Cmd::File(FileCmd::EmptyBin), self.bin_full)];
            self.open_popup(items, x, y);
            return;
        }
        if y < self.m.menu_h || self.dock.contains(x, y) {
            return;
        }
        self.context_at = (x, y);
        let m = self.m;
        let items = if let Some(i) = self.hit_window(x, y) {
            let id = self.windows[i].id;
            self.raise(id);
            let i = self.windows.len() - 1;
            let f = self.windows[i].frame;
            let clip = !self.file_clip.is_empty();
            let App::Files(fl) = &mut self.windows[i].app else { return };
            let target = fl.context(&m, x - f.x, y - f.y);
            let one = fl.selected_entry().map(|e| e.kind);
            let sel = fl.selected_entry().map(|e| (e.path.clone(), e.kind));
            let in_bin = fl.in_bin();
            let bin_full = self.bin_full;
            self.windows[i].redraw = true;
            match target {
                files::ContextTarget::None => return,
                files::ContextTarget::Drive(id, name) => vec![item("Open", "", Cmd::File(FileCmd::OpenDrive(id)), self.drives.iter().any(|d| d.id == id)), sep(), item(&format!("Eject “{name}”"), "", Cmd::File(FileCmd::EjectVolume(id)), true)],
                files::ContextTarget::Folder if in_bin => vec![item("Empty Bin", "⇧⌘⌫", Cmd::File(FileCmd::EmptyBin), bin_full)],
                files::ContextTarget::Folder => vec![
                    item("New Folder", "⇧⌘N", Cmd::File(FileCmd::NewFolder), true),
                    item("Get Info", "⌘I", Cmd::File(FileCmd::GetInfo), true),
                    sep(),
                    item(&paste_label(self.file_clip.len()), "⌘V", Cmd::File(FileCmd::Paste), clip),
                    sep(),
                    item("View as Icons", "⌘1", Cmd::File(FileCmd::Icons), true),
                    item("View as List", "⌘2", Cmd::File(FileCmd::List), true),
                ],
                files::ContextTarget::Items => {
                    let mut v = vec![item("Open", "⌘O", Cmd::File(FileCmd::Open), true)];
                    if let Some((path, kind)) = sel.filter(|e| e.1 != files::EntryKind::Folder && e.1 != files::EntryKind::Drive) {
                        let always = input::modifiers() & input::ALT != 0;
                        let home = self.user.map(|u| u.home);
                        let all = assoc::apps(home);
                        let x = assoc::ext(&path);
                        let def = assoc::default_for(&all, &x).map(|a| a.path.clone());
                        let mut choices: Vec<(String, String)> = assoc::handlers(&all, &x).into_iter().map(|a| (a.path.clone(), a.title.clone())).collect();
                        if matches!(kind, files::EntryKind::Image | files::EntryKind::Text) {
                            choices.push((String::new(), String::from("Viewer")));
                        }
                        let rest: Vec<(String, String)> = all.iter().filter(|a| a.window && !choices.iter().any(|c| c.0 == a.path)).map(|a| (a.path.clone(), a.title.clone())).collect();
                        choices.extend(rest);
                        self.open_choices = choices.iter().map(|c| c.0.clone()).collect();
                        for (n, (p, title)) in choices.iter().enumerate().take(12) {
                            let mark = if def.as_deref() == Some(p.as_str()) || (def.is_none() && p.is_empty()) { " (default)" } else { "" };
                            let label = if always { format!("Always Open With {title}{mark}") } else { format!("Open With {title}{mark}") };
                            v.push(item(&label, "", Cmd::File(if always { FileCmd::AlwaysWith(n as u8) } else { FileCmd::OpenWith(n as u8) }), true));
                        }
                    }
                    v.push(sep());
                    if one.is_some_and(|k| k != files::EntryKind::Drive) {
                        v.push(item("Rename", "↩", Cmd::File(FileCmd::Rename), true));
                    }
                    v.push(item("Get Info", "⌘I", Cmd::File(FileCmd::GetInfo), true));
                    v.push(item("Copy", "⌘C", Cmd::File(FileCmd::Copy), true));
                    if in_bin {
                        v.push(item("Put Back", "⌘⌫", Cmd::File(FileCmd::PutBack), true));
                        v.push(item("Delete Immediately…", "⌥⌘⌫", Cmd::File(FileCmd::Delete), true));
                    } else {
                        v.push(item("Move to Bin", "⌘⌫", Cmd::File(FileCmd::MoveToBin), one != Some(files::EntryKind::Drive)));
                    }
                    if one == Some(files::EntryKind::Image) {
                        v.push(sep());
                        v.push(item("Set as Wallpaper", "", Cmd::File(FileCmd::SetWallpaper), true));
                    }
                    if one == Some(files::EntryKind::Drive) {
                        v.push(sep());
                        v.push(item("Eject", "⌘E", Cmd::File(FileCmd::Eject), true));
                    }
                    v
                }
            }
        } else if let Some(d) = self.drives.iter().find(|d| d.rect.contains(x, y)) {
            let (id, name, path, kind) = (d.id, d.name.clone(), d.path.clone(), d.kind);
            self.desk_sel = Some(path);
            self.drives_gen = u64::MAX;
            if kind == files::EntryKind::Drive {
                vec![item("Open", "", Cmd::File(FileCmd::OpenDrive(id)), true), sep(), item(&format!("Eject “{name}”"), "", Cmd::File(FileCmd::EjectVolume(id)), true)]
            } else {
                vec![item("Open", "", Cmd::File(FileCmd::DeskOpen), true), sep(), item("Move to Bin", "", Cmd::File(FileCmd::DeskBin), true)]
            }
        } else {
            if self.desk_sel.take().is_some() {
                self.drives_gen = u64::MAX;
            }
            vec![
                item("New Folder", "", Cmd::File(FileCmd::DeskNewFolder), self.desk.is_some()),
                sep(),
                item("New Files Window", "", Cmd::File(FileCmd::NewWindow), self.user.is_some()),
                item("New Terminal Window", "", Cmd::NewTerminal, true),
                sep(),
                item("Change Wallpaper…", "", Cmd::File(FileCmd::ShowWallpapers), true),
                item("System Settings…", "", Cmd::Settings, true),
            ]
        };
        self.open_popup(items, x, y);
    }

    fn on_wheel(&mut self, wheel: i32) {
        let (x, y) = (self.mx as i32, self.my as i32);
        let m = self.m;
        if let Some(lp) = &mut self.pad {
            lp.wheel(&m, wheel);
            self.pad_damage();
            return;
        }
        if let Some(i) = self.hit_window(x, y) {
            if let App::Client(c) = &self.windows[i].app {
                let (f, pid, id) = (self.windows[i].frame, c.proc, self.windows[i].id);
                self.send(pid, Event { kind: procs::EV_WHEEL, window: id, x: x - f.x, y: y - f.y - m.title_h, d: wheel, ..Event::default() });
                return;
            }
            let redraw = match &mut self.windows[i].app {
                App::Terminal(t) => {
                    t.term.scroll_view(wheel * 3);
                    false
                }
                App::Settings(s) => s.wheel(&m, wheel),
                App::Files(f) => f.wheel(&m, wheel),
                App::Calendar(c) => c.wheel(wheel),
                App::Viewer(v) => v.wheel(&m, wheel),
                _ => false,
            };
            self.windows[i].redraw |= redraw;
        }
    }

    fn on_down(&mut self, now: u64) {
        let (x, y) = (self.mx as i32, self.my as i32);
        let double = now.saturating_sub(self.last_click.0) < timer::us_to_ticks(prefs::double_click_us(&self.prefs))
            && (x - self.last_click.1).abs() < self.m.p(5.0)
            && (y - self.last_click.2).abs() < self.m.p(5.0);
        self.last_click = (now, x, y);
        if let Mode::Login(_) = &self.mode {
            self.login_click(x, y);
            return;
        }
        if let Some(alert) = &self.alert {
            if let Some(b) = alert.buttons.iter().position(|b| b.offset(alert.rect.x, alert.rect.y).contains(x, y)).filter(|&b| !alert.single || b == 1) {
                let cmd = alert.confirm;
                self.close_alert();
                if b == 1 {
                    self.command(cmd);
                } else if cmd == Cmd::File(FileCmd::ConfirmDelete) {
                    self.pending_delete = None;
                }
            }
            return;
        }
        if self.pad.is_some() && !self.dock.contains(x, y) {
            let m = self.m;
            if let Some(lp) = &mut self.pad {
                lp.press(&m, x, y);
            }
            self.pad_damage();
            return;
        }
        if let Some(sp) = &self.spot {
            if sp.rect.contains(x, y) {
                if let Some(t) = sp.row_at(x, y).and_then(|n| sp.target(n)) {
                    self.close_spotlight();
                    self.open_target(t);
                }
                return;
            }
            let on_icon = self.spot_icon.contains(x, y);
            self.close_spotlight();
            if on_icon {
                return;
            }
        }
        if let Some(menu) = &self.menu {
            if menu.rect.contains(x, y) {
                return;
            }
            let on_title = y < self.m.menu_h && self.titles.iter().position(|r| r.contains(x, y)) == Some(menu.index);
            self.close_menu();
            if on_title || y < self.m.menu_h && self.titles.iter().any(|r| r.contains(x, y)) && on_title {
                return;
            }
            if y < self.m.menu_h {
                return;
            }
        }
        if y < self.m.menu_h {
            if let Some(t) = self.titles.iter().position(|r| r.contains(x, y)) {
                self.open_menu(t);
                if let Some(m) = &mut self.menu {
                    m.fresh = true;
                }
            } else if let Some(k) = self.status_rects.iter().position(|r| r.contains(x, y)) {
                self.open_status(k);
            } else if self.spot_icon.contains(x, y) {
                self.toggle_spotlight();
            } else if self.clock_rect.contains(x, y) {
                self.open_app(Kind::Calendar);
            }
            return;
        }
        if let Some((r, _, _)) = &self.banner
            && r.contains(x, y)
        {
            let r = r.grow(self.m.p(4.0));
            self.banner = None;
            self.add_damage(r);
            return;
        }
        if let Some(i) = self.dock_item_at(x, y) {
            self.dock_pressed = Some(i);
            self.dock_dirty = true;
            self.drag = Some(Drag::Dock(i));
            return;
        }
        if self.dock.contains(x, y) {
            return;
        }
        let Some(i) = self.hit_window(x, y) else {
            let hit = self.drives.iter().find(|d| d.rect.contains(x, y)).map(|d| d.path.clone());
            if hit != self.desk_sel {
                self.desk_sel = hit.clone();
                self.drives_gen = u64::MAX;
            }
            if let Some(p) = hit {
                if double {
                    self.open_desk(&p);
                } else {
                    self.drag = Some(Drag::Desk { x, y, moving: false });
                }
            }
            return;
        };
        if self.desk_sel.take().is_some() {
            self.drives_gen = u64::MAX;
        }
        let id = self.windows[i].id;
        self.raise(id);
        let i = self.windows.len() - 1;
        let f = self.windows[i].frame;
        let edges = self.edges(&self.windows[i], x, y);
        if let Some(l) = self.light_at(&self.windows[i], x, y) {
            self.windows[i].pressed = Some(l);
            self.windows[i].redraw = true;
            self.drag = Some(Drag::Light { id, which: l });
        } else if edges != 0 {
            self.drag = Some(Drag::Resize { id, edges, start: f, mx: x, my: y });
        } else if self.tab_click(i, x, y) {
            self.menubar_dirty = true;
        } else if let Some(bar) = self.bar_at(i, x, y) {
            if double && bar {
                self.zoom(id);
            } else {
                self.drag = Some(Drag::Move { id, dx: x - f.x, dy: y - f.y });
            }
        } else {
            let m = self.m;
            if let App::Client(c) = &self.windows[i].app {
                let pid = c.proc;
                let e = Event { kind: procs::EV_DOWN, window: id, x: x - f.x, y: y - f.y - m.title_h, a: 1, b: client::mods(), c: if double { 2 } else { 1 }, ..Event::default() };
                self.send(pid, e);
                self.drag = Some(Drag::Content(id));
                return;
            }
            match &mut self.windows[i].app {
                App::Terminal(t) => {
                    let cell = t.term.cell_at(&t.lay, x - f.x, y - f.y);
                    if double {
                        t.term.select((cell.0, 0), (cell.0, t.term.cols));
                    } else {
                        t.term.select(cell, cell);
                    }
                    self.drag = Some(Drag::Select { id, anchor: cell });
                }
                App::Settings(s) => {
                    if s.click(&m, x - f.x, y - f.y) {
                        self.windows[i].redraw = true;
                    }
                    self.drag = Some(Drag::Content(id));
                }
                App::Files(fl) => {
                    if fl.click(&m, x - f.x, y - f.y, double) {
                        self.windows[i].redraw = true;
                        self.menubar_dirty = true;
                    }
                    self.drag = Some(Drag::Content(id));
                }
                App::Calendar(c) => {
                    match c.click(&m, x - f.x, y - f.y) {
                        calendar::Click::Redraw => self.windows[i].redraw = true,
                        calendar::Click::Settings => self.open_settings(settings::PANE_TIME),
                        calendar::Click::None => {}
                    }
                    self.drag = Some(Drag::Content(id));
                }
                App::Viewer(_) => self.drag = Some(Drag::Content(id)),
                App::Info(inf) => {
                    if inf.click(x - f.x, y - f.y) {
                        self.windows[i].redraw = true;
                    }
                    self.drag = Some(Drag::Content(id));
                }
                App::About => {
                    if apps::about_more_info(&m, f, x - f.x, y - f.y) {
                        self.open_settings(settings::PANE_ABOUT);
                    }
                    self.drag = Some(Drag::Content(id));
                }
                App::Monitor(_) | App::Client(_) => self.drag = Some(Drag::Content(id)),
                App::Disks(d) => {
                    let a = d.click(x - f.x, y - f.y);
                    self.disks_action(id, a);
                    self.drag = Some(Drag::Content(id));
                }
            }
        }
    }

    fn on_up(&mut self) {
        let (x, y) = (self.mx as i32, self.my as i32);
        if let Mode::Login(_) = &self.mode {
            self.login_release(x, y);
            return;
        }
        if self.pad.is_some() && self.drag.is_none() {
            let m = self.m;
            let action = self.pad.as_mut().map(|lp| lp.release(&m, x, y));
            self.pad_damage();
            if let Some(a) = action {
                self.pad_action(a);
            }
            return;
        }
        if let Some(menu) = &mut self.menu {
            if menu.fresh {
                menu.fresh = false;
                if y < self.m.menu_h {
                    return;
                }
            }
            if let Some(i) = menu.rows.iter().position(|r| r.offset(menu.rect.x, menu.rect.y).contains(x, y)) {
                let (cmd, enabled) = (menu.items[i].cmd, menu.items[i].enabled);
                if enabled {
                    self.close_menu();
                    self.command(cmd);
                }
            }
            return;
        }
        match self.drag.take() {
            Some(Drag::Light { id, which }) => {
                if let Some(i) = self.index(id) {
                    self.windows[i].pressed = None;
                    self.windows[i].redraw = true;
                    if self.light_at(&self.windows[i], x, y) == Some(which) {
                        match which {
                            0 => self.close_window(id),
                            1 => self.minimize(id),
                            _ => self.zoom(id),
                        }
                    }
                }
            }
            Some(Drag::Dock(i)) => {
                self.dock_pressed = None;
                self.dock_dirty = true;
                if self.dock_item_at(x, y) == Some(i) {
                    self.open_slot(i);
                }
            }
            Some(Drag::Desk { moving, .. }) => {
                self.clear_ghost();
                if moving && let Some(p) = self.desk_sel.clone() {
                    self.drop_paths(vec![p], x, y, None);
                }
            }
            Some(Drag::Content(id)) => {
                let m = self.m;
                if let Some(i) = self.index(id)
                    && let App::Client(c) = &self.windows[i].app
                {
                    let (f, pid) = (self.windows[i].frame, c.proc);
                    self.send(pid, Event { kind: procs::EV_UP, window: id, x: x - f.x, y: y - f.y - m.title_h, a: 1, b: client::mods(), ..Event::default() });
                } else if let Some(i) = self.index(id) {
                    let f = self.windows[i].frame;
                    let mut out = None;
                    match &mut self.windows[i].app {
                        App::Settings(s) => s.release(),
                        App::Files(fl) => {
                            if !f.contains(x, y) {
                                out = fl.take_drag();
                            }
                            if fl.release(&m) || out.is_some() {
                                self.windows[i].redraw = true;
                            }
                        }
                        _ => {}
                    }
                    self.clear_ghost();
                    if let Some(paths) = out {
                        self.drop_paths(paths, x, y, Some(id));
                    }
                }
            }
            Some(Drag::Select { id, .. }) => {
                if let Some(t) = self.term_mut(id)
                    && let Some(((a, b), (c, d))) = t.term.selection
                    && a == c
                    && b == d
                {
                    t.term.selection = None;
                }
            }
            _ => {}
        }
        self.on_move();
    }

    fn login_click(&mut self, x: i32, y: i32) {
        let m = self.m;
        let screen = self.screen;
        let Mode::Login(l) = &mut self.mode else { return };
        let lay = login_layout(&m, screen, l.accounts.len());
        if let Some(i) = lay.avatars.iter().position(|r| r.contains(x, y))
            && i != l.selected
        {
            l.selected = i;
            l.clear_field();
            l.message = None;
            self.full_damage();
            return;
        }
        if let Some(b) = lay.power.iter().position(|r| r.contains(x, y)) {
            l.pressed = Some(b);
        }
    }

    fn login_release(&mut self, x: i32, y: i32) {
        let m = self.m;
        let screen = self.screen;
        let Mode::Login(l) = &mut self.mode else { return };
        let lay = login_layout(&m, screen, l.accounts.len());
        if let Some(b) = l.pressed.take()
            && lay.power[b].contains(x, y)
        {
            self.action = Some(if b == 0 { Action::Reboot } else { Action::PowerOff });
        }
    }

    fn open_desk(&mut self, path: &str) {
        let Some(kind) = self.drives.iter().find(|d| d.path == path).map(|d| d.kind) else { return };
        if matches!(kind, files::EntryKind::Drive | files::EntryKind::Folder) {
            self.new_files(path);
        } else {
            self.open_file(path, kind);
        }
    }

    fn move_ghost(&mut self, x: i32, y: i32) {
        let Some(g) = &mut self.ghost else { return };
        let old = g.rect;
        g.rect = Rect::new(x - g.dx, y - g.dy, g.surface.w, g.surface.h);
        let new = g.rect;
        self.add_damage(old);
        self.add_damage(new);
        let hover = self.dock_item_at(x, y).filter(|&i| matches!(self.slots.get(i), Some(Slot::Bin | Slot::App { .. })));
        if hover != self.dock_pressed {
            self.dock_pressed = hover;
            self.dock_dirty = true;
        }
    }

    fn clear_ghost(&mut self) {
        if let Some(g) = self.ghost.take() {
            self.add_damage(g.rect);
        }
        if self.dock_pressed.take().is_some() {
            self.dock_dirty = true;
        }
    }

    fn bin_paths(&mut self, paths: &[String]) {
        let vols = vfs::with(|fs| fs.volumes()).unwrap_or_default();
        let (drives, rest): (Vec<String>, Vec<String>) = paths.iter().cloned().partition(|p| vols.iter().any(|v| !v.system && v.path == *p));
        for p in drives {
            if let Some(v) = vols.iter().find(|v| v.path == p) {
                self.command(Cmd::File(FileCmd::EjectVolume(v.id)));
            }
        }
        if !rest.is_empty()
            && let Some(d) = &mut self.desk
        {
            d.trash(&rest);
            self.bin_check = 0;
        }
        self.drives_gen = u64::MAX;
    }

    fn drop_paths(&mut self, paths: Vec<String>, x: i32, y: i32, from: Option<u32>) {
        let m = self.m;
        if let Some(slot) = self.dock_item_at(x, y) {
            match self.slots.get(slot).cloned() {
                Some(Slot::Bin) => self.bin_paths(&paths),
                Some(Slot::App { path, .. }) => {
                    for p in &paths {
                        self.open_with_app(&path, p);
                    }
                }
                _ => {}
            }
            return;
        }
        if self.dock.contains(x, y) {
            return;
        }
        if let Some(i) = self.hit_window(x, y) {
            let (id, f) = (self.windows[i].id, self.windows[i].frame);
            if Some(id) == from {
                return;
            }
            let pid = match &self.windows[i].app {
                App::Client(c) => Some(c.proc),
                _ => None,
            };
            if let App::Files(fl) = &mut self.windows[i].app {
                let dest = fl.folder_at(&m, x - f.x, y - f.y).unwrap_or_else(|| fl.path.clone());
                fl.drop_into(&paths, &dest);
                self.windows[i].redraw = true;
            } else if let Some(app) = pid.and_then(|pid| self.procs.iter().find(|p| p.id == pid)).map(|p| p.path.clone()) {
                for p in &paths {
                    self.open_with_app(&app, p);
                }
            }
            return;
        }
        let folder = self.drives.iter().find(|d| d.rect.contains(x, y) && matches!(d.kind, files::EntryKind::Drive | files::EntryKind::Folder) && !paths.contains(&d.path)).map(|d| d.path.clone());
        let dest = match (folder, from, &self.desk) {
            (Some(f), _, _) => f,
            (None, Some(_), Some(d)) => d.path.clone(),
            _ => return,
        };
        if let Some(d) = &mut self.desk {
            d.drop_into(&paths, &dest);
        }
        self.drives_gen = u64::MAX;
    }

    fn dock_item_at(&self, x: i32, y: i32) -> Option<usize> {
        if !matches!(self.mode, Mode::Desktop) || !self.dock_area.contains(x, y) {
            return None;
        }
        self.dock_slots.iter().position(|r| r.contains(x, y))
    }

    fn render_dock(&mut self) {
        let m = self.m;
        let pad = m.p(6.0);
        let gap = m.p(4.0);
        let base = self.dock_size;
        let sizes = self.dock_sizes();
        let n = self.slots.len() as i32;
        let bin = self.bin_slot();
        let sep_w = m.p(SEPARATOR);
        let tallest = sizes.iter().copied().max().unwrap_or(base);
        let w = sizes.iter().sum::<i32>() + (n - 1) * gap + 2 * pad + sep_w;
        let panel_h = base + 2 * pad;
        let bottom = self.screen.h - m.p(4.0);
        let panel = Rect::new((self.screen.w - w) / 2, bottom - panel_h, w, panel_h);
        let area_h = tallest + 2 * pad;
        let area = Rect::new(panel.x, bottom - area_h, w, area_h);
        let old = self.dock_area;
        self.dock = panel;
        self.dock_area = area;
        let mut s = Surface::new(w, area_h, 0);
        let mut glass = Surface::new(w, panel_h, 0);
        glass.copy_from(&self.walls.frosted, -panel.x, -panel.y, glass.bounds());
        let dark = theme::get().dark;
        glass.blend_fill(glass.bounds(), if dark { rgba(0, 0, 0, 90) } else { rgba(255, 255, 255, 70) });
        let radius = m.f(18.0);
        let py = area_h - panel_h;
        for y in 0..panel_h {
            for x in 0..w {
                let cov = gfx::rounded_coverage(w, panel_h, radius, x, y);
                let i = (y * w + x) as usize;
                s.px[((y + py) * w + x) as usize] = with_alpha(glass.px[i], (cov * 235.0) as u32);
            }
        }
        s.rounded_border(Rect::new(0, py, w, panel_h), radius, 1.0, if dark { rgba(255, 255, 255, 50) } else { rgba(255, 255, 255, 90) });
        let clip = s.bounds();
        let mut x = pad;
        self.dock_slots.clear();
        for (i, &size) in sizes.iter().enumerate().take(self.slots.len()) {
            let y = area_h - pad - size;
            if i == bin {
                let lx = (x - gap / 2 + sep_w / 2) as f32;
                s.line(lx, (py + pad) as f32, lx, (area_h - pad) as f32, m.f(1.0), if dark { rgba(255, 255, 255, 70) } else { rgba(0, 0, 0, 45) });
                x += sep_w;
            }
            let at = if i == bin { bin + self.bin_full as usize } else { i };
            if size == base || self.dock_big.len() != self.icons.len() {
                s.blit(&self.icons[at], x, y, clip);
            } else {
                let icon = art::scale(&self.dock_big[at], size, size);
                s.blit(&icon, x, y, clip);
            }
            if self.dock_pressed == Some(i) {
                let r = Rect::new(x, y, size, size).grow(-(size as f32 * 0.08) as i32);
                s.rounded(r, art::squircle_radius(r.w as f32), rgba(0, 0, 0, 70));
            }
            if self.prefs.indicators && i < bin && self.slot_running(i) {
                s.circle(x as f32 + size as f32 / 2.0, (area_h - m.p(3.0)) as f32, m.f(2.0), if dark { rgba(240, 240, 245, 220) } else { rgba(20, 20, 30, 200) });
            }
            self.dock_slots.push(Rect::new(area.x + x, area.y + y, size, size));
            x += size + gap;
        }
        self.dock_surface = s;
        if sizes.iter().all(|&z| z == base) {
            let mut at: Vec<i32> = self.dock_slots.iter().map(|r| r.x + r.w / 2).collect();
            at.push(area.y + area_h - pad - base / 2);
            if at != self.dock_logged {
                let text: Vec<String> = at.iter().map(|v| v.to_string()).collect();
                crate::println!("desktop: dock at {}", text.join(" "));
                self.dock_logged = at;
            }
        }
        self.add_damage(old);
        self.add_damage(area);
        if self.tooltip.is_some() {
            self.update_tooltip();
        }
    }

    fn update_tooltip(&mut self) {
        if let Some((r, _)) = self.tooltip.take() {
            self.add_damage(r);
        }
        let Some(i) = self.dock_hover else { return };
        let m = self.m;
        let Some(slot) = self.dock_slots.get(i).copied() else { return };
        let label = self.slot_name(i);
        let label = label.as_str();
        let tw = font::measure(Face::Regular, m.font, label);
        let (w, h) = (tw + m.p(20.0), m.p(24.0));
        let r = Rect::new(slot.x + slot.w / 2 - w / 2, slot.y.min(self.dock.y) - h - m.p(8.0), w, h);
        let t = theme::get();
        let mut s = Surface::new(w, h, 0);
        s.rounded(s.bounds(), m.f(6.0), t.tooltip);
        s.rounded_border(s.bounds(), m.f(6.0), 1.0, t.menu_border);
        let (asc, desc) = font::metrics(Face::Regular, m.font);
        let clip = s.bounds();
        font::draw(&mut s, m.f(10.0), (h + asc - desc) / 2, Face::Regular, m.font, label, t.text, clip);
        self.add_damage(r);
        self.tooltip = Some((r, s));
    }

    fn menus(&self) -> Vec<(String, Vec<Item>)> {
        let kind = self.active_kind();
        let term = kind == Some(Kind::Terminal);
        let focused = self.focused().is_some();
        let grouped = self.focused().is_some_and(|f| self.group_index(f).is_some());
        let has_selection = self.focused().and_then(|id| self.windows.iter().find(|w| w.id == id)).is_some_and(|w| matches!(&w.app, App::Terminal(t) if t.term.selection.is_some()));
        let user = self.user.map_or("", |u| u.name);
        let mut menus = vec![(
            String::new(),
            vec![
                item("About This Bramble", "", Cmd::About, true),
                sep(),
                item("System Settings…", "⌘,", Cmd::Settings, true),
                item("Monitor", "", Cmd::Monitor, true),
                item("Disk Utility", "", Cmd::Disks, true),
                sep(),
                item("Restart…", "", Cmd::Restart, true),
                item("Shut Down…", "", Cmd::ShutDown, true),
                sep(),
                item(&format!("Log Out {user}…"), "⇧⌘Q", Cmd::LogOut, true),
            ],
        )];
        let client_app = self.focused().and_then(|id| self.windows.iter().find(|w| w.id == id)).and_then(|w| match &w.app {
            App::Client(c) => Some(c.app.clone()),
            _ => None,
        });
        let app = client_app.as_deref().unwrap_or(kind.map_or("Desktop", kind_name));
        let quit = format!("Quit {app}");
        menus.push((
            app.to_string(),
            if kind == Some(Kind::Terminal) {
                vec![item(&format!("About {app}"), "", Cmd::About, true), sep(), item("Settings…", "⌘,", Cmd::Settings, true), sep(), item(&quit, "⌘Q", Cmd::Quit, true)]
            } else {
                vec![item(&format!("About {app}"), "", Cmd::About, true), sep(), item(&quit, "⌘Q", Cmd::Quit, kind.is_some() && kind != Some(Kind::About))]
            },
        ));
        let files = self.focused().and_then(|id| self.windows.iter().find(|w| w.id == id)).and_then(|w| match &w.app {
            App::Files(f) => Some(f.as_ref()),
            _ => None,
        });
        if let Some(f) = files {
            let sel = !f.selection().is_empty();
            let one = f.selected_entry().map(|e| e.kind);
            let file = |c| Cmd::File(c);
            menus.push((
                "File".to_string(),
                vec![
                    item("New Files Window", "⌘N", file(FileCmd::NewWindow), true),
                    item("New Tab", "⌘T", Cmd::NewTab, true),
                    item("New Folder", "⇧⌘N", file(FileCmd::NewFolder), true),
                    sep(),
                    item("Open", "⌘O", file(FileCmd::Open), sel),
                    item("Rename", "↩", file(FileCmd::Rename), one.is_some_and(|k| k != files::EntryKind::Drive)),
                    item("Get Info", "⌘I", file(FileCmd::GetInfo), true),
                    item("Set as Wallpaper", "", file(FileCmd::SetWallpaper), one == Some(files::EntryKind::Image)),
                    sep(),
                    item("Move to Bin", "⌘⌫", file(FileCmd::MoveToBin), sel && !f.in_bin()),
                    item("Put Back", "⌘⌫", file(FileCmd::PutBack), sel && f.in_bin()),
                    item("Delete Immediately…", "⌥⌘⌫", file(FileCmd::Delete), sel),
                    item("Empty Bin…", "⇧⌘⌫", file(FileCmd::EmptyBin), self.bin_full),
                    item("Eject", "⌘E", file(FileCmd::Eject), f.can_eject().is_some()),
                    sep(),
                    item("Close Window", "⌘W", Cmd::Close, true),
                ],
            ));
            menus.push((
                "Edit".to_string(),
                vec![
                    item("Copy", "⌘C", file(FileCmd::Copy), sel),
                    item(&paste_label(self.file_clip.len()), "⌘V", file(FileCmd::Paste), !self.file_clip.is_empty()),
                    item("Select All", "⌘A", file(FileCmd::SelectAll), true),
                ],
            ));
            let mut icons = item("as Icons", "⌘1", file(FileCmd::Icons), true);
            icons.check = f.view == files::View::Icons;
            let mut list = item("as List", "⌘2", file(FileCmd::List), true);
            list.check = f.view == files::View::List;
            menus.push(("View".to_string(), vec![icons, list]));
            menus.push((
                "Go".to_string(),
                vec![
                    item("Back", "⌘[", file(FileCmd::Back), f.can_back()),
                    item("Forward", "⌘]", file(FileCmd::Forward), f.can_forward()),
                    item("Enclosing Folder", "⌘↑", file(FileCmd::Up), f.path != "/"),
                    sep(),
                    item("Home", "⇧⌘H", file(FileCmd::Home), true),
                    item("Documents", "", file(FileCmd::Documents), true),
                    item("Downloads", "", file(FileCmd::Downloads), true),
                    item("Pictures", "", file(FileCmd::Pictures), true),
                    item("Bin", "", file(FileCmd::Bin), true),
                    sep(),
                    item("Bramble", "⇧⌘C", file(FileCmd::Computer), true),
                ],
            ));
        } else {
        if term || kind.is_none() {
            menus.push((
                if term { "Shell" } else { "File" }.to_string(),
                vec![
                    item("New Window", "⌘N", Cmd::NewTerminal, true),
                    item("New Tab", "⌘T", Cmd::NewTab, true),
                    item("New Files Window", "", Cmd::File(FileCmd::NewWindow), self.user.is_some()),
                    sep(),
                    item(if grouped { "Close Tab" } else { "Close Window" }, "⌘W", Cmd::Close, focused),
                ],
            ));
        } else {
            menus.push(("File".to_string(), vec![item("New Terminal Window", "⌘N", Cmd::NewTerminal, true), item("New Files Window", "", Cmd::File(FileCmd::NewWindow), self.user.is_some()), sep(), item("Close Window", "⌘W", Cmd::Close, focused)]));
        }
        menus.push((
            "Edit".to_string(),
            vec![
                item("Copy", "⌘C", Cmd::Copy, term && has_selection),
                item("Paste", "⌘V", Cmd::Paste, term && !self.clipboard.is_empty()),
                item("Select All", "⌘A", Cmd::SelectAll, term),
                sep(),
                item("Clear Scrollback", "⌘K", Cmd::ClearScrollback, term),
            ],
        ));
        if term {
            menus.push((
                "View".to_string(),
                vec![item("Bigger", "⌘+", Cmd::Bigger, true), item("Smaller", "⌘−", Cmd::Smaller, true), item("Actual Size", "⌘0", Cmd::ActualSize, true)],
            ));
        }
        }
        let tabbable = matches!(kind, Some(Kind::Terminal | Kind::Files));
        let mergeable = tabbable && self.windows.iter().filter(|w| Some(w.app.kind()) == kind && !w.minimized && self.focused().is_none_or(|f| self.group_index(f).is_none_or(|g| !self.tab_groups[g].contains(&w.id)) || w.id == f)).count() > 1;
        let mut window = vec![
            item("Minimize", "⌘M", Cmd::Minimize, focused),
            item("Zoom", "", Cmd::Zoom, focused && kind != Some(Kind::About)),
            sep(),
            item("Show Previous Tab", "⌃⇧⇥", Cmd::PrevTab, grouped),
            item("Show Next Tab", "⌃⇥", Cmd::NextTab, grouped),
            item("Move Tab to New Window", "", Cmd::MoveTabToWindow, grouped),
            item("Merge All Windows", "", Cmd::MergeWindows, mergeable),
            sep(),
            item("Bring All to Front", "", Cmd::BringAll, !self.windows.is_empty()),
        ];
        if !self.windows.is_empty() {
            window.push(sep());
            let top = self.focused();
            for w in self.windows.iter().rev() {
                let mut it = item(&window_title(w, self.user), "", Cmd::Focus(w.id), true);
                it.check = Some(w.id) == top;
                window.push(it);
            }
        }
        menus.push(("Window".to_string(), window));
        menus.push(("Help".to_string(), vec![item("Bramble Commands", "", Cmd::Help, true)]));
        menus
    }

    fn render_menubar(&mut self) {
        let m = self.m;
        let (w, h) = (self.screen.w, m.menu_h);
        let mut s = Surface::new(w, h, 0);
        s.copy_from(&self.walls.frosted, 0, 0, s.bounds());
        let dark = theme::get().dark;
        s.blend_fill(s.bounds(), if dark { rgba(0, 0, 0, 70) } else { rgba(255, 255, 255, 34) });
        s.blend_fill(Rect::new(0, h - 1, w, 1), rgba(0, 0, 0, 40));
        let ink = if self.walls.light_top && !dark { TEXT_ON_LIGHT } else { WHITE };
        let clip = s.bounds();
        let (asc, desc) = font::metrics(Face::Regular, m.font);
        let base = (h + asc - desc) / 2;
        let open = self.menu.as_ref().map(|m| m.index);
        let menus = self.menus();
        self.titles.clear();
        let mut x = m.p(10.0);
        for (i, (title, _)) in menus.iter().enumerate() {
            let face = if i == 1 { Face::Bold } else { Face::Regular };
            let tw = if i == 0 { m.p(16.0) } else { font::measure(face, m.font, title) };
            let r = Rect::new(x, m.p(3.0), tw + m.p(20.0), h - m.p(6.0));
            if open == Some(i) {
                s.rounded(r, m.f(5.0), if ink == WHITE { rgba(255, 255, 255, 70) } else { rgba(0, 0, 0, 30) });
            }
            if i == 0 {
                art::berry(&mut s, (x + m.p(10.0)) as f32 - m.f(1.0), m.f(3.5), m.f(17.0), Some(ink));
            } else {
                font::draw(&mut s, (x + m.p(10.0)) as f32, base, face, m.font, title, ink, clip);
            }
            self.titles.push(r);
            x += r.w;
        }
        let c = clock::civil(prefs::local(clock::now()));
        let p = &self.prefs;
        let clock_text = if p.clock_24h { format!("{:02}:{:02}", c.hour, c.minute) } else { format!("{}:{:02} {}", (c.hour + 11) % 12 + 1, c.minute, if c.hour < 12 { "AM" } else { "PM" }) };
        let time = if p.show_date { format!("{} {} {}  {clock_text}", clock::DAYS[c.weekday], c.day, clock::MONTHS[(c.month - 1) as usize]) } else { clock_text };
        let tw = font::measure(Face::Regular, m.font, &time);
        let tx = w - m.p(14.0) - tw;
        font::draw(&mut s, tx as f32, base, Face::Regular, m.font, &time, ink, clip);
        self.clock_rect = Rect::new(tx - m.p(6.0), 0, tw + m.p(12.0), h);
        let lit = if ink == WHITE { rgba(255, 255, 255, 70) } else { rgba(0, 0, 0, 30) };
        let slot = m.p(30.0);
        let (top, hh) = (m.p(3.0), h - m.p(6.0));
        let cc = Rect::new(tx - m.p(8.0) - slot, top, slot, hh);
        let sp = Rect::new(cc.x - slot, top, slot, hh);
        let wf = Rect::new(sp.x - slot, top, slot, hh);
        let label = if self.prefs.british { "GB" } else { "US" };
        let lw = font::measure(Face::Bold, m.small, label) + m.p(8.0);
        let inp = Rect::new(wf.x - lw - m.p(12.0), top, lw + m.p(12.0), hh);
        for (k, r) in [inp, wf, cc].iter().enumerate() {
            if open == Some(STATUS + k) {
                s.rounded(*r, m.f(5.0), lit);
            }
        }
        if self.spot.is_some() {
            s.rounded(sp, m.f(5.0), lit);
        }
        let bh = m.p(15.0);
        let bx = Rect::new(inp.x + m.p(6.0), (h - bh) / 2, lw, bh);
        s.rounded_border(bx, m.f(3.5), m.f(1.2), ink);
        let (sa, sd) = font::metrics(Face::Bold, m.small);
        font::draw(&mut s, (bx.x + m.p(4.0)) as f32, bx.y + (bx.h + sa - sd) / 2, Face::Bold, m.small, label, ink, clip);
        let (bars, _) = self.wifi_level;
        art::wifi(&mut s, (wf.x + wf.w / 2) as f32, (h as f32) * 0.5 + m.f(6.0), m.f(13.0), bars, ink, with_alpha(ink, 90));
        let (cx, cy, r) = ((sp.x + sp.w / 2) as f32 - m.f(1.5), h as f32 / 2.0 - m.f(1.5), m.f(5.0));
        s.rounded_border(Rect::new((cx - r) as i32, (cy - r) as i32, (2.0 * r) as i32, (2.0 * r) as i32), r, m.f(1.6), ink);
        s.line(cx + r * 0.75, cy + r * 0.75, cx + r * 1.7, cy + r * 1.7, m.f(1.8), ink);
        let (cx, cy) = ((cc.x + cc.w / 2) as f32, h as f32 / 2.0);
        let (pw, ph) = (m.f(15.0), m.f(5.5));
        for (dy, left) in [(-m.f(3.6), true), (m.f(3.6), false)] {
            let pill = Rect::new((cx - pw / 2.0) as i32, (cy + dy - ph / 2.0) as i32, pw as i32, ph as i32);
            s.rounded_border(pill, ph / 2.0, m.f(1.2), ink);
            let kx = if left { pill.x as f32 + ph / 2.0 } else { pill.right() as f32 - ph / 2.0 };
            s.circle(kx, pill.y as f32 + ph / 2.0, ph * 0.3, ink);
        }
        self.wifi_icon = Rect::new(wf.x, 0, wf.w, h);
        if self.status_rects[2] != Rect::new(cc.x, 0, cc.w, h) {
            crate::println!("desktop: status items at {} {} {} {} {}", inp.x + inp.w / 2, wf.x + wf.w / 2, sp.x + sp.w / 2, cc.x + cc.w / 2, h / 2);
        }
        self.status_rects = [Rect::new(inp.x, 0, inp.w, h), Rect::new(wf.x, 0, wf.w, h), Rect::new(cc.x, 0, cc.w, h)];
        self.spot_icon = Rect::new(sp.x, 0, sp.w, h);
        self.menubar = s;
        self.add_damage(Rect::new(0, 0, w, h));
    }

    fn open_menu(&mut self, index: usize) {
        let m = self.m;
        let menus = self.menus();
        let Some((_, items)) = menus.into_iter().nth(index) else { return };
        let Some(title) = self.titles.get(index).copied() else { return };
        let row_h = m.p(22.0);
        let sep_h = m.p(11.0);
        let pad = m.p(5.0);
        let label_w = items.iter().map(|i| font::measure(Face::Regular, m.font, &i.label)).max().unwrap_or(0);
        let keys_w = items.iter().map(|i| font::measure(Face::Regular, m.font, i.keys)).max().unwrap_or(0);
        let w = (label_w + keys_w + m.p(70.0)).max(m.p(200.0));
        let mut rows = Vec::new();
        let mut y = pad;
        for it in &items {
            let h = if it.label.is_empty() { sep_h } else { row_h };
            rows.push(Rect::new(pad, y, w - 2 * pad, h));
            y += h;
        }
        let h = y + pad;
        let x = title.x.min(self.screen.w - w - m.p(4.0)).max(0);
        let rect = Rect::new(x, m.menu_h + m.p(2.0), w, h);
        let blur = m.p(9.0);
        if let Some(old) = self.menu.take() {
            self.add_damage(old.rect.grow(2 * blur + m.p(4.0)));
        }
        self.menu = Some(OpenMenu { index, rect, surface: Surface::new(w, h, 0), shadow: Mask::shadow(w, h, m.f(7.0), blur, 80), items, rows, hover: None, fresh: false, tiles: false });
        self.redraw_menu();
        self.menubar_dirty = true;
    }

    fn open_popup(&mut self, items: Vec<Item>, x: i32, y: i32) {
        let m = self.m;
        let row_h = m.p(22.0);
        let sep_h = m.p(11.0);
        let pad = m.p(5.0);
        let label_w = items.iter().map(|i| font::measure(Face::Regular, m.font, &i.label)).max().unwrap_or(0);
        let keys_w = items.iter().map(|i| font::measure(Face::Regular, m.font, i.keys)).max().unwrap_or(0);
        let w = (label_w + keys_w + m.p(60.0)).max(m.p(180.0));
        let mut rows = Vec::new();
        let mut yy = pad;
        for it in &items {
            let h = if it.label.is_empty() { sep_h } else { row_h };
            rows.push(Rect::new(pad, yy, w - 2 * pad, h));
            yy += h;
        }
        let h = yy + pad;
        let rx = if x + 1 + w > self.screen.w { x - w } else { x + 1 }.max(0);
        let ry = if y + 1 + h > self.screen.h { (y - h).max(m.menu_h) } else { y + 1 };
        let rect = Rect::new(rx, ry, w, h);
        let blur = m.p(9.0);
        if let Some(old) = self.menu.take() {
            self.add_damage(old.rect.grow(2 * blur + m.p(4.0)));
        }
        self.menu = Some(OpenMenu { index: usize::MAX, rect, surface: Surface::new(w, h, 0), shadow: Mask::shadow(w, h, m.f(7.0), blur, 80), items, rows, hover: None, fresh: false, tiles: false });
        self.redraw_menu();
    }

    fn redraw_menu(&mut self) {
        let m = self.m;
        let t = theme::get();
        let accent = prefs::accent();
        let Some(menu) = &mut self.menu else { return };
        if menu.tiles {
            draw_tiles(menu, &m, t, accent);
            let r = menu.rect.grow(2 * m.p(9.0) + m.p(4.0));
            self.add_damage(r);
            return;
        }
        let s = &mut menu.surface;
        s.px.fill(0);
        let b = s.bounds();
        s.rounded(b, m.f(7.0), t.menu);
        s.rounded_border(b, m.f(7.0), 1.0, t.menu_border);
        let clip = s.bounds();
        let (asc, desc) = font::metrics(Face::Regular, m.font);
        for (i, (it, r)) in menu.items.iter().zip(&menu.rows).enumerate() {
            if it.label.is_empty() {
                s.fill(Rect::new(r.x + m.p(5.0), r.y + r.h / 2, r.w - m.p(10.0), 1), t.menu_sep);
                continue;
            }
            let hover = menu.hover == Some(i) && it.enabled;
            if hover {
                s.rounded(*r, m.f(4.0), accent);
            }
            let color = if hover {
                WHITE
            } else if it.enabled {
                t.text
            } else {
                t.faint
            };
            let base = r.y + (r.h + asc - desc) / 2;
            if it.check {
                font::draw(s, (r.x + m.p(5.0)) as f32, base, Face::Regular, m.font, "✓", color, clip);
            }
            font::draw(s, (r.x + m.p(18.0)) as f32, base, Face::Regular, m.font, &it.label, color, clip);
            if !it.keys.is_empty() {
                let kw = font::measure(Face::Regular, m.font, it.keys);
                font::draw(s, (r.right() - m.p(10.0) - kw) as f32, base, Face::Regular, m.font, it.keys, if hover { WHITE } else { t.dim }, clip);
            }
        }
        let r = menu.rect.grow(2 * m.p(9.0) + m.p(4.0));
        self.add_damage(r);
    }

    fn status_items(&self, k: usize) -> Vec<Item> {
        let british = self.prefs.british;
        match k {
            0 => {
                let mut us = item("U.S.", "", Cmd::Layout(false), true);
                us.check = !british;
                let mut gb = item("British", "", Cmd::Layout(true), true);
                gb.check = british;
                vec![us, gb, sep(), item("Keyboard Settings…", "", Cmd::Pane(9), true)]
            }
            1 => match crate::wifi::status() {
                Ok(st) => {
                    let mut v = Vec::new();
                    if let Some(n) = &st.network {
                        let mut it = item(n, "", Cmd::Pane(0), true);
                        it.check = true;
                        v.push(it);
                        v.push(item("Disconnect", "", Cmd::WifiOff, true));
                    } else if let Some(n) = &st.joining {
                        v.push(item(&format!("Joining {n}…"), "", Cmd::Nothing, false));
                    } else {
                        v.push(item("Not connected", "", Cmd::Nothing, false));
                    }
                    v.push(sep());
                    v.push(item("Other Networks…", "", Cmd::Pane(0), true));
                    v.push(item("Wi-Fi Settings…", "", Cmd::Pane(0), true));
                    v
                }
                Err(_) => vec![item("No Wi-Fi on this computer", "", Cmd::Nothing, false), sep(), item("Network Settings…", "", Cmd::Pane(1), true)],
            },
            _ => {
                let net = crate::wifi::status().ok().and_then(|s| s.network);
                let mut wifi = item(&format!("Wi-Fi\n{}", net.as_deref().unwrap_or("Not connected")), "", Cmd::Pane(0), true);
                wifi.check = net.is_some();
                let mut keyboard = item(&format!("Keyboard\n{}", if british { "British" } else { "U.S." }), "", Cmd::Layout(!british), true);
                keyboard.check = british;
                let dark = theme::get().dark;
                let mut mode = item(&format!("Dark Mode\n{}", if dark { "On" } else { "Off" }), "", Cmd::Dark, true);
                mode.check = dark;
                let display = item(&format!("Display\n{} × {}", self.screen.w, self.screen.h), "", Cmd::Pane(7), true);
                #[allow(unused_mut)]
                let mut v = vec![wifi, keyboard, mode, display];
                #[cfg(feature = "pi5")]
                if let Some((temp, level)) = crate::fan::status() {
                    let fan = if level == 0 { String::from("Fan off") } else { format!("Fan speed {level} of 4") };
                    let title = temp.map_or(String::from("Cooling"), |t| format!("CPU {}.{} °C", t / 1000, t % 1000 / 100));
                    v.push(item(&format!("{title}\n{fan}"), "", Cmd::Nothing, false));
                }
                v
            }
        }
    }

    fn open_status(&mut self, k: usize) {
        let m = self.m;
        let items = self.status_items(k);
        let anchor = self.status_rects[k];
        if k == 2 {
            let pad = m.p(10.0);
            let w = m.p(330.0);
            let tw = (w - 3 * pad) / 2;
            let th = m.p(54.0);
            let mut rows = Vec::new();
            let mut y = pad;
            let mut i = 0;
            while i < items.len() {
                if i < 4 && i + 1 < items.len() {
                    rows.push(Rect::new(pad, y, tw, th));
                    rows.push(Rect::new(2 * pad + tw, y, tw, th));
                    i += 2;
                } else {
                    rows.push(Rect::new(pad, y, w - 2 * pad, th));
                    i += 1;
                }
                y += th + pad;
            }
            let x = (anchor.right() - w).min(self.screen.w - w - m.p(4.0)).max(0);
            let rect = Rect::new(x, m.menu_h + m.p(2.0), w, y);
            let blur = m.p(9.0);
            if let Some(old) = self.menu.take() {
                self.add_damage(old.rect.grow(2 * blur + m.p(4.0)));
            }
            self.menu = Some(OpenMenu { index: STATUS + k, rect, surface: Surface::new(w, y, 0), shadow: Mask::shadow(w, y, m.f(12.0), blur, 80), items, rows, hover: None, fresh: true, tiles: true });
        } else {
            self.open_popup(items, 0, 0);
            let sw = self.screen.w;
            if let Some(menu) = &mut self.menu {
                let x = anchor.x.min(sw - menu.rect.w - m.p(4.0)).max(0);
                menu.rect = Rect::new(x, m.menu_h + m.p(2.0), menu.rect.w, menu.rect.h);
                menu.index = STATUS + k;
                menu.fresh = true;
            }
        }
        self.redraw_menu();
        self.menubar_dirty = true;
    }

    fn spot_damage(&mut self) {
        if let Some(sp) = &self.spot {
            let r = sp.rect.grow(2 * self.m.p(16.0) + self.m.p(8.0));
            self.add_damage(r);
        }
    }

    fn pad_damage(&mut self) {
        self.add_damage(Rect::new(0, 0, self.screen.w, self.screen.h));
    }

    fn toggle_launchpad(&mut self) {
        if self.pad.is_some() {
            self.close_launchpad();
            return;
        }
        if !matches!(self.mode, Mode::Desktop) || self.user.is_none() {
            return;
        }
        self.close_menu();
        self.close_spotlight();
        let m = self.m;
        let home = self.user.map(|u| u.home);
        self.pad = Some(launchpad::Launchpad::new(&m, self.screen.w, self.screen.h, &self.walls.frosted, home));
        self.pad_damage();
        self.menubar_dirty = true;
        crate::println!("desktop: Launchpad opened");
        self.refresh_pinned();
    }

    fn close_launchpad(&mut self) {
        if self.pad.take().is_some() {
            self.pad_damage();
            self.menubar_dirty = true;
            crate::println!("desktop: Launchpad closed");
        }
    }

    fn pad_key(&mut self, k: Key) {
        let m = self.m;
        let Some(lp) = &mut self.pad else { return };
        let action = lp.key(&m, k);
        self.pad_damage();
        self.pad_action(action);
    }

    fn pad_action(&mut self, a: launchpad::Action) {
        match a {
            launchpad::Action::None => {}
            launchpad::Action::Close => self.close_launchpad(),
            launchpad::Action::Open(l) => {
                self.close_launchpad();
                match l {
                    launchpad::Launch::Builtin(k) => self.open_app(k),
                    launchpad::Launch::App { path, window: true } => {
                        if let Some(user) = self.user {
                            crate::println!("desktop: opening {path}");
                            self.launch(&path, &[], user);
                        }
                    }
                    launchpad::Launch::App { path, window: false } => {
                        crate::println!("desktop: opening {path} in a terminal");
                        if let Some(id) = self.new_terminal()
                            && let Some(t) = self.term_mut(id)
                        {
                            t.input.extend(path.bytes());
                            t.input.push_back(b'\r');
                        }
                    }
                }
            }
        }
    }

    fn toggle_spotlight(&mut self) {
        if self.spot.is_some() {
            self.close_spotlight();
            return;
        }
        if !matches!(self.mode, Mode::Desktop) {
            return;
        }
        self.close_menu();
        let screen = Rect::new(0, 0, self.screen.w, self.screen.h);
        self.spot = Some(spotlight::Spotlight::new(&self.m, screen, self.user.map(|u| u.home)));
        self.spot_damage();
        self.menubar_dirty = true;
    }

    fn close_spotlight(&mut self) {
        if self.spot.is_some() {
            self.spot_damage();
            self.spot = None;
            self.menubar_dirty = true;
        }
    }

    fn spot_key(&mut self, k: Key) {
        let m = self.m;
        let screen = Rect::new(0, 0, self.screen.w, self.screen.h);
        self.spot_damage();
        let Some(sp) = &mut self.spot else { return };
        match sp.key(&m, screen, k) {
            spotlight::Action::None => self.spot_damage(),
            spotlight::Action::Close => self.close_spotlight(),
            spotlight::Action::Open(t) => {
                self.close_spotlight();
                self.open_target(t);
            }
        }
    }

    fn open_target(&mut self, t: spotlight::Target) {
        match t {
            spotlight::Target::App(k) => self.open_app(k),
            spotlight::Target::Pane(i) => self.open_settings(i),
            spotlight::Target::Folder(p) => {
                self.new_files(&p);
            }
            spotlight::Target::File(p, kind @ (files::EntryKind::Image | files::EntryKind::Text)) => self.open_viewer(&p, kind),
            spotlight::Target::File(p, _) => {
                let dir = match p.rsplit_once('/') {
                    Some(("", _)) | None => String::from("/"),
                    Some((d, _)) => String::from(d),
                };
                self.new_files(&dir);
            }
        }
    }

    fn close_menu(&mut self) {
        if let Some(menu) = self.menu.take() {
            let r = menu.rect.grow(2 * self.m.p(9.0) + self.m.p(4.0));
            self.add_damage(r);
            self.menubar_dirty = true;
        }
    }
}

fn draw_tiles(menu: &mut OpenMenu, m: &M, t: &theme::Palette, accent: u32) {
    let s = &mut menu.surface;
    s.px.fill(0);
    let b = s.bounds();
    s.rounded(b, m.f(12.0), t.menu);
    s.rounded_border(b, m.f(12.0), 1.0, t.menu_border);
    let (sa, _) = font::metrics(Face::Regular, m.small);
    for (i, (it, r)) in menu.items.iter().zip(&menu.rows).enumerate() {
        s.rounded(*r, m.f(9.0), t.card);
        s.rounded_border(*r, m.f(9.0), 1.0, t.card_border);
        if menu.hover == Some(i) && it.enabled {
            s.rounded_border(*r, m.f(9.0), m.f(2.0), accent);
        }
        let d = m.f(30.0);
        let (cx, cy) = (r.x as f32 + m.f(10.0) + d / 2.0, r.y as f32 + r.h as f32 / 2.0);
        let disc = if it.check { accent } else if t.dark { rgb(84, 84, 90) } else { rgb(222, 222, 226) };
        let mark = if it.check { WHITE } else { t.text };
        s.circle(cx, cy, d / 2.0, disc);
        let (title, sub) = it.label.split_once('\n').unwrap_or((it.label.as_str(), ""));
        if title == "Wi-Fi" {
            art::wifi(s, cx, cy + d * 0.2, d * 0.48, if it.check { 3 } else { 0 }, mark, with_alpha(mark, 90));
        } else {
            let g = match title {
                "Keyboard" => art::Glyph::Keyboard,
                "Dark Mode" => art::Glyph::Appearance,
                "Display" => art::Glyph::Display,
                _ => art::Glyph::Computer,
            };
            art::glyph(s, g, cx, cy, d * 0.55, mark, disc);
        }
        let lx = cx + d / 2.0 + m.f(10.0);
        let inner = Rect::new(lx as i32, r.y, r.right() - lx as i32 - m.p(6.0), r.h);
        let base = r.y + r.h / 2 - m.p(2.0);
        font::draw(s, lx, base, Face::Bold, m.font, title, t.text, inner);
        font::draw(s, lx, base + sa + m.p(3.0), Face::Regular, m.small, sub, t.dim, inner);
    }
}

fn cursor_of(c: &art::Cursors, kind: CursorKind) -> &art::Cursor {
    match kind {
        CursorKind::Arrow => &c.arrow,
        CursorKind::Ibeam => &c.ibeam,
        CursorKind::Ew => &c.ew,
        CursorKind::Ns => &c.ns,
        CursorKind::Nwse => &c.nwse,
        CursorKind::Nesw => &c.nesw,
    }
}

fn edge_cursor(edges: u8) -> CursorKind {
    match edges {
        1 | 2 => CursorKind::Ew,
        4 | 8 => CursorKind::Ns,
        5 | 10 => CursorKind::Nwse,
        _ => CursorKind::Nesw,
    }
}

fn wrap(text: &str, face: Face, size: f32, width: i32) -> Vec<String> {
    let mut lines = Vec::new();
    let mut line = String::new();
    for word in text.split(' ') {
        let candidate = if line.is_empty() { word.to_string() } else { format!("{line} {word}") };
        if font::measure(face, size, &candidate) > width && !line.is_empty() {
            lines.push(core::mem::take(&mut line));
            line = word.to_string();
        } else {
            line = candidate;
        }
    }
    if !line.is_empty() {
        lines.push(line);
    }
    lines
}

#[allow(clippy::too_many_arguments)]
fn draw_centered(s: &mut Surface, cx: i32, base: i32, face: Face, size: f32, text: &str, color: u32, clip: Rect) {
    let w = font::measure(face, size, text);
    font::draw(s, (cx - w / 2) as f32, base, face, size, text, color, clip);
}

fn render_alert(a: &mut Alert, m: &M) {
    let t = theme::get();
    let s = &mut a.surface;
    s.px.fill(0);
    let b = s.bounds();
    s.rounded(b, m.f(12.0), t.alert);
    s.rounded_border(b, m.f(12.0), 1.0, t.menu_border);
    let clip = s.bounds();
    let pad = m.p(16.0);
    let icon = m.p(56.0);
    art::berry(s, ((b.w - icon) / 2) as f32, pad as f32, icon as f32, None);
    let mut y = pad + icon + m.p(14.0) + m.p(12.0);
    for line in wrap(&a.title, Face::Bold, m.font, b.w - 2 * pad) {
        draw_centered(s, b.w / 2, y, Face::Bold, m.font, &line, t.text, clip);
        y += m.p(17.0);
    }
    y += m.p(6.0) - m.p(2.0);
    for line in wrap(&a.message, Face::Regular, m.small, b.w - 2 * pad) {
        draw_centered(s, b.w / 2, y, Face::Regular, m.small, &line, t.text, clip);
        y += m.p(15.0);
    }
    let (asc, desc) = font::metrics(Face::Regular, m.font);
    for (i, r) in a.buttons.iter().enumerate() {
        let default = i == 1;
        if a.single && !default {
            continue;
        }
        let fill = if default { prefs::accent() } else { t.button };
        s.rounded(*r, m.f(6.0), fill);
        if !default {
            s.rounded_border(*r, m.f(6.0), 1.0, t.button_border);
        }
        if a.hover == Some(i) {
            s.rounded(*r, m.f(6.0), rgba(0, 0, 0, 20));
        }
        let label = if default { a.ok } else { "Cancel" };
        draw_centered(s, r.x + r.w / 2, r.y + (r.h + asc - desc) / 2, Face::Regular, m.font, label, if default { WHITE } else { t.text }, clip);
    }
}

struct LoginLayout {
    date: i32,
    time: i32,
    avatars: Vec<Rect>,
    name: i32,
    field: Rect,
    message: i32,
    power: [Rect; 2],
}

fn login_layout(m: &M, screen: Rect, accounts: usize) -> LoginLayout {
    let (w, h) = (screen.w, screen.h);
    let size = m.p(76.0);
    let gap = m.p(36.0);
    let n = accounts.max(1) as i32;
    let total = n * size + (n - 1) * gap;
    let ay = h * 60 / 100;
    let avatars = (0..n).map(|i| Rect::new((w - total) / 2 + i * (size + gap), ay, size, size)).collect();
    let name = ay + size + m.p(26.0);
    let field = Rect::new((w - m.p(190.0)) / 2, name + m.p(14.0), m.p(190.0), m.p(28.0));
    let pb = m.p(34.0);
    let py = h - m.p(96.0);
    let power = [Rect::new(w / 2 - m.p(60.0) - pb / 2, py, pb, pb), Rect::new(w / 2 + m.p(60.0) - pb / 2, py, pb, pb)];
    LoginLayout { date: h * 12 / 100, time: h * 12 / 100 + m.p(92.0), avatars, name, field, message: field.bottom() + m.p(22.0), power }
}

fn draw_login(s: &mut Surface, m: &M, l: &Login, clip: Rect, now: u64) {
    let screen = s.bounds();
    let lay = login_layout(m, screen, l.accounts.len());
    let cx = screen.w / 2;
    let c = clock::civil(prefs::local(clock::now()));
    let date = format!("{} {} {}", clock::DAY_NAMES[c.weekday], c.day, clock::MONTH_NAMES[(c.month - 1) as usize]);
    draw_centered(s, cx, lay.date, Face::Bold, m.f(20.0), &date, rgba(255, 255, 255, 230), clip);
    let time = if prefs::get().clock_24h { format!("{:02}:{:02}", c.hour, c.minute) } else { format!("{}:{:02}", (c.hour + 11) % 12 + 1, c.minute) };
    draw_centered(s, cx, lay.time, Face::Bold, m.f(84.0), &time, rgba(255, 255, 255, 235), clip);
    if l.accounts.is_empty() {
        draw_centered(s, cx, lay.name, Face::Regular, m.font, "This system has no accounts. Run make adduser on the build computer.", WHITE, clip);
    }
    for (i, r) in lay.avatars.iter().enumerate().take(l.accounts.len()) {
        let selected = i == l.selected;
        if !r.grow(m.p(40.0)).intersect(&clip).is_empty() {
            if selected && l.accounts.len() > 1 {
                s.circle((r.x + r.w / 2) as f32, (r.y + r.h / 2) as f32, r.w as f32 / 2.0 + m.f(3.0), rgba(255, 255, 255, 160));
            }
            let av = &l.avatars[i];
            let alpha_blit = |s: &mut Surface| s.blit(av, r.x, r.y, clip);
            alpha_blit(s);
            if !selected {
                s.circle((r.x + r.w / 2) as f32, (r.y + r.h / 2) as f32, r.w as f32 / 2.0, rgba(0, 0, 0, 70));
            }
            let name_y = lay.name;
            draw_centered(s, r.x + r.w / 2, name_y, Face::Bold, m.f(15.0), l.accounts[i].name, if selected { WHITE } else { rgba(255, 255, 255, 170) }, clip);
        }
    }
    if !l.accounts.is_empty() {
        let mut f = lay.field;
        if l.shaking {
            let t = timer::ticks_to_us(now.saturating_sub(l.shake_start)) as f32 / SHAKE_US as f32;
            f.x += (gfx::sin(t * 6.0 * gfx::PI) * m.f(9.0) * (1.0 - t)) as i32;
        }
        let rad = f.h as f32 / 2.0;
        s.rounded(f, rad, rgba(255, 255, 255, 52));
        s.rounded_border(f, rad, 1.0, rgba(255, 255, 255, 70));
        let (asc, desc) = font::metrics(Face::Regular, m.font);
        let base = f.y + (f.h + asc - desc) / 2;
        let fclip = f.intersect(&clip);
        if l.field.is_empty() {
            let text = if l.wait_until != 0 { "Please wait" } else { "Enter Password" };
            draw_centered(s, f.x + f.w / 2, base, Face::Regular, m.font, text, rgba(255, 255, 255, 150), fclip);
        } else {
            let dots: String = l.field.chars().map(|_| '•').take(40).collect();
            font::draw(s, (f.x + m.p(12.0)) as f32, base, Face::Bold, m.font, &dots, WHITE, fclip);
            let ar = f.h as f32 / 2.0 - m.f(4.0);
            let (acx, acy) = ((f.right() - m.p(4.0)) as f32 - ar, (f.y + f.h / 2) as f32);
            s.circle(acx, acy, ar, rgba(255, 255, 255, 90));
            let k = ar * 0.45;
            s.line(acx - k, acy, acx + k, acy, m.f(1.6), WHITE);
            s.line(acx + k, acy, acx + k * 0.1, acy - k * 0.85, m.f(1.6), WHITE);
            s.line(acx + k, acy, acx + k * 0.1, acy + k * 0.85, m.f(1.6), WHITE);
        }
        if let Some(msg) = &l.message {
            draw_centered(s, f.x + f.w / 2, lay.message, Face::Regular, m.small, msg, WHITE, clip);
        }
    }
    for (i, r) in lay.power.iter().enumerate() {
        if r.grow(m.p(30.0)).intersect(&clip).is_empty() {
            continue;
        }
        let (pcx, pcy) = ((r.x + r.w / 2) as f32, (r.y + r.h / 2) as f32);
        s.circle(pcx, pcy, r.w as f32 / 2.0, rgba(255, 255, 255, if l.pressed == Some(i) { 90 } else { 45 }));
        let ir = r.w as f32 * 0.24;
        let lw = m.f(1.7);
        let start = if i == 0 { -0.2 } else { -0.32 };
        let end = if i == 0 { 1.55 } else { 1.32 };
        let n = 24;
        let mut prev = None;
        for k in 0..=n {
            let a = gfx::PI * (start + (end - start) * k as f32 / n as f32) - gfx::PI / 2.0 + if i == 0 { 0.0 } else { gfx::PI };
            let a = if i == 0 { a } else { a - gfx::PI };
            let p = (pcx + ir * gfx::cos(a), pcy + ir * gfx::sin(a));
            if let Some(q) = prev {
                let (qx, qy): (f32, f32) = q;
                s.line(qx, qy, p.0, p.1, lw, WHITE);
            }
            prev = Some(p);
        }
        if i == 1 {
            s.line(pcx, pcy - ir * 1.15, pcx, pcy - ir * 0.15, lw, WHITE);
        } else if let Some((px, py)) = prev {
            s.line(px, py, px + ir * 0.45, py - ir * 0.05, lw, WHITE);
            s.line(px, py, px + ir * 0.05, py + ir * 0.45, lw, WHITE);
        }
        let label = if i == 0 { "Restart" } else { "Shut Down" };
        draw_centered(s, r.x + r.w / 2, r.bottom() + m.p(18.0), Face::Regular, m.small, label, rgba(255, 255, 255, 220), clip);
    }
}

fn term_title(t: &TermWin, user: Option<Account>) -> String {
    let name = user.map_or("", |u| u.name);
    if !t.term.title.is_empty() {
        return t.term.title.clone();
    }
    format!("{name} — sh — {}×{}", t.term.cols, t.term.rows)
}

fn window_title(w: &Window, user: Option<Account>) -> String {
    match &w.app {
        App::Terminal(t) => term_title(t, user),
        App::Monitor(_) => "Monitor".to_string(),
        App::Disks(_) => "Disk Utility".to_string(),
        App::Settings(s) => settings::PANES[s.pane].to_string(),
        App::Files(f) => f.title(),
        App::Viewer(v) => v.name.clone(),
        App::Info(x) => x.title(),
        App::Calendar(_) => "Calendar".to_string(),
        App::Client(c) => c.title.clone(),
        App::About => String::new(),
    }
}

fn layout_terminal(t: &mut TermWin, frame: Rect, m: &M, tab_h: i32) {
    let pad = m.p(6.0);
    let top = m.title_h + tab_h;
    let area = Rect::new(pad, top + pad, frame.w - 2 * pad, frame.h - top - 2 * pad);
    let cols = (area.w / t.lay.cell_w).max(2) as usize;
    let rows = (area.h / t.lay.cell_h).max(2) as usize;
    t.lay.area = area;
    t.term.resize(cols, rows);
    console::set_terminal_size(t.slot, cols, rows);
}

#[allow(clippy::too_many_arguments)]
pub fn chrome(s: &mut Surface, m: &M, title: &str, active: bool, hover: bool, pressed: Option<usize>, buttons: [bool; 3], bar: Option<u32>) {
    let th = m.title_h;
    let w = s.w;
    if let Some(bg) = bar {
        s.fill(Rect::new(0, 0, w, th), bg);
        s.fill(Rect::new(0, th - 1, w, 1), gfx::mix(bg, rgb(0, 0, 0), 30));
    }
    let colors = [(rgb(255, 95, 87), rgb(226, 70, 64)), (rgb(254, 188, 46), rgb(223, 160, 35)), (rgb(40, 200, 64), rgb(30, 170, 44))];
    let pal = theme::get();
    let cy = th as f32 / 2.0;
    for (i, (fill, edge)) in colors.iter().enumerate() {
        let cx = m.f(14.0 + 20.0 * i as f32);
        let r = m.f(6.0);
        let (mut fill, mut edge) = if (active || hover) && buttons[i] { (*fill, *edge) } else if pal.dark { (rgb(86, 86, 90), rgb(70, 70, 74)) } else { (rgb(206, 206, 210), rgb(188, 188, 192)) };
        if pressed == Some(i) {
            fill = gfx::mix(fill, rgb(0, 0, 0), 50);
            edge = gfx::mix(edge, rgb(0, 0, 0), 50);
        }
        s.circle(cx, cy, r, edge);
        s.circle(cx, cy, r - m.f(0.7), fill);
        if hover && buttons[i] {
            let k = r * 0.48;
            let ink = [rgba(90, 0, 0, 220), rgba(130, 70, 0, 220), rgba(0, 90, 0, 220)][i];
            let lw = m.f(1.1).max(1.0);
            match i {
                0 => {
                    s.line(cx - k, cy - k, cx + k, cy + k, lw, ink);
                    s.line(cx - k, cy + k, cx + k, cy - k, lw, ink);
                }
                1 => s.line(cx - k * 1.15, cy, cx + k * 1.15, cy, lw, ink),
                _ => {
                    let clip = s.bounds();
                    gfx::fill_polygon(s, &[(cx - k, cy - k), (cx + k * 0.45, cy - k), (cx - k, cy + k * 0.45)], ink, clip);
                    gfx::fill_polygon(s, &[(cx + k, cy + k), (cx - k * 0.45, cy + k), (cx + k, cy - k * 0.45)], ink, clip);
                }
            }
        }
    }
    if !title.is_empty() {
        let clip = Rect::new(m.p(72.0), 0, w - m.p(144.0), th);
        let (asc, desc) = font::metrics(Face::Bold, m.font);
        let color = if active { pal.title_text } else { pal.title_text_off };
        let mut text = title.to_string();
        while font::measure(Face::Bold, m.font, &text) > clip.w && text.chars().count() > 2 {
            text.pop();
            text.pop();
            text.push('…');
        }
        draw_centered(s, w / 2, (th + asc - desc) / 2, Face::Bold, m.font, &text, color, clip);
    }
}

fn draw_window(w: &mut Window, m: &M, active: bool, info: &SysInfo, user: Option<Account>, tab_bar: Option<(Rect, usize)>) {
    let s = &mut w.surface;
    let hover = w.hover;
    let pressed = w.pressed;
    let pal = theme::get();
    let bar = if active { pal.title } else { pal.title_off };
    match &mut w.app {
        App::Files(f) => {
            f.draw(s, m, active);
            chrome(s, m, "", active, hover, pressed, [true, true, true], None);
        }
        App::Viewer(v) => {
            v.draw(s, m);
            let title = v.name.clone();
            chrome(s, m, &title, active, hover, pressed, [true, true, true], Some(bar));
        }
        App::Info(x) => {
            x.draw(s, m);
            let title = x.title();
            chrome(s, m, &title, active, hover, pressed, [true, true, false], None);
        }
        App::Calendar(c) => {
            c.draw(s, m);
            chrome(s, m, "", active, hover, pressed, [true, true, true], None);
        }
        App::Terminal(t) => {
            s.fill(s.bounds(), t.lay.base());
            let title = term_title(t, user);
            chrome(s, m, &title, active, hover, pressed, [true, true, true], Some(bar));
            t.term.render(s, &t.lay, active, true);
        }
        App::Settings(st) => {
            st.draw(s, m, info, active);
            chrome(s, m, "", active, hover, pressed, [true, true, true], None);
        }
        App::Monitor(mon) => {
            mon.draw(s, m, info, active);
            chrome(s, m, "Monitor", active, hover, pressed, [true, true, true], None);
        }
        App::Disks(d) => {
            d.draw(s, m, active);
            chrome(s, m, "", active, hover, pressed, [true, true, true], None);
        }
        App::Client(c) => {
            c.draw(s, m);
            let title = c.title.clone();
            chrome(s, m, &title, active, hover, pressed, [true, true, true], Some(bar));
        }
        App::About => {
            apps::draw_about(s, m, info);
            chrome(s, m, "", active, hover, pressed, [true, true, false], None);
        }
    }
    if let Some((bar, at)) = tab_bar {
        tabs::draw(s, m, bar, &w.tab_titles, at, active, w.tab_hover);
    }
    let b = s.bounds();
    s.rounded_border(b, m.radius, 1.0, if active { pal.edge } else { pal.edge_off });
    if pal.dark {
        s.rounded_border(b.grow(-1), m.radius - 1.0, 1.0, rgba(255, 255, 255, 28));
    }
}

fn dock_icon_size(m: &M, p: &prefs::Prefs) -> i32 {
    (m.icon as f32 * (0.6 + 0.8 * p.dock_size)) as i32
}

fn magnified_size(m: &M, p: &prefs::Prefs, base: i32) -> i32 {
    ((base as f32 * (1.2 + 0.9 * p.magnify_size)).min(m.f(140.0)) as i32).max(base)
}

fn dock_icons(slots: &[Slot], size: i32) -> Vec<Surface> {
    let c = clock::civil(prefs::local(clock::now()));
    slots
        .iter()
        .filter_map(|s| match s {
            Slot::Kind(Kind::Files) => Some(art::files_icon(size)),
            Slot::Kind(Kind::Terminal) => Some(art::terminal_icon(size)),
            Slot::Kind(Kind::Calendar) => Some(art::calendar_icon(size, c.day, clock::DAYS[c.weekday])),
            Slot::Kind(Kind::Monitor) => Some(art::monitor_icon(size)),
            Slot::Kind(Kind::Launchpad) => Some(art::launchpad_icon(size)),
            Slot::Kind(_) => Some(art::settings_icon(size)),
            Slot::App { path, title } => Some(art::app_icon_for(size, path, title)),
            Slot::Bin => None,
        })
        .chain([art::bin_icon(size, false), art::bin_icon(size, true)])
        .collect()
}

fn paste_label(n: usize) -> String {
    if n > 1 { format!("Paste {n} Items") } else { "Paste Item".to_string() }
}

fn desk_icon(kind: files::EntryKind, size: i32) -> Surface {
    match kind {
        files::EntryKind::Drive => art::drive_icon(size, true),
        files::EntryKind::Folder => art::folder_icon(size),
        files::EntryKind::Image => art::doc_icon(size, art::DocKind::Image),
        files::EntryKind::Text => art::doc_icon(size, art::DocKind::Text),
        files::EntryKind::Other => art::doc_icon(size, art::DocKind::Other),
    }
}

fn faded(s: &Surface, alpha: u32) -> Surface {
    let mut out = Surface { w: s.w, h: s.h, px: s.px.clone() };
    for p in &mut out.px {
        let c = *p;
        let scale = |v: u32| (v * alpha + 127) / 255;
        *p = (scale(c >> 24) << 24) | (scale((c >> 16) & 0xFF) << 16) | (scale((c >> 8) & 0xFF) << 8) | scale(c & 0xFF);
    }
    out
}

fn drag_ghost(m: &M, count: usize, kind: files::EntryKind) -> Ghost {
    let size = m.p(56.0);
    let mut s = Surface::new(size + m.p(12.0), size + m.p(12.0), 0);
    let clip = s.bounds();
    s.blit(&faded(&desk_icon(kind, size), 170), 0, m.p(12.0), clip);
    if count > 1 {
        let label = format!("{count}");
        let tw = font::measure(Face::Bold, m.small, &label);
        let bw = (tw + m.p(10.0)).max(m.p(20.0));
        let badge = Rect::new(s.w - bw, 0, bw, m.p(20.0));
        s.rounded(badge, m.f(10.0), rgb(232, 64, 58));
        font::draw(&mut s, (badge.x + (bw - tw) / 2) as f32, badge.y + m.p(14.5), Face::Bold, m.small, &label, WHITE, clip);
    }
    Ghost { dx: size / 2, dy: size / 2 + m.p(12.0), rect: Rect::default(), surface: s }
}

struct Shared<T>(*const T);

unsafe impl<T> Sync for Shared<T> {}
unsafe impl<T> Send for Shared<T> {}

impl<T> Shared<T> {
    fn get(&self) -> *const T {
        self.0
    }
}

fn bands(rects: &[Rect], cores: usize) -> Vec<Rect> {
    const PIECE: i32 = 24_000;
    if cores <= 1 {
        return rects.to_vec();
    }
    let mut out = Vec::new();
    for r in rects {
        let pieces = ((r.w * r.h) / PIECE).clamp(1, cores as i32 * 3).min(r.h.max(1));
        let mut y = r.y;
        for k in 0..pieces {
            let end = r.y + r.h * (k + 1) / pieces;
            if end > y {
                out.push(Rect::new(r.x, y, r.w, end - y));
            }
            y = end;
        }
    }
    out
}
