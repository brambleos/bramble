#![allow(irrefutable_let_patterns, unreachable_patterns)]

mod anim;
mod appswitch;
pub mod assoc;
pub mod art;
mod decoder;
mod client;
mod display;
mod dockedit;
mod ending;
mod files;
mod glass;
mod intro;
mod kiosk;
mod picture;
mod planes;
pub mod prefs;
mod settings;
mod shot;
mod png;
mod launchpad;
mod shelf;
mod shown;
mod spotlight;
mod surface;
mod tabs;
mod thumbs;
pub mod theme;
mod ui;
mod veil;
mod wayland;

use alloc::boxed::Box;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;

use crate::accounts::{self, Account};
use crate::gfx::{self, Face, Mask, Rect, Surface, blend, font, rgb, rgba, with_alpha};
use crate::input::{self, Mouse};
use crate::shell::Action;
use crate::shell::proc::{self as procs, Event};
use crate::{clock, sys, timer, vfs};
use client::Proc;
use files::Files;
use planes::Layer;
use ui::Key;

const FRAME_US: u64 = 16_667;
const WHOLE_AREA: i64 = 6_000_000;
const FRAME_GAP_US: u64 = 2_000;
const LATE_DROP_US: u64 = 5_000_000;
const FAIL_DELAY_US: u64 = 2_000_000;
const LOCKOUT_US: u64 = 30_000_000;
const LOCKOUT_AFTER: u32 = 5;
const SHAKE_US: u64 = 450_000;
const BLINK_US: u64 = 500_000;
const MAGNIFY_US: f32 = 170_000.0;
const BOUNCE_US: u64 = 520_000;
const BOUNCES: u64 = 3;
const PASSWORD_MAX: usize = 128;

pub const TEXT_ON_LIGHT: u32 = rgb(29, 29, 31);
const WHITE: u32 = rgb(255, 255, 255);

pub use bramble_draw::metrics::M;
use bramble_draw::keymap::{LAYOUTS, Layout};
use bramble_draw::ui::{draw_centered, wrap};

#[derive(Clone, Copy)]
pub struct SysInfo {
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
    fn new(radius: f32, layers: &[(i32, u32, i32)]) -> Self {
        let (blur, _, dy) = layers[0];
        let pad = blur * 2;
        let k = gfx::ceil(radius) as i32 + pad + 2;
        // 2 * half, not 2 * k: the draw path repeats column half - 1
        // through the middle of wide windows, so that column must sit
        // at the middle of the rounded-rect region (a straight edge),
        // where it carries the real edge coverage.  Sized 2 * k it
        // lands 2 * pad past the centre, in the faded-out shadow
        // margin, and the whole straight edge renders invisible.
        let size = 2 * (k + pad);
        let inner = size - 2 * pad;
        let mut mask = Mask::new(size, size);
        for &(b, strength, ldy) in layers {
            let layer = Mask::shadow(inner, inner, radius, b, strength);
            // The layer's inner box (Mask::shadow pads by 2 * blur) must
            // land at (pad, pad + ldy - dy), the inner region of the mask.
            let (ox, oy) = (pad - 2 * b, pad + ldy - dy - 2 * b);
            for y in 0..layer.h {
                let ty = y + oy;
                if ty < 0 || ty >= size {
                    continue;
                }
                for x in 0..layer.w {
                    let tx = x + ox;
                    if tx < 0 || tx >= size {
                        continue;
                    }
                    let a = layer.a[(y * layer.w + x) as usize] as u32;
                    let d = &mut mask.a[(ty * size + tx) as usize];
                    *d = (*d as u32 + a - (*d as u32 * a + 127) / 255).min(255) as u8;
                }
            }
        }
        Self { mask, half: k + pad, pad, dy }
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
        // The mask is the border of the frame and one repeated column through
        // the middle, so a row of the band is at most three pieces: the left
        // margin of the mask, a run that all has the coverage of column
        // `half - 1`, and the right margin. Those are the shapes the surface
        // draws a pixel vector at a time, and the ring of a window shadow is
        // around a fifth of the screen for a window this size.
        let (p1, p2) = (outer.x + self.half, outer.right() - self.half);
        for y in area.y..area.bottom() {
            let my = map(y - outer.y, outer.h).clamp(0, msz - 1);
            let (skip0, skip1) = if (!opaque || y >= frame.y + ri) && y >= frame.y && y < frame.bottom() && (!opaque || y < frame.bottom() - ri) {
                (frame.x, frame.right())
            } else if y >= frame.y && y < frame.bottom() {
                (frame.x + ri, frame.right() - ri)
            } else {
                (0, 0)
            };
            for (x0, x1) in [(area.x, area.right().min(skip0.max(area.x))), (skip1.max(area.x).min(area.right()), area.right())] {
                if skip1 <= skip0 && x0 != area.x {
                    continue;
                }
                let row = Rect::new(x0, y, x1 - x0, 1);
                let left = row.intersect(&Rect::new(area.x, y, (p1 - area.x).max(0), 1));
                let right = row.intersect(&Rect::new(p2.max(area.x), y, (area.right() - p2).max(0), 1));
                let mid = row.intersect(&Rect::new(p1.max(area.x), y, (p2.min(area.right()) - p1.max(area.x)).max(0), 1));
                for (r, ox) in [(left, outer.x), (right, outer.right() - msz)] {
                    if !r.is_empty() {
                        // One row of the mask, at the column the row lines up with.
                        dst.mask(&self.mask, ox, y - my, 0xFF00_0000, r);
                    }
                }
                if !mid.is_empty() {
                    let a = self.mask.a[(my * msz + self.half - 1) as usize] as u32;
                    if a != 0 {
                        dst.blend_fill(mid, a << 24);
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
            // Between the two corners the row is whole: copied at once, so a longer
            // corner costs only its own pixels.
            let (m0, m1) = ((frame.x + ri).clamp(area.x, area.right()), (frame.right() - ri).clamp(area.x, area.right()));
            if m0 < m1 {
                let from = &src.px[srow + (m0 - frame.x) as usize..srow + (m1 - frame.x) as usize];
                let to = &mut dst.px[drow + m0 as usize..drow + m1 as usize];
                if opaque {
                    to.copy_from_slice(from);
                } else {
                    for (d, &sp) in to.iter_mut().zip(from) {
                        *d = blend(*d, sp);
                    }
                }
            }
            for x in (area.x..m0).chain(m1.max(m0)..area.right()) {
                let lx = x - frame.x;
                let cx = if lx < ri { lx } else { frame.w - 1 - lx };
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
    /// Counts the changes to the desktop that are not the glass's own doing: a
    /// window painted, moved, raised, opened or closed. The plates behind the
    /// panels hold the number they were frosted at, so a surface standing over a
    /// desktop that has not moved does not have anything blurred again. See
    /// [`Desktop::glass_plate`].
    scene: u64,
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

    /// The scene number, for a plate to be keyed on.
    fn stamp(&self) -> u64 {
        self.scene
    }

    /// Record a rectangle in which only the glass's own surfaces changed. It goes
    /// to the compositor and nowhere near the plates: the backdrop under a panel
    /// did not alter because the panel was drawn again, and if this moved the
    /// scene number every glass surface would rebuild its plate each time it drew
    /// itself, which is the one cost all the caching exists to avoid.
    fn add_ink(&mut self, r: Rect, screen: Rect) {
        self.add(r, screen);
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Client,
    Launchpad,
}

const DOCK: [Kind; 1] = [Kind::Launchpad];
const PINNED: [&str; 7] = ["Files", "Terminal", "Calendar", "Activity Monitor", "System Settings", "TextEdit", "Preview"];
const DOCK_ORDER: [&str; 8] = ["Files", "Launchpad", "Terminal", "Calendar", "Activity Monitor", "System Settings", "TextEdit", "Preview"];

#[derive(Clone, PartialEq, Debug)]
enum Slot {
    Kind(Kind),
    App { path: String, title: String },
    Doc { path: String, name: String, folder: bool },
    Bin,
}

fn base_slots() -> Vec<Slot> {
    DOCK.iter().map(|k| Slot::Kind(*k)).chain([Slot::Bin]).collect()
}

fn slot_key(s: &Slot) -> String {
    match s {
        Slot::Kind(k) => String::from(kind_name(*k)),
        Slot::App { title, .. } => title.clone(),
        Slot::Doc { path, .. } => path.clone(),
        Slot::Bin => String::from("Bin"),
    }
}

fn slot_named(s: &Slot, name: &str) -> bool {
    match s {
        Slot::Kind(k) => kind_name(*k).eq_ignore_ascii_case(name),
        Slot::App { title, .. } => title.eq_ignore_ascii_case(name),
        Slot::Doc { path, .. } => path == name,
        Slot::Bin => false,
    }
}
const SEPARATOR: f32 = 13.0;
const BIN_CHECK_US: u64 = 1_500_000;

fn kind_name(k: Kind) -> &'static str {
    match k {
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
    Go(&'static str),
    ConfirmDelete,
    EmptyBin,
    ConfirmEmptyBin,
    OpenBin,
    EjectVolume(usize),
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

enum App {
    Client(Box<client::Client>),
}

impl App {
    fn kind(&self) -> Kind {
        match self {
            App::Client(_) => Kind::Client,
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
    concealed: bool,
    tiled: bool,
}

impl Window {
    fn hidden(&self) -> bool {
        self.minimized || self.tab_hidden || self.concealed
    }

    fn opaque(&self) -> bool {
        !matches!(&self.app, App::Client(c) if c.translucent)
    }

    fn tab_title(&self) -> String {
        window_title(self)
    }
}

#[derive(Clone, PartialEq, Debug)]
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
    MoveTabToWindow,
    MergeWindows,
    Monitor,
    Disks,
    SystemInfo,
    Close,
    Minimize,
    Zoom,
    Tile(u8),
    Hide,
    HideOthers,
    ShowAll,
    Lock,
    ShotSave(u8),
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
    DockOpen(String),
    DockKeepInDock(String),
    DockRemoveFromDock(String),
    DockReveal(String),
    DockHide(String),
    DockShowAll(String),
    DockQuit(String),
    DockForceQuit(String),
    ForceQuit,
    Help,
    ConfirmRestart,
    ConfirmShutDown,
    ConfirmLogOut,
    File(FileCmd),
    Pane(usize),
    Layout(usize),
    Dark,
    WifiOff,
    Bluetooth(bool),
    BtDevice(String, bool),
    AppMenu(u32, u32),
    Volume,
    Mute,
    Output(String),
    Nothing,
}

const STATUS: usize = 1000;
const TILE_FILL: u8 = 0;
const TILE_CENTRE: u8 = 1;
const TILE_LEFT: u8 = 2;
const TILE_RIGHT: u8 = 3;
const TILE_BACK: u8 = 4;

struct Item {
    label: String,
    keys: String,
    cmd: Cmd,
    enabled: bool,
    check: bool,
}

fn item(label: &str, keys: &str, cmd: Cmd, enabled: bool) -> Item {
    Item { label: label.to_string(), keys: keys.to_string(), cmd, enabled, check: false }
}

fn sep() -> Item {
    Item { label: String::new(), keys: String::new(), cmd: Cmd::Nothing, enabled: false, check: false }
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
    /// The letters typed since the menu opened, so that "s" then "e" (within
    /// 0.7 s) becomes the beginning "se". Kept with the menu so a fresh menu
    /// starts with a fresh buffer.
    jump: String,
    jump_at: u64,
    /// A multibyte letter (Polish, accented) arrives across several events; this
    /// holds the code point being assembled so the jump matches on whole letters
    /// the way the app path does. Reset every time the menu is (re)opened.
    jump_utf8: (u32, u8),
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

/// The in-progress in-place rename of a selected desktop icon: the icon's full
/// path, the editable name buffer being typed, its kept extension, and whether
/// the stem is still pre-selected (the next key replaces it).
struct DeskRename {
    path: String,
    text: String,
    ext: String,
    selected: bool,
}

/// The Force Quit panel (Cmd-Option-Escape, like macOS): a centred list of the
/// running apps with a single Force Quit button. The list is re-derived and
/// the whole panel resized on every key press, so a proc that starts or exits
/// while it is open stays in sync without a timer and the rows never overlap
/// the buttons.
struct ForceQuit {
    rect: Rect,
    surface: Surface,
    shadow: Mask,
    names: Vec<String>,
    pids: Vec<u32>,
    sel: usize,
    button: Rect,
    cancel: Rect,
    close: Rect,
    hover: Option<usize>,
    confirming: bool,
}

/// A proc the Force Quit panel may list: a live client that is a real GUI app
/// (a .app bundle or one that is showing a window) but is *not* a core system
/// service. Core services live under /System/Library (the window server's own
/// decode/wayland/vncd bridge, …) and the sbin daemons; none of those are the
/// signed-in user's own apps, so they are excluded here.
fn is_force_quit_app(p: &Proc) -> bool {
    p.exited.is_none()
        && !p.path.starts_with("/System/Library/")
        && !p.path.starts_with("/sbin/")
        && !p.path.starts_with("/usr/sbin/")
        && (p.path.ends_with(".app") || !p.windows.is_empty())
}

#[derive(Clone, Copy)]
enum Drag {
    Move { id: u32, dx: i32, dy: i32 },
    Resize { id: u32, edges: u8, start: Rect, mx: i32, my: i32 },
    Light { id: u32, which: usize },
    Dock { at: usize, x0: i32, y0: i32, moved: bool },
    Content(u32),
    Desk { x: i32, y: i32, moving: bool },
    Volume(Rect),
}

#[derive(Clone, Copy, PartialEq)]
enum CursorKind {
    Arrow,
    Ew,
    Ns,
    Nwse,
    Nesw,
    Cross,
    Text,
    Hand,
}

struct Login {
    wall: Surface,
    accounts_gen: u64,
    accounts: Vec<Account>,
    avatars: Vec<Surface>,
    selected: usize,
    field: String,
    message: Option<String>,
    failures: u32,
    wait_until: u64,
    queued: bool,
    shake_start: u64,
    shaking: bool,
    pressed: Option<usize>,
    typed: u64,
    caret_on: bool,
}

impl Login {
    fn caret_wanted(&self, now: u64) -> bool {
        let locked = self.wait_until > now && self.failures >= LOCKOUT_AFTER;
        !self.accounts.is_empty() && !locked && (now.saturating_sub(self.typed) / timer::us_to_ticks(BLINK_US)).is_multiple_of(2)
    }

    fn clear_field(&mut self) {
        unsafe { self.field.as_bytes_mut().fill(0) };
        self.field.clear();
        self.queued = false;
    }
}

enum Mode {
    Login(Box<Login>),
    Desktop,
}

pub struct Desktop {
    screen: Rect,
    m: M,
    back: Option<display::Buffer>,
    walls: art::Backdrop,
    cursors: art::Cursors,
    shadow_active: Shadow,
    shadow_inactive: Shadow,
    corners: Corners,
    icons: Vec<Surface>,
    mode: Mode,
    user: Option<Account>,
    windows: Vec<Window>,
    menubar: Surface,
    menubar_dirty: bool,
    // A minute tick only changes the clock text; the rest of the bar is
    // untouched, so it gets the clock-only redraw instead of a full rebuild.
    clock_dirty: bool,
    // The clock rectangle's background, cached by the full render: the
    // wallpaper under the bar is static, so a minute tick copies these rows
    // instead of repainting the frosted wallpaper.
    clock_bg: Surface,
    clock_bg_rect: Rect,
    clock_date: String,
    clock_text_x: i32,
    titles: Vec<Rect>,
    minute: u64,
    wifi_level: (u32, bool),
    bt_level: Option<bool>,
    wifi_check: u64,
    /// Connected Screen Sharing viewers, for the mark in the menu bar. The
    /// kernel rings the bell when the number changes, so no timer is needed.
    vnc_viewers: u32,
    wifi_icon: Rect,
    status_rects: [Rect; 6],
    sound_shown: (f32, bool),
    spot_icon: Rect,
    spot: Option<spotlight::Spotlight>,
    pad: Option<launchpad::Launchpad>,
    dock: Rect,
    dock_surface: Surface,
    dock_glass: Surface,
    snap_spare: Surface,
    dock_dirty: bool,
    dock_hover: Option<usize>,
    dock_pressed: Option<usize>,
    mx: f32,
    my: f32,
    buttons: u8,
    cursor: CursorKind,
    drag: Option<Drag>,
    menu: Option<OpenMenu>,
    alert: Option<Alert>,
    force_quit: Option<ForceQuit>,
    /// The Cmd+Tab switcher: the session from the first switch key until the
    /// release record arrives, and the glass panel when the hold outlives
    /// `appswitch::OPEN_US`.
    appswitch: Option<appswitch::Panel>,
    /// True while the kernel's modifier state says a Cmd is held: it is set
    /// from the record stream and cleared by the release record, and it is the
    /// release, not a key, that commits the switcher.
    cmd_held: bool,
    /// The last tick any input record arrived: the watchdog ends a held-Cmd
    /// state that never sends its release.
    last_input: u64,
    damage: Damage,
    next_frame: u64,
    tab_groups: Vec<Vec<u32>>,
    action: Option<Action>,
    last_click: (u64, i32, i32),
    esc: u8,
    scratch_input: Vec<(u8, input::Item)>,
    tooltip: Option<(Rect, Surface)>,
    frames: u64,
    prefs: prefs::Prefs,
    prefs_gen: u64,
    wall_missing: bool,
    dock_area: Rect,
    dock_slots: Vec<Rect>,
    dock_logged: Vec<i32>,
    dock_edit: dockedit::Edit,
    bin_full: bool,
    bin_check: u64,
    dock_big: Vec<Surface>,
    dock_scaled: Vec<(usize, i32, Surface)>,
    dock_size: i32,
    dock_mag: f32,
    dock_mag_goal: f32,
    dock_mag_t: u64,
    /// Frame times of the magnification run: kept while the glass or the frost
    /// is growing or shrinking under the pointer, printed as one line when it
    /// settles. A pointer crossing the Dock is a run; a still desk is none.
    dock_mag_frames: Vec<u32>,
    /// Frame times while a window is being dragged, printed as one line when
    /// the drag ends. This is the worst-frame number for a window moving under
    /// the Dock in glass, where the plate behind the Dock is gathered again on
    /// every frame the dragged window covers it.
    drag_frames: Vec<u32>,
    /// The window's id and rectangle after the last `Drag::Move` release, printed
    /// with the drag line and cleared there.
    drag_rect: Option<(u32, Rect)>,
    dock_focus: f32,
    dock_bounce: Option<(usize, u64)>,
    drives: Vec<DriveIcon>,
    drives_gen: u64,
    desk_sel: Option<String>,
    desk_rename: Option<DeskRename>,
    desk: Option<Box<Files>>,
    ghost: Option<Ghost>,
    anim: Option<anim::Anim>,
    icons_log: String,
    menus_log: String,
    clock_log: String,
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
    held: Vec<(u32, Event)>,
    relay_buf: Vec<u8>,
    cursor_key: u64,
    notice_check: u64,
    thumbs_waiting: bool,
    sim: bool,
    panes: Vec<usize>,
    slots: Vec<Slot>,
    pinned: Vec<(String, String)>,
    dock_sync: bool,
    focus_sent: Option<u32>,
    /// The look has changed since the windows were last told.
    look_moved: bool,
    /// What each client window was last told about being seen, and the scratch the
    /// pass over the windows is built in. Both are kept so the sends of one pass cost
    /// no allocation, which is the pass `send_focus` already makes.
    shown_sent: Vec<(u32, bool)>,
    shown_rows: Vec<shown::Row>,
    focus_drawn: Option<u32>,
    drag_moved: bool,
    gpu: bool,
    planes: Vec<planes::PlaneImage>,
    plane_pool: Vec<(display::Buffer, u64)>,
    ending: bool,
    planes_dirty: bool,
    plane_damage: Vec<Rect>,
    plane_retry: bool,
    base_front: Option<display::Buffer>,
    base_age: Vec<Rect>,
    base_free_at: u64,
    base_failed: bool,
    health_at: u64,
    check: Option<display::Buffer>,
    sim_dirty: bool,
    hints: Vec<(u32, Rect, u32)>,
    tile: Option<Rect>,
    last_frames: Vec<(String, Rect)>,
    locked: bool,
    shot: Option<shot::Shot>,
    thumb: Option<shot::Thumb>,
    shot_dir: u8,
    cross: Option<(u32, art::Cursor)>,
    late_drop: Option<(u32, u32, i32, i32, u64)>,
    intro: Option<intro::Intro>,
    kiosk: Option<Box<kiosk::Kiosk>>,
    wayland_at: u64,
    wayland_quick: u32,
    wayland_sync: u64,
    wayland_files: [wayland::Stamp; 3],
    pad_asked: Option<(u64, u64)>,
    pad_out: Option<launchpad::Launchpad>,
    pad_kept: Option<launchpad::Launchpad>,
    pad_back: Option<alloc::sync::Arc<Surface>>,
    pad_desk: Surface,
    pad_in_base: bool,
    pad_planes_off: bool,
    fade_checks: u32,
    pad_serial: u64,
}


pub fn run(info: SysInfo) -> Action {
    let started = timer::now();
    let mut d = Desktop::new(info);
    d.update_cursor();
    crate::println!("desktop: {}x{} at scale {:.2}, ready in {} ms", info.width, info.height, d.m.s, timer::ticks_to_us(timer::now() - started) / 1000);
    let geometry = |d: &Desktop| {
        let a = d.visible_area();
        sys::call(sys::WS_RELAY, [sys::R_GEOMETRY, (d.m.s).to_bits() as u64, ((a.x as u32 as u64) << 32) | a.y as u32 as u64, ((a.w as u32 as u64) << 32) | a.h as u32 as u64, 0, 0]);
    };
    geometry(&d);
    if !d.kiosk_start()
        && let Some(user) = accounts::current()
    {
        d.resume(user);
    }
    let mut area = (d.visible_area(), d.m.s);
    loop {
        let now = timer::now();
        d.service(now);
        if (d.visible_area(), d.m.s) != area {
            area = (d.visible_area(), d.m.s);
            geometry(&d);
        }
        if let Some(a) = d.action.take() {
            break a;
        }
        let mut wake = now.saturating_add(timer::us_to_ticks(1_000_000));
        if d.wants_frame() {
            wake = wake.min(d.next_frame);
        }
        if let Some(t) = d.next_tick(now) {
            wake = wake.min(t);
        }
        sys::wait_until(wake);
    }
}

impl Desktop {
    fn new(info: SysInfo) -> Self {
        let (w, h) = (info.width as i32, info.height as i32);
        let m = M::chosen_for(w, h, prefs::get().scale);
        let p = prefs::defaults();
        let walls = art::backdrop(w, h, &p.wallpaper);
        let (accounts_gen, accounts) = accounts::list();
        let avatar = m.p(76.0);
        let login = Login {
            wall: walls.soft.surface(art::DIMMED),
            accounts_gen,
            avatars: accounts.iter().map(|a| art::avatar(avatar, a.name)).collect(),
            accounts,
            selected: 0,
            field: String::new(),
            message: None,
            failures: 0,
            wait_until: 0,
            queued: false,
            shake_start: 0,
            shaking: false,
            pressed: None,
            typed: timer::now(),
            caret_on: true,
        };
        let dock_size = dock_icon_size(&m, &p);
        let slots = base_slots();
        let icons = dock_icons(&slots, dock_size);
        let dock_big = if p.magnify { dock_icons(&slots, magnified_size(&m, &p, dock_size)) } else { Vec::new() };
        let screen = Rect::new(0, 0, w, h);
        let mut d = Self {
            screen,
            m,
            back: display::Buffer::new(w, h),
            walls,
            cursors: art::cursors(m.s),
            shadow_active: shadow(&m, true),
            shadow_inactive: shadow(&m, false),
            corners: Corners::new(m.radius),
            icons,
            mode: Mode::Login(Box::new(login)),
            user: None,
            windows: Vec::new(),
            menubar: Surface::new(1, 1, 0),
            menubar_dirty: true,
            clock_dirty: false,
            clock_bg: Surface::new(1, 1, 0),
            clock_bg_rect: Rect::new(0, 0, 0, 0),
            clock_date: String::new(),
            clock_text_x: 0,
            titles: Vec::new(),
            minute: u64::MAX,
            wifi_level: (0, false),
            bt_level: None,
            wifi_check: 0,
            vnc_viewers: 0,
            wifi_icon: Rect::new(0, 0, 0, 0),
            status_rects: [Rect::default(); 6],
            sound_shown: (-1.0, false),
            spot_icon: Rect::default(),
            spot: None,
            pad: None,
            dock: Rect::default(),
            dock_surface: Surface::new(1, 1, 0),
            dock_glass: Surface::new(1, 1, 0),
            snap_spare: Surface::new(1, 1, 0),
            dock_dirty: true,
            dock_hover: None,
            dock_pressed: None,
            mx: (w / 2) as f32,
            my: (h / 2) as f32,
            buttons: 0,
            cursor: CursorKind::Arrow,
            drag: None,
            menu: None,
            alert: None,
            force_quit: None,
            damage: Damage::default(),
            next_frame: 0,
            tab_groups: Vec::new(),
            action: None,
            last_click: (0, 0, 0),
            esc: 0,
            scratch_input: Vec::new(),
            tooltip: None,
            frames: 0,
            prefs: p,
            prefs_gen: u64::MAX,
            wall_missing: false,
            dock_area: Rect::default(),
            dock_slots: Vec::new(),
            dock_logged: Vec::new(),
            dock_edit: dockedit::Edit::default(),
            bin_full: false,
            bin_check: 0,
            dock_big,
            dock_scaled: Vec::new(),
            dock_mag: 0.0,
            dock_mag_goal: 0.0,
            dock_mag_t: 0,
            dock_mag_frames: Vec::new(),
            drag_frames: Vec::new(),
            drag_rect: None,
            dock_focus: 0.0,
            dock_bounce: None,
            dock_size,
            drives: Vec::new(),
            drives_gen: u64::MAX,
            desk_sel: None,
            desk_rename: None,
            desk: None,
            ghost: None,
            anim: None,
            icons_log: String::new(),
            menus_log: String::new(),
            clock_log: String::new(),
            banner: None,
            app_esc: 0,
            app_num: 0,
            app_mod: false,
            app_utf8: (0, 0),
            pending_delete: None,
            context_at: (0, 0),
            clock_rect: Rect::default(),
            icon_day: prefs::local(clock::now()) / 86_400,
            appswitch: None,
            cmd_held: false,
            last_input: 0,
            procs: Vec::new(),
            held: Vec::new(),
            relay_buf: Vec::new(),
            cursor_key: u64::MAX,
            notice_check: 0,
            thumbs_waiting: false,
            sim: sys::sim(),
            panes: Vec::new(),
            slots,
            pinned: Vec::new(),
            dock_sync: false,
            focus_sent: None,
            look_moved: false,
            shown_sent: Vec::new(),
            shown_rows: Vec::new(),
            focus_drawn: None,
            drag_moved: false,
            gpu: false,
            planes: Vec::new(),
            plane_pool: Vec::new(),
            ending: false,
            planes_dirty: false,
            plane_damage: Vec::new(),
            plane_retry: false,
            base_front: None,
            base_age: Vec::new(),
            base_free_at: 0,
            base_failed: false,
            health_at: 0,
            check: None,
            sim_dirty: false,
            hints: Vec::new(),
            tile: None,
            last_frames: Vec::new(),
            locked: false,
            shot: None,
            thumb: None,
            shot_dir: 0,
            cross: None,
            late_drop: None,
            intro: sys::splash().then(|| intro::Intro::new(w, h)),
            kiosk: None,
            wayland_at: 0,
            wayland_quick: 0,
            wayland_sync: 0,
            wayland_files: [None; 3],
            pad_asked: None,
            pad_out: None,
            pad_kept: None,
            pad_back: None,
            pad_desk: Surface::new(1, 1, 0),
            pad_in_base: false,
            pad_planes_off: false,
            fade_checks: 0,
            pad_serial: 0,
        };
        theme::set_dark(prefs::wants_dark(&d.prefs, clock::now()));
        d.dock = d.dock_rect();
        d.dock_area = d.dock;
        match display::engine_start() {
            Ok(()) => {
                d.gpu = true;
                crate::println!("desktop: composited by the display engine");
            }
            Err(why) => crate::println!("desktop: composited on the CPU: {why}"),
        }
        d.full_damage();
        d
    }

    fn bin_slot(&self) -> usize {
        self.slots.len().saturating_sub(1)
    }

    fn wanted_slots(&self) -> Vec<Slot> {
        let hidden = |n: &str| self.prefs.dock_hidden.iter().any(|h| h.eq_ignore_ascii_case(n));
        let mut v: Vec<Slot> = DOCK.iter().filter(|k| !hidden(kind_name(**k))).map(|k| Slot::Kind(*k)).collect();
        for (title, path) in &self.pinned {
            if !hidden(title) {
                v.push(Slot::App { path: path.clone(), title: title.clone() });
            }
        }
        self.kept_extras(&mut v);
        for p in self.procs.iter().filter(|p| p.exited.is_none() && !p.windows.is_empty()) {
            if !v.iter().any(|s| matches!(s, Slot::App { path, .. } if *path == p.path)) {
                v.push(Slot::App { path: p.path.clone(), title: p.display.clone() });
            }
        }
        v.push(Slot::Bin);
        let order: Vec<String> = if self.prefs.dock_order.is_empty() { DOCK_ORDER.iter().map(|n| String::from(*n)).collect() } else { self.prefs.dock_order.clone() };
        {
            let mut out: Vec<Slot> = Vec::new();
            let mut rest = core::mem::take(&mut v);
            for name in &order {
                if let Some(at) = rest.iter().position(|s| slot_named(s, name)) {
                    out.push(rest.remove(at));
                }
            }
            out.extend(rest);
            v = out;
        }
        self.add_docs(&mut v);
        v
    }

    fn refresh_pinned(&mut self) {
        let home = self.user.map(|u| u.home);
        let all = assoc::apps(home);
        let names: Vec<String> = PINNED.iter().map(|t| String::from(*t)).chain(self.prefs.dock_keep.iter().cloned()).collect();
        let mut pinned: Vec<(String, String)> = Vec::new();
        for t in names {
            if let Some(a) = all.iter().find(|a| a.title == t && a.window)
                && !pinned.iter().any(|(k, _)| *k == t)
            {
                pinned.push((a.title.clone(), a.path.clone()));
            }
        }
        let rank = |t: &str| self.prefs.dock_order.iter().position(|n| n.eq_ignore_ascii_case(t)).unwrap_or(usize::MAX);
        pinned.sort_by_key(|(t, _)| rank(t));
        if pinned != self.pinned {
            self.pinned = pinned;
            self.sync_dock();
        }
    }

    fn slot_at(&self, name: &str) -> Option<usize> {
        self.slots.iter().position(|s| slot_named(s, name))
    }

    fn slot_windows(&self, slot: &Slot) -> Vec<u32> {
        match slot {
            Slot::Kind(k) => self.windows.iter().filter(|w| w.app.kind() == *k).map(|w| w.id).collect(),
            Slot::App { path, .. } => {
                let pids: Vec<u32> = self.procs.iter().filter(|p| p.path == *path && p.exited.is_none()).map(|p| p.id).collect();
                self.windows.iter().filter(|w| match &w.app { App::Client(c) => pids.contains(&c.owner()), _ => false }).map(|w| w.id).collect()
            }
            Slot::Bin | Slot::Doc { .. } => Vec::new(),
        }
    }

    fn dock_menu(&self, i: usize) -> Vec<Item> {
        let Some(slot) = self.slots.get(i).cloned() else { return Vec::new() };
        if matches!(slot, Slot::Bin) {
            return vec![item("Open", "", Cmd::File(FileCmd::OpenBin), true), sep(), item("Empty Bin", "", Cmd::File(FileCmd::EmptyBin), self.bin_full)];
        }
        if let Slot::Doc { path, .. } = &slot {
            return self.dock_doc_menu(path);
        }
        let name = slot_key(&slot);
        let running = self.slot_running(i);
        let mut v: Vec<Item> = Vec::new();
        if running {
            let wins: Vec<(u32, String)> = self.windows.iter().filter(|w| self.slot_windows(&slot).contains(&w.id)).map(|w| (w.id, window_title(w))).collect();
            if wins.len() > 1 {
                for (n, (id, title)) in wins.iter().enumerate() {
                    v.push(item(&format!("Window {}: {}", n + 1, title), "", Cmd::Focus(*id), true));
                }
                v.push(sep());
            }
            v.push(item("Show All Windows", "", Cmd::DockShowAll(name.clone()), true));
            v.push(sep());
            let ids = self.slot_windows(&slot);
            let hidden = !ids.is_empty() && ids.iter().all(|&id| self.index(id).is_some_and(|i| self.windows[i].concealed));
            v.push(if hidden { item("Show", "", Cmd::DockShowAll(name.clone()), true) } else { item("Hide", "", Cmd::DockHide(name.clone()), true) });
            v.push(item("Quit", "", Cmd::DockQuit(name.clone()), true));
            if matches!(slot, Slot::App { .. }) {
                v.push(item("Force Quit", "", Cmd::DockForceQuit(name.clone()), true));
            }
        } else {
            v.push(item("Open", "", Cmd::DockOpen(name.clone()), true));
        }
        let kept = self.dock_kept(&slot);
        let mut keep = item("Keep in Dock", "", Cmd::DockKeepInDock(name.clone()), true);
        keep.check = kept;
        v.push(sep());
        v.push(keep);
        v.push(item("Remove from Dock", "", Cmd::DockRemoveFromDock(name.clone()), kept && self.dock_removable(i)));
        v
    }

    fn sync_dock(&mut self) {
        let want = self.wanted_slots();
        if want == self.slots || self.dock_hold_sync() {
            return;
        }
        let old = core::mem::replace(&mut self.slots, want);
        self.icons = kept_icons(&old, core::mem::take(&mut self.icons), &self.slots, self.dock_size);
        self.dock_big = if self.prefs.magnify { kept_icons(&old, core::mem::take(&mut self.dock_big), &self.slots, magnified_size(&self.m, &self.prefs, self.dock_size)) } else { Vec::new() };
        self.dock_scaled.clear();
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
            Some(Slot::Doc { name, .. }) => name.clone(),
            _ => String::from("Bin"),
        }
    }

    fn open_slot(&mut self, i: usize) {
        let starting = !self.slot_running(i);
        if starting && !matches!(self.slots.get(i), Some(Slot::Doc { .. } | Slot::Kind(Kind::Launchpad))) {
            self.start_bounce(i);
        }
        match self.slots.get(i).cloned() {
            Some(Slot::Kind(k)) => self.open_app(k),
            Some(s @ (Slot::App { .. } | Slot::Doc { .. })) => self.open_dock_item(&s),
            Some(Slot::Bin) => self.file_command(FileCmd::OpenBin),
            None => {}
        }
    }

    fn open_path(&mut self, path: &str) {
        if self.activate_app(path) {
            return;
        }
        let win = self.procs.iter().find(|p| p.path == path && p.exited.is_none()).and_then(|p| p.windows.first().copied());
        if let Some(w) = win {
            self.restore(w);
            self.raise(w);
        } else if let Some(user) = self.user {
            crate::println!("desktop: opening {path}");
            self.launch(path, &[], user);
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
        Rect::new((self.screen.w - w) / 2, dock_top(self.screen, &self.m), w, h)
    }

    fn dock_goal(&self, x: i32, y: i32) -> f32 {
        let on = self.prefs.magnify
            && !self.dock_big.is_empty()
            && matches!(self.mode, Mode::Desktop)
            && self.drag.is_none()
            && self.menu.is_none()
            && self.alert.is_none()
            && self.pad.is_none()
            && (self.dock.contains(x, y) || (self.dock_mag > 0.0 && self.dock_area.contains(x, y)));
        if on { 1.0 } else { 0.0 }
    }

    fn dock_layout(&self) -> (Vec<i32>, i32) {
        let base = self.dock_size;
        let n = self.slots.len();
        let rest = self.dock_rect();
        if self.dock_mag <= 0.0 || self.dock_big.is_empty() || !matches!(self.mode, Mode::Desktop) || self.dock_edit_active() {
            return (vec![base; n], rest.x);
        }
        let bin = self.divider();
        let big = self.dock_big[0].w;
        let a = self.dock_mag * self.dock_mag * (3.0 - 2.0 * self.dock_mag);
        let pad = self.m.p(6.0);
        let gap = self.m.p(4.0);
        let sep = self.m.p(SEPARATOR);
        let reach = (base + gap) as f32 * 2.6;
        let fx = self.dock_focus;
        let sizes: Vec<i32> = (0..n)
            .map(|i| {
                let s = if i >= bin { sep } else { 0 };
                let c = rest.x as f32 + pad as f32 + s as f32 + i as f32 * (base + gap) as f32 + base as f32 / 2.0;
                let d = (gfx::abs(fx - c) / reach).min(1.0);
                let f = 1.0 - d * d * (3.0 - 2.0 * d);
                base + gfx::round((big - base) as f32 * f * a)
            })
            .collect();
        let mut segs: Vec<(i32, i32)> = vec![(pad, pad)];
        for (i, &z) in sizes.iter().enumerate() {
            if i == bin {
                segs.push((sep, sep));
            }
            segs.push((base, z));
            if i + 1 < n {
                segs.push((gap, gap));
            }
        }
        segs.push((pad, pad));
        let width: i32 = segs.iter().map(|s| s.1).sum();
        let left = if fx <= rest.x as f32 {
            rest.x as f32
        } else if fx >= rest.right() as f32 {
            (rest.right() - width) as f32
        } else {
            let (mut r0, mut m0) = (rest.x as f32, 0.0f32);
            let mut left = rest.x as f32;
            for &(rw, mw) in &segs {
                if fx < r0 + rw as f32 {
                    let t = (fx - r0) / rw.max(1) as f32;
                    left = fx - (m0 + t * mw as f32);
                    break;
                }
                r0 += rw as f32;
                m0 += mw as f32;
            }
            left
        };
        let left = gfx::round(left).clamp(0, (self.screen.w - width).max(0));
        (sizes, left)
    }

    fn bounce_lift(&self, i: usize, now: u64) -> i32 {
        let Some((slot, start)) = self.dock_bounce else { return 0 };
        if slot != i {
            return 0;
        }
        let us = timer::ticks_to_us(now.saturating_sub(start)) % BOUNCE_US;
        let t = us as f32 / BOUNCE_US as f32;
        gfx::round(self.dock_size as f32 * 0.55 * 4.0 * t * (1.0 - t))
    }

    fn tick_dock(&mut self, now: u64) {
        if self.pad.as_ref().is_some_and(|lp| lp.animating()) {
            self.dock_mag_t = now;
        } else if self.dock_mag != self.dock_mag_goal {
            let dt = timer::ticks_to_us(now.saturating_sub(self.dock_mag_t)) as f32;
            self.dock_mag_t = now;
            let step = dt / MAGNIFY_US;
            self.dock_mag = if self.dock_mag_goal > self.dock_mag { (self.dock_mag + step).min(self.dock_mag_goal) } else { (self.dock_mag - step).max(self.dock_mag_goal) };
            self.dock_dirty = true;
        }
        if let Some((slot, start)) = self.dock_bounce {
            let done = timer::ticks_to_us(now.saturating_sub(start)) / BOUNCE_US;
            let ready = match self.slots.get(slot) {
                Some(Slot::App { path, .. }) => !self.procs.iter().any(|p| p.path == *path && p.exited.is_none() && p.windows.is_empty()),
                _ => true,
            };
            if done >= BOUNCES || (done >= 1 && ready) {
                self.dock_bounce = None;
            }
            self.dock_dirty = true;
        }
        self.tick_dock_edit(now);
    }

    fn start_bounce(&mut self, i: usize) {
        if !self.slot_running(i) || matches!(self.slots.get(i), Some(Slot::App { .. })) {
            self.dock_bounce = Some((i, timer::now()));
            self.dock_dirty = true;
        }
    }

    fn full_damage(&mut self) {
        self.damage.add(self.screen, self.screen);
    }

    /// Mark a rectangle of the desktop's own surfaces as damaged, which is the
    /// only thing that moves the scene number. A window that painted, moved,
    /// opened or closed changes what the glass gathers; a glass surface drawing
    /// itself over a backdrop that has not moved does not, and says so with
    /// [`Damage::add_ink`] instead.
    fn add_scene_damage(&mut self, r: Rect) {
        if r.is_empty() {
            return;
        }
        self.damage.scene += 1;
        self.add_damage(r);
    }

    /// True when the desktop is in Liquid Glass. Every surface that follows the
    /// style asks this first and then draws what it drew yesterday if the answer
    /// is no: the setting chooses which of the two paths is taken, and nothing
    /// else about the desktop is allowed to care.
    fn glass(&self) -> bool {
        theme::glass()
    }

    /// The sheet a surface standing on the wallpaper is cut from.
    fn ink(&self) -> glass::Ink {
        glass::ink()
    }

    /// The blurred backdrop under one rectangle, gathered from the desktop as it
    /// stands: the wallpaper, the icons on it, and the windows that are up.
    /// `scene` says whether the windows count - they do not behind anything that
    /// only ever stands on the wallpaper, such as the menu bar.
    fn glass_plate(&self, at: Rect, ink: &glass::Ink, scene: bool) -> alloc::sync::Arc<Surface> {
        let screen = self.screen;
        let at = at.intersect(&screen);
        // A plate is keyed on the rectangle it serves, so that had better not be
        // the empty one.
        let at = Rect::new(at.x, at.y, at.w.max(1), at.h.max(1));
        let walls = &self.walls;
        let windows = &self.windows;
        let drives = &self.drives;
        let behind = if scene { glass::Behind::Scene(self.damage.stamp()) } else { glass::Behind::Wall };
        glass::plate(behind, at, ink, screen, &|s, r| {
            s.copy_from(&walls.sharp, -r.x, -r.y, s.bounds());
            for d in drives {
                if !d.rect.intersect(&r).is_empty() {
                    s.blit(&d.surface, d.rect.x - r.x, d.rect.y - r.y, s.bounds());
                }
            }
            for w in windows {
                if w.hidden() || self.veiled(w.id) {
                    continue;
                }
                s.blit(&w.surface, w.frame.x - r.x, w.frame.y - r.y, s.bounds());
            }
        })
    }

    fn add_damage(&mut self, r: Rect) {
        self.damage.add(r, self.screen);
    }

    fn wants_frame(&self) -> bool {
        self.anim.is_some() || self.intro.is_some() || self.dock_moving() || !self.damage.is_empty() || self.planes_dirty || self.menubar_dirty || self.clock_dirty || self.dock_dirty || self.windows.iter().any(|w| w.redraw || matches!(&w.app, App::Client(c) if c.damage.is_some()))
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
        self.rescale();
        sys::call(sys::WS_CURSOR, [sys::C_GAIN, prefs::tracking_gain(&p).to_bits() as u64, self.m.s.to_bits() as u64, 0, 0, 0]);
        if old.layout != p.layout {
            self.menubar_dirty = true;
            crate::println!("desktop: keyboard layout {}", p.layout.name());
        }
        if old.wallpaper != p.wallpaper {
            glass::drop_plates();
            match self.show_wallpaper(&p.wallpaper) {
                Ok(()) => self.wall_missing = false,
                Err(why) if first => {
                    crate::println!("desktop: wallpaper {:?} not shown yet: {why}", p.wallpaper);
                    self.wall_missing = true;
                }
                Err(why) => {
                    crate::println!("desktop: wallpaper {:?} failed: {why}", p.wallpaper);
                    let back = old.wallpaper.clone();
                    prefs::update(|q| q.wallpaper = back);
                    self.prefs.wallpaper = old.wallpaper.clone();
                    self.prefs_gen = prefs::generation();
                }
            }
            self.full_damage();
            self.drives_gen = u64::MAX;
        }
        if old.dock_keep != p.dock_keep || old.dock_hidden != p.dock_hidden || old.dock_items != p.dock_items || old.dock_order != p.dock_order {
            self.refresh_pinned();
            self.sync_dock();
        }
        let size = dock_icon_size(&self.m, &p);
        if size != self.dock_size || old.magnify_size != p.magnify_size || old.magnify != p.magnify {
            self.dock_size = size;
            self.icons = dock_icons(&self.slots, size);
            self.dock_big = if p.magnify { dock_icons(&self.slots, magnified_size(&self.m, &p, size)) } else { Vec::new() };
            self.dock_scaled.clear();
        }
        if old.accent != p.accent {
            self.look_moved = true;
            for w in &mut self.windows {
                w.redraw = true;
            }
        }
        if theme::set_dark(prefs::wants_dark(&p, clock::now())) || old.appearance != p.appearance {
            self.restyle();
        }
        // The material is a look and not a layout, so like the appearance it
        // marks every window for a redraw - clients pick it up off the same page
        // of /proc/bramble/desktop the appearance is on - and the plates go with
        // it, since glass frosted over a desktop that has just changed colour is
        // holding the wrong backdrop in it.
        if theme::set_style(p.style) || old.style != p.style {
            glass::drop_plates();
            // The two looks cut windows to different corners.
            if self.kiosk.is_none() {
                self.m = M::chosen_for(self.screen.w, self.screen.h, p.scale);
                self.shadow_active = shadow(&self.m, true);
                self.shadow_inactive = shadow(&self.m, false);
                self.corners = Corners::new(self.m.radius);
            }
            self.restyle();
            // Whatever is standing on the desktop at the moment of the change
            // takes the new material at once, as the appearance does: the menu
            // and the Apps view redraw themselves, Spotlight gets a plate.
            if self.menu.is_some() {
                self.redraw_menu();
            }
            if self.spot.is_some() {
                let m = self.m;
                if let Some(sp) = &mut self.spot {
                    sp.redraw(&m);
                }
                self.spot_paint();
                self.spot_damage();
            }
            crate::println!("desktop: style {}", p.style.name());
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
            prefs::Wallpaper::Image(path) => picture::load(path, w, h, true).map(art::backdrop_from)?,
            other => art::backdrop(w, h, other),
        };
        if let Mode::Login(l) = &mut self.mode {
            l.wall = self.walls.soft.surface(art::DIMMED);
        }
        self.pad_back = None;
        if self.user.is_some() && matches!(self.mode, Mode::Desktop) {
            self.pad_backdrop();
        }
        crate::println!("desktop: wallpaper {choice:?} in {} ms", timer::ticks_to_us(timer::now() - started) / 1000);
        Ok(())
    }

    fn restyle(&mut self) {
        self.look_moved = true;
        // The plates hold the wallpaper's pixels tinted, and so does every other
        // cached surface of it, so both go when the appearance changes.
        glass::drop_plates();
        for w in &mut self.windows {
            w.redraw = true;
        }
        if let Some(a) = &mut self.alert {
            let m = self.m;
            render_alert(a, &m);
        }
        self.redraw_menu();
        // An open Apps view takes the new look at once: its sheet's ink is black
        // on the light sheet and white on the dark one. A closed one is kept
        // from the last opening, and `Launchpad::fresh` sees the look has moved
        // and draws it again when it is opened next.
        // When the style itself changed the view is closed instead: the two styles
        // are laid over the desktop in different ways.
        let glass = self.glass();
        if self.pad.as_ref().is_some_and(|lp| lp.floats() != glass) || self.pad_out.as_ref().is_some_and(|lp| lp.floats() != glass) {
            self.pad = None;
            self.pad_out = None;
        }
        if let Some(mut lp) = self.pad.take() {
            let m = self.m;
            self.pad_plates(&mut lp);
            lp.draw(&m);
            self.pad = Some(lp);
            self.pad_damage();
        }
        // An open switcher panel takes the new material at once: the hold's
        // clock reopens it on the next tick with a fresh plate and a fresh
        // look.
        if let Some(p) = self.appswitch.as_mut().filter(|p| p.open) {
            p.open = false;
            p.backdrop = None;
            p.apps.clear();
        }
        self.dock_dirty = true;
        self.menubar_dirty = true;
        self.full_damage();
    }

    fn rescale(&mut self) {
        let m = M::chosen_for(self.screen.w, self.screen.h, self.prefs.scale);
        if m.s == self.m.s || self.kiosk.is_some() {
            return;
        }
        let k = m.s / self.m.s;
        self.m = m;
        crate::println!("desktop: interface scale {:.2}", m.s);
        self.cursors = art::cursors(m.s);
        self.update_cursor();
        self.shadow_active = shadow(&m, true);
        self.shadow_inactive = shadow(&m, false);
        self.corners = Corners::new(m.radius);
        self.dock_size = dock_icon_size(&m, &self.prefs);
        self.icons = dock_icons(&self.slots, self.dock_size);
        self.dock_big = if self.prefs.magnify { dock_icons(&self.slots, magnified_size(&m, &self.prefs, self.dock_size)) } else { Vec::new() };
        self.dock_scaled.clear();
        self.dock = self.dock_rect();
        self.dock_area = self.dock;
        self.close_menu();
        self.close_spotlight();
        // The panel's surface was sized at the old scale: the hold's clock
        // reopens it at the new one.
        if let Some(p) = self.appswitch.as_mut().filter(|p| p.open) {
            p.open = false;
            p.backdrop = None;
            p.apps.clear();
        }
        self.pad = None;
        self.pad_out = None;
        self.pad_kept = None;
        self.pad_back = None;
        self.tooltip = None;
        self.drag = None;
        self.drives_gen = u64::MAX;
        if let Mode::Login(l) = &mut self.mode {
            let size = m.p(76.0);
            l.avatars = l.accounts.iter().map(|a| art::avatar(size, a.name)).collect();
        }
        if let Some(a) = self.alert.take() {
            self.ask(a.confirm, &a.title, &a.message, a.ok);
            if let Some(b) = &mut self.alert {
                b.single = a.single;
            }
        }
        let area = self.visible_area();
        let screen = self.screen;
        let fit = |r: Rect| {
            let (w, h) = (gfx::round(r.w as f32 * k).min(area.w), gfx::round(r.h as f32 * k).min(area.h));
            Rect::new(r.x.clamp(0, (screen.w - w).max(0)), r.y.clamp(area.y, (area.bottom() - h).max(area.y)), w, h)
        };
        let mut resized = Vec::new();
        for w in &mut self.windows {
            w.restore = w.restore.map(fit);
            w.frame = if w.restore.is_some() { area.grow(-m.p(4.0)) } else { fit(w.frame) };
            w.surface = Surface::new(w.frame.w, w.frame.h, WHITE);
            w.redraw = true;
            let App::Client(c) = &w.app;
            resized.push((c.proc, w.id, w.frame, c.top(&m)));
        }
        for (pid, id, f, top) in resized {
            crate::println!("desktop: window {id} at {} {} {}x{} after the scale change", f.x, f.y, f.w, f.h);
            self.send(pid, Event { kind: procs::EV_RESIZE, window: id, a: f.w as u32, b: (f.h - top).max(1) as u32, c: (m.s * 100.0) as u32, ..Event::default() });
        }
        if matches!(self.mode, Mode::Desktop) && self.user.is_some() {
            self.prepare_pad();
            self.pad_backdrop();
        }
        self.menubar_dirty = true;
        self.dock_dirty = true;
        self.planes_dirty = true;
        self.full_damage();
    }

    /// Force the desktop-icon layer to repaint on the next cycle.
    fn desk_icons_dirty(&mut self) {
        self.drives_gen = u64::MAX;
    }

    /// Move the selection to the next desktop icon (Tab). Without a selection,
    /// the first icon is chosen; the pick cycles so every icon is reachable by
    /// keyboard alone (the harness has no pointer).
    fn desk_cycle_select(&mut self) {
        // Pick up files created since the last paint, then rebuild the icons,
        // so a fresh Tab cycles over the current contents of the desktop folder.
        if let Some(d) = self.desk.as_mut() {
            let _ = d.reload();
        }
        self.drives_gen = u64::MAX;
        self.refresh_drives();
        let n = self.drives.len();
        if n == 0 {
            return;
        }
        let cur = self
            .desk_sel
            .as_deref()
            .and_then(|p| self.drives.iter().position(|d| d.path == p));
        let next = match cur {
            Some(c) => (c + 1).rem_euclid(n),
            None => 0,
        };
        self.desk_sel = Some(self.drives[next].path.clone());
        self.desk_icons_dirty();
    }

    /// Enter on a selected icon starts an in-place rename. Only files that live
    /// directly in the desktop folder are renamable, never a mounted volume.
    fn desk_start_rename(&mut self) {
        let Some(p) = self.desk_sel.clone() else {
            return;
        };
        let Some(d) = self.desk.as_ref() else {
            return;
        };
        if d.path != files::parent_of(&p) {
            return;
        }
        let name = p.rsplit('/').next().unwrap_or("").to_string();
        // Only the stem of a file is editable: the extension (from the last dot, when
        // the name has one that is not a leading dot) is kept and re-appended on
        // commit, matching "the name without its extension is selected"; an .app is
        // split as now. A plain folder has no extension at all, so its whole name
        // is editable.
        let folder = d.entries().iter().any(|e| e.path == p && e.kind == files::EntryKind::Folder);
        let (text, ext) = if folder && !name.ends_with(".app") {
            (name.clone(), String::new())
        } else {
            match name.rfind('.') {
                Some(i) if i > 0 => (name[..i].to_string(), name[i..].to_string()),
                _ => (name.clone(), String::new()),
            }
        };
        crate::println!("desktop: rename started");
        // The stem starts pre-selected, as in macOS: the next key replaces it.
        self.desk_rename = Some(DeskRename { path: p, text, ext, selected: true });
        self.desk_icons_dirty();
    }

    /// Commit any in-progress desktop-icon rename, keeping whatever was typed,
    /// because something else is taking over the input: a mouse press
    /// anywhere, a window that gets the focus, or a menu / Spotlight /
    /// Launchpad / Force Quit that opens. macOS commits the name on click-away.
    /// Calling it with no rename in progress is a no-op.
    fn commit_desk_rename(&mut self) {
        if self.desk_rename.is_some() {
            self.desk_rename_finish(true);
        }
    }

    /// Commit (or give up on) the in-progress rename of a desktop icon.
    fn desk_rename_finish(&mut self, commit: bool) {
        let Some(r) = self.desk_rename.take() else {
            return;
        };
        let old = r.path;
        if !commit {
            self.desk_sel = Some(old);
            crate::println!("desktop: rename cancelled");
            self.desk_icons_dirty();
            return;
        }
        // Compared before the spaces are trimmed: "a .txt" left as it is stays "a .txt".
        if format!("{}{}", r.text, r.ext) == picture::file_name(&old) {
            self.desk_sel = Some(old);
            crate::println!("desktop: rename ended, the name is the same");
            self.desk_icons_dirty();
            return;
        }
        let stem = r.text.trim().to_string();
        if stem.is_empty() {
            crate::println!("desktop: rename refused: an empty name");
            self.desk_sel = Some(old);
            self.desk_icons_dirty();
            return;
        }
        let title = format!("“{}” couldn't be renamed.", picture::file_name(&old));
        if stem.contains('/') || stem == "." || stem == ".." {
            crate::println!("desktop: rename refused: a name with '/'");
            self.desk_sel = Some(old);
            self.desk_icons_dirty();
            self.inform(&title, "A name can't contain “/” and can't be “.” or “..”.");
            return;
        }
        let new_name = format!("{stem}{}", r.ext);
        if new_name == picture::file_name(&old) {
            self.desk_sel = Some(old);
            crate::println!("desktop: rename ended, the name is the same");
            self.desk_icons_dirty();
            return;
        }
        match self.desk.as_mut().map(|d| d.rename_entry(&old, &new_name)) {
            Some(Ok(new_path)) => {
                self.desk_sel = Some(new_path);
                crate::println!("desktop: renamed an icon");
            }
            Some(Err(e)) => {
                crate::println!("desktop: rename refused: {}", files::why(&e));
                self.desk_sel = Some(old);
                self.inform(&title, &format!("It failed because {}.", files::why(&e)));
            }
            None => {
                self.desk_sel = Some(old);
            }
        }
        self.desk_icons_dirty();
    }

    /// Keys for desktop-icon navigation and in-place rename. Returns whether the
    /// key was consumed. While a rename is in progress it captures every key;
    /// otherwise it only reacts to Tab (select next) and Return (start rename).
    fn desk_icon_key(&mut self, k: Key) -> bool {
        if let Some(r) = self.desk_rename.as_mut() {
            match k {
                Key::Enter => {
                    self.desk_rename_finish(true);
                    return true;
                }
                Key::Esc => {
                    self.desk_rename_finish(false);
                    return true;
                }
                Key::Back => {
                    if r.selected {
                        r.selected = false;
                        r.text.clear();
                    } else {
                        r.text.pop();
                    }
                }
                Key::Char(c) if !c.is_control() => {
                    if r.selected {
                        r.selected = false;
                        r.text.clear();
                    }
                    r.text.push(c);
                }
                // End and the right arrow put the caret at the end of the whole name:
                // the extension joins the editable part, not selected, so that
                // Backspace then goes into the extension.
                Key::Right | Key::End => {
                    r.text.push_str(&r.ext);
                    r.ext.clear();
                    r.selected = false;
                }
                // The other arrows and Home only break the selection (the caret
                // moves and the text is no longer highlighted for replacement).
                Key::Left | Key::Up | Key::Down | Key::Home => {
                    r.selected = false;
                }
                _ => return true,
            }
            self.desk_icons_dirty();
            return true;
        }
        match k {
            Key::Tab => {
                self.desk_cycle_select();
                true
            }
            Key::Enter if self.desk_sel.is_some() => {
                self.desk_start_rename();
                true
            }
            _ => false,
        }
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
        let vols = if self.prefs.show_drives { vfs::volumes() } else { Vec::new() };
        let shares: Vec<String> = vols.iter().filter(|v| v.kind == "smbfs" || v.kind == "nfs").map(|v| v.path.clone()).collect();
        let mut items: Vec<(usize, String, String, files::EntryKind, u64)> = vols.into_iter().filter(|v| !v.system).map(|v| (v.id, v.name, v.path, files::EntryKind::Drive, 0)).collect();
        if let Some(d) = &self.desk {
            items.extend(d.entries().iter().map(|e| (usize::MAX, e.name.clone(), e.path.clone(), e.kind, e.mtime)));
        }
        let mut made = 0;
        let mut waiting = false;
        let m = self.m;
        let (cw, ch) = (m.p(96.0), m.p(92.0));
        let size = m.p(56.0);
        let mut icons: Vec<((files::EntryKind, String), Surface)> = Vec::new();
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
            } else if id != usize::MAX && shares.contains(&path) {
                app = art::network_drive_icon(size);
                &app
            } else {
                let key = icon_key(kind, &name);
                if !icons.iter().any(|(k, _)| *k == key) {
                    icons.push((key.clone(), desk_icon(kind, &name, size)));
                }
                &icons.iter().find(|(k, _)| *k == key).expect("icon").1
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
            let renaming = self
                .desk_rename
                .as_ref()
                .is_some_and(|r| r.path == path);
            let ty = icon.h + m.p(18.0);
            if renaming {
                // The whole name is shown: the part without the extension is
                // marked with the accent colour behind it (as the selected name
                // of an icon has) and the extension stays normal. No block sign.
                let d = self.desk_rename.as_ref().unwrap();
                let base = d.text.clone();
                let ext = d.ext.clone();
                let full = format!("{base}{ext}");
                let fw = font::measure(Face::Bold, m.small, &full);
                let bw = font::measure(Face::Bold, m.small, &base);
                let bx = ((cw - fw) / 2).min(cw - bw - m.p(6.0)) as f32;
                if d.selected {
                    s.rounded(Rect::new(bx as i32 - m.p(2.0), ty - m.p(12.0), bw + m.p(4.0), m.p(17.0)), m.f(4.0), prefs::accent());
                } else {
                    s.rounded(Rect::new(m.p(2.0), ty - m.p(12.0), cw - m.p(4.0), m.p(17.0)), m.f(4.0), rgba(0, 0, 0, 150));
                    s.rounded(Rect::new(bx as i32 + bw, ty - m.p(10.0), m.p(1.5).max(1), m.p(13.0)), 0.0, prefs::accent());
                }
                font::draw(&mut s, bx, ty, Face::Bold, m.small, &base, WHITE, clip);
                font::draw(&mut s, bx + bw as f32, ty, Face::Bold, m.small, &ext, WHITE, clip);
            } else {
                let src = name.clone();
                let label = ui::ellipsize(Face::Bold, m.small, &src, cw - m.p(8.0));
                let tw = font::measure(Face::Bold, m.small, &label);
                if selected {
                    s.rounded(Rect::new((cw - tw) / 2 - m.p(5.0), ty - m.p(12.0), tw + m.p(10.0), m.p(17.0)), m.f(4.0), prefs::accent());
                } else {
                    font::draw(&mut s, ((cw - tw) / 2) as f32 + m.f(0.8), ty + m.p(1.0), Face::Bold, m.small, &label, rgba(0, 0, 0, 160), clip);
                }
                font::draw(&mut s, ((cw - tw) / 2) as f32, ty, Face::Bold, m.small, &label, WHITE, clip);
            }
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
        if self.kiosk_quiet(title) {
            return;
        }
        let m = self.m;
        let w = m.p(340.0);
        let pad = m.p(12.0);
        let size = m.p(36.0);
        let icon = if title.starts_with("Disk") {
            art::drive_icon(size, true)
        } else if message.starts_with('/') && message.ends_with(".app") {
            art::app_icon_for(size, message, picture::file_name(message).trim_end_matches(".app"))
        } else {
            art::sysinfo_icon(size)
        };
        let lines = wrap(message, Face::Regular, m.small, w - icon.w - 3 * pad);
        let h = (pad * 2 + m.p(18.0) + lines.len() as i32 * m.p(15.0)).max(icon.h + 2 * pad);
        let rect = Rect::new(self.screen.w - w - m.p(10.0), m.menu_h + m.p(10.0), w, h);
        let blur = m.p(7.0);
        let e = 2 * blur + m.p(3.0);
        let mut s = Surface::new(w + 2 * e, h + 2 * e, 0);
        let clip = s.bounds();
        s.mask(&Mask::shadow(w, h, m.f(16.0), blur, 70), e - 2 * blur, e - 2 * blur + m.p(3.0), rgb(0, 0, 0), clip);
        let card = Rect::new(e, e, w, h);
        let t = theme::get();
        if self.glass() {
            // A sheet standing on the wallpaper near the top of the screen, so
            // its plate is the wallpaper's own and stays good until the wallpaper
            // changes: an alert costs one pass over its own pixels.
            let ink = self.ink();
            let plate = self.glass_plate(rect, &ink, false);
            glass::sheet(&mut s, &plate, card, glass::panel(&m), &m, &ink);
        } else {
            s.rounded(card, m.f(16.0), solid(t.alert));
            s.rounded_border(card, m.f(16.0), 1.0, t.menu_border);
            if t.dark {
                s.rounded_border(card.grow(-1), m.f(15.0), 1.0, rgba(255, 255, 255, 24));
            }
        }
        s.blit(&icon, e + pad, e + (h - icon.h) / 2, clip);
        let tx = e + pad * 2 + icon.w;
        let text = Rect::new(tx, e, w - (tx - e) - pad, h);
        font::draw(&mut s, tx as f32, e + pad + m.p(12.0), Face::Bold, m.font, title, t.text, text);
        let mut y = e + pad + m.p(30.0);
        for l in lines {
            font::draw(&mut s, tx as f32, y, Face::Regular, m.small, &l, t.dim, text);
            y += m.p(15.0);
        }
        if let Some((old, _, _)) = self.banner.take() {
            self.add_damage(old.grow(m.p(20.0)));
        }
        self.add_damage(rect.grow(m.p(20.0)));
        self.banner = Some((rect, s, timer::now() + timer::us_to_ticks(8_000_000)));
    }

    fn handle_requests(&mut self) {
        let mut reqs = Vec::new();
        if let Some(d) = &mut self.desk {
            for r in d.take_requests() {
                reqs.push((DESK, r));
            }
        }
        for (id, r) in reqs {
            match r {
                files::Request::DeleteNow(paths) => {
                    let title = if paths.len() == 1 {
                        format!("“{}” will be deleted immediately.", picture::file_name(&paths[0]))
                    } else {
                        format!("These {} items will be deleted immediately.", paths.len())
                    };
                    self.pending_delete = Some((id, paths));
                    self.ask(Cmd::File(FileCmd::ConfirmDelete), &title, "They are on another disk, so they can't go in the Bin. This can't be undone.", "Delete");
                }
                files::Request::Alert(title, message) => self.inform(&title, &message),
            }
            if let Some(i) = self.index(id) {
                self.windows[i].redraw = true;
            }
        }
    }

    fn next_tick(&self, now: u64) -> Option<u64> {
        let second = timer::us_to_ticks(1_000_000);
        let mut t: Option<u64> = None;
        if self.thumbs_waiting && decoder::busy() {
            t = Some(now + timer::us_to_ticks(20_000));
        }
        if let Mode::Login(l) = &self.mode {
            if l.shaking {
                t = Some(now);
            }
            if l.wait_until > now {
                t = Some(t.map_or(l.wait_until, |v: u64| v.min(l.wait_until)).min(now + second));
            }
            if !l.accounts.is_empty() {
                let step = timer::us_to_ticks(BLINK_US);
                let flip = l.typed + (now.saturating_sub(l.typed) / step + 1) * step;
                t = Some(t.map_or(flip, |v: u64| v.min(flip)));
            }
        }
        if let Some(d) = self.desk.as_ref().filter(|_| matches!(self.mode, Mode::Desktop)).and_then(|d| d.deadline(now)) {
            t = Some(t.map_or(d, |v| v.min(d)));
        }
        if let Some(k) = self.kiosk_next(now) {
            t = Some(t.map_or(k, |v| v.min(k)));
        }
        if let Some((_, _, until)) = &self.banner {
            t = Some(t.map_or(*until, |v| v.min(*until)));
        }
        // The hold's own clocks: the panel opens OPEN_US after the switch
        // key even when the keyboard sends nothing in the meantime, and the
        // last-resort stop (LOST_US of silence with a hold running) is named
        // here, the way the loop reads it, or a quiet machine never wakes
        // for it.
        if self.cmd_held
            && let Some(p) = self.appswitch.as_ref().filter(|p| !p.open)
            && p.key_at + timer::us_to_ticks(appswitch::OPEN_US) > now
        {
            let d = p.key_at + timer::us_to_ticks(appswitch::OPEN_US);
            t = Some(t.map_or(d, |v| v.min(d)));
        }
        if let Some(d) = self.hold_deadline()
            && d > now
        {
            t = Some(t.map_or(d, |v| v.min(d)));
        }
        if let Some(d) = self.thumb_deadline(now) {
            t = Some(t.map_or(d, |v| v.min(d)));
        }
        t
    }

    fn service(&mut self, now: u64) {
        let sound = crate::sound::settings();
        if (sound.volume, sound.muted) != self.sound_shown {
            self.sound_shown = (sound.volume, sound.muted);
            self.menubar_dirty = true;
            if self.menu.as_ref().is_some_and(|mm| mm.index == STATUS + 3) {
                self.redraw_menu();
            }
        }
        if !self.ending {
            self.poll_input(now);
        }
        if !matches!(self.mode, Mode::Login(_))
            && now >= self.notice_check
        {
            self.notice_check = now + timer::us_to_ticks(1_000_000);
            if let Some((title, text)) = crate::health::take_notice() {
                self.show_banner(&title, &text);
            }
        }
        self.run_procs();
        self.wayland_lists(now);
        self.send_hints();
        self.tick_ui(now);
        self.handle_requests();
        self.check_bin(now);
        self.kiosk_tick(now);
        if !self.ending {
            self.frame(now);
        }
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
        self.tick_appswitch(now);
        self.tick_thumb(now);
        self.tick_shelf();
        self.tick_dock(now);
        self.tick_anim(now);
        self.tick_intro(now);
        let avatar = self.m.p(76.0);
        if !self.locked
            && let Mode::Login(l) = &mut self.mode
            && l.accounts_gen != accounts::generation()
        {
            l.accounts_gen = accounts::generation();
            let list = accounts::list().1;
            if l.accounts != list {
                l.avatars = list.iter().map(|a| art::avatar(avatar, a.name)).collect();
                l.selected = l.selected.min(list.len().saturating_sub(1));
                l.accounts = list;
                l.clear_field();
                self.full_damage();
            }
        }
        let minute = prefs::local(clock::now()) / 60;
        if minute != self.minute {
            self.minute = minute;
            self.clock_dirty = true;
            if theme::set_dark(prefs::wants_dark(&self.prefs, clock::now())) {
                self.restyle();
            }
            let day = prefs::local(clock::now()) / 86_400;
            if day != self.icon_day {
                self.icon_day = day;
                shelf::recheck();
                self.icons = dock_icons(&self.slots, self.dock_size);
                if self.prefs.magnify {
                    self.dock_big = dock_icons(&self.slots, magnified_size(&self.m, &self.prefs, self.dock_size));
                    self.dock_scaled.clear();
                }
                self.dock_dirty = true;
            }
            if matches!(self.mode, Mode::Login(_)) {
                self.full_damage();
            }
        }
        let mut login_damage = false;
        let mut caret_damage = false;
        let mut resubmit = false;
        if let Mode::Login(l) = &mut self.mode {
            let want = l.caret_wanted(now);
            if want != l.caret_on {
                l.caret_on = want;
                caret_damage = true;
            }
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
                    resubmit = core::mem::take(&mut l.queued);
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
        } else if caret_damage {
            let r = self.caret_rect();
            self.add_damage(r);
        }
        if resubmit {
            self.submit_login(now);
        }
        self.apply_prefs();
        self.refresh_drives();
        if matches!(self.mode, Mode::Desktop) {
            for name in vfs::take_pulled() {
                crate::println!("desktop: disk {name} was not ejected properly");
                self.show_banner("Disk not ejected properly", &format!("Eject “{name}” before you unplug it or switch it off."));
            }
        }
        if let Some((r, _, until)) = &self.banner
            && now >= *until
        {
            let r = r.grow(self.m.p(20.0));
            self.banner = None;
            self.add_damage(r);
        }
        if matches!(self.mode, Mode::Desktop)
            && let Some(d) = &mut self.desk
            && d.tick(now, true)
        {
            self.drives_gen = u64::MAX;
        }
        if matches!(self.mode, Mode::Desktop) && now >= self.wifi_check {
            self.wifi_check = now + timer::us_to_ticks(3_000_000);
            let level = settings::wifi_bars();
            if level != self.wifi_level {
                self.wifi_level = level;
                self.menubar_dirty = true;
            }
            let bt = crate::bluetooth::indicator();
            if bt != self.bt_level {
                self.bt_level = bt;
                self.menubar_dirty = true;
            }
        }
        // The Screen Sharing mark: the kernel rings the bell when a viewer
        // comes or goes, so the mark follows the viewers without a timer.
        if matches!(self.mode, Mode::Desktop) {
            let n = crate::kernel::vnc_viewers();
            if n != self.vnc_viewers {
                self.vnc_viewers = n;
                self.menubar_dirty = true;
            }
        }
    }

    fn frame(&mut self, now: u64) {
        if now < self.next_frame {
            return;
        }
        if !self.wants_frame() {
            sys::frame_done(0, false);
            if self.sim {
                self.sim_idle();
            }
            return;
        }
        let start = timer::now();
        self.update_surfaces();
        self.update_cursor();
        self.planes_dirty = false;
        if self.gpu {
            self.frame_planes();
            if self.sim {
                self.sim_fade();
            }
        } else {
            let rects = self.damage.take();
            if rects.is_empty() {
                sys::frame_done(0, false);
                return;
            }
            self.draw_base(&rects, &[]);
        }
        let spent = timer::ticks_to_us(timer::now() - start);
        sys::frame_done(spent, true);
        if let Some((asked, built)) = self.pad_asked.take() {
            let total = timer::now().saturating_sub(asked);
            let what = if self.pad.is_some() { "first frame" } else { "first closing frame" };
            crate::println!("launchpad: {what} {}.{} ms after the toggle (set up in {}.{} ms, frame {}.{} ms)", total / 1000, total % 1000 / 100, built / 1000, built % 1000 / 100, spent / 1000, spent % 1000 / 100);
        }
        if let Some(lp) = &mut self.pad {
            lp.note_frame(spent);
        }
        if let Some(lp) = &mut self.pad_out {
            lp.note_frame(spent);
        }
        self.dock_note_frame(spent);
        self.note_magnify_frame(spent);
        self.note_drag_frame(spent);
        self.frames += 1;
        let end = timer::now();
        self.next_frame = if core::mem::take(&mut self.plane_retry) { end + timer::us_to_ticks(planes::RETRY_US) } else { (start + timer::us_to_ticks(FRAME_US)).max(end + timer::us_to_ticks(FRAME_GAP_US)) };
    }

    fn update_surfaces(&mut self) {
        let bar = matches!(self.mode, Mode::Desktop) && self.kiosk.is_none();
        let clock_only = bar && !self.menubar_dirty && self.clock_dirty;
        if self.menubar_dirty && bar {
            self.render_menubar();
        }
        self.menubar_dirty = false;
        if clock_only {
            self.render_clock();
        }
        self.clock_dirty = false;
        if self.dock_dirty && matches!(self.mode, Mode::Desktop) && self.kiosk.is_none() {
            self.render_dock();
        }
        self.dock_dirty = false;
        // The desktop moved under an open switcher: the plate it stands on is
        // stale, and so is the row it shows - an app that exited or opened
        // changes it.
        if self.appswitch.as_ref().is_some_and(|p| p.open && (self.damage.stamp() != p.stamp || self.windows.len() != p.wins || self.procs.len() != p.procs)) {
            self.appswitch_paint();
        }
        self.redraw_focus();
        let focused = self.focused();
        let m = self.m;
        let mut damage = Vec::new();
        let mut bars = Vec::new();
        for g in 0..self.tab_groups.len() {
            let Some(v) = self.visible_tab(g) else { continue };
            let Some(i) = self.index(v) else { continue };
            let Some(rect) = self.tab_bar_rect(i) else { continue };
            let titles: Vec<String> = self.tab_groups[g].iter().filter_map(|&t| self.index(t)).map(|k| self.windows[k].tab_title()).collect();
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
                if let App::Client(c) = &mut w.app {
                    c.damage = None;
                }
                draw_window(w, &m, active, bar);
                damage.push(w.frame);
            } else if let App::Client(c) = &mut w.app
                && let Some(r) = c.damage.take()
            {
                let top = c.top(&m);
                let lights = Rect::new(0, 0, m.p(84.0), m.p(48.0));
                if (c.full() && !r.intersect(&lights).is_empty()) || (c.seamless() && r.y == 0) {
                    draw_window(w, &m, active, bar);
                    damage.push(w.frame);
                    continue;
                }
                let area = Rect::new(0, top, w.surface.w, w.surface.h - top);
                let r = r.offset(0, top).intersect(&area);
                if r.w > 0 && r.h > 0 {
                    c.paint(&mut w.surface, top, r);
                    damage.push(r.offset(w.frame.x, w.frame.y));
                }
            }
        }
        for r in damage {
            // Windows are not glass: whatever one does is the backdrop moving
            // under the panels, and the plates have to be told.
            self.add_scene_damage(r);
        }
    }

    fn update_cursor(&mut self) {
        let key = self.cursor as u64 | ((self.m.s * 100.0) as u64) << 8;
        if key == self.cursor_key {
            return;
        }
        self.cursor_key = key;
        if self.cursor == CursorKind::Cross {
            self.ensure_cross();
        }
        let c = match (&self.cross, self.cursor) {
            (Some((_, c)), CursorKind::Cross) => c,
            _ => cursor_of(&self.cursors, self.cursor),
        };
        let size = ((c.surface.w as u64) << 16) | c.surface.h as u64;
        let hot = ((c.hot.0 as u64) << 16) | c.hot.1 as u64;
        sys::call(sys::WS_CURSOR, [sys::C_IMAGE, key, c.surface.px.as_ptr() as u64, size, hot, 0]);
    }

    fn compose(&self, back: &mut Surface, r: Rect, floated: &[Layer]) {
        let up = |l: Layer| floated.contains(&l);
        match &self.mode {
            Mode::Login(l) => {
                back.copy_from(&l.wall, 0, 0, r);
                draw_login(back, &self.m, l, r, timer::now());
                if let Some(i) = &self.intro
                    && !up(Layer::Intro)
                {
                    i.veil(back, r);
                }
            }
            Mode::Desktop => {
                let ri = self.corners.size;
                let inside = |a: Rect| a.intersect(&r) == r;
                let covered = self.windows.iter().rposition(|w| {
                    let f = w.frame;
                    !w.hidden()
                        && !self.veiled(w.id)
                        && !up(Layer::Window(w.id))
                        && w.opaque()
                        && (inside(Rect::new(f.x, f.y + ri, f.w, f.h - 2 * ri)) || inside(Rect::new(f.x + ri, f.y, f.w - 2 * ri, f.h)))
                });
                let floated = up(Layer::PadBack);
                let owned = !floated && self.pad.as_ref().is_some_and(|lp| lp.opaque());
                if !owned && covered.is_none() && !self.kiosk_paint(back, r) {
                    back.copy_from(&self.walls.sharp, 0, 0, r);
                    for d in &self.drives {
                        if !d.rect.intersect(&r).is_empty() {
                            back.blit(&d.surface, d.rect.x, d.rect.y, r);
                        }
                    }
                }
                let focused = self.windows.iter().rev().find(|w| !w.hidden()).map(|w| w.id);
                let tile_under = match (self.tile, self.drag) {
                    (Some(t), Some(Drag::Move { id, .. })) => Some((t, id)),
                    _ => None,
                };
                for w in &self.windows[if owned { self.windows.len() } else { covered.unwrap_or(0) }..] {
                    if let Some((t, id)) = tile_under
                        && id == w.id
                    {
                        draw_tile_preview(back, &self.m, t, r);
                    }
                    if w.hidden() || self.veiled(w.id) || up(Layer::Window(w.id)) {
                        continue;
                    }
                    let shadow = if Some(w.id) == focused { &self.shadow_active } else { &self.shadow_inactive };
                    if covered.is_none_or(|c| self.windows[c].id != w.id) {
                        shadow.draw(back, w.frame, r, self.corners.size, w.opaque());
                    }
                    self.corners.blit(back, &w.surface, w.frame, r, w.opaque());
                }
                if let Some(lp) = self.pad_out.as_ref().filter(|_| !floated) {
                    lp.paint(back, r);
                }
                if let Some(lp) = self.pad.as_ref().filter(|_| !floated) {
                    lp.paint(back, r);
                }
                for l in planes::OVERLAYS {
                    if !up(l) {
                        self.draw_layer(l, back, 0, 0, r);
                    }
                }
                self.draw_shot(back, r);
            }
        }
    }

    fn poll_input(&mut self, now: u64) {
        let mut items = core::mem::take(&mut self.scratch_input);
        input::fetch(&mut items);
        if !items.is_empty() {
            self.last_input = now;
        }
        for &(mods, item) in &items {
            input::hold(mods);
            self.cmd_held = mods & input::GUI != 0;
            if !matches!(item, input::Item::Key(_) | input::Item::CmdRelease) {
                self.lone_escape();
            }
            match item {
                input::Item::Key(b) => self.key(b, now),
                input::Item::Shortcut(c, _) => self.shortcut(c),
                input::Item::Power => self.power_key(),
                input::Item::Mouse(e) => self.mouse(e, now),
                // The last of the held Cmd keys went up: the switcher commits
                // here, and on no key. An old server never sees this record,
                // and then the watchdog below ends a hold on its own.
                input::Item::CmdRelease => {
                    self.cmd_held = false;
                    self.appswitch_release();
                }
            }
        }
        self.lone_escape();
        items.clear();
        self.scratch_input = items;
    }

    fn lone_escape(&mut self) {
        if self.esc == 1 {
            self.esc = 0;
            self.escape_key();
        }
        if self.app_esc == 1 {
            self.app_esc = 0;
            if self.appswitch.as_ref().is_some_and(|p| !p.row.is_empty()) {
                self.appswitch_cancel();
            } else {
                self.app_key(Key::Esc);
            }
        }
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
        // A letter in an open menu jumps to the next item that begins with it; a
        // letter typed less than 0.7 s after the last one lengthens the beginning
        // ("se" finds Settings). Arrow keys and Return below break the buffer.
        if self.menu.is_some() && self.esc == 0 {
            if let Some(c) = self.menu_letter(b) {
                self.jump_menu(c);
                return true;
            }
        }
        match (self.esc, b) {
            (0, 0x1B) => self.esc = 1,
            (1, b'[') | (1, b'O') => self.esc = 2,
            (1, _) => {
                self.esc = 0;
                self.escape_key();
                return self.modal_key(b);
            }
            (2, b'C') | (2, b'D') if self.menu.as_ref().is_some_and(|m| m.index < self.titles.len()) => {
                self.esc = 0;
                let n = self.titles.len();
                let at = self.menu.as_ref().map_or(0, |m| m.index);
                self.open_menu(if b == b'C' { (at + 1) % n } else { (at + n - 1) % n });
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
                    // An arrow choice is deliberate navigation, not a typed prefix, so
                    // a later letter starts a fresh beginning rather than extending
                    // the one that led here.
                    menu.jump.clear();
                    menu.jump_utf8 = (0, 0);
                    self.redraw_menu();
                }
            }
            (2, _) => {}
            (_, b'\r') => {
                if let Some(alert) = &self.alert {
                    let cmd = alert.confirm.clone();
                    self.close_alert();
                    self.command(cmd);
                } else if let Some(menu) = &self.menu {
                    let cmd = menu.hover.map(|i| (menu.items[i].cmd.clone(), menu.items[i].enabled));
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

    /// The letter the byte (or the byte that completes a multibyte one) stands for, or
    /// None. ASCII letters are returned at once; a two-to-four-byte letter (Polish,
    /// accented) is assembled here across its events before it is returned, so the jump
    /// matches on whole letters exactly as it would for a single-byte one.
    fn menu_letter(&mut self, b: u8) -> Option<char> {
        let menu = self.menu.as_mut()?;
        if b < 0x80 {
            let c = char::from(b).to_ascii_lowercase();
            return c.is_ascii_alphabetic().then_some(c);
        }
        let (code, left) = menu.jump_utf8;
        menu.jump_utf8 = match b {
            0x80..=0xBF if left > 0 => (code << 6 | (b & 0x3F) as u32, left - 1),
            0xC2..=0xDF => ((b & 0x1F) as u32, 1),
            0xE0..=0xEF => ((b & 0x0F) as u32, 2),
            0xF0..=0xF4 => ((b & 0x07) as u32, 3),
            _ => (0, 0),
        };
        match menu.jump_utf8 {
            (c, 0) if c > 0 => Some(char::from_u32(c).unwrap_or_default()),
            _ => None,
        }
    }

    /// Move the open menu's highlight to the next item whose label begins with the
    /// letters typed so far, upper or lower case, Polish or otherwise. Disabled items
    /// and separators are passed over. Letters typed less than 0.7 s apart make a longer
    /// beginning; a letter after the gap starts again with just that letter.
    fn jump_menu(&mut self, c: char) {
        let now = timer::now();
        let Some(menu) = &mut self.menu else { return };
        if now.saturating_sub(menu.jump_at) > 700_000 {
            menu.jump.clear();
        }
        // A key within the window extends the typed prefix: start the match
        // with the current item, so "s" then "e" stays on "Settings" when "se"
        // still fits it. A fresh single letter (the window expired) starts with
        // the next item, so repeating a letter cycles through the matches.
        let continuation = !menu.jump.is_empty();
        menu.jump.push(c);
        menu.jump_at = now;
        let buf: Vec<char> = menu.jump.chars().flat_map(|ch| ch.to_lowercase()).collect();
        if buf.is_empty() {
            return;
        }
        let n = menu.items.len();
        if n == 0 {
            return;
        }
        let first = match menu.hover {
            Some(h) if continuation => h,
            Some(h) => (h + 1) % n,
            None => 0,
        };
        for step in 0..n {
            let i = (first + step) % n;
            let it = &menu.items[i];
            if !it.enabled || it.label.is_empty() {
                continue;
            }
            let label: Vec<char> = it.label.chars().flat_map(|ch| ch.to_lowercase()).collect();
            let matches = label.len() >= buf.len()
                && label[..buf.len()].iter().zip(buf.iter()).all(|(a, b)| a == b);
            if matches {
                if menu.hover != Some(i) {
                    menu.hover = Some(i);
                    self.redraw_menu();
                }
                return;
            }
        }
    }

    fn key(&mut self, b: u8, now: u64) {
        if self.kiosk_key(b, now) {
            return;
        }
        if matches!(self.mode, Mode::Login(_)) {
            self.login_key(b, now);
            return;
        }
        // While a switch session runs, the keyboard belongs to it: a Tab or
        // an arrow that still carries the Cmd bit walks the selection, a
        // held-Cmd Return commits, and a held-Cmd Esc dismisses. The escape
        // state machine keeps a lone Esc apart from the 0x1B that starts an
        // F-key or arrow sequence. A held-Cmd Return or Esc arrives as a
        // shortcut instead, which the shortcut handler answers the same way.
        // A key that arrives *without* the Cmd bit is the release having been
        // lost on the way in: it ends the session the way the release would
        // have - the selection commits - and goes on to the app it lands in.
        if self.appswitch.as_ref().is_some_and(|p| !p.row.is_empty()) {
            let k = self.decode_key(b);
            let held = input::modifiers() & input::GUI != 0;
            match k {
                Some(Key::Esc) if held => {
                    self.appswitch_cancel();
                    return;
                }
                Some(Key::Enter) if held => {
                    self.appswitch_commit();
                    return;
                }
                Some(Key::Tab) if held => {
                    self.appswitch_step(input::modifiers() & input::SHIFT != 0);
                    return;
                }
                Some(Key::Up) if held => {
                    self.appswitch_step(true);
                    return;
                }
                Some(Key::Left) if held => {
                    self.appswitch_step(true);
                    return;
                }
                Some(Key::Down) if held => {
                    self.appswitch_step(false);
                    return;
                }
                Some(Key::Right) if held => {
                    self.appswitch_step(false);
                    return;
                }
                _ => {
                    self.cmd_held = false;
                    self.appswitch_release();
                    if let Some(k) = k {
                        self.app_key(k);
                    }
                    return;
                }
            }
        }
        if self.force_quit.is_some() {
            if let Some(k) = self.decode_key(b) {
                self.force_quit_key(k);
            }
            return;
        }
        if self.spot.is_some() || self.pad.is_some() || self.shot.is_some() {
            if let Some(k) = self.decode_key(b) {
                self.app_key(k);
            }
            return;
        }
        if self.modal_key(b) {
            return;
        }
        if self.desk_rename.is_some()
            || (self.focused().is_none() && matches!(self.mode, Mode::Desktop))
        {
            if let Some(k) = self.decode_key(b) {
                self.desk_icon_key(k);
            }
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
        if let Some(k) = self.decode_key(b) {
            self.app_key(k);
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
                if self.appswitch.as_ref().is_some_and(|p| !p.row.is_empty()) {
                    self.appswitch_cancel();
                } else {
                    self.app_key(Key::Esc);
                }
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
                    (b'P'..=b'S', _) => self.function_key(b - b'P' + 1),
                    (b'~', n @ 15) => self.function_key(n as u8 - 10),
                    (b'~', n @ 17..=21) => self.function_key(n as u8 - 11),
                    (b'~', n @ 23..=24) => self.function_key(n as u8 - 12),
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

    /// F1 to F12 go to the app in front and nowhere else: the desktop's own panels have no use
    /// for them. The event's key number is 13 more than the F-key's; an app that does not know
    /// it drops the event.
    fn function_key(&mut self, n: u8) -> Option<Key> {
        if self.force_quit.is_some() || self.shot.is_some() || self.pad.is_some() || self.spot.is_some() || self.menu.is_some() || self.alert.is_some() || !matches!(self.mode, Mode::Desktop) {
            return None;
        }
        let id = self.focused()?;
        let pid = self.focused_proc()?;
        self.send(pid, Event { kind: procs::EV_KEY, window: id, a: 13 + u32::from(n), b: client::mods(), ..Event::default() });
        None
    }

    fn app_key(&mut self, k: Key) {
        // The Force Quit panel is the topmost modal. decode_key produces its
        // lone-Escape and arrow keys internally (it calls app_key rather than
        // returning them), so route every decoded key to the panel's handler
        // while it is open; the key() branch only sees the keys decode_key
        // returns.
        if self.force_quit.is_some() {
            self.force_quit_key(k);
            return;
        }
        if self.shot.is_some() {
            self.shot_key(k);
            return;
        }
        if matches!(k, Key::Back) && client::mods() & 4 != 0 && (self.pad.is_some() || self.spot.is_some()) {
            self.erase_search(false);
            return;
        }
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
        // A lone Escape comes this way and not through key(): it gives up a rename.
        if self.desk_rename.is_some() {
            self.desk_icon_key(k);
            return;
        }
        let Some(id) = self.focused() else { return };
        let Some(i) = self.index(id) else { return };
        if let App::Client(c) = &self.windows[i].app {
            let pid = c.proc;
            self.send(pid, client::key_event(id, k));
        }
    }

    fn shortcut(&mut self, c: u8) {
        if self.kiosk_shortcut(c) {
            return;
        }
        if !matches!(self.mode, Mode::Desktop) || self.alert.is_some() {
            return;
        }
        // A switch key while the switcher's hold is running steers it: Tab and
        // its mirror move the selection, the arrows do the same, Return commits,
        // Esc dismisses, Q quits and H hide the app under the selection while
        // the panel stays over what is left, a lock ends the hold and locks,
        // and the rest of the held-Cmd shortcuts (a Space, a screenshot) go
        // nowhere until the release. Tab alone keeps the quick-tap path so a
        // quick Cmd+Tab stays a switch. The arrows steer only while that
        // session runs: with no session they are the text cursor keys, which
        // the app answers.
        let switcher_active = self.appswitch.as_ref().is_some_and(|p| !p.row.is_empty());
        if switcher_active {
            // The steering keys keep the session; every other held-Cmd
            // shortcut (a Space, a screenshot) ends it the way a lost release
            // would - the selection commits - and goes on to do what it does
            // anywhere else on the desktop.
            let steered = match c {
                b'\t' | input::KEY_PREV_APP => {
                    self.appswitch_step(c == input::KEY_PREV_APP);
                    true
                }
                b'\r' => {
                    self.appswitch_commit();
                    true
                }
                b'\x1b' => {
                    self.appswitch_cancel();
                    true
                }
                input::KEY_LEFT | input::KEY_UP => {
                    self.appswitch_step(true);
                    true
                }
                input::KEY_RIGHT | input::KEY_DOWN => {
                    self.appswitch_step(false);
                    true
                }
                b'q' => {
                    self.appswitch_quit_selected();
                    true
                }
                b'h' => {
                    self.appswitch_hide_selected();
                    true
                }
                input::KEY_LOCK => {
                    self.lock();
                    true
                }
                _ => {
                    // A character is not a steering key: it ends the hold -
                    // the selection commits - and then falls through below,
                    // where client_shortcut hands it, with Cmd, to the app
                    // the selection just committed to.  The desktop's own
                    // commands (Q quits, H hides, ...) keep the menu
                    // meaning they have everywhere else on the desktop.
                    self.cmd_held = false;
                    self.appswitch_release();
                    false
                }
            };
            if steered {
                return;
            }
        }
        // Without a session a held-Cmd arrow is not a desktop shortcut: it is
        // the text cursor key the app answers (line start and end), so it goes
        // to the focused app with the modifiers it was pressed with, and it
        // never starts a session.
        if !switcher_active
            && matches!(c, input::KEY_UP | input::KEY_DOWN | input::KEY_LEFT | input::KEY_RIGHT)
        {
            if !self.client_shortcut(c) {
                self.beep();
            }
            return;
        }
        // While a name is typed, Cmd-Backspace clears the field and Cmd-A marks the whole
        // name with its extension: neither may reach the icon (it would go to the Bin).
        // Locking gives the rename up; every other shortcut ends it first and keeps the
        // name.
        if let Some(r) = self.desk_rename.as_mut() {
            match c {
                0x7F => {
                    r.text.clear();
                    r.selected = false;
                    self.desk_icons_dirty();
                    return;
                }
                b'a' => {
                    // The extension joins the marked part, so that the next key
                    // replaces the whole name, as on the Mac.
                    r.text.push_str(&r.ext);
                    r.ext.clear();
                    r.selected = true;
                    self.desk_icons_dirty();
                    return;
                }
                b'c' | b'v' | b'V' | b'x' => return,
                input::KEY_LOCK => {}
                _ => {
                    self.commit_desk_rename();
                    if self.alert.is_some() {
                        return;
                    }
                }
            }
        }
        // Ctrl+F2 focuses the menu bar: open the first (Bramble) menu exactly
        // as a click would. Desktop and unlocked only; it is a no-op in kiosk.
        if c == input::KEY_MENUBAR && self.kiosk.is_none() && self.menu.is_none() {
            crate::println!("desktop: menu bar focused");
            self.open_menu(0);
            return;
        }
        // Cmd-Option-Escape toggles Force Quit, desktop and unlocked only.
        if c == input::KEY_FORCE_QUIT && self.kiosk.is_none() {
            if self.force_quit.is_none() {
                self.open_force_quit();
            } else {
                self.close_force_quit();
            }
            return;
        }
        if self.shot_code(c) {
            return;
        }
        if c == b' ' {
            self.close_menu();
            self.toggle_spotlight();
            return;
        }
        if c == 0x7F && (self.pad.is_some() || self.spot.is_some()) {
            self.erase_search(true);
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
        let cmd = match c {
            b'H' => Cmd::File(FileCmd::Go("~")),
            b'C' => Cmd::File(FileCmd::Go("/")),
            b'n' => Cmd::File(FileCmd::NewWindow),
            b'N' if self.desk.is_some() => Cmd::File(FileCmd::DeskNewFolder),
            b'h' => Cmd::Hide,
            input::KEY_HIDE_OTHERS => Cmd::HideOthers,
            input::KEY_LOCK => Cmd::Lock,
            b't' => Cmd::NewTab,
            b'{' | input::KEY_PREV_TAB => Cmd::PrevTab,
            b'}' | input::KEY_NEXT_TAB => Cmd::NextTab,
            b'w' => Cmd::Close,
            b'm' => Cmd::Minimize,
            b'q' => Cmd::Quit,
            b'Q' => Cmd::LogOut,
            b'c' => Cmd::Copy,
            b'v' | b'V' => Cmd::Paste,
            b'a' => Cmd::SelectAll,
            b'k' => Cmd::ClearScrollback,
            b'=' | b'+' => Cmd::Bigger,
            b'-' => Cmd::Smaller,
            b'0' => Cmd::ActualSize,
            b',' => Cmd::Settings,
            b'`' => {
                self.cycle_windows();
                return;
            }
            b'\t' | input::KEY_PREV_APP => {
                // The switcher's hold starts here and ends with the release
                // record: a quick tap is committed by the release with the
                // panel never shown, which is the old switch; a Cmd that stays
                // held opens the panel instead.
                self.appswitch_start(c == input::KEY_PREV_APP, timer::now());
                return;
            }
            _ => {
                self.beep();
                return;
            }
        };
        self.command(cmd);
    }

    fn erase_search(&mut self, all: bool) {
        let m = self.m;
        let screen = Rect::new(0, 0, self.screen.w, self.screen.h);
        if let Some(lp) = &mut self.pad {
            lp.erase(all);
            self.pad_damage();
        } else if self.spot.is_some() {
            self.spot_damage();
            if let Some(sp) = &mut self.spot {
                sp.erase(&m, screen, all);
            }
            self.spot_paint();
            self.spot_damage();
        }
    }

    fn beep(&mut self) {
        let _ = crate::status::act("alert");
    }

    fn owner(&self, w: &Window) -> Option<String> {
        match &w.app {
            App::Client(c) => self.procs.iter().find(|p| p.id == c.owner()).map(|p| p.path.clone()),
        }
    }

    fn focused_owner(&self) -> Option<String> {
        let id = self.focused()?;
        self.windows.iter().find(|w| w.id == id).and_then(|w| self.owner(w))
    }

    fn cycle_windows(&mut self) {
        let Some(top) = self.focused_owner() else { return };
        let visible: Vec<u32> = self.windows.iter().filter(|w| !w.hidden() && self.owner(w).as_deref() == Some(top.as_str())).map(|w| w.id).collect();
        if visible.len() > 1 {
            self.raise(visible[0]);
        }
    }

    /// The owning apps in order of use: the focused one first, then the rest
    /// most-recently-used first. A launch stamps the first use; every switch
    /// stamps a new one, so the row the Cmd+Tab switcher walks follows the
    /// way the apps were actually used, not the stack order of their windows.
    /// The switcher's row: the signed-in user's own running apps, most
    /// recently used first, the focused one at the front.  Built from the
    /// process list, not the windows: a hung app keeps its process and its one
    /// drawn frame long after it stops answering the relay, and several
    /// instances of the same kind each hold a window slot, so a row built only
    /// from live windows loses the instances the relay never got a frame out
    /// of.  The Force Quit filter already draws the line at the signed-in
    /// user's own apps, so the switcher walks the same set.
    fn app_row(&self) -> Vec<String> {
        let mut row: Vec<String> = Vec::new();
        for p in self.procs.iter() {
            if is_force_quit_app(p) && !row.contains(&p.path) {
                row.push(p.path.clone());
            }
        }
        let used = |p: &str| self
            .procs
            .iter()
            .filter(|q| &q.path == p && q.exited.is_none())
            .map(|q| q.used)
            .max()
            .unwrap_or(0);
        row.sort_by(|a, b| used(b).cmp(&used(a)));
        // The focused app stands at the front only if it is one of the row's
        // own: the focused window's owner is a user app, but never add one the
        // filter did not keep.
        if let Some(f) = self.focused_owner()
            && row.contains(&f)
        {
            row.retain(|p| p != &f);
            row.insert(0, f);
        }
        row
    }

    /// The last-resort stop of a running hold: LOST_US after the last input
    /// record while Cmd is still held. `None` while no hold runs, because
    /// the release is only lost somewhere there is a hold to end.
    fn hold_deadline(&self) -> Option<u64> {
        if !self.cmd_held {
            return None;
        }
        if !self.appswitch.as_ref().is_some_and(|p| !p.row.is_empty()) {
            return None;
        }
        Some(self.last_input + timer::us_to_ticks(appswitch::LOST_US))
    }

    fn activate_app(&mut self, path: &str) -> bool {
        let ids: Vec<u32> = self.windows.iter().filter(|w| !w.tab_hidden && self.owner(w).as_deref() == Some(path)).map(|w| w.id).collect();
        if ids.is_empty() {
            return false;
        }
        self.reveal(&ids);
        let shown: Vec<u32> = ids.iter().copied().filter(|&id| self.index(id).is_some_and(|i| !self.windows[i].minimized)).collect();
        if shown.is_empty() {
            self.restore(ids[0]);
            self.raise(ids[0]);
        } else {
            for id in shown {
                self.raise(id);
            }
        }
        if let Some(p) = self.procs.iter_mut().find(|p| p.path == path && p.exited.is_none()) {
            p.used = timer::now();
        }
        self.focus_changed();
        true
    }

    /// The switcher's hold begins on a switch key: the session runs until the
    /// release record, and a quick tap commits with the panel never shown,
    /// which is the switch it used to be.
    fn appswitch_start(&mut self, back: bool, now: u64) {
        if self.alert.is_some() {
            return;
        }
        let row = self.app_row();
        if row.is_empty() {
            return;
        }
        self.close_force_quit();
        self.close_spotlight();
        self.close_launchpad();
        let n = row.len();
        // The hand is already on the focused app (or on the most used one
        // where nothing is focused): the session starts there, and the key
        // that began it makes the first step - forward to the next most
        // used app, backward to the last - the step the old switch made on
        // a tap. A quick tap commits that one step with the panel never
        // shown; a hold keeps walking from it, so a walk out and back
        // lands on the app it left and counts as a stay.
        let sel = if n > 1 { if back { n - 1 } else { 1 } } else { 0 };
        crate::println!("desktop: app switcher, {n} apps: {}", row.join(" "));
        let mut p = appswitch::Panel::session(row, now, sel);
        p.last_back = back;
        self.appswitch = Some(p);
    }

    /// A switch key or an arrow while the hold runs: the selection walks one
    /// step. The panel is never opened by a key: it opens on the hold's own
    /// clock (OPEN_US after the first switch key) and on nothing else, so a
    /// quick tap stays a switch. Outside a hold an arrow is not a switch
    /// key at all - it never starts a session - and is the text cursor key,
    /// which the app under it answers.
    fn appswitch_step(&mut self, back: bool) {
        let Some(p) = self.appswitch.as_mut() else { return };
        let n = p.row.len();
        if n == 0 {
            return;
        }
        p.sel = if back { (p.sel + n - 1) % n } else { (p.sel + 1) % n };
        p.last_back = back;
        if p.open {
            self.appswitch_paint();
        }
    }

    /// The hold has outlived the quick-tap window: the panel opens, centered,
    /// its plate gathered from the desktop as it stands.
    fn appswitch_open(&mut self) {
        if !self.appswitch.as_ref().is_some_and(|p| !p.open && !p.row.is_empty()) {
            return;
        }
        let m = self.m;
        let row = self.appswitch.as_ref().unwrap().row.clone();
        let screen = self.screen;
        // The plate is cut to the row's geometry; the panel itself takes the
        // same rectangle again in layout, so only the icon size comes out of
        // this call.
        let (_rect, icon) = appswitch::Panel::geometry(row.len(), screen, &m);
        let apps = self.build_apps(&row, icon);
        let backdrop = if self.glass() { Some(self.glass_plate(_rect, &self.ink(), true)) } else { None };
        let stamp = self.damage.stamp();
        let wins = self.windows.len();
        let procs = self.procs.len();
        let p = self.appswitch.as_mut().unwrap();
        p.layout(screen, &m);
        p.apps = apps;
        p.stamp = stamp;
        p.wins = wins;
        p.procs = procs;
        p.backdrop = backdrop;
        p.open = true;
        crate::println!("desktop: app switcher panel opened");
        self.appswitch_paint();
    }

    /// The hold's clockwork: OPEN_US after a switch key, a still-held Cmd
    /// opens the panel, and the panel stays for as long as Cmd is held -
    /// a held key is a hold, and a minute of thinking is not a bug. What the
    /// release cannot come through (a keyboard pulled, a viewer gone that
    /// sent nothing) ends the hold on its own after LOST_US, the last
    /// resort: it is named in `next_tick`, so a quiet machine still wakes
    /// for it.
    fn tick_appswitch(&mut self, now: u64) {
        // The release never came: a minute of silence with the hold still up
        // ends it the way the release would have - the selection commits -
        // rather than leaving a panel over the scene forever.
        if let Some(d) = self.hold_deadline()
            && now >= d
        {
            self.cmd_held = false;
            crate::println!("desktop: app switcher: release never came; the selection is committed");
            self.appswitch_release();
        }
        // An open panel standing over a scene that moved - an app that
        // started or ended, a window that painted - repaints its row over
        // the new scene with the choice kept. A changed scene is what asks
        // for the frame, so a closed or quiet panel does none of this.
        let stale = self.appswitch.as_ref().is_some_and(|p| p.open
            && (self.damage.stamp() != p.stamp || self.windows.len() != p.wins || self.procs.len() != p.procs));
        if stale {
            self.appswitch_paint();
        }
        let due = self.appswitch.as_ref().is_some_and(|p| !p.open && now >= p.key_at + timer::us_to_ticks(appswitch::OPEN_US));
        if due && self.cmd_held {
            self.appswitch_open();
        }
    }

    /// The row's apps: a display name and an icon for each path, the icons the
    /// dock knows how to draw.
    fn build_apps(&self, row: &[String], icon: i32) -> Vec<appswitch::App> {
        row.iter().map(|path| {
            let name = self
                .procs
                .iter()
                .find(|p| &p.path == path && p.exited.is_none())
                .map(|p| p.display.clone())
                .unwrap_or_else(|| path.rsplit('/').next().unwrap_or_default().to_string());
            appswitch::App { name: name.clone(), icon: art::app_icon_for(icon, path, &name) }
        }).collect()
    }

    /// The panel's pixels: the sheet over its plate, or the old card, then the
    /// row of icons, the selected tile's icon lit in the accent.
    fn appswitch_paint(&mut self) {
        if !self.appswitch.as_ref().is_some_and(|p| p.open) {
            return;
        }
        let m = self.m;
        let glass = self.glass();
        let stamp = self.damage.stamp();
        let wins = self.windows.len();
        let procs = self.procs.len();
        let (pstamp, pwins, pprocs, sel, plate_fit, old_row) = {
            let p = self.appswitch.as_ref().unwrap();
            let fit = p.backdrop.as_ref().is_some_and(|b| b.w != p.rect.w || b.h != p.rect.h);
            (p.stamp, p.wins, p.procs, p.sel, fit, p.row.clone())
        };
        // The desktop moved under the panel: the plate is stale, and so is
        // the row it stands over - an app that exited or opened, a Q and an H
        // among them, changes it. The choice stays on the app it was on, and
        // gone is a neighbour.
        if pstamp != stamp || pwins != wins || pprocs != procs || (glass && plate_fit) {
            let row = self.app_row();
            let sel = old_row.get(sel).cloned()
                .and_then(|chosen| row.iter().position(|r| *r == chosen))
                .unwrap_or_else(|| sel.min(row.len().saturating_sub(1)));
            let screen = self.screen;
            let (rect2, icon) = appswitch::Panel::geometry(row.len(), screen, &m);
            let apps = self.build_apps(&row, icon);
            {
                let p = self.appswitch.as_mut().unwrap();
                p.stamp = stamp;
                p.wins = wins;
                p.procs = procs;
                p.row = row;
                p.apps = apps;
                p.sel = sel;
                // A row that has changed size gets its geometry again: the
                // rectangle, the tiles, and later a plate cut to the new size.
                p.layout(screen, &m);
            }
            let backdrop = if glass { Some(self.glass_plate(rect2, &self.ink(), true)) } else { None };
            {
                let p = self.appswitch.as_mut().unwrap();
                p.backdrop = backdrop;
                if p.row.len() != old_row.len() {
                    let name = p.apps.get(p.sel).map(|a| a.name.as_str()).unwrap_or("");
                    let n = p.row.len();
                    crate::println!("desktop: app switcher: row now {n} apps, on {name}");
                }
                if p.row != old_row {
                    // A change under the panel is activity: the hold is being
                    // watched, and the stuck watchdog's clock starts again
                    // instead of dismissing a hold whose only silence is an
                    // app dying somewhere else on the machine.
                    self.last_input = timer::now();
                }
            }
        }
        let m2 = self.m;
        self.appswitch.as_mut().unwrap().paint(&m2);
        let rect = self.appswitch.as_ref().unwrap().rect;
        let blur = m.p(16.0);
        let r = Rect::new(rect.x - 2 * blur, rect.y - 2 * blur, rect.w + 4 * blur, rect.h + 4 * blur + m.p(8.0));
        self.layer_damage(Layer::AppSwitch, r);
    }

    /// The selection is sent off: the app under it is activated, unless it is
    /// the one already in front.  The row is re-derived the moment the release
    /// lands: an app that died while the hold ran (a Q, a crash, a kill) has
    /// its window out of the relay's book, and the selection walks to the
    /// neighbour the way a tab past it would, instead of committing onto a
    /// row no one else can see.
    fn appswitch_commit(&mut self) {
        let Some(p) = self.appswitch.take() else { return };
        if p.open {
            let m = self.m;
            let blur = m.p(16.0);
            self.add_damage(Rect::new(p.rect.x - 2 * blur, p.rect.y - 2 * blur, p.rect.w + 4 * blur, p.rect.h + 4 * blur + m.p(8.0)));
        }
        let mut row = self.app_row();
        row.retain(|r| !p.quit.iter().any(|q| q == r));
        let n = row.len();
        let sel = if n == 0 {
            0
        } else {
            let picked = p.row.get(p.sel).map(String::as_str).unwrap_or("");
            row.iter().position(|r| r == picked).unwrap_or_else(|| p.sel.min(n - 1))
        };
        let path = row.get(sel).cloned().unwrap_or_default();
        let f = self.focused_owner();
        if path.is_empty() || f.as_deref() == Some(path.as_str()) {
            // The release landed on the app already in front: the hold was a
            // stay, and so it counts.
            if let Some(f) = f {
                crate::println!("desktop: app switcher: stayed with {f}");
            }
        } else {
            self.activate_app(&path);
            crate::println!("desktop: app switcher: switched to {path}");
        }
    }

    /// The release record: the hold is over, the selection commits. This is
    /// also what the stuck watchdog calls when the release never arrives.
    fn appswitch_release(&mut self) {
        self.appswitch_commit();
    }

    /// Esc abandons the hold: Cmd is still down, and the release that follows
    /// finds nothing to commit.
    fn appswitch_cancel(&mut self) {
        let Some(p) = self.appswitch.take() else { return };
        if p.open {
            let m = self.m;
            let blur = m.p(16.0);
            self.add_damage(Rect::new(p.rect.x - 2 * blur, p.rect.y - 2 * blur, p.rect.w + 4 * blur, p.rect.h + 4 * blur + m.p(8.0)));
        }
        crate::println!("desktop: app switcher dismissed");
    }

    /// Q with the switcher up: the app under the selection quits, and the hold
    /// carries on over whatever is left.  The row drops the app at once - the
    /// relay may keep its window a frame or two longer, and a window that is
    /// going is not a choice that stands - the selection walks to the
    /// neighbour, and an empty row ends the hold.
    fn appswitch_quit_selected(&mut self) {
        let path = self.appswitch.as_ref().and_then(|p| p.row.get(p.sel)).cloned();
        let Some(path) = path else { return };
        let Some(pid) = self.procs.iter().find(|p| p.path == path && p.exited.is_none()).map(|p| p.id) else {
            return;
        };
        crate::println!("desktop: app switcher: quit {path}");
        self.quit_proc(pid);
        // The window the relay sends for it cannot rebuild the row around it
        // again, so the row the panel stands over drops the path now, and the
        // selection moves on to the neighbour in the direction the hand was
        // walking.
        let empty = self.appswitch.as_mut().is_some_and(|p| {
            let n = p.row.len();
            if n == 0 {
                return true;
            }
            let i = p.row.iter().position(|r| r == &path).unwrap_or(p.sel.min(n.saturating_sub(1)));
            let next = if p.last_back { (i + n - 1) % n } else { (i + 1) % n };
            let target = p.row.get(next).cloned();
            p.row.remove(i);
            p.quit.push(path.clone());
            p.sel = target.as_ref().and_then(|t| p.row.iter().position(|r| r == t))
                .unwrap_or_else(|| p.sel.min(p.row.len().saturating_sub(1)));
            p.row.is_empty()
        });
        if empty {
            self.appswitch_cancel();
            return;
        }
        if self.appswitch.as_ref().is_some_and(|p| p.open) {
            let (row, sel) = {
                let p = self.appswitch.as_ref().unwrap();
                (p.row.clone(), p.sel)
            };
            // The row lost one: its tiles and its plate change with it, so the
            // panel takes its geometry again and so do its surface and shadow.
            let icon = appswitch::Panel::geometry(row.len(), self.screen, &self.m).1;
            let apps = self.build_apps(&row, icon);
            let m = self.m;
            {
                let p = self.appswitch.as_mut().unwrap();
                p.row = row;
                p.apps = apps;
                p.sel = sel;
                p.layout(self.screen, &m);
            }
            let name = self.appswitch.as_ref().unwrap().apps.get(sel).map(|a| a.name.as_str()).unwrap_or("");
            let n = self.appswitch.as_ref().unwrap().row.len();
            crate::println!("desktop: app switcher: row now {n} apps, on {name}");
            self.appswitch_paint();
        }
    }

    /// H with the switcher up: the app under the selection hides, and the hold
    /// carries on; a switch to it brings it back the way a switch always has.
    /// The app keeps its place in the row, but the selection moves on to the
    /// neighbour in the direction walked, so the release does not commit onto
    /// what is out of sight.
    fn appswitch_hide_selected(&mut self) {
        let path = self.appswitch.as_ref().and_then(|p| p.row.get(p.sel)).cloned();
        let Some(path) = path else { return };
        self.hide_where(|o| o == Some(path.as_str()));
        {
            let n = self.appswitch.as_ref().map_or(0, |p| p.row.len());
            if let Some(p) = self.appswitch.as_mut()
                && n > 1
            {
                let i = p.row.iter().position(|r| r == &path).unwrap_or(p.sel);
                p.sel = if p.last_back { (i + n - 1) % n } else { (i + 1) % n };
            }
        }
        crate::println!("desktop: app switcher: hidden {path}");
        if self.appswitch.as_ref().is_some_and(|p| p.open) {
            self.appswitch_paint();
        }
    }

    fn reveal(&mut self, ids: &[u32]) {
        let mut damage = Vec::new();
        for w in self.windows.iter_mut().filter(|w| w.concealed && ids.contains(&w.id)) {
            w.concealed = false;
            w.redraw = true;
            damage.push(w.frame);
        }
        for f in damage {
            self.window_damage(f);
        }
    }

    fn hide_where(&mut self, hide: impl Fn(Option<&str>) -> bool) {
        let ids: Vec<u32> = self.windows.iter().filter(|w| hide(self.owner(w).as_deref())).map(|w| w.id).collect();
        self.conceal(&ids);
    }

    fn conceal(&mut self, ids: &[u32]) {
        let mut damage = Vec::new();
        for w in self.windows.iter_mut().filter(|w| !w.hidden() && ids.contains(&w.id)) {
            w.concealed = true;
            damage.push(w.frame);
        }
        for f in damage {
            self.window_damage(f);
        }
        self.focus_changed();
    }

    fn tile_rect(&self, which: u8, f: Rect) -> Option<Rect> {
        let a = self.visible_area().grow(-self.m.p(4.0));
        let half = (a.w - self.m.p(4.0)) / 2;
        Some(match which {
            TILE_FILL => a,
            TILE_LEFT => Rect::new(a.x, a.y, half, a.h),
            TILE_RIGHT => Rect::new(a.right() - half, a.y, half, a.h),
            TILE_CENTRE => {
                let (w, h) = (f.w.min(a.w), f.h.min(a.h));
                Rect::new(a.x + (a.w - w) / 2, a.y + (a.h - h) / 2, w, h)
            }
            _ => return None,
        })
    }

    fn tile_window(&mut self, id: u32, which: u8) {
        let Some(i) = self.index(id) else { return };
        let old = self.windows[i].frame;
        let to = match which {
            TILE_BACK => match self.windows[i].restore.take() {
                Some(r) => r,
                None => return,
            },
            _ => match self.tile_rect(which, old) {
                Some(r) => r,
                None => return,
            },
        };
        if to == old {
            return;
        }
        let w = &mut self.windows[i];
        if which != TILE_BACK && which != TILE_CENTRE && w.restore.is_none() {
            w.restore = Some(old);
        }
        w.tiled = which != TILE_BACK && which != TILE_CENTRE;
        let snap = if self.windows[i].hidden() { None } else { self.snapshot(id) };
        self.set_frame(id, to);
        self.window_damage(old);
        crate::println!("desktop: window {id} tiled to {} {} {}x{}", to.x, to.y, to.w, to.h);
        self.start_anim(id, anim::Kind::Zoom, to, snap);
    }

    fn tile_zone(&self, x: i32, y: i32) -> Option<u8> {
        let e = self.m.p(4.0);
        if y < e {
            Some(TILE_FILL)
        } else if x < e {
            Some(TILE_LEFT)
        } else if x >= self.screen.w - e {
            Some(TILE_RIGHT)
        } else {
            None
        }
    }

    fn set_tile_preview(&mut self, r: Option<Rect>) {
        if r == self.tile {
            return;
        }
        let grow = self.m.p(2.0);
        if let Some(old) = self.tile.take() {
            self.add_damage(old.grow(grow));
        }
        if let Some(new) = r {
            self.add_damage(new.grow(grow));
        }
        self.tile = r;
    }

    fn lock(&mut self) {
        let Some(user) = self.user else { return };
        // Locking takes the desktop away: close Force Quit and abandon any
        // in-progress rename (its name stays on disk unchanged).
        self.close_force_quit();
        self.appswitch_cancel();
        self.desk_rename_finish(false);
        self.close_menu();
        self.close_spotlight();
        self.close_launchpad();
        self.alert = None;
        self.drag = None;
        self.tooltip = None;
        self.tile = None;
        let avatar = self.m.p(76.0);
        self.mode = Mode::Login(Box::new(Login {
            wall: self.walls.soft.surface(art::DIMMED),
            accounts_gen: accounts::generation(),
            avatars: vec![art::avatar(avatar, user.name)],
            accounts: vec![user],
            selected: 0,
            field: String::new(),
            message: None,
            failures: 0,
            wait_until: 0,
            queued: false,
            shake_start: 0,
            shaking: false,
            pressed: None,
            typed: timer::now(),
            caret_on: true,
        }));
        self.locked = true;
        crate::println!("desktop: screen locked for {}", user.name);
        self.full_damage();
    }

    fn command(&mut self, cmd: Cmd) {
        let focused = self.focused();
        match cmd {
            Cmd::About => self.open_installed("About This Bramble"),
            Cmd::Pane(i) => self.open_settings(i),
            Cmd::Mute => {
                crate::sound::set_muted(!crate::sound::settings().muted);
                self.menubar_dirty = true;
            }
            Cmd::Output(key) => {
                crate::sound::set_output(&key);
                self.menubar_dirty = true;
            }
            Cmd::Layout(i) => prefs::update(|p| p.layout = Layout::from_index(i)),
            Cmd::Dark => {
                let dark = theme::get().dark;
                prefs::update(|p| p.appearance = if dark { 0 } else { 1 });
            }
            Cmd::WifiOff => {
                let _ = crate::wifi::disconnect();
                self.wifi_check = 0;
            }
            Cmd::Bluetooth(on) => {
                if crate::bluetooth::set_power(on).is_ok() {
                    self.bt_level = Some(on);
                    self.menubar_dirty = true;
                }
            }
            Cmd::BtDevice(addr, connected) => {
                let r = match self.user {
                    Some(_) if connected => crate::bluetooth::disconnect(&addr),
                    Some(u) => crate::bluetooth::connect(&addr, u.uid),
                    None => Ok(()),
                };
                if let Err(e) = r {
                    crate::println!("desktop: bluetooth {addr}: {e}");
                }
            }
            Cmd::Settings => self.open_installed("System Settings"),
            Cmd::Monitor => self.open_installed("Activity Monitor"),
            Cmd::Disks => self.open_installed("Disk Utility"),
            Cmd::SystemInfo => self.open_installed("System Information"),
            Cmd::NewTerminal => self.open_terminal(None),
            Cmd::NewTab => self.new_tab(),
            Cmd::NextTab => self.step_tab(true),
            Cmd::PrevTab => self.step_tab(false),
            Cmd::MoveTabToWindow => self.move_tab_out(),
            Cmd::MergeWindows => self.merge_windows(),
            Cmd::Restart => self.ask(Cmd::ConfirmRestart, "Are you sure you want to restart now?", "Open windows will close.", "Restart"),
            Cmd::ShutDown => self.ask(Cmd::ConfirmShutDown, "Are you sure you want to shut down now?", "Open windows will close.", "Shut Down"),
            Cmd::LogOut => {
                let name = self.user.map_or("", |u| u.name);
                let title = format!("Are you sure you want to log out {name}?");
                self.ask(Cmd::ConfirmLogOut, &title, "Open windows will close.", "Log Out")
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
            Cmd::Tile(which) => {
                if let Some(id) = focused {
                    self.tile_window(id, which);
                }
            }
            Cmd::Hide => {
                let front = self.focused_owner();
                self.hide_where(|o| o.is_some() && o.map(String::from) == front);
            }
            Cmd::HideOthers => {
                let front = self.focused_owner();
                self.hide_where(|o| o.map(String::from) != front);
            }
            Cmd::ShowAll => {
                let ids: Vec<u32> = self.windows.iter().filter(|w| w.concealed).map(|w| w.id).collect();
                self.reveal(&ids);
                self.focus_changed();
            }
            Cmd::Lock => self.lock(),
            Cmd::ShotSave(d) => {
                self.shot_dir = d;
                crate::println!("desktop: screenshots go to {}", ["Desktop", "Documents", "the clipboard"][d.min(2) as usize]);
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
            Cmd::AppMenu(pid, id) => {
                let window = self.focused().filter(|&w| self.windows.iter().any(|x| x.id == w && matches!(&x.app, App::Client(c) if c.proc == pid)));
                if let Some(window) = window {
                    let name = self.procs.iter().find(|p| p.id == pid).map(|p| p.name.clone()).unwrap_or_default();
                    crate::println!("desktop: menu item {id} sent to {name}");
                    self.send(pid, crate::shell::proc::Event { kind: crate::shell::proc::EV_MENU, window, a: id, ..Default::default() });
                }
            }
            Cmd::Focus(id) => {
                if let Some(i) = self.index(id) {
                    if self.windows[i].tab_hidden {
                        self.select_tab(id);
                    } else {
                        self.restore(id);
                        self.raise(id);
                    }
                }
            }
            Cmd::DockOpen(name) => {
                if let Some(i) = self.slot_at(&name) {
                    self.open_slot(i);
                }
            }
            Cmd::DockKeepInDock(name) => {
                let kept = self.slot_at(&name).is_some_and(|i| self.dock_kept(&self.slots[i]));
                self.dock_command_keep(&name, !kept);
            }
            Cmd::DockRemoveFromDock(name) => self.dock_command_keep(&name, false),
            Cmd::DockReveal(path) => self.open_files(&path),
            Cmd::DockHide(name) => {
                if let Some(slot) = self.slots.iter().find(|s| slot_named(s, &name)).cloned() {
                    let ids = self.slot_windows(&slot);
                    self.conceal(&ids);
                }
            }
            Cmd::DockShowAll(name) => {
                if let Some(slot) = self.slots.iter().find(|s| slot_named(s, &name)).cloned() {
                    let ids = self.slot_windows(&slot);
                    self.reveal(&ids);
                    for id in ids {
                        if let Some(i) = self.index(id) {
                            if self.windows[i].tab_hidden {
                                self.select_tab(id);
                            } else {
                                self.restore(id);
                            }
                        }
                    }
                    self.full_damage();
                }
            }
            Cmd::DockQuit(name) => match self.slots.iter().find(|s| slot_named(s, &name)).cloned() {
                Some(Slot::App { path, .. }) => {
                    if let Some(pid) = self.procs.iter().find(|p| p.path == path && p.exited.is_none()).map(|p| p.id) {
                        self.quit_proc(pid);
                    }
                }
                Some(Slot::Kind(k)) => {
                    let ids: Vec<u32> = self.windows.iter().filter(|w| w.app.kind() == k).map(|w| w.id).collect();
                    for id in ids {
                        self.close_window(id);
                    }
                }
                _ => {}
            },
            Cmd::DockForceQuit(name) => match self.slots.iter().find(|s| slot_named(s, &name)).cloned() {
                Some(Slot::App { path, .. }) => {
                    if let Some(p) = self.procs.iter_mut().find(|p| p.path == path && p.exited.is_none()) {
                        crate::println!("desktop: force quitting {}", p.name);
                        p.kill(137);
                    }
                }
                Some(Slot::Kind(k)) => {
                    let ids: Vec<u32> = self.windows.iter().filter(|w| w.app.kind() == k).map(|w| w.id).collect();
                    for id in ids {
                        self.remove_window(id);
                    }
                }
                _ => {}
            },
            Cmd::ForceQuit => self.open_force_quit(),
            Cmd::Copy | Cmd::Paste | Cmd::SelectAll | Cmd::ClearScrollback | Cmd::Bigger | Cmd::Smaller | Cmd::ActualSize => {}
            Cmd::File(f) => self.file_command(f),
            Cmd::Help => self.open_terminal(Some("help")),
            Cmd::Nothing | Cmd::Volume => {}
        }
        self.menubar_dirty = true;
    }

    fn file_command(&mut self, f: FileCmd) {
        match f {
            FileCmd::NewWindow => {
                let home = self.user.map_or("/", |u| u.home).to_string();
                self.open_files(&home);
            }
            FileCmd::Go(to) => {
                let Some(user) = self.user else { return };
                let path = match to {
                    "~" => user.home.to_string(),
                    "/" => String::from("/"),
                    name => files::join(user.home, name),
                };
                self.open_files(&path);
            }
            FileCmd::OpenDrive(id) => {
                if let Some(path) = self.drives.iter().find(|d| d.id == id).map(|d| d.path.clone()) {
                    self.open_files(&path);
                }
            }
            FileCmd::DeskOpen => {
                if let Some(p) = self.desk_sel.clone() {
                    self.open_desk(&p);
                }
            }
            FileCmd::DeskBin => {
                if let Some(p) = self.desk_sel.take() {
                    self.bin_paths(&[p]);
                }
            }
            FileCmd::DeskNewFolder => {
                if let Some(d) = &mut self.desk {
                    d.new_folder();
                    self.desk_sel = d.selection().first().cloned();
                }
                self.drives_gen = u64::MAX;
            }
            FileCmd::EjectVolume(id) => {
                if let Err(e) = vfs::eject(id) {
                    self.inform("The disk couldn't be ejected.", &format!("It failed because {e}. Close files on it and try again."));
                }
                self.desk_sel = None;
            }
            FileCmd::ShowWallpapers => self.open_settings(settings::PANE_WALLPAPER),
            FileCmd::OpenBin => {
                let Some(user) = self.user else { return };
                self.open_files(&files::bin_of(user.home));
            }
            FileCmd::EmptyBin => {
                let Some(user) = self.user else { return };
                let n = Files::bin_count(user.home);
                if n == 0 {
                    return;
                }
                let title = if n == 1 { "Are you sure you want to permanently erase the item in the Bin?".to_string() } else { format!("Are you sure you want to permanently erase the {n} items in the Bin?") };
                self.ask(Cmd::File(FileCmd::ConfirmEmptyBin), &title, "This can't be undone.", "Empty Bin");
            }
            FileCmd::ConfirmEmptyBin => {
                if let Some(d) = &mut self.desk {
                    d.empty_bin();
                }
                self.bin_check = 0;
            }
            FileCmd::ConfirmDelete => {
                if let Some((DESK, paths)) = self.pending_delete.take()
                    && let Some(d) = &mut self.desk
                {
                    d.delete(&paths);
                    self.drives_gen = u64::MAX;
                }
            }
        }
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

    /// The running apps the Force Quit panel lists: any live proc that is a
    /// real app (a .app, or one that is showing a window), named and sorted.
    fn force_quit_apps(&self) -> Vec<(String, u32)> {
        let mut rows: Vec<(String, u32)> = self
            .procs
            .iter()
            .filter(|p| is_force_quit_app(p))
            .map(|p| (p.display.clone(), p.id))
            .collect();
        rows.sort_by(|a, b| a.0.cmp(&b.0));
        rows
    }

    /// Build (or rebuild) the Force Quit panel geometry for a given row count:
    /// the height, the centered rect, and the button/cancel/close rectangles
    /// are all derived from the number of rows, so when apps start or exit
    /// while the panel is open the whole panel is resized to fit and the rows
    /// never overlap the buttons.
    fn force_quit_panel(&self, rows: &[(String, u32)], sel: usize) -> ForceQuit {
        let m = self.m;
        let w = m.p(320.0);
        let pad = m.p(16.0);
        let title_h = m.p(30.0);
        let row_h = m.p(24.0);
        let button_h = m.p(28.0);
        let close_sz = m.p(16.0);
        let list_h = (rows.len() as i32) * row_h;
        let h = pad + title_h + m.p(8.0) + list_h + m.p(14.0) + button_h + pad;
        let rect = Rect::new((self.screen.w - w) / 2, (self.screen.h - h) / 2 - self.screen.h / 12, w, h);
        let bw = m.p(110.0);
        let button = Rect::new(w - pad - bw, h - pad - button_h, bw, button_h);
        let cancel = Rect::new(pad, h - pad - button_h, bw, button_h);
        let close = Rect::new(w - pad - close_sz, pad, close_sz, close_sz);
        let blur = m.p(16.0);
        ForceQuit {
            rect,
            surface: Surface::new(w, h, 0),
            shadow: Mask::shadow(w, h, m.f(12.0), blur, 90),
            names: rows.iter().map(|(n, _)| n.clone()).collect(),
            pids: rows.iter().map(|(_, pid)| *pid).collect(),
            sel,
            button,
            cancel,
            close,
            hover: None,
            confirming: false,
        }
    }

    fn open_force_quit(&mut self) {
        // Opening Force Quit takes over the input, so commit any in-progress
        // desktop-icon rename first (keeping the name), as macOS does.
        self.commit_desk_rename();
        if self.alert.is_some() {
            return;
        }
        let rows = self.force_quit_apps();
        if rows.is_empty() {
            self.beep();
            return;
        }
        let focus_pid = self
            .focused()
            .and_then(|id| self.windows.iter().find(|w| w.id == id))
            .and_then(|w| match &w.app {
                App::Client(c) => Some(c.proc),
                _ => None,
            });
        let sel = rows.iter().position(|(_, pid)| Some(*pid) == focus_pid).unwrap_or(0);
        crate::println!("desktop: force quit opened");
        self.close_menu();
        self.force_quit = Some(self.force_quit_panel(&rows, sel));
        self.force_quit_paint();
    }

    fn close_force_quit(&mut self) {
        if let Some(fq) = self.force_quit.take() {
            crate::println!("desktop: force quit dismissed");
            let blur = self.m.p(16.0);
            self.add_damage(Rect::new(fq.rect.x - 2 * blur, fq.rect.y - 2 * blur, fq.rect.w + 4 * blur, fq.rect.h + 4 * blur + self.m.p(8.0)));
        }
    }

    fn force_quit_refresh(&mut self) {
        let rows = self.force_quit_apps();
        let (old_count, prev) = match self.force_quit.as_ref() {
            Some(fq) => (fq.pids.len(), fq.pids.get(fq.sel).copied()),
            None => return,
        };
        if rows.is_empty() {
            self.close_force_quit();
            return;
        }
        let new_sel = prev
            .and_then(|p| rows.iter().position(|(_, pid)| *pid == p))
            .unwrap_or(0)
            .min(rows.len() - 1);
        if rows.len() != old_count {
            // The row count changed, so the panel's height and its
            // button/cancel/close rectangles are stale: rebuild the whole panel
            // at the new size so the rows never overlap the buttons.
            let panel = self.force_quit_panel(&rows, new_sel);
            if let Some(old) = self.force_quit.replace(panel) {
                let blur = self.m.p(16.0);
                self.add_damage(Rect::new(old.rect.x - 2 * blur, old.rect.y - 2 * blur, old.rect.w + 4 * blur, old.rect.h + 4 * blur + self.m.p(8.0)));
            }
        } else {
            let fq = self.force_quit.as_mut().expect("force quit still open");
            fq.names = rows.iter().map(|(n, _)| n.clone()).collect();
            fq.pids = rows.iter().map(|(_, pid)| *pid).collect();
            fq.sel = new_sel;
        }
    }

    /// Kill the selected app, for real: SIGKILL, so it ends even when the app
    /// is hung and never answers. Only ever called once the user confirmed.
    fn force_quit_selected(&mut self) {
        let Some(fq) = self.force_quit.as_ref() else { return };
        let i = fq.sel.min(fq.pids.len().saturating_sub(1));
        let pid = fq.pids[i];
        if let Some(p) = self.procs.iter_mut().find(|p| p.id == pid) {
            crate::println!("desktop: force quit killed an app");
            p.kill(137);
        }
    }

    fn force_quit_key(&mut self, k: Key) {
        if self.force_quit.is_none() {
            return;
        }
        let confirming = self.force_quit.as_ref().unwrap().confirming;
        if !confirming {
            self.force_quit_refresh();
            if self.force_quit.is_none() {
                return;
            }
        }
        if confirming && !matches!(k, Key::Esc | Key::Enter) {
            return;
        }
        let n = self.force_quit.as_ref().unwrap().pids.len().saturating_sub(1);
        match k {
            Key::Esc => {
                if confirming {
                    self.force_quit.as_mut().unwrap().confirming = false;
                    crate::println!("desktop: force quit confirm cancelled");
                } else {
                    self.close_force_quit();
                    return;
                }
            }
            Key::Enter => {
                if confirming {
                    self.force_quit_selected();
                    self.close_force_quit();
                    return;
                }
                self.force_quit.as_mut().unwrap().confirming = true;
                crate::println!("desktop: force quit confirming");
            }
            // Up on the first row stays put (no wrap to the last), matching Down
            // on the last row staying put: both directions stay at the ends.
            Key::Up => {
                if let Some(fq) = self.force_quit.as_mut() && fq.sel > 0 { fq.sel -= 1; }
            }
            Key::Down | Key::PageDown => {
                if let Some(fq) = self.force_quit.as_mut() { fq.sel = (fq.sel + 1).min(n); }
            }
            Key::Home => {
                if let Some(fq) = self.force_quit.as_mut() { fq.sel = 0; }
            }
            Key::End => {
                if let Some(fq) = self.force_quit.as_mut() { fq.sel = n; }
            }
            Key::Char(c) if c.is_ascii_alphabetic() => {
                let want = c.to_ascii_uppercase();
                if let Some(fq) = self.force_quit.as_mut() {
                    fq.sel = fq.names.iter().position(|nm| nm.chars().next().map(|x| x.to_ascii_uppercase()) == Some(want)).unwrap_or(fq.sel);
                }
            }
            _ => return,
        }
        self.force_quit_paint();
    }

    fn force_quit_down(&mut self, x: i32, y: i32) {
        // A click is a mouse press: it ends any in-progress desktop-icon rename
        // first (keeping the name), then is handled by the panel.
        self.commit_desk_rename();
        // Compute every hit decision from a shared borrow first, then act on a
        // fresh mutable borrow, so the panel can be repainted in place.
        let (confirming, hit_close, hit_cancel, hit_button, row_i, outside) = {
            let Some(fq) = self.force_quit.as_ref() else { return };
            let close_r = fq.close.offset(fq.rect.x, fq.rect.y);
            let cancel_r = fq.cancel.offset(fq.rect.x, fq.rect.y);
            let button_r = fq.button.offset(fq.rect.x, fq.rect.y);
            let row_h = self.m.p(24.0);
            let list_top = self.m.p(16.0) + self.m.p(30.0) + self.m.p(8.0);
            let list_r = Rect::new(fq.rect.x, fq.rect.y + list_top, fq.rect.w, fq.pids.len() as i32 * row_h);
            let row_i = if list_r.contains(x, y) {
                let idx = (((y - (fq.rect.y + list_top)) as f32) / (row_h as f32)) as usize;
                Some(idx.min(fq.pids.len().saturating_sub(1)))
            } else { None };
            let grown = fq.rect.grow(self.m.p(16.0));
            (fq.confirming, close_r.contains(x, y), cancel_r.contains(x, y), button_r.contains(x, y), row_i, !grown.contains(x, y))
        };
        if hit_close {
            self.close_force_quit();
            return;
        }
        if confirming {
            if hit_button {
                self.force_quit_selected();
                self.close_force_quit();
                return;
            }
            if outside {
                self.close_force_quit();
                return;
            }
            // Cancel button or any other spot on the sheet: cancel, keep the list.
            self.force_quit.as_mut().unwrap().confirming = false;
            crate::println!("desktop: force quit confirm cancelled");
            self.force_quit_paint();
            return;
        }
        if hit_button {
            self.force_quit.as_mut().unwrap().confirming = true;
            crate::println!("desktop: force quit confirming");
            self.force_quit_paint();
            return;
        }
        if let Some(i) = row_i {
            self.force_quit.as_mut().unwrap().sel = i;
            self.force_quit_paint();
            return;
        }
        if outside {
            self.close_force_quit();
        }
        let _ = hit_cancel;
    }

    fn force_quit_paint(&mut self) {
        let Some(fq) = self.force_quit.as_mut() else { return };
        let m = self.m;
        let t = theme::get();
        let s = &mut fq.surface;
        let b = s.bounds();
        s.px.fill(0);
        s.rounded(b, m.f(12.0), solid(t.alert));
        s.rounded_border(b, m.f(12.0), 1.0, t.menu_border);
        let clip = s.bounds();
        let pad = m.p(16.0);
        let (asc, _desc) = font::metrics(Face::Regular, m.font);
        // close button (top-right): a rounded square with a mark.
        if fq.hover == Some(0) {
            s.rounded(fq.close, m.f(5.0), rgba(0, 0, 0, 24));
        }
        font::draw(s, (fq.close.x + fq.close.w / 2) as f32 - (font::measure(Face::Regular, m.small, "×") as f32) / 2.0, fq.close.y + (fq.close.h + asc) / 2, Face::Regular, m.small, "×", t.dim, clip);
        // title
        font::draw(s, pad as f32, pad + ((m.p(30.0) as f32 + asc as f32) / 2.0) as i32, Face::Bold, m.font, "Force Quit", t.text, clip);
        if fq.confirming {
            // Confirm sheet: name the app, then Cancel / Force Quit.
            let name = fq.names.get(fq.sel).cloned().unwrap_or_default();
            let label = format!("Force {name} to quit? You will lose unsaved changes.");
            font::draw(s, pad as f32, (pad + m.p(38.0)) as i32, Face::Regular, m.small, &label, t.dim, clip);
            s.rounded(fq.cancel, m.f(6.0), rgba(0, 0, 0, 40));
            if fq.hover == Some(2) {
                s.rounded(fq.cancel, m.f(6.0), rgba(0, 0, 0, 20));
            }
            draw_centered(s, fq.cancel.x + fq.cancel.w / 2, fq.cancel.y + (fq.cancel.h + asc) / 2, Face::Regular, m.font, "Cancel", t.text, clip);
            s.rounded(fq.button, m.f(6.0), 0xFFD24B4B);
            if fq.hover == Some(1) {
                s.rounded(fq.button, m.f(6.0), rgba(0, 0, 0, 20));
            }
            draw_centered(s, fq.button.x + fq.button.w / 2, fq.button.y + (fq.button.h + asc) / 2, Face::Regular, m.font, "Force Quit", 0xFFFFFFFF, clip);
        } else {
            // list
            let row_h = m.p(24.0);
            let list_top = pad + m.p(30.0) + m.p(8.0);
            for (i, name) in fq.names.iter().enumerate() {
                let y = list_top + i as i32 * row_h;
                if i == fq.sel {
                    s.rounded(Rect::new(0, y, b.w, row_h), m.f(5.0), prefs::accent());
                }
                font::draw(s, (pad + m.p(8.0)) as f32, y + ((row_h as f32 + asc as f32) / 2.0) as i32, Face::Regular, m.font, name, if i == fq.sel { WHITE } else { t.text }, clip);
            }
            s.rounded(fq.button, m.f(6.0), prefs::accent());
            if fq.hover == Some(1) {
                s.rounded(fq.button, m.f(6.0), rgba(0, 0, 0, 20));
            }
            draw_centered(s, fq.button.x + fq.button.w / 2, fq.button.y + (fq.button.h + asc) / 2, Face::Regular, m.font, "Force Quit", WHITE, clip);
        }
        let blur = m.p(16.0);
        let r = Rect::new(fq.rect.x - 2 * blur, fq.rect.y - 2 * blur, fq.rect.w + 4 * blur, fq.rect.h + 4 * blur + m.p(8.0));
        self.add_damage(r);
    }

    fn log_out(&mut self) {
        // Logging out takes the desktop away: close Force Quit and abandon any
        // in-progress rename (its name stays on disk unchanged).
        self.close_force_quit();
        self.appswitch_cancel();
        self.desk_rename_finish(false);
        let ids: Vec<u32> = self.windows.iter().map(|w| w.id).collect();
        for id in ids {
            self.remove_window(id);
        }
        self.dock_sync = true;
        self.desk = None;
        self.desk_sel = None;
        self.ghost = None;
        self.pad_out = None;
        self.pad_kept = None;
        self.drives_gen = u64::MAX;
        if let Some(user) = self.user.take() {
            crate::println!("desktop: {} logged out", user.name);
            for line in sys::report().lines() {
                crate::println!("stats: {line}");
            }
            accounts::logout();
        }
        let mut accounts = Vec::new();
        accounts::each(|a| accounts.push(*a));
        let avatar = self.m.p(76.0);
        self.mode = Mode::Login(Box::new(Login {
            wall: self.walls.soft.surface(art::DIMMED),
            accounts_gen: accounts::generation(),
            avatars: accounts.iter().map(|a| art::avatar(avatar, a.name)).collect(),
            accounts,
            selected: 0,
            field: String::new(),
            message: None,
            failures: 0,
            wait_until: 0,
            queued: false,
            shake_start: 0,
            shaking: false,
            pressed: None,
            typed: timer::now(),
            caret_on: true,
        }));
        self.menu = None;
        self.alert = None;
        self.tooltip = None;
        self.drag = None;
        self.full_damage();
    }

    fn visible_area(&self) -> Rect {
        if self.kiosk.is_some() {
            return self.screen;
        }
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

    fn add_window_with(&mut self, id: u32, app: App, frame: Rect) -> u32 {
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
            concealed: false,
            tiled: false,
        });
        self.focus_changed();
        self.pointer_again();
        id
    }

    fn open_files(&mut self, what: &str) {
        self.close_launchpad();
        self.open_with_app(art::FILES_APP, what);
    }

    fn open_settings(&mut self, pane: usize) {
        let Some(user) = self.user else { return };
        self.close_launchpad();
        let Some(app) = assoc::apps(Some(user.home)).into_iter().find(|a| a.title == "System Settings" && a.window) else {
            crate::println!("desktop: System Settings is not installed");
            return;
        };
        let pane = pane.min(settings::PANES.len() - 1);
        self.open_with_app(&app.path, settings::PANE_KEYS[pane]);
        crate::println!("desktop: settings pane {}", settings::PANES[pane]);
    }

    fn open_terminal(&mut self, run: Option<&str>) {
        let Some(user) = self.user else { return };
        let Some(app) = assoc::apps(Some(user.home)).into_iter().find(|a| a.title == "Terminal") else {
            crate::println!("desktop: Terminal is not installed");
            return;
        };
        match run {
            Some(r) => self.open_with_app(&app.path, r),
            None => self.open_path(&app.path),
        }
    }

    fn open_installed(&mut self, title: &str) {
        let Some(user) = self.user else { return };
        self.close_launchpad();
        match assoc::apps(Some(user.home)).into_iter().find(|a| a.title == title && a.window) {
            Some(a) => self.open_path(&a.path),
            None => crate::println!("desktop: {title} is not installed"),
        }
    }

    fn open_app(&mut self, kind: Kind) {
        if kind == Kind::Launchpad {
            self.toggle_launchpad();
            return;
        }
        self.close_launchpad();
    }

    fn raise(&mut self, id: u32) {
        self.bring_up(id);
        if let Some(dialog) = self.dialog_over(id) {
            self.bring_up(dialog);
        }
    }

    fn bring_up(&mut self, id: u32) {
        let Some(i) = self.index(id) else { return };
        if self.windows[i].concealed {
            let owner = self.owner(&self.windows[i]);
            let ids: Vec<u32> = self.windows.iter().filter(|w| w.concealed && self.owner(w) == owner).map(|w| w.id).collect();
            self.reveal(&ids);
        }
        if i + 1 == self.windows.len() && !self.windows[i].hidden() {
            return;
        }
        let w = self.windows.remove(i);
        let f = w.frame;
        self.windows.push(w);
        self.menubar_dirty = true;
        self.window_damage(f);
    }

    fn focus_changed(&mut self) {
        // A window taking the focus ends any in-progress desktop-icon rename
        // first, keeping the name as macOS does.
        self.commit_desk_rename();
        self.menubar_dirty = true;
        self.dock_dirty = true;
        if let Some(i) = self.focused().and_then(|id| self.index(id)) {
            let f = self.windows[i].frame;
            self.window_damage(f);
        }
    }

    fn redraw_focus(&mut self) {
        let focused = self.focused();
        if focused == self.focus_drawn {
            return;
        }
        let was = core::mem::replace(&mut self.focus_drawn, focused);
        for id in [was, focused].into_iter().flatten() {
            let Some(i) = self.index(id) else { continue };
            self.windows[i].redraw = true;
            if !self.windows[i].hidden() {
                let f = self.windows[i].frame;
                self.window_damage(f);
            }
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
        self.remove_window(id);
    }

    fn remove_window(&mut self, id: u32) {
        if self.anim.as_ref().is_some_and(|a| a.id == id) {
            self.finish_anim();
        }
        self.leave_group(id);
        let Some(i) = self.index(id) else { return };
        let w = self.windows.remove(i);
        match &w.app {
            App::Client(c) if !w.tab_hidden && !w.minimized && !c.app.is_empty() => {
                self.last_frames.retain(|(a, _)| *a != c.app);
                self.last_frames.push((c.app.clone(), w.frame));
            }
            _ => {}
        }
        if let Some(Drag::Move { id: d, .. } | Drag::Resize { id: d, .. } | Drag::Light { id: d, .. } | Drag::Content(d)) = self.drag
            && d == id
        {
            self.drag = None;
            self.set_tile_preview(None);
        }
        self.window_damage(w.frame);
        self.focus_changed();
        self.pointer_again();
    }

    /// The pointer an app chose goes with its window, not with the next move of the mouse.
    fn pointer_again(&mut self) {
        if self.cursor != CursorKind::Arrow && self.drag.is_none() {
            self.on_move();
            self.update_cursor();
        }
    }

    fn veiled(&self, id: u32) -> bool {
        self.anim.as_ref().is_some_and(|a| a.id == id && a.hides())
    }

    fn snapshot(&mut self, id: u32) -> Option<(Surface, Rect)> {
        let w = self.windows.iter().find(|w| w.id == id)?;
        let f = w.frame;
        if f.w <= 0 || f.h <= 0 || w.surface.w != f.w || w.surface.h != f.h {
            return None;
        }
        let mut s = reuse(&mut self.snap_spare, f.w, f.h, 0);
        let all = Rect::new(0, 0, f.w, f.h);
        self.corners.blit(&mut s, &w.surface, all, all, w.opaque());
        Some((s, f))
    }

    fn dock_spot(&self, id: u32) -> Rect {
        let w = self.windows.iter().find(|w| w.id == id);
        let slot = w.and_then(|w| match &w.app {
            App::Client(c) => {
                let path = self.procs.iter().find(|p| p.id == c.owner()).map(|p| p.path.clone())?;
                self.slots.iter().position(|s| matches!(s, Slot::App { path: p, .. } if *p == path))
            }
            a => {
                let k = a.kind();
                self.slots.iter().position(|s| matches!(s, Slot::Kind(x) if *x == k))
            }
        });
        let bin = self.bin_slot();
        match slot.or(Some(bin)).and_then(|i| self.dock_slots.get(i).copied()) {
            Some(r) if !r.is_empty() => r,
            _ => {
                let s = self.m.p(48.0);
                Rect::new(self.screen.w / 2 - s / 2, self.screen.h - s, s, s)
            }
        }
    }

    fn start_anim(&mut self, id: u32, kind: anim::Kind, to: Rect, snap: Option<(Surface, Rect)>) {
        self.finish_anim();
        let Some((snap, from)) = snap else { return };
        let us = match kind {
            anim::Kind::Minimize => anim::MINIMIZE_US,
            anim::Kind::Restore => anim::RESTORE_US,
            anim::Kind::Zoom => anim::ZOOM_US,
        };
        let a = anim::Anim::new(id, kind, snap, from, to, timer::now(), us);
        crate::println!("desktop: {kind:?} animation for window {id}");
        self.layer_damage(Layer::Anim, a.bbox);
        self.anim = Some(a);
    }

    fn tick_anim(&mut self, now: u64) {
        let Some(a) = &mut self.anim else { return };
        let done = a.advance(now);
        let bbox = a.bbox;
        self.layer_damage(Layer::Anim, bbox);
        if done {
            self.finish_anim();
        }
    }

    fn finish_anim(&mut self) {
        let Some(a) = self.anim.take() else { return };
        self.add_damage(a.bbox);
        if let Some(i) = self.index(a.id) {
            self.windows[i].redraw = true;
            let f = self.windows[i].frame;
            self.window_damage(f);
        }
        self.snap_spare = a.into_snap();
    }

    fn restore(&mut self, id: u32) {
        let Some(i) = self.index(id) else { return };
        if !self.windows[i].minimized || self.windows[i].tab_hidden {
            return;
        }
        let snap = self.snapshot(id);
        self.windows[i].minimized = false;
        self.windows[i].redraw = true;
        let to = self.dock_spot(id);
        self.start_anim(id, anim::Kind::Restore, to, snap);
    }

    fn minimize(&mut self, id: u32) {
        let Some(i) = self.index(id) else { return };
        if !self.windows[i].hidden() {
            let snap = self.snapshot(id);
            let to = self.dock_spot(id);
            self.start_anim(id, anim::Kind::Minimize, to, snap);
        }
        let Some(i) = self.index(id) else { return };
        self.windows[i].minimized = true;
        let f = self.windows[i].frame;
        let w = self.windows.remove(i);
        self.windows.insert(0, w);
        self.window_damage(f);
        self.focus_changed();
        self.pointer_again();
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
        let snap = if self.windows[i].hidden() { None } else { self.snapshot(id) };
        self.set_frame(id, new);
        self.window_damage(old);
        self.start_anim(id, anim::Kind::Zoom, new, snap);
    }

    fn set_frame(&mut self, id: u32, frame: Rect) {
        let m = self.m;
        let Some(i) = self.index(id) else { return };
        let w = &mut self.windows[i];
        let resized = w.frame.w != frame.w || w.frame.h != frame.h;
        w.frame = frame;
        if resized {
            w.surface = Surface::new(frame.w, frame.h, WHITE);
            w.redraw = true;
        }
        let client = match &w.app {
            App::Client(c) if resized => Some((c.proc, c.top(&m))),
            _ => None,
        };
        self.window_damage(frame);
        if let Some((pid, top)) = client {
            let e = Event { kind: procs::EV_RESIZE, window: id, a: frame.w as u32, b: (frame.h - top).max(1) as u32, c: (m.s * 100.0) as u32, ..Event::default() };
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
        let _ = w;
        None
    }

    fn relayout(&mut self, id: u32) {
        let tab_h = self.tab_h(id);
        let Some(i) = self.index(id) else { return };
        let w = &mut self.windows[i];
        let frame = w.frame;
        let _ = tab_h;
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

    fn new_tab(&mut self) {}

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
        if kind != Kind::Client {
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
                    l.typed = now;
                    l.caret_on = l.caret_wanted(now);
                    self.full_damage();
                }
                return;
            }
            (2, _) => return,
            _ => self.esc = 0,
        }
        if l.accounts.is_empty() || (l.wait_until > now && (l.queued || l.failures >= LOCKOUT_AFTER)) {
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
        l.typed = now;
        l.caret_on = l.caret_wanted(now);
        let r = self.login_field_band();
        self.add_damage(r);
    }

    fn submit_login(&mut self, now: u64) {
        let Mode::Login(l) = &mut self.mode else { return };
        let Some(account) = l.accounts.get(l.selected).copied() else { return };
        let ok = if self.locked { accounts::unlock(account.name, l.field.as_bytes()).map(|_| account) } else { accounts::login(account.name, l.field.as_bytes()) };
        if ok == Err(sys::EAGAIN) {
            let wait = sys::call(sys::WS_LOGIN, [sys::L_WAIT, 0, 0, 0, 0, 0]).max(0) as u64;
            l.wait_until = timer::now() + timer::us_to_ticks(wait.max(1));
            l.queued = true;
            l.message = Some("Checking the password in a moment".to_string());
            crate::println!("desktop: login for {} waits {} ms after a wrong password", account.name, wait / 1000);
            let r = self.login_field_band();
            self.add_damage(r);
            return;
        }
        l.clear_field();
        match ok.ok() {
            Some(user) if self.locked => {
                crate::println!("desktop: {} unlocked the screen", user.name);
                self.locked = false;
                self.mode = Mode::Desktop;
                self.menubar_dirty = true;
                self.dock_dirty = true;
                self.full_damage();
            }
            Some(user) => {
                crate::println!("desktop: {} logged in", user.name);
                self.user = Some(user);
                let desktop = format!("{}/Desktop", user.home.trim_end_matches('/'));
                self.desk = Some(Box::new(Files::new(&desktop, user.home, user.uid, user.gid)));
                self.drives_gen = u64::MAX;
                self.mode = Mode::Desktop;
                self.menubar_dirty = true;
                self.dock_dirty = true;
                self.full_damage();
                self.refresh_pinned();
                self.pad_backdrop();
                self.prepare_pad();
                self.open_terminal(None);
                self.wayland_quick = 0;
                self.start_wayland(user);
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

    fn resume(&mut self, user: accounts::Account) {
        crate::println!("desktop: {} is still logged in; restoring the desktop", user.name);
        self.user = Some(user);
        let desktop = format!("{}/Desktop", user.home.trim_end_matches('/'));
        self.desk = Some(Box::new(Files::new(&desktop, user.home, user.uid, user.gid)));
        self.drives_gen = u64::MAX;
        self.mode = Mode::Desktop;
        self.menubar_dirty = true;
        self.dock_dirty = true;
        self.full_damage();
        self.refresh_pinned();
        self.pad_backdrop();
        self.prepare_pad();
    }

    fn send_hints(&mut self) {
        for w in &self.windows {
            if !matches!(w.app, App::Client(_)) {
                continue;
            }
            let (f, state) = (w.frame, u32::from(w.minimized));
            match self.hints.iter_mut().find(|h| h.0 == w.id) {
                Some(h) if (h.1, h.2) == (f, state) => continue,
                Some(h) => (h.1, h.2) = (f, state),
                None => self.hints.push((w.id, f, state)),
            }
            let pack = |a: i32, b: i32| ((a as u32 as u64) << 32) | b as u32 as u64;
            sys::call(sys::WS_RELAY, [sys::R_HINT, w.id as u64, pack(f.x, f.y), pack(f.w, f.h), state as u64, 0]);
        }
        let windows = &self.windows;
        self.hints.retain(|h| windows.iter().any(|w| w.id == h.0));
    }

    fn caret_rect(&self) -> Rect {
        let Mode::Login(l) = &self.mode else { return Rect::default() };
        let lay = login_layout(&self.m, self.screen, l.accounts.len());
        login_caret(&self.m, lay.field, &l.field).grow(self.m.p(2.0))
    }

    fn login_field_band(&self) -> Rect {
        let lay = login_layout(&self.m, self.screen, 1);
        Rect::new(0, lay.field.y - self.m.p(6.0), self.screen.w, lay.field.h + self.m.p(40.0))
    }

    fn mouse(&mut self, e: Mouse, now: u64) {
        if self.kiosk_mouse(e, now) {
            return;
        }
        self.planes_dirty |= self.gpu;
        if matches!(self.mode, Mode::Desktop) && self.thumb_mouse(e) {
            return;
        }
        if matches!(self.mode, Mode::Desktop) && self.shot.is_some() && self.menu.is_none() {
            self.shot_mouse(e);
            return;
        }
        if e.dx != 0 || e.dy != 0 {
            self.mx = e.x as f32;
            self.my = e.y as f32;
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
                self.late_drop = None;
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
        if changed != 0 && sys::qemu() {
            crate::println!("desktop: mouse {} {} buttons {}", self.mx as i32, self.my as i32, e.buttons);
        }
    }

    fn hit_window(&self, x: i32, y: i32) -> Option<usize> {
        let edge = self.m.p(4.0);
        self.windows.iter().rposition(|w| !w.hidden() && w.frame.grow(edge).contains(x, y))
    }

    fn edges(&self, w: &Window, x: i32, y: i32) -> u8 {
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
        let (x0, cy) = lights_origin(&self.m, unified(w));
        (0..3).find(|&i| {
            let cx = x0 + self.m.p(light_step() * i as f32);
            let r = self.m.p(7.0);
            (lx - cx) * (lx - cx) + (ly - cy) * (ly - cy) <= r * r
        })
    }

    fn lights_rect(&self, w: &Window) -> Rect {
        let (x0, cy) = lights_origin(&self.m, unified(w));
        Rect::new(w.frame.x + x0 - self.m.p(10.0), w.frame.y + cy - self.m.title_h / 2, self.m.p(26.0 + 2.0 * light_step()), self.m.title_h)
    }

    fn content_top(&self, i: usize) -> i32 {
        match &self.windows[i].app {
            App::Client(c) => c.top(&self.m),
        }
    }

    fn on_move(&mut self) {
        let (x, y) = (self.mx as i32, self.my as i32);
        let mut cursor = CursorKind::Arrow;
        if let Mode::Login(l) = &mut self.mode {
            let _ = l;
            self.cursor = cursor;
            return;
        }
        // An open switcher takes the pointer: a hovered tile becomes the
        // selection, and nothing behind the panel gets hover.
        if self.appswitch.as_ref().is_some_and(|p| p.open) {
            if let Some(i) = self.appswitch.as_ref().unwrap().tile_at(&self.m, x, y)
                && i != self.appswitch.as_ref().unwrap().sel
            {
                self.appswitch.as_mut().unwrap().sel = i;
                self.appswitch_paint();
            }
            self.cursor = cursor;
            return;
        }
        match self.drag {
            Some(Drag::Volume(track)) => self.set_volume_from(track, x),
            Some(Drag::Move { id, mut dx, dy }) => {
                if let Some(i) = self.index(id) {
                    let mut f = self.windows[i].frame;
                    if self.windows[i].tiled
                        && let Some(r) = self.windows[i].restore.take()
                    {
                        self.windows[i].tiled = false;
                        dx = (dx * r.w / f.w.max(1)).clamp(0, (r.w - 1).max(0));
                        self.drag = Some(Drag::Move { id, dx, dy });
                        self.set_frame(id, Rect::new(x - dx, f.y, r.w, r.h));
                        self.window_damage(f);
                        f = self.windows[i].frame;
                    }
                    let zone = self.tile_zone(x, y).and_then(|z| self.tile_rect(z, f));
                    self.set_tile_preview(zone);
                    let nx = (x - dx).clamp(-(f.w - self.m.p(80.0)), self.screen.w - self.m.p(80.0));
                    let ny = (y - dy).clamp(self.m.menu_h, self.screen.h - self.m.title_h);
                    if nx != f.x || ny != f.y {
                        self.drag_moved = true;
                        self.windows[i].frame = Rect::new(nx, ny, f.w, f.h);
                        self.windows[i].restore = None;
                        if self.floated(Layer::Window(id)) {
                            self.planes_dirty = true;
                        } else {
                            self.window_damage(f);
                            self.window_damage(self.windows[i].frame);
                        }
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
            Some(Drag::Dock { at, x0, y0, moved }) => self.dock_drag_move(at, x0, y0, moved, x, y),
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
                    let (f, pid, top) = (self.windows[i].frame, c.proc, c.top(&m));
                    self.send(pid, Event { kind: procs::EV_MOVE, window: id, x: x - f.x, y: y - f.y - top, a: 1, ..Event::default() });
                    let carried = self.procs.iter().find(|p| p.id == pid).and_then(|p| p.dragging.as_ref()).filter(|(w, _)| *w == id).map(|(_, paths)| (paths.len(), String::from(paths[0].rsplit('/').next().unwrap_or(""))));
                    match carried {
                        Some((n, name)) if !f.contains(x, y) => {
                            if self.ghost.is_none() {
                                self.ghost = Some(drag_ghost(&m, n, files::kind_of(&name), &name));
                            }
                            self.move_ghost(x, y);
                        }
                        _ => self.clear_ghost(),
                    }
                } else if self.index(id).is_some() {
                    self.clear_ghost();
                }
            }
            None => {
                if let Some(lp) = self.pad.as_mut().filter(|lp| lp.dragging() || !self.dock.contains(x, y)) {
                    let m = self.m;
                    let redraw = lp.hover(&m, x, y);
                    let start = lp.take_drag_start();
                    let dragging = lp.dragging();
                    if redraw {
                        self.pad_damage();
                    }
                    if let Some((surface, dx, dy)) = start {
                        self.ghost = Some(Ghost { surface: faded(&surface, 220), dx, dy, rect: Rect::default() });
                    }
                    if dragging {
                        self.move_ghost(x, y);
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
                    if edges != 0 {
                        cursor = edge_cursor(edges);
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
        if matches!(self.mode, Mode::Desktop) {
            let goal = self.dock_goal(x, y);
            if goal != self.dock_mag_goal {
                self.dock_mag_goal = goal;
                self.dock_mag_t = timer::now();
                self.dock_dirty = true;
            }
            if goal > 0.0 && self.dock_focus != x as f32 {
                self.dock_focus = x as f32;
                self.dock_dirty |= self.dock_mag > 0.0;
            }
        }
        if dock_hover != self.dock_hover {
            self.dock_hover = dock_hover;
            self.update_tooltip();
        }
        self.cursor = cursor;
        if cursor == CursorKind::Arrow && !self.dock.contains(x, y) {
            self.client_pointer();
        }
    }

    fn bar_at(&self, i: usize, y: i32) -> Option<bool> {
        (y < self.windows[i].frame.y + self.content_top(i)).then_some(true)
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
            self.dock_popup(self.bin_slot(), items);
            return;
        }
        if let Some(i) = self.dock_item_at(x, y).filter(|_| self.user.is_some()) {
            self.context_at = (x, y);
            let items = self.dock_menu(i);
            self.dock_popup(i, items);
            return;
        }
        if y < self.m.menu_h || self.dock.contains(x, y) {
            return;
        }
        self.context_at = (x, y);
        let items = if self.hit_window(x, y).is_some() {
            return;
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
        if let Some(i) = self.hit_window(x, y)
            && let App::Client(c) = &self.windows[i].app
        {
            let (f, pid, id, top) = (self.windows[i].frame, c.proc, self.windows[i].id, c.top(&m));
            self.send(pid, Event { kind: procs::EV_WHEEL, window: id, x: x - f.x, y: y - f.y - top, b: client::mods(), d: wheel, ..Event::default() });
        }
    }

    fn on_down(&mut self, now: u64) {
        // A mouse press anywhere ends any in-progress desktop-icon rename
        // first, keeping the name as macOS does.
        self.commit_desk_rename();
        self.drag_moved = false;
        let (x, y) = (self.mx as i32, self.my as i32);
        let double = now.saturating_sub(self.last_click.0) < timer::us_to_ticks(prefs::double_click_us(&self.prefs))
            && (x - self.last_click.1).abs() < self.m.p(5.0)
            && (y - self.last_click.2).abs() < self.m.p(5.0);
        self.last_click = (now, x, y);
        if let Mode::Login(_) = &self.mode {
            self.login_click(x, y);
            return;
        }
        if self.appswitch.as_ref().is_some_and(|p| p.open) {
            // A press commits: a hand with the mouse is not holding Cmd, and a
            // VNC client steers the selection with the pointer first. A press
            // beside the panel abandons the hold instead, without switching.
            if let Some(i) = self.appswitch.as_ref().unwrap().tile_at(&self.m, x, y) {
                self.appswitch.as_mut().unwrap().sel = i;
                self.appswitch_commit();
            } else {
                self.appswitch_cancel();
            }
            return;
        }
        if let Some(alert) = &self.alert {
            if let Some(b) = alert.buttons.iter().position(|b| b.offset(alert.rect.x, alert.rect.y).contains(x, y)).filter(|&b| !alert.single || b == 1) {
                let cmd = alert.confirm.clone();
                self.close_alert();
                if b == 1 {
                    self.command(cmd);
                } else if cmd == Cmd::File(FileCmd::ConfirmDelete) {
                    self.pending_delete = None;
                }
            } else if !alert.rect.contains(x, y) {
                self.beep();
            }
            return;
        }
        if self.force_quit.is_some() {
            self.force_quit_down(x, y);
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
                if let Some(track) = self.sound_menu_hit(x, y) {
                    self.drag = Some(Drag::Volume(track));
                    self.set_volume_from(track, x);
                }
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
                self.open_installed("Calendar");
            }
            return;
        }
        if let Some((r, _, _)) = &self.banner
            && r.contains(x, y)
        {
            let r = r.grow(self.m.p(20.0));
            self.banner = None;
            self.add_damage(r);
            return;
        }
        if let Some(i) = self.dock_item_at(x, y) {
            self.dock_pressed = Some(i);
            self.dock_dirty = true;
            self.drag = Some(Drag::Dock { at: i, x0: x, y0: y, moved: false });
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
        } else if let Some(bar) = self.bar_at(i, y) {
            if double && bar {
                self.zoom(id);
            } else {
                self.drag = Some(Drag::Move { id, dx: x - f.x, dy: y - f.y });
            }
        } else {
            let m = self.m;
            if let App::Client(c) = &self.windows[i].app {
                let pid = c.proc;
                let e = Event { kind: procs::EV_DOWN, window: id, x: x - f.x, y: y - f.y - c.top(&m), a: 1, b: client::mods(), c: if double { 2 } else { 1 }, ..Event::default() };
                self.send(pid, e);
                self.drag = Some(Drag::Content(id));
                return;
            }
            match &mut self.windows[i].app {
                App::Client(_) => self.drag = Some(Drag::Content(id)),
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
            if self.dock_take_launch(x, y) {
                return;
            }
            let m = self.m;
            let action = self.pad.as_mut().map(|lp| lp.release(&m, x, y));
            self.clear_ghost();
            self.pad_damage();
            if let Some(a) = action {
                self.pad_action(a);
            }
            return;
        }
        if let Some(Drag::Volume(_)) = self.drag {
            self.drag = None;
            if let Some(m) = &mut self.menu {
                m.fresh = false;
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
                let (cmd, enabled) = (menu.items[i].cmd.clone(), menu.items[i].enabled);
                if enabled {
                    self.close_menu();
                    self.command(cmd);
                }
            }
            return;
        }
        match self.drag.take() {
            Some(Drag::Move { id, .. }) => {
                if let Some(zone) = self.tile_zone(x, y) {
                    self.tile_window(id, zone);
                }
                self.set_tile_preview(None);
                // Where the drag left the window, so a test rig can tell whether it
                // is back where it started or has wandered off the screen.
                self.drag_rect = self.index(id).map(|i| (id, self.windows[i].frame));
            }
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
            Some(Drag::Dock { at, moved, .. }) => {
                self.dock_pressed = None;
                self.dock_dirty = true;
                if moved {
                    self.dock_drag_end(x, y);
                } else if self.dock_item_at(x, y) == Some(at) {
                    self.open_slot(at);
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
                    let (f, pid, top) = (self.windows[i].frame, c.proc, c.top(&m));
                    self.send(pid, Event { kind: procs::EV_UP, window: id, x: x - f.x, y: y - f.y - top, a: 1, b: client::mods(), ..Event::default() });
                    let carried = self.procs.iter_mut().find(|p| p.id == pid).and_then(|p| p.take_dragging()).filter(|(w, _)| *w == id).map(|(_, paths)| paths);
                    self.clear_ghost();
                    match carried {
                        Some(paths) if !f.contains(x, y) => {
                            crate::println!("desktop: dragged {} item(s) out of window {id}", paths.len());
                            self.drop_paths(paths, x, y, Some(id));
                        }
                        None if !f.contains(x, y) => self.late_drop = Some((pid, id, x, y, timer::now() + timer::us_to_ticks(LATE_DROP_US))),
                        _ => {}
                    }
                } else {
                    self.clear_ghost();
                }
            }
            _ => {}
        }
        // A release ends the drag: print the drag line now. A quiet desktop
        // schedules no frame after `on_up`, so the frame-time hook would miss it.
        self.flush_drag_frames();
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
            self.open_files(path);
        } else {
            self.open_file(path, kind);
        }
    }

    fn move_ghost(&mut self, x: i32, y: i32) {
        if let Some(g) = self.ghost.as_mut().filter(|g| g.dx != dockedit::OWN) {
            let old = g.rect;
            g.rect = Rect::new(x - g.dx, y - g.dy, g.surface.w, g.surface.h);
            let new = g.rect;
            self.add_damage(old);
            self.add_damage(new);
        }
        self.dock_offer(x, y);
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
        let vols = vfs::volumes();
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

    pub(super) fn late_drag(&mut self, pid: u32) {
        let Some((p, id, x, y, until)) = self.late_drop else { return };
        if p != pid {
            return;
        }
        self.late_drop = None;
        if timer::now() > until {
            return;
        }
        let carried = self.procs.iter_mut().find(|p| p.id == pid).and_then(|p| p.take_dragging()).filter(|(w, _)| *w == id).map(|(_, paths)| paths);
        if let Some(paths) = carried {
            crate::println!("desktop: dragged {} item(s) out of window {id}", paths.len());
            self.drop_paths(paths, x, y, Some(id));
        }
    }

    fn drop_paths(&mut self, paths: Vec<String>, x: i32, y: i32, from: Option<u32>) {
        if self.dock_take_paths(&paths, x, y) {
            return;
        }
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
            let (id, f, top) = (self.windows[i].id, self.windows[i].frame, self.content_top(i));
            if Some(id) == from {
                return;
            }
            let pid = match &self.windows[i].app {
                App::Client(c) => Some(c.proc),
                _ => None,
            };
            if let Some(p) = pid.and_then(|pid| self.procs.iter_mut().find(|p| p.id == pid)).filter(|p| p.drops) {
                p.drop_in(id, x - f.x, y - f.y - top, &paths);
                crate::println!("desktop: dropped {} item(s) on {}", paths.len(), p.name);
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
        let base = self.dock_size;
        let (sizes, left) = self.dock_layout();
        let now = timer::now();
        let lifts: Vec<i32> = (0..sizes.len()).map(|i| self.bounce_lift(i, now)).collect();
        let bin = self.bin_slot();
        let div = self.divider();
        let tallest = sizes.iter().zip(&lifts).map(|(s, l)| s + l).max().unwrap_or(base).max(if self.dock_bounce.is_some() { base + gfx::round(base as f32 * 0.55) } else { base });
        let (xs, sep_x, w) = self.dock_xs(&sizes);
        let left = self.dock_left(left, w);
        let panel_h = base + 2 * pad;
        let bottom = self.screen.h - m.p(4.0);
        let panel = Rect::new(left, bottom - panel_h, w, panel_h);
        let area_h = tallest + 2 * pad;
        let area = Rect::new(panel.x, bottom - area_h, w, area_h);
        let old = self.dock_area;
        self.dock = panel;
        self.dock_area = area;
        let mut s = reuse(&mut self.dock_surface, w, area_h, 0);
        let mut glass = reuse(&mut self.dock_glass, w, panel_h, 0);
        let gb = glass.bounds();
        let dark = theme::get().dark;
        // The Dock's panel. In the old style it is the wallpaper frosted and
        // tinted, exactly as it has always been. In glass it is a plate: the
        // desktop behind the Dock, blurred, with the sheet's line laid over it.
        // Both are then written into the Dock's surface with the same rounded
        // coverage, which is what makes the Dock translucent either way - the
        // plane it is laid on blends it over the live screen, and the plate only
        // decides what the glass looks like where it is standing.
        let radius = if self.glass() {
            let ink = self.ink();
            // One plate the width of the screen, at the panel's height. A plate
            // keyed to the panel itself would re-gather on every frame of a
            // magnification sweep, which is exactly where the old style took no
            // cost: the frost it paints is of the wallpaper, and the wallpaper
            // has not moved. Keyed to a fixed rectangle instead, the sweep
            // changes what is shown through the glass and nothing else, and the
            // plate is remade only when the scene behind the Dock changes.
            let wide = Rect::new(0, panel.y, self.screen.w, panel.h);
            let plate = self.glass_plate(wide, &ink, true);
            let src = Rect::new(panel.x, 0, panel.w, panel.h);
            glass::sheet_part(&mut glass, &plate, src, gb, glass::dock(&m), &m, &ink);
            glass::dock(&m)
        } else {
            self.walls.soft.paint(&mut glass, -panel.x, -panel.y, gb, art::FROSTED);
            glass.blend_fill(glass.bounds(), if dark { rgba(0, 0, 0, 90) } else { rgba(255, 255, 255, 70) });
            m.f(18.0)
        };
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
        self.dock_slots.clear();
        let lx = sep_x as f32;
        s.line(lx, (py + pad) as f32, lx, (area_h - pad) as f32, m.f(1.0), if dark { rgba(255, 255, 255, 70) } else { rgba(0, 0, 0, 45) });
        for (i, &size) in sizes.iter().enumerate().take(self.slots.len()) {
            let y = area_h - pad - size - lifts[i];
            let x = xs[i];
            let at = if i == bin { bin + self.bin_full as usize } else { i };
            let shown = self.dock_shows(i);
            if shown && (size == base || self.dock_big.len() != self.icons.len()) {
                s.blit(&self.icons[at], x, y, clip);
            } else if shown {
                let k = match self.dock_scaled.iter().position(|(a, z, _)| *a == at && *z == size) {
                    Some(k) => k,
                    None => {
                        if self.dock_scaled.len() >= 64 {
                            self.dock_scaled.remove(0);
                        }
                        self.dock_scaled.push((at, size, art::scale(&self.dock_big[at], size, size)));
                        self.dock_scaled.len() - 1
                    }
                };
                s.blit(&self.dock_scaled[k].2, x, y, clip);
            }
            if self.dock_pressed == Some(i) {
                let r = Rect::new(x, y, size, size).grow(-(size as f32 * 0.08) as i32);
                s.rounded(r, art::squircle_radius(r.w as f32), rgba(0, 0, 0, 70));
            }
            if self.prefs.indicators && i < div && self.slot_running(i) && shown {
                s.circle(x as f32 + size as f32 / 2.0, (area_h - m.p(3.0)) as f32, m.f(2.0), if dark { rgba(240, 240, 245, 220) } else { rgba(20, 20, 30, 200) });
            }
            self.dock_slots.push(Rect::new(area.x + x, area.y + y, size, size));
        }
        self.dock_surface = s;
        self.dock_glass = glass;
        self.log_dock_names();
        if sizes.iter().all(|&z| z == base) && !self.dock_edit_active() {
            let mut at: Vec<i32> = self.dock_slots.iter().map(|r| r.x + r.w / 2).collect();
            at.push(area.y + area_h - pad - base / 2);
            if at != self.dock_logged {
                let text: Vec<String> = at.iter().map(|v| v.to_string()).collect();
                crate::println!("desktop: dock at {}", text.join(" "));
                self.dock_logged = at;
            }
        }
        self.layer_damage(Layer::Dock, old);
        self.layer_damage(Layer::Dock, area);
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
        s.rounded(s.bounds(), m.f(6.0), solid(t.tooltip));
        s.rounded_border(s.bounds(), m.f(6.0), 1.0, t.menu_border);
        let (asc, desc) = font::metrics(Face::Regular, m.font);
        let clip = s.bounds();
        font::draw(&mut s, m.f(10.0), (h + asc - desc) / 2, Face::Regular, m.font, label, t.text, clip);
        self.add_damage(r);
        self.tooltip = Some((r, s));
    }

    fn client_menus(&self) -> Option<Vec<(String, Vec<Item>)>> {
        let id = self.focused()?;
        let pid = self.windows.iter().find(|w| w.id == id).and_then(|w| match &w.app {
            App::Client(c) => Some(c.proc),
            _ => None,
        })?;
        let p = self.procs.iter().find(|p| p.id == pid)?;
        if p.menus.is_empty() {
            return None;
        }
        Some(
            p.menus
                .iter()
                .map(|m| {
                    let items = m.items.iter().map(|it| if it.label.is_empty() { sep() } else { Item { check: it.check, ..item(&it.label, &it.keys, Cmd::AppMenu(pid, it.id), it.enabled) } }).collect();
                    (m.title.clone(), items)
                })
                .collect(),
        )
    }

    fn menus(&self) -> Vec<(String, Vec<Item>)> {
        let kind = self.active_kind();
        let focused = self.focused().is_some();
        let grouped = self.focused().is_some_and(|f| self.group_index(f).is_some());
        let user = self.user.map_or("", |u| u.name);
        let mut client_window: Option<Vec<Item>> = None;
        let mut menus = vec![(
            String::new(),
            vec![
                item("About This Bramble", "", Cmd::About, true),
                sep(),
                item("System Settings…", "⌘,", Cmd::Settings, true),
                item("Activity Monitor", "", Cmd::Monitor, true),
                item("Disk Utility", "", Cmd::Disks, true),
                item("System Information…", "", Cmd::SystemInfo, true),
                sep(),
                item("Force Quit…", "⌥⌘⎋", Cmd::ForceQuit, true),
                sep(),
                item("Restart…", "", Cmd::Restart, true),
                item("Shut Down…", "", Cmd::ShutDown, true),
                sep(),
                item("Lock Screen", "⌃⌘Q", Cmd::Lock, self.user.is_some()),
                item(&format!("Log Out {user}…"), "⇧⌘Q", Cmd::LogOut, true),
            ],
        )];
        // The name in the menu bar is the one the Dock tile carries too: the display name of the
        // program the window is of, which for a Wayland window is the package the desktop started,
        // not the bridge that carried the surface.
        let client_app = self.focused().and_then(|id| self.windows.iter().find(|w| w.id == id)).and_then(|w| match &w.app {
            App::Client(c) => self.procs.iter().find(|p| p.id == c.owner()).map(|p| p.display.clone()).or_else(|| Some(c.app.clone())),
            _ => None,
        });
        let app = client_app.as_deref().unwrap_or(kind.map_or("Desktop", kind_name));
        let quit = format!("Quit {app}");
        menus.push((
            app.to_string(),
            vec![
                item(&format!("About {app}"), "", Cmd::About, true),
                sep(),
                item(&format!("Hide {app}"), "⌘H", Cmd::Hide, focused),
                item("Hide Others", "⌥⌘H", Cmd::HideOthers, focused && self.windows.iter().any(|w| !w.hidden() && self.owner(w) != self.focused_owner())),
                item("Show All", "", Cmd::ShowAll, self.windows.iter().any(|w| w.concealed)),
                sep(),
                item(&quit, "⌘Q", Cmd::Quit, kind.is_some()),
            ],
        ));
        if let Some(mut own) = self.client_menus() {
            if own.first().is_some_and(|m| m.0 == app)
                && let Some(bold) = menus.iter_mut().find(|m| m.0 == app)
            {
                let mut extra = own.remove(0).1;
                extra.push(sep());
                let at = 2.min(bold.1.len());
                bold.1.splice(at..at, extra);
            }
            if let Some(k) = own.iter().position(|m| m.0 == "Window") {
                client_window = Some(own.remove(k).1);
            }
            menus.extend(own);
        } else {
            menus.push((
                "File".to_string(),
                vec![
                    item("New Files Window", "⌘N", Cmd::File(FileCmd::NewWindow), self.user.is_some()),
                    item("New Folder", "⇧⌘N", Cmd::File(FileCmd::DeskNewFolder), self.desk.is_some()),
                    item("New Terminal Window", "", Cmd::NewTerminal, self.user.is_some()),
                    sep(),
                    item("Close Window", "⌘W", Cmd::Close, focused),
                ],
            ));
            let go = |c| Cmd::File(FileCmd::Go(c));
            let on = self.user.is_some();
            menus.push((
                "Go".to_string(),
                vec![
                    item("Home", "⇧⌘H", go("~"), on),
                    item("Documents", "", go("Documents"), on),
                    item("Downloads", "", go("Downloads"), on),
                    item("Pictures", "", go("Pictures"), on),
                    item("Bin", "", Cmd::File(FileCmd::OpenBin), on),
                    sep(),
                    item("Bramble", "⇧⌘C", go("/"), on),
                ],
            ));
        }
        let tabbable = false;
        let mergeable = tabbable && self.windows.iter().filter(|w| Some(w.app.kind()) == kind && !w.minimized && self.focused().is_none_or(|f| self.group_index(f).is_none_or(|g| !self.tab_groups[g].contains(&w.id)) || w.id == f)).count() > 1;
        let tiled = self.focused().and_then(|f| self.index(f)).is_some_and(|i| self.windows[i].restore.is_some());
        let mut window = vec![
            item("Minimise", "⌘M", Cmd::Minimize, focused),
            item("Zoom", "", Cmd::Zoom, focused),
            item("Fill", "", Cmd::Tile(TILE_FILL), focused),
            item("Centre", "", Cmd::Tile(TILE_CENTRE), focused),
            sep(),
            item("Move to Left Half", "", Cmd::Tile(TILE_LEFT), focused),
            item("Move to Right Half", "", Cmd::Tile(TILE_RIGHT), focused),
            item("Return to Previous Size", "", Cmd::Tile(TILE_BACK), tiled),
            sep(),
        ];
        window.extend(client_window.unwrap_or_else(|| {
            vec![
                item("Show Previous Tab", "⌃⇧⇥", Cmd::PrevTab, grouped),
                item("Show Next Tab", "⌃⇥", Cmd::NextTab, grouped),
                item("Move Tab to New Window", "", Cmd::MoveTabToWindow, grouped),
                item("Merge All Windows", "", Cmd::MergeWindows, mergeable),
            ]
        }));
        window.extend([sep(), item("Bring All to Front", "", Cmd::BringAll, !self.windows.is_empty())]);
        if !self.windows.is_empty() {
            window.push(sep());
            let top = self.focused();
            for w in self.windows.iter().rev() {
                let mut it = item(&window_title(w), "", Cmd::Focus(w.id), true);
                it.check = Some(w.id) == top;
                window.push(it);
            }
        }
        menus.push(("Window".to_string(), window));
        menus.push(("Help".to_string(), vec![item("Bramble Commands", "", Cmd::Help, true)]));
        menus
    }

    fn render_menubar(&mut self) {
        self.clock_dirty = false;
        let m = self.m;
        let (w, h) = (self.screen.w, m.menu_h);
        let mut s = Surface::new(w, h, 0);
        let sb = s.bounds();
        let dark = theme::get().dark;
        // In Liquid Glass the bar takes no frost and no tint. Blurring and
        // tinting a strip the full width of the screen, every time anything in
        // the bar changes, is the largest single piece of that work on the
        // desktop, and the whole point of the material is that a bar is the
        // backdrop seen through rather than a band drawn over it. What the bar
        // keeps is the ability to read: the marks get a shadow behind them from
        // [`Desktop::bar_halo`] at the end of this function instead.
        let glass = self.glass();
        if !glass {
            self.walls.soft.paint(&mut s, 0, 0, sb, art::FROSTED);
            s.blend_fill(s.bounds(), if dark { rgba(0, 0, 0, 70) } else { rgba(255, 255, 255, 34) });
            s.blend_fill(Rect::new(0, h - 1, w, 1), rgba(0, 0, 0, 40));
        }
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
                art::mark(&mut s, (x + m.p(10.0)) as f32 - m.f(1.0), m.f(3.5), m.f(17.0), art::Look::Mono(ink));
            } else {
                font::draw(&mut s, (x + m.p(10.0)) as f32, base, face, m.font, title, ink, clip);
            }
            self.titles.push(r);
            x += r.w;
        }
        if sys::qemu() {
            let log: Vec<String> = menus.iter().zip(&self.titles).skip(1).map(|((t, _), r)| format!("{t} at {}", r.x + r.w / 2)).collect();
            let log = log.join(", ");
            if log != self.menus_log {
                crate::println!("desktop: menu bar {log}");
                self.menus_log = log;
            }
        }
        let c = clock::civil(prefs::local(clock::now()));
        let p = &self.prefs;
        let clock_text = if p.clock_24h { format!("{:02}:{:02}", c.hour, c.minute) } else { format!("{}:{:02} {}", (c.hour + 11) % 12 + 1, c.minute, if c.hour < 12 { "AM" } else { "PM" }) };
        let prefix = if p.show_date { format!("{} {} {}  ", clock::DAYS[c.weekday], c.day, clock::MONTHS[(c.month - 1) as usize]) } else { String::new() };
        let time = prefix.clone() + &clock_text;
        if sys::qemu() && time != self.clock_log {
            crate::println!("desktop: menu bar clock {time} {}", prefs::tz_abbr());
            self.clock_log = time.clone();
        }
        let tw = font::measure(Face::Regular, m.font, &time);
        let tx = w - m.p(14.0) - tw;
        self.clock_rect = Rect::new(tx - m.p(6.0), 0, tw + m.p(12.0), h);
        // The bar has the background but not the clock text yet: take the
        // background cache now, before the text is drawn on top of it.
        self.clock_date = prefix;
        self.clock_text_x = tx;
        // Take the cache with left padding: the digit widths vary a pixel or
        // two between minutes, so keep the neighbours in the cache too.
        let pad = m.p(32.0);
        let cap = Rect::new((tx - m.p(6.0)).saturating_sub(pad), 0, tw + m.p(12.0) + pad, h).intersect(&s.bounds());
        self.clock_bg = Self::capture_bg_rows(&s, cap);
        self.clock_bg_rect = cap;
        font::draw(&mut s, tx as f32, base, Face::Regular, m.font, &time, ink, clip);
        let lit = if ink == WHITE { rgba(255, 255, 255, 70) } else { rgba(0, 0, 0, 30) };
        let slot = m.p(30.0);
        let (top, hh) = (m.p(3.0), h - m.p(6.0));
        let cc = Rect::new(tx - m.p(8.0) - slot, top, slot, hh);
        let sp = Rect::new(cc.x - slot, top, slot, hh);
        // A machine without a radio has no icon at all, so it keeps no slot
        // and its neighbours close the gap, the same as Bluetooth below.
        let wifi_hw = self.wifi_level.1;
        let wf = Rect::new(sp.x - if wifi_hw { slot } else { 0 }, top, if wifi_hw { slot } else { 0 }, hh);
        let bt = Rect::new(wf.x - if self.bt_level.is_some() { slot } else { 0 }, top, if self.bt_level.is_some() { slot } else { 0 }, hh);
        // A small display with a lit dot, shown while somebody is connected
        // to Screen Sharing.
        let vnc = self.vnc_viewers > 0;
        let vn = Rect::new(bt.x - if vnc { slot } else { 0 }, top, if vnc { slot } else { 0 }, hh);
        let vol = Rect::new(vn.x - slot, top, slot, hh);
        let label = self.prefs.layout.short();
        let lw = font::measure(Face::Bold, m.small, label) + m.p(8.0);
        let inp = Rect::new(vol.x - lw - m.p(12.0), top, lw + m.p(12.0), hh);
        for (k, r) in [inp, wf, cc, vol, bt, vn].iter().enumerate() {
            if open == Some(STATUS + k) && r.w > 0 {
                s.rounded(*r, m.f(5.0), lit);
            }
        }
        if self.spot.is_some() {
            s.rounded(sp, m.f(5.0), lit);
        }
        let bh = m.p(15.0);
        let bx = Rect::new(inp.x + m.p(6.0), (h - bh) / 2, lw, bh);
        s.rounded_border(bx, m.radius(3.5), m.stroke(1.0), ink);
        let (sa, sd) = font::metrics(Face::Bold, m.small);
        let lt = font::measure(Face::Bold, m.small, label);
        font::draw(&mut s, (bx.x + (bx.w - lt) / 2) as f32, bx.y + (bx.h + sa - sd) / 2, Face::Bold, m.small, label, ink, clip);
        if wifi_hw {
            let (bars, _) = self.wifi_level;
            art::wifi(&mut s, (wf.x + wf.w / 2) as f32, (h as f32) * 0.5 + m.f(6.0), m.f(13.0), bars, ink, with_alpha(ink, 90));
        }
        if let Some(on) = self.bt_level {
            art::bluetooth(&mut s, (bt.x + bt.w / 2) as f32, h as f32 / 2.0, m.f(14.0), if on { ink } else { with_alpha(ink, 90) });
        }
        if vnc {
            let (cx, cy) = (vn.x as f32 + vn.w as f32 / 2.0, h as f32 / 2.0);
            let (w2, h2) = (m.f(8.0), m.f(6.0));
            let vb = Rect::new((cx - w2) as i32, (cy - h2) as i32, (2.0 * w2) as i32, (2.0 * h2) as i32);
            s.rounded_border(vb, m.f(2.5), m.stroke(1.4), ink);
            s.circle(cx, cy, m.f(1.7), ink);
        }
        let sound = crate::sound::settings();
        let waves = if sound.volume <= 0.0 { 0 } else { 1 + (sound.volume * 2.99) as u32 };
        art::speaker(&mut s, (vol.x + vol.w / 2) as f32, h as f32 / 2.0, m.f(17.0), waves, sound.muted, ink, with_alpha(ink, 90));
        self.sound_shown = (sound.volume, sound.muted);
        ui::search_glass(&mut s, (sp.x + sp.w / 2) as f32 - m.f(1.5), h as f32 / 2.0 - m.f(1.5), m.f(5.0), m.f(1.6), ink);
        let (pw, ph, gap) = (m.p(15.0), m.p(5.5), m.p(1.7));
        let px = cc.x + (cc.w - pw) / 2;
        let top = (h - 2 * ph - gap) / 2;
        for (y, left) in [(top, true), (top + ph + gap, false)] {
            let pill = Rect::new(px, y, pw, ph);
            s.rounded_border(pill, ph as f32 / 2.0, m.stroke(1.2), ink);
            let kx = if left { pill.x as f32 + ph as f32 / 2.0 } else { pill.right() as f32 - ph as f32 / 2.0 };
            s.circle(kx, pill.y as f32 + ph as f32 / 2.0, ph as f32 * 0.3, ink);
        }
        self.wifi_icon = Rect::new(wf.x, 0, wf.w, h);
        if self.status_rects[2] != Rect::new(cc.x, 0, cc.w, h) {
            crate::println!("desktop: status items at {} {} {} {} {}", inp.x + inp.w / 2, wf.x + wf.w / 2, sp.x + sp.w / 2, cc.x + cc.w / 2, h / 2);
        }
        if self.status_rects[3] != Rect::new(vol.x, 0, vol.w, h) {
            crate::println!("desktop: volume item at {} {}", vol.x + vol.w / 2, h / 2);
        }
        self.status_rects = [Rect::new(inp.x, 0, inp.w, h), Rect::new(wf.x, 0, wf.w, h), Rect::new(cc.x, 0, cc.w, h), Rect::new(vol.x, 0, vol.w, h), Rect::new(bt.x, 0, bt.w, h), Rect::new(vn.x, 0, vn.w, h)];
        self.spot_icon = Rect::new(sp.x, 0, sp.w, h);
        // The shadow behind the marks, put on once every mark is there, so the
        // clock's digits have one too and a mark overlapping another is counted
        // once rather than twice.
        if glass {
            let bar = s.bounds();
            Self::bar_halo(&mut s, bar, if ink == WHITE { 110 } else { 150 });
        }
        self.menubar = s;
        self.layer_damage(Layer::Menubar, Rect::new(0, 0, w, h));
    }

    /// The shadow a sheet of glass throws on the backdrop it lies on, in place of
    /// the band of colour the old style puts behind its text. The pixels come from
    /// the finished bar - the marks as the whole render drew them - and the region
    /// is cleared first, so a mark is never counted twice: it takes the strongest
    /// of its neighbours, the way a real cast shadow would.
    ///
    /// Two passes over the bar's own pixels, and nothing allocated bigger than the
    /// bar, which is 128 by 2550 at the desktop's scale: around a fifth of the
    /// cost of the frost this replaces, and it runs only when the bar is rebuilt.
    fn bar_halo(s: &mut Surface, r: Rect, alpha: u32) {
        let r = r.intersect(&s.bounds());
        if r.is_empty() || alpha == 0 {
            return;
        }
        let (w, h) = (r.w as usize, r.h as usize);
        let mut cut = Surface::new(w as i32, h as i32, 0);
        cut.copy_from(s, -r.x, -r.y, cut.bounds());
        s.fill(r, 0);
        for y in 0..h {
            let row = ((r.y + y as i32) * s.w + r.x) as usize;
            let src = y * w;
            for x in 0..w {
                // The shadow reaches the four neighbours and two pixels below,
                // where a cast shadow falls, and keeps the strongest of them.
                let mut a = 0u32;
                for (dx, dy) in [(-1isize, 0isize), (1, 0), (0, -1), (0, 1), (0, 2)] {
                    let (nx, ny) = (x as isize + dx, y as isize + dy);
                    if nx < 0 || ny < 0 || nx >= w as isize || ny >= h as isize {
                        continue;
                    }
                    a = a.max(cut.px[ny as usize * w + nx as usize] >> 24);
                }
                a = a * alpha / 255;
                // The mark over its own shadow, as one ARGB pixel: the plane this
                // surface is laid on blends by that pixel's own alpha.
                let mark = cut.px[src + x];
                s.px[row + x] = blend(if a > 0 { with_alpha(rgb(0, 0, 0), a) } else { 0 }, mark);
            }
        }
    }

    /// The per-minute tick. The bar's background under the clock is static
    /// (the wallpaper does not move), so the full render caches the clock
    /// rectangle's background; the tick copies the cached rows over the
    /// changed part and redraws the text, then damages only that rectangle.
    /// A minute normally changes only the time, so only the time's
    /// sub-rectangle is touched; a midnight date change redraws the whole
    /// clock rectangle from the cache. The one case the cache cannot serve
    /// - the clock's own width changing, which would move it over different
    /// wallpaper - repaints the background for real.
    fn render_clock(&mut self) {
        let m = self.m;
        let h = m.menu_h;
        let c = clock::civil(prefs::local(clock::now()));
        let p = &self.prefs;
        let clock_text = if p.clock_24h { format!("{:02}:{:02}", c.hour, c.minute) } else { format!("{}:{:02} {}", (c.hour + 11) % 12 + 1, c.minute, if c.hour < 12 { "AM" } else { "PM" }) };
        let prefix = if p.show_date { format!("{} {} {}  ", clock::DAYS[c.weekday], c.day, clock::MONTHS[(c.month - 1) as usize]) } else { String::new() };
        let time = prefix.clone() + &clock_text;
        if sys::qemu() && time != self.clock_log {
            crate::println!("desktop: menu bar clock {time} {}", prefs::tz_abbr());
            self.clock_log = time.clone();
        }
        let tw = font::measure(Face::Regular, m.font, &time);
        let tx = self.menubar.w - m.p(14.0) - tw;
        let new = Rect::new(tx - m.p(6.0), 0, tw + m.p(12.0), h);
        // The clock is anchored at the bar's right edge, but digit widths
        // vary by a pixel or two between minutes. The cache was taken with
        // left padding, so any new rect that stays inside it is fine.
        let bg_ok = new.h == self.clock_bg_rect.h && new.y == self.clock_bg_rect.y
            && new.right() == self.clock_bg_rect.right() && new.x >= self.clock_bg_rect.x;
        // The clock sits to the right of the status items; if the text grew
        // into them the repaint cannot stay local, so fall back to the full
        // rebuild.
        if new.x < self.status_rects[2].x || !bg_ok {
            self.render_menubar();
            return;
        }
        let (asc, desc) = font::metrics(Face::Regular, m.font);
        let base = (h + asc - desc) / 2;
        let ink = if self.walls.light_top && !theme::get().dark { TEXT_ON_LIGHT } else { WHITE };
        // The clock is where the cache was taken: copy the cached background
        // over the part that changes. With the same date in the same place that
        // is the time alone. At midnight, or when the new digits are a pixel
        // wider or narrower and the right-anchored string moves, it is all of it.
        let whole = prefix != self.clock_date || tx != self.clock_text_x;
        let (u, at, text) = if whole {
            (new.union(&self.clock_rect), tx, &time)
        } else {
            let date_w = font::measure(Face::Regular, m.font, &prefix);
            (Rect::new(tx + date_w, 0, (tw - date_w).max(1), h), tx + date_w, &clock_text)
        };
        Self::copy_bg_rows(&mut self.menubar, &self.clock_bg, u, self.clock_bg_rect);
        font::draw(&mut self.menubar, at as f32, base, Face::Regular, m.font, text, ink, u);
        // In glass the bar has no band to copy back, so the clock's shadow is
        // redone with its digits, and the rectangle that has to be composited
        // grows by the shadow's reach.
        let u = if self.glass() {
            Self::bar_halo(&mut self.menubar, u, if ink == WHITE { 110 } else { 150 });
            u.grow(3)
        } else {
            u
        };
        self.clock_date = prefix;
        self.clock_text_x = tx;
        self.clock_rect = new;
        self.layer_damage(Layer::Menubar, u);
    }

    /// Copy the cached clock background over a bar region. A free function
    /// so it can take the bar and the cache as disjoint borrows.
    fn copy_bg_rows(dst: &mut Surface, src: &Surface, r: Rect, src_r: Rect) {
        let r = r.intersect(&src_r).intersect(&dst.bounds());
        if r.is_empty() {
            return;
        }
        for y in r.y..r.bottom() {
            let d = (y * dst.w + r.x) as usize;
            let b = ((y - src_r.y) * src.w + (r.x - src_r.x)) as usize;
            dst.px[d..d + r.w as usize].copy_from_slice(&src.px[b..b + r.w as usize]);
        }
    }

    /// The background of a bar region, as its own surface. The bar at this
    /// point has the background but not the clock text.
    fn capture_bg_rows(src: &Surface, r: Rect) -> Surface {
        let mut bg = Surface::new(r.w, r.h, 0);
        if r.is_empty() {
            return bg;
        }
        for y in r.y..r.bottom() {
            let d = (y * src.w + r.x) as usize;
            bg.px[((y - r.y) * r.w) as usize..((y - r.y) * r.w + r.w) as usize]
                .copy_from_slice(&src.px[d..d + r.w as usize]);
        }
        bg
    }

    fn open_menu(&mut self, index: usize) {
        // Opening a menu takes over the input: end any in-progress rename first.
        self.commit_desk_rename();
        let m = self.m;
        let menus = self.menus();
        let Some((_, items)) = menus.into_iter().nth(index) else { return };
        let Some(title) = self.titles.get(index).copied() else { return };
        let row_h = m.p(22.0);
        let sep_h = m.p(11.0);
        let pad = m.p(5.0);
        let label_w = items.iter().map(|i| font::measure(Face::Regular, m.font, &i.label)).max().unwrap_or(0);
        let keys_w = items.iter().map(|i| font::measure(Face::Regular, m.font, &i.keys)).max().unwrap_or(0);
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
        self.menu = Some(OpenMenu { index, rect, surface: Surface::new(w, h, 0), shadow: Mask::shadow(w, h, if theme::glass() { glass::menu(&m) } else { m.f(7.0) }, blur, 80), items, rows, hover: None, fresh: false, tiles: false, jump: String::new(), jump_at: 0, jump_utf8: (0, 0) });
        self.redraw_menu();
        self.menubar_dirty = true;
    }

    fn dock_popup(&mut self, i: usize, items: Vec<Item>) {
        self.open_popup(items, self.mx as i32, self.my as i32);
        let (m, sw, top) = (self.m, self.screen.w, self.dock.y);
        let Some(slot) = self.dock_slots.get(i).copied() else { return };
        let gap = m.p(6.0);
        if let Some(menu) = &mut self.menu {
            let r = menu.rect;
            let x = (slot.x + slot.w / 2 - r.w / 2).clamp(gap, (sw - r.w - gap).max(gap));
            menu.rect = Rect::new(x, (slot.y.min(top) - r.h - gap).max(m.menu_h), r.w, r.h);
        }
        self.redraw_menu();
    }

    fn open_popup(&mut self, items: Vec<Item>, x: i32, y: i32) {
        self.dock_hover = None;
        self.update_tooltip();
        let m = self.m;
        let row_h = m.p(22.0);
        let sep_h = m.p(11.0);
        let pad = m.p(5.0);
        let label_w = items.iter().map(|i| font::measure(Face::Regular, m.font, &i.label)).max().unwrap_or(0);
        let keys_w = items.iter().map(|i| font::measure(Face::Regular, m.font, &i.keys)).max().unwrap_or(0);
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
        self.menu = Some(OpenMenu { index: usize::MAX, rect, surface: Surface::new(w, h, 0), shadow: Mask::shadow(w, h, if theme::glass() { glass::menu(&m) } else { m.f(7.0) }, blur, 80), items, rows, hover: None, fresh: false, tiles: false, jump: String::new(), jump_at: 0, jump_utf8: (0, 0) });
        self.redraw_menu();
    }

    fn open_sound(&mut self, items: Vec<Item>, anchor: Rect) {
        let m = self.m;
        let row_h = m.p(22.0);
        let sep_h = m.p(11.0);
        let pad = m.p(5.0);
        let w = m.p(270.0);
        let mut rows = Vec::new();
        let mut yy = pad;
        for it in &items {
            let h = if it.cmd == Cmd::Volume { m.p(52.0) } else if it.label.is_empty() { sep_h } else { row_h };
            rows.push(Rect::new(pad, yy, w - 2 * pad, h));
            yy += h;
        }
        let h = yy + pad;
        let x = (anchor.right() - w).min(self.screen.w - w - m.p(4.0)).max(0);
        let rect = Rect::new(x, m.menu_h + m.p(2.0), w, h);
        let blur = m.p(9.0);
        if let Some(old) = self.menu.take() {
            self.add_damage(old.rect.grow(2 * blur + m.p(4.0)));
        }
        self.menu = Some(OpenMenu { index: STATUS + 3, rect, surface: Surface::new(w, h, 0), shadow: Mask::shadow(w, h, m.f(12.0), blur, 80), items, rows, hover: None, fresh: true, tiles: false, jump: String::new(), jump_at: 0, jump_utf8: (0, 0) });
    }

    fn volume_track(m: &M, row: Rect) -> Rect {
        let y = row.y + m.p(36.0);
        let left = row.x + m.p(32.0);
        let right = row.right() - m.p(32.0);
        Rect::new(left, y - m.p(2.0), (right - left).max(m.p(40.0)), m.p(4.0).max(2))
    }

    fn sound_menu_hit(&self, x: i32, y: i32) -> Option<Rect> {
        let menu = self.menu.as_ref().filter(|mm| mm.index == STATUS + 3)?;
        let i = menu.items.iter().position(|it| it.cmd == Cmd::Volume)?;
        let row = menu.rows[i].offset(menu.rect.x, menu.rect.y);
        let track = Self::volume_track(&self.m, row);
        track.grow(self.m.p(10.0)).contains(x, y).then_some(track)
    }

    fn set_volume_from(&mut self, track: Rect, x: i32) {
        crate::sound::set_volume(ui::slider_value(track, x));
        self.redraw_menu();
        self.menubar_dirty = true;
    }

    fn redraw_menu(&mut self) {
        let m = self.m;
        let t = theme::get();
        let accent = prefs::accent();
        // A menu is a sheet of glass in this style, and the one thing it must not
        // be is a hole in the plate: the gathering happens out here, before the
        // menu's own surface is cleared, so what the plate holds is the desktop
        // and not the menu that was standing there a moment ago. It is gathered
        // by scene number for the same reason - an open menu has the desktop
        // behind it, not only the wallpaper.
        let ink = glass::ink();
        let glass_on = self.glass();
        let plate = match (&self.menu, glass_on) {
            (Some(menu), true) => Some((self.glass_plate(menu.rect, &ink, true), menu.rect)),
            _ => None,
        };
        let ink = if glass_on { Some(ink) } else { None };
        let Some(menu) = &mut self.menu else { return };
        if menu.tiles {
            draw_tiles(menu, &m, t, accent, plate.as_ref().map(|(p, r)| (p.as_ref(), *r)), ink.as_ref());
            let r = menu.rect.grow(2 * m.p(9.0) + m.p(4.0));
            self.layer_damage(Layer::Menu, r);
            return;
        }
        let s = &mut menu.surface;
        s.px.fill(0);
        let b = s.bounds();
        match &plate {
            Some((p, _)) => {
                glass::sheet(s, p, b, glass::menu(&m), &m, ink.as_ref().expect("glass"));
            }
            None => {
                s.rounded(b, m.f(7.0), solid(t.menu));
                s.rounded_border(b, m.f(7.0), 1.0, t.menu_border);
                if t.dark {
                    s.rounded_border(b.grow(-1), m.f(6.0), 1.0, rgba(255, 255, 255, 24));
                }
            }
        }
        let clip = s.bounds();
        // On a sheet of glass the palette's dim and faint greys (134 and 176 on
        // a light sheet that can be as dark as the window under it, 152 and 96
        // on a dark one) do not hold 4.5:1 against the mix the sheet comes out
        // as: a shortcut, a disabled item or a bold heading on the panel read
        // at 1.5-4:1 on the dark wallpapers. So the glyphs on a plate are black
        // at the light sheet's mix and white at the dark one's, opaque for the
        // label and translucent for the second and third rank - the same ink
        // the Spotlight capsule uses on its plate (out/glass.md, Contrast).
        // Dark ranks are 250 and 240 of 255, not 226 and 200: a dark sheet over
        // the Lagoon wallpaper comes out at (42,119,142), luminance 0.156, and
        // white at 226 on it reads at 4.2:1 (out/glass.md, Contrast).
        let (sheet_text, sheet_dim, sheet_faint) = if plate.is_some() {
            if t.dark { (rgb(255, 255, 255), with_alpha(rgb(255, 255, 255), 250), with_alpha(rgb(255, 255, 255), 240)) } else { (rgb(0, 0, 0), with_alpha(rgb(0, 0, 0), 214), with_alpha(rgb(0, 0, 0), 190)) }
        } else {
            (t.text, t.dim, t.faint)
        };
        let (asc, desc) = font::metrics(Face::Regular, m.font);
        for (i, (it, r)) in menu.items.iter().zip(&menu.rows).enumerate() {
            if it.label.is_empty() {
                s.fill(Rect::new(r.x + m.p(5.0), r.y + r.h / 2, r.w - m.p(10.0), 1), t.menu_sep);
                continue;
            }
            if it.cmd == Cmd::Volume {
                let sound = crate::sound::settings();
                let (ba, bd) = font::metrics(Face::Bold, m.font);
                font::draw(s, (r.x + m.p(18.0)) as f32, r.y + m.p(4.0) + (m.p(18.0) + ba - bd) / 2, Face::Bold, m.font, &it.label, sheet_text, clip);
                let track = Self::volume_track(&m, *r);
                let cy = (track.y + track.h / 2) as f32;
                art::speaker(s, (r.x + m.p(17.0)) as f32, cy, m.f(13.0), 0, false, sheet_dim, 0);
                art::speaker(s, (track.right() + m.p(16.0)) as f32, cy, m.f(13.0), 3, false, sheet_dim, sheet_dim);
                ui::slider(s, &m, track, if sound.muted { 0.0 } else { sound.volume }, None, !sound.muted);
                continue;
            }
            let hover = menu.hover == Some(i) && it.enabled;
            if hover {
                s.rounded(*r, m.f(if plate.is_some() { 8.0 } else { 4.0 }), accent);
            }
            let color = if hover {
                WHITE
            } else if it.enabled {
                sheet_text
            } else {
                sheet_faint
            };
            let base = r.y + (r.h + asc - desc) / 2;
            if menu.index == STATUS + 3 && it.cmd == Cmd::Nothing && it.label == "Output" {
                font::draw(s, (r.x + m.p(18.0)) as f32, base, Face::Bold, m.font, &it.label, sheet_dim, clip);
                continue;
            }
            if it.check {
                font::draw(s, (r.x + m.p(5.0)) as f32, base, Face::Regular, m.font, "✓", color, clip);
            }
            font::draw(s, (r.x + m.p(18.0)) as f32, base, Face::Regular, m.font, &it.label, color, clip);
            if !it.keys.is_empty() {
                let kw = font::measure(Face::Regular, m.font, &it.keys);
                font::draw(s, (r.right() - m.p(10.0) - kw) as f32, base, Face::Regular, m.font, &it.keys, if hover { WHITE } else { sheet_dim }, clip);
            }
        }
        let r = menu.rect.grow(2 * m.p(9.0) + m.p(4.0));
        self.layer_damage(Layer::Menu, r);
    }

    fn status_items(&self, k: usize) -> Vec<Item> {
        let layout = self.prefs.layout;
        match k {
            0 => {
                let mut v: Vec<Item> = LAYOUTS
                    .iter()
                    .map(|l| {
                        let mut it = item(l.name(), "", Cmd::Layout(l.index()), true);
                        it.check = *l == layout;
                        it
                    })
                    .collect();
                v.push(sep());
                v.push(item("Keyboard Settings…", "", Cmd::Pane(9), true));
                v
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
            3 => {
                let sound = crate::sound::settings();
                let (outputs, active) = crate::sound::outputs();
                let mut v = vec![item("Sound", "", Cmd::Volume, false), sep(), item("Output", "", Cmd::Nothing, false)];
                for o in &outputs {
                    let mut it = item(&o.name, "", Cmd::Output(o.key.clone()), true);
                    it.check = Some(o.id) == active;
                    v.push(it);
                }
                if outputs.is_empty() {
                    v.push(item("No sound output", "", Cmd::Nothing, false));
                    v.push(item("Plug in USB speakers or a headset", "", Cmd::Nothing, false));
                }
                v.push(sep());
                let mut mute = item("Mute", "", Cmd::Mute, true);
                mute.check = sound.muted;
                v.push(mute);
                v.push(item("Sound Settings…", "", Cmd::Pane(settings::PANE_SOUND), true));
                v
            }
            4 => {
                let on = self.bt_level == Some(true);
                let mut v = vec![item(if on { "Bluetooth: On" } else { "Bluetooth: Off" }, "", Cmd::Nothing, false), item(if on { "Turn Bluetooth Off" } else { "Turn Bluetooth On" }, "", Cmd::Bluetooth(!on), true)];
                let devices = self.user.map(|u| crate::bluetooth::devices(u.uid).unwrap_or_default()).unwrap_or_default();
                let paired: Vec<_> = devices.iter().filter(|d| d.paired).collect();
                if on && !paired.is_empty() {
                    v.push(sep());
                    v.push(item("Devices", "", Cmd::Nothing, false));
                    for d in paired {
                        let name = if d.name.is_empty() { d.addr.as_str() } else { d.name.as_str() };
                        let mut it = item(name, "", Cmd::BtDevice(d.addr.clone(), d.connected), !d.busy);
                        it.check = d.connected;
                        v.push(it);
                    }
                }
                v.push(sep());
                v.push(item("Bluetooth Settings…", "", Cmd::Pane(settings::PANE_BLUETOOTH), true));
                v
            }
            5 => {
                let n = self.vnc_viewers;
                let count = format!("{} viewer{} connected", n, if n == 1 { "" } else { "s" });
                vec![
                    item("Screen Sharing", "", Cmd::Nothing, false),
                    item(if n == 0 { "No viewers" } else { count.as_str() }, "", Cmd::Nothing, false),
                    sep(),
                    item("Screen Sharing Settings…", "", Cmd::Pane(settings::PANE_NETWORK), true),
                ]
            }
            _ => {
                let net = crate::wifi::status().ok().and_then(|s| s.network);
                let mut wifi = item(&format!("Wi-Fi\n{}", net.as_deref().unwrap_or("Not connected")), "", Cmd::Pane(0), true);
                wifi.check = net.is_some();
                let mut keyboard = item(&format!("Keyboard\n{}", layout.brief()), "", Cmd::Layout((layout.index() + 1) % LAYOUTS.len()), true);
                keyboard.check = layout != Layout::Us;
                let dark = theme::get().dark;
                let mut mode = item(&format!("Dark Mode\n{}", if dark { "On" } else { "Off" }), "", Cmd::Dark, true);
                mode.check = dark;
                let display = item(&format!("Display\n{} × {}", self.screen.w, self.screen.h), "", Cmd::Pane(7), true);
                let mut v = vec![wifi, keyboard, mode, display];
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
            let th = m.p(52.0);
            let tall = 2 * th + pad;
            let mut rows = Vec::new();
            let mut y = pad;
            for i in 0..items.len() {
                match i {
                    0 => rows.push(Rect::new(pad, pad, tw, tall / 2)),
                    1 => rows.push(Rect::new(pad, pad + tall / 2, tw, tall - tall / 2)),
                    2 => rows.push(Rect::new(2 * pad + tw, pad, tw, th)),
                    3 => rows.push(Rect::new(2 * pad + tw, 2 * pad + th, tw, th)),
                    _ => rows.push(Rect::new(pad, y, w - 2 * pad, th)),
                }
                y = rows.iter().map(|r| r.bottom()).max().unwrap_or(0) + pad;
            }
            let x = (self.screen.w - w - m.p(8.0)).max(0);
            let rect = Rect::new(x, m.menu_h + m.p(2.0), w, y);
            let blur = m.p(9.0);
            if let Some(old) = self.menu.take() {
                self.add_damage(old.rect.grow(2 * blur + m.p(4.0)));
            }
            self.menu = Some(OpenMenu { index: STATUS + k, rect, surface: Surface::new(w, y, 0), shadow: if theme::glass() { tiles_shadow(w, y, &tiles_of(&rows), glass::tile(&m), blur, 80) } else { Mask::shadow(w, y, m.f(16.0), blur, 80) }, items, rows, hover: None, fresh: true, tiles: true, jump: String::new(), jump_at: 0, jump_utf8: (0, 0) });
            crate::println!("desktop: Control Centre opened");
        } else if k == 3 {
            self.open_sound(items, anchor);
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

    /// The plate under Spotlight, gathered by the desktop (it is the desktop
    /// that can see what the capsule will hide), and the capsule redraw over
    /// it. The plate is keyed on the rectangle and the desktop's scene number,
    /// so typing on a still desktop blurs once and reuses; only a keystroke
    /// that changes the height of the box gathers a new one. Called before
    /// every publish of the layer, and nowhere else: the old style draws an
    /// opaque card and needs no backdrop at all.
    fn spot_paint(&mut self) {
        if !self.glass() || self.spot.is_none() {
            return;
        }
        let m = self.m;
        let at = self.spot.as_ref().map_or(Rect::default(), |sp| sp.rect);
        let ink = self.ink();
        let plate = self.glass_plate(at, &ink, true);
        if let Some(sp) = &mut self.spot {
            sp.set_backdrop(plate);
            sp.redraw(&m);
        }
    }

    fn pad_damage(&mut self) {
        let (r, fade) = match self.pad.as_mut().map(|lp| (lp.take_damage(), lp.take_fade())) {
            Some((None, false)) => return,
            Some((r, fade)) => (r, fade),
            None => {
                let full = Rect::new(0, 0, self.screen.w, self.screen.h);
                (Some(self.pad_out.as_ref().map_or(full, |lp| lp.reach())), false)
            }
        };
        if fade {
            self.pad_fade();
        }
        if let Some(r) = r {
            self.pad_area(r);
        }
    }

    fn pad_fade(&mut self) {
        if self.pad_plane().is_some() {
            self.planes_dirty = true;
        } else {
            self.add_damage(Rect::new(0, 0, self.screen.w, self.screen.h));
        }
    }

    fn pad_area(&mut self, r: Rect) {
        let Some(split) = self.pad_plane().and_then(|lp| lp.split()) else {
            self.add_damage(r);
            return;
        };
        if split && self.floated(Layer::Pad) {
            self.layer_damage(Layer::Pad, r);
        } else if !split && self.floated(Layer::PadBack) {
            self.layer_damage(Layer::PadBack, r);
        } else {
            self.planes_dirty = true;
        }
    }

    /// In glass the Apps view stands on two sheets, and each of them shows what is
    /// behind it, blurred. Nothing is gathered when the desktop has not moved
    /// since the last time: the plates are kept by place and by scene.
    fn pad_plates(&mut self, lp: &mut launchpad::Launchpad) {
        if !self.glass() {
            return;
        }
        let m = self.m;
        let at = launchpad::Launchpad::place(self.screen, &m);
        let ink = launchpad::Launchpad::ink();
        let pill = self.glass_plate(at.pill, &ink, true);
        let panel = self.glass_plate(at.panel, &ink, true);
        lp.set_plates(&m, pill, panel);
    }

    fn toggle_launchpad(&mut self) {
        // Opening Launchpad takes over the input: end any in-progress rename first.
        self.commit_desk_rename();
        if self.pad.is_some() {
            self.close_launchpad();
            return;
        }
        if !matches!(self.mode, Mode::Desktop) || self.user.is_none() {
            return;
        }
        self.close_menu();
        self.close_spotlight();
        let asked = timer::now();
        let m = self.m;
        let home = self.user.map(|u| u.home);
        let (icon, _) = self.prepare_pad();
        self.tick_shelf();
        if !shelf::watched() {
            shelf::recheck();
        }
        let back = self.pad_backdrop();
        let stock = shelf::ready(icon, home);
        let serial = stock.as_ref().map_or(0, |s| s.serial);
        let (level, kept) = match self.pad_out.take() {
            Some(lp) => (lp.level(), Some(lp)),
            None => (0.0, self.pad_kept.take()),
        };
        let desk = self.back.take();
        let mut lp = match kept {
            Some(k) if k.fits(&m, serial, self.screen.w, self.screen.h) => k,
            _ => launchpad::Launchpad::new(&m, back.clone(), stock.as_deref()),
        };
        let glass = self.glass();
        lp.whole = self.gpu && !glass && self.screen.area() >= WHOLE_AREA;
        self.pad_plates(&mut lp);
        lp.open(&m, back, level, desk.as_deref().filter(|_| !glass && !self.gpu && level <= 0.0 && !matches!(self.drag, Some(Drag::Move { .. }))));
        self.back = desk;
        if !lp.stocked() {
            crate::println!("launchpad: waiting for the apps to be prepared");
        }
        crate::println!("desktop: Launchpad opened {} dock {}", lp.layout_log(&m), self.dock.y);
        self.pad = Some(lp);
        self.pad_damage();
        self.menubar_dirty = true;
        self.pad_asked = Some((asked, timer::now() - asked));
    }

    fn prepare_pad(&mut self) -> (i32, i32) {
        let (icon, mini) = launchpad::sizes(&self.m);
        if matches!(self.mode, Mode::Desktop) && self.kiosk.is_none() {
            shelf::prepare(icon, mini, self.user.map(|u| u.home));
        }
        (icon, mini)
    }

    fn pad_backdrop(&mut self) -> alloc::sync::Arc<Surface> {
        // The glass view has no backdrop of its own - the desktop stays in sight -
        // so there it is a size and no pixels, and nothing is blurred for it.
        let glass = self.glass();
        if let Some(b) = self.pad_back.as_ref().filter(|b| b.w == self.screen.w && b.h == self.screen.h && b.px.is_empty() == glass) {
            return b.clone();
        }
        let b = alloc::sync::Arc::new(if glass { Surface { w: self.screen.w, h: self.screen.h, px: Vec::new() } } else { launchpad::backdrop(&self.walls.soft, self.screen.w, self.screen.h) });
        self.pad_back = Some(b.clone());
        // The Apps view's backdrop is a plate of a different kind - the desktop
        // as it was, frosted - and the old one is not the wallpaper any more.
        glass::drop_plates();
        if self.kiosk.is_none() {
            shelf::recipe(self.m, b.clone());
        }
        b
    }

    fn tick_shelf(&mut self) {
        let serial = shelf::serial();
        if serial != self.pad_serial {
            self.pad_serial = serial;
            if matches!(self.mode, Mode::Desktop) && self.user.is_some() {
                self.refresh_pinned();
            }
        }
        let stale = |lp: &Option<launchpad::Launchpad>| lp.as_ref().is_some_and(|lp| lp.serial() != serial);
        if serial != 0 && (stale(&self.pad_kept) || (self.pad_kept.is_none() && self.pad.is_none() && self.pad_out.is_none()))
            && let Some(mut lp) = shelf::take_spare(serial)
        {
            if self.gpu {
                lp.shed();
            }
            self.pad_kept = Some(lp);
        }
        if !stale(&self.pad) && !stale(&self.pad_kept) {
            return;
        }
        let m = self.m;
        let Some(stock) = shelf::ready(launchpad::sizes(&m).0, self.user.map(|u| u.home)) else { return };
        if stale(&self.pad) && self.pad.as_mut().is_some_and(|lp| lp.restock(&m, &stock)) {
            self.pad_damage();
        }
        if let Some(k) = self.pad_kept.as_mut().filter(|k| k.serial() != stock.serial) {
            k.restock(&m, &stock);
        }
    }

    fn tick_pad_out(&mut self, now: u64) {
        let Some(lp) = &mut self.pad_out else { return };
        lp.tick(now);
        let full = Rect::new(0, 0, self.screen.w, self.screen.h);
        let reach = lp.reach();
        let floats = lp.floats();
        if lp.gone() {
            let m = self.m;
            lp.reset(&m);
            if self.gpu {
                lp.shed();
            }
            self.pad_kept = self.pad_out.take();
            self.pad_planes_off = false;
            if floats && !self.gpu {
                self.add_damage(reach);
            } else if self.pad_in_base {
                self.add_damage(full);
            } else {
                self.planes_dirty = true;
            }
        } else if lp.whole {
            let r = lp.take_damage();
            lp.take_fade();
            self.pad_fade();
            if let Some(r) = r {
                self.pad_area(r);
            }
        } else {
            self.pad_area(reach);
        }
    }

    fn close_launchpad(&mut self) {
        let asked = timer::now();
        if let Some(mut lp) = self.pad.take() {
            if self.pad_out.is_none() && !self.gpu && !lp.floats() {
                let mut desk = reuse(&mut self.pad_desk, self.screen.w, self.screen.h, 0);
                let bands = bands(&[self.screen], crate::pool::online());
                {
                    let me = Shared(self as *const Desktop);
                    let out = Shared(&mut desk as *mut Surface as *const Surface);
                    crate::pool::parallel(bands.len(), &|i| unsafe { (*me.get()).compose(&mut *(out.get() as *mut Surface), bands[i], &planes::OVERLAYS) });
                }
                lp.hide(Some(&mut desk));
                self.pad_desk = desk;
            } else {
                lp.hide(None);
            }
            self.pad_out = Some(lp);
            self.clear_ghost();
            self.pad_damage();
            self.menubar_dirty = true;
            crate::println!("desktop: Launchpad closed");
            self.pad_asked = Some((asked, timer::now() - asked));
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
                self.launch_from_pad(l);
            }
        }
    }

    fn launch_from_pad(&mut self, l: launchpad::Launch) {
        match l {
            launchpad::Launch::App { path, window: true } => self.open_path(&path),
            launchpad::Launch::App { path, window: false } => {
                crate::println!("desktop: opening in a terminal");
                self.open_terminal(Some(&path));
            }
        }
    }

    fn toggle_spotlight(&mut self) {
        // Opening Spotlight takes over the input: end any in-progress rename first.
        self.commit_desk_rename();
        if self.spot.is_some() {
            self.close_spotlight();
            return;
        }
        if !matches!(self.mode, Mode::Desktop) {
            return;
        }
        self.close_menu();
        // Keys go to an open Launchpad before Spotlight (app_key), so Spotlight
        // opened over it would show a caret while the typing went to the
        // Launchpad's field. Spotlight replaces the Launchpad instead.
        if self.pad.is_some() {
            self.close_launchpad();
        }
        let screen = Rect::new(0, 0, self.screen.w, self.screen.h);
        self.spot = Some(spotlight::Spotlight::new(&self.m, screen, self.user.map(|u| u.home)));
        self.spot_paint();
        self.spot_damage();
        self.menubar_dirty = true;
        crate::println!("desktop: Spotlight opened");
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
            spotlight::Action::None => {
                self.spot_paint();
                self.spot_damage()
            }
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
            spotlight::Target::Installed(p) => self.open_path(&p),
            spotlight::Target::Pane(i) => self.open_settings(i),
            spotlight::Target::Folder(p) => self.open_files(&p),
            spotlight::Target::File(p, files::EntryKind::Image | files::EntryKind::Text) => self.open_files(&format!("view:{p}")),
            spotlight::Target::File(p, _) => self.open_files(&p),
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

/// The tiles of the Control Centre: the first two rows share one.
fn tiles_of(rows: &[Rect]) -> Vec<Rect> {
    let mut tiles: Vec<Rect> = Vec::new();
    for (i, r) in rows.iter().enumerate() {
        if i == 1 && !tiles.is_empty() {
            tiles[0] = tiles[0].union(r);
        } else {
            tiles.push(*r);
        }
    }
    tiles
}

/// One shadow for a set of tiles that stand on nothing, made when they open. The
/// same size and margins as [`Mask::shadow`] of a panel around them all.
fn tiles_shadow(w: i32, h: i32, tiles: &[Rect], radius: f32, blur: i32, strength: u32) -> Mask {
    let pad = blur * 2;
    let mut mask = Mask::new(w + 2 * pad, h + 2 * pad);
    for t in tiles {
        for y in 0..t.h {
            for x in 0..t.w {
                let cov = gfx::rounded_coverage(t.w, t.h, radius, x, y);
                mask.a[((y + t.y + pad) * mask.w + x + t.x + pad) as usize] = (cov * strength as f32) as u8;
            }
        }
    }
    mask.blur(blur);
    mask
}

fn draw_tiles(menu: &mut OpenMenu, m: &M, t: &theme::Palette, accent: u32, plate: Option<(&Surface, Rect)>, ink: Option<&glass::Ink>) {
    let s = &mut menu.surface;
    s.px.fill(0);
    let b = s.bounds();
    // The Centre stands on one plate of glass, gathered for the panel as a whole.
    // In glass the panel is laid first, then each module is a tile on it: the
    // module's own rounded shape, lighter or darker than the panel by a fixed
    // amount, ringed with a hairline - and its backdrop is the one plate, read
    // through the same mix as the panel, so the whole Centre costs one gather and
    // one blur, not one per module. The first cut of this drew the tiles with the
    // same sheet and the same ink as the panel, so they vanished into it; the
    // tile is the panel's pixel pulled toward white (dark) or black (light).
    let glass_on = matches!((plate, ink), (Some(_), Some(_)));
    if !glass_on {
        let panel = if t.dark { rgb(38, 38, 40) } else { rgb(232, 232, 235) };
        s.rounded(b, m.f(16.0), panel);
        s.rounded_border(b, m.f(16.0), 1.0, t.menu_border);
        if t.dark {
            s.rounded_border(b.grow(-1), m.f(15.0), 1.0, rgba(255, 255, 255, 26));
        }
    }
    let modules = tiles_of(&menu.rows);
    if !glass_on {
        // Classic: each module is a flat tile on the panel - a lighter fill in
        // light, a lighter one in dark, a soft shadow line under it and a
        // hairline edge. This is the old style's own drawing, kept here word
        // for word: the glass branch below used to replace both, which made the
        // Classic Control Centre lose its tiles (the ref picture showed them).
        let module = if t.dark { rgba(255, 255, 255, 26) } else { rgba(255, 255, 255, 190) };
        let edge = if t.dark { rgba(255, 255, 255, 18) } else { rgba(0, 0, 0, 14) };
        for r in &modules {
            s.rounded(r.offset(0, m.p(1.0)), m.f(12.0), rgba(0, 0, 0, if t.dark { 40 } else { 12 }));
            s.rounded(*r, m.f(12.0), module);
            s.rounded_border(*r, m.f(12.0), 1.0, edge);
        }
    }
    if let (Some((p, _)), Some(ink)) = (plate, ink) {
        let radius = glass::tile(m);
        // Every tile is a piece of glass of its own, straight on the desktop: no
        // slab behind them. The surface is clear in between.
        for r in &modules {
            // The plate is the panel's own size and the tiles are laid out in it.
            glass::sheet_over_part(s, p, *r, *r, radius, m, ink);
        }
    }
    // The module contents - disc, glyph, title and second line - go on top of the
    // tile in both styles. They used to be below a `return` in the glass branch,
    // which left every glass tile blank.
    // On a tile of glass the palette's dim grey does not hold: the light tile
    // comes out around 195 and (134,134,139) on it reads at 2:1, the dark tile
    // around 70 and (152,152,158) at 3:1, across all six wallpapers. So the
    // glass tile takes its ink from the plate's own mix, the way the Spotlight
    // capsule and the open menus do: black at the light sheet's mix with the
    // second line translucent, white at the dark one's (out/glass.md).
    let (title_ink, sub_ink) = if glass_on {
        if t.dark { (rgb(255, 255, 255), with_alpha(rgb(255, 255, 255), 226)) } else { (rgb(0, 0, 0), with_alpha(rgb(0, 0, 0), 214)) }
    } else {
        (t.text, t.dim)
    };
    let (sa, _) = font::metrics(Face::Regular, m.small);
    for (i, (it, r)) in menu.items.iter().zip(&menu.rows).enumerate() {
        if menu.hover == Some(i) && it.enabled {
            let lit = if i < 2 { r.grow(-m.p(4.0)) } else { *r };
            s.rounded(lit, m.f(if i < 2 { 8.0 } else { 12.0 }), if t.dark { rgba(255, 255, 255, 22) } else { rgba(0, 0, 0, 14) });
        }
        let d = m.f(28.0);
        let (cx, cy) = (r.x as f32 + m.f(12.0) + d / 2.0, r.y as f32 + r.h as f32 / 2.0);
        let disc = if it.check { accent } else if t.dark { rgb(84, 84, 88) } else { rgb(216, 216, 220) };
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
        let lx = cx + d / 2.0 + m.f(9.0);
        let inner = Rect::new(lx as i32, r.y, r.right() - lx as i32 - m.p(6.0), r.h);
        let base = r.y + r.h / 2 - m.p(2.0);
        font::draw(s, lx, base, Face::Bold, m.font, title, title_ink, inner);
        font::draw(s, lx, base + sa + m.p(3.0), Face::Regular, m.small, sub, sub_ink, inner);
    }
}

pub(super) fn solid(c: u32) -> u32 {
    let a = c >> 24;
    if a == 0 {
        return c;
    }
    let f = |shift: u32| ((((c >> shift) & 0xFF) * 255 + a / 2) / a).min(255) as u8;
    rgb(f(16), f(8), f(0))
}

fn draw_tile_preview(s: &mut Surface, m: &M, t: Rect, clip: Rect) {
    let rad = m.f(10.0);
    s.rounded_in(t, rad, rgba(255, 255, 255, 60), clip);
    s.rounded_border_in(t, rad, 1.0, rgba(0, 0, 0, 70), clip);
    s.rounded_border_in(t.grow(-1), rad - 1.0, 1.0, rgba(255, 255, 255, 150), clip);
}

fn cursor_of(c: &art::Cursors, kind: CursorKind) -> &art::Cursor {
    match kind {
        CursorKind::Arrow => &c.arrow,
        CursorKind::Ew => &c.ew,
        CursorKind::Ns => &c.ns,
        CursorKind::Nwse => &c.nwse,
        CursorKind::Nesw => &c.nesw,
        CursorKind::Cross => &c.arrow,
        CursorKind::Text => &c.text,
        CursorKind::Hand => &c.hand,
    }
}

/// The pointers an app can ask for, by the number in its window's style.
fn client_cursor(n: u8) -> CursorKind {
    match n {
        1 => CursorKind::Text,
        2 => CursorKind::Hand,
        3 => CursorKind::Ew,
        4 => CursorKind::Ns,
        5 => CursorKind::Nwse,
        6 => CursorKind::Nesw,
        _ => CursorKind::Arrow,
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

fn render_alert(a: &mut Alert, m: &M) {
    let t = theme::get();
    let s = &mut a.surface;
    s.px.fill(0);
    let b = s.bounds();
    s.rounded(b, m.f(12.0), solid(t.alert));
    s.rounded_border(b, m.f(12.0), 1.0, t.menu_border);
    let clip = s.bounds();
    let pad = m.p(16.0);
    let icon = m.p(56.0);
    art::mark(s, ((b.w - icon) / 2) as f32, pad as f32, icon as f32, if t.dark { art::Look::Dark } else { art::Look::Light });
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

fn password_dots(field: &str) -> String {
    field.chars().map(|_| '•').take(40).collect()
}

fn login_caret(m: &M, f: Rect, field: &str) -> Rect {
    let (asc, desc) = font::metrics(Face::Regular, m.font);
    let base = f.y + (f.h + asc - desc) / 2;
    let typed = if field.is_empty() { 0 } else { font::measure(Face::Bold, m.font, &password_dots(field)) + m.p(2.0) };
    let x = (f.x + m.p(12.0) + typed).min(f.right() - m.p(28.0));
    Rect::new(x, base - asc - m.p(1.0), m.p(1.5).max(1), asc + desc.max(0) + m.p(2.0))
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
                s.circle_in((r.x + r.w / 2) as f32, (r.y + r.h / 2) as f32, r.w as f32 / 2.0 + m.f(3.0), rgba(255, 255, 255, 160), clip);
            }
            let av = &l.avatars[i];
            let alpha_blit = |s: &mut Surface| s.blit(av, r.x, r.y, clip);
            alpha_blit(s);
            if !selected {
                s.circle_in((r.x + r.w / 2) as f32, (r.y + r.h / 2) as f32, r.w as f32 / 2.0, rgba(0, 0, 0, 70), clip);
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
        s.rounded_in(f, rad, rgba(255, 255, 255, 52), clip);
        s.rounded_border_in(f, rad, 1.0, rgba(255, 255, 255, 70), clip);
        let (asc, desc) = font::metrics(Face::Regular, m.font);
        let base = f.y + (f.h + asc - desc) / 2;
        let fclip = f.intersect(&clip);
        if l.field.is_empty() {
            let text = if l.wait_until != 0 { "Please wait" } else { "Enter Password" };
            draw_centered(s, f.x + f.w / 2, base, Face::Regular, m.font, text, rgba(255, 255, 255, 150), fclip);
        } else {
            let dots = password_dots(&l.field);
            font::draw(s, (f.x + m.p(12.0)) as f32, base, Face::Bold, m.font, &dots, WHITE, fclip);
            let ar = f.h as f32 / 2.0 - m.f(4.0);
            let (acx, acy) = ((f.right() - m.p(4.0)) as f32 - ar, (f.y + f.h / 2) as f32);
            s.circle_in(acx, acy, ar, rgba(255, 255, 255, 90), clip);
            let k = ar * 0.45;
            s.line_in(acx - k, acy, acx + k, acy, m.f(1.6), WHITE, clip);
            s.line_in(acx + k, acy, acx + k * 0.1, acy - k * 0.85, m.f(1.6), WHITE, clip);
            s.line_in(acx + k, acy, acx + k * 0.1, acy + k * 0.85, m.f(1.6), WHITE, clip);
        }
        if l.caret_on {
            s.fill(login_caret(m, f, &l.field).intersect(&fclip), WHITE);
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
        s.circle_in(pcx, pcy, r.w as f32 / 2.0, rgba(255, 255, 255, if l.pressed == Some(i) { 90 } else { 45 }), clip);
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
                s.line_in(qx, qy, p.0, p.1, lw, WHITE, clip);
            }
            prev = Some(p);
        }
        if i == 1 {
            s.line_in(pcx, pcy - ir * 1.15, pcx, pcy - ir * 0.15, lw, WHITE, clip);
        } else if let Some((px, py)) = prev {
            s.line_in(px, py, px + ir * 0.45, py - ir * 0.05, lw, WHITE, clip);
            s.line_in(px, py, px + ir * 0.05, py + ir * 0.45, lw, WHITE, clip);
        }
        let label = if i == 0 { "Restart" } else { "Shut Down" };
        draw_centered(s, r.x + r.w / 2, r.bottom() + m.p(18.0), Face::Regular, m.small, label, rgba(255, 255, 255, 220), clip);
    }
}

fn window_title(w: &Window) -> String {
    match &w.app {
        App::Client(c) => c.title.clone(),
    }
}

fn unified(w: &Window) -> bool {
    matches!(&w.app, App::Client(c) if c.full())
}

/// How far apart the three round buttons of a window stand.
fn light_step() -> f32 {
    if theme::glass() { 23.0 } else { 20.0 }
}

fn lights_origin(m: &M, unified: bool) -> (i32, i32) {
    if unified { (m.p(26.0), m.p(26.0)) } else { (m.p(14.0), m.title_h / 2) }
}

#[allow(clippy::too_many_arguments)]
pub fn chrome(s: &mut Surface, m: &M, title: &str, active: bool, hover: bool, pressed: Option<usize>, bar: Option<u32>, unified: bool) {
    let th = m.title_h;
    let w = s.w;
    if let Some(bg) = bar {
        s.fill(Rect::new(0, 0, w, th), bg);
        s.fill(Rect::new(0, th - 1, w, 1), gfx::mix(bg, rgb(0, 0, 0), if theme::get().dark { 90 } else { 26 }));
    }
    let colors = [(rgb(255, 95, 87), rgb(224, 68, 62)), (rgb(254, 188, 46), rgb(222, 161, 35)), (rgb(40, 200, 64), rgb(26, 171, 41))];
    let pal = theme::get();
    let (x0, cy) = lights_origin(m, unified);
    let cy = if unified { m.f(26.0) } else { cy as f32 + if th % 2 == 1 { 0.5 } else { 0.0 } };
    for (i, (fill, edge)) in colors.iter().enumerate() {
        let cx = x0 as f32 + m.f(light_step() * i as f32);
        let r = m.f(if theme::glass() { 7.0 } else { 6.0 });
        let (mut fill, mut edge) = if active || hover { (*fill, *edge) } else if pal.dark { (rgb(78, 78, 80), rgb(64, 64, 66)) } else { (rgb(214, 214, 216), rgb(194, 194, 197)) };
        if pressed == Some(i) {
            fill = gfx::mix(fill, rgb(0, 0, 0), 55);
            edge = gfx::mix(edge, rgb(0, 0, 0), 55);
        }
        if theme::glass() {
            s.circle(cx, cy, r, fill);
        } else {
            s.circle(cx, cy, r, edge);
            s.circle(cx, cy, r - m.f(0.6).max(0.6), fill);
        }
        if hover {
            let k = r * 0.46;
            let ink = [rgba(110, 4, 0, 230), rgba(146, 84, 0, 230), rgba(0, 98, 10, 230)][i];
            let lw = m.f(1.15).max(1.0);
            match i {
                0 => {
                    s.line(cx - k, cy - k, cx + k, cy + k, lw, ink);
                    s.line(cx - k, cy + k, cx + k, cy - k, lw, ink);
                }
                1 => s.line(cx - k * 1.2, cy, cx + k * 1.2, cy, lw, ink),
                _ => {
                    let clip = s.bounds();
                    gfx::fill_polygon(s, &[(cx - k, cy - k), (cx + k * 0.5, cy - k), (cx - k, cy + k * 0.5)], ink, clip);
                    gfx::fill_polygon(s, &[(cx + k, cy + k), (cx - k * 0.5, cy + k), (cx + k, cy - k * 0.5)], ink, clip);
                }
            }
        }
    }
    if !title.is_empty() {
        let clip = Rect::new(m.p(76.0), 0, w - m.p(152.0), th);
        let (asc, desc) = font::metrics(Face::Bold, m.font);
        let color = if active { pal.title_text } else { pal.title_text_off };
        let mut text = title.to_string();
        while font::measure(Face::Bold, m.font, &text) > clip.w && text.chars().count() > 2 {
            text.pop();
            text.pop();
            text.push('…');
        }
        if theme::glass() {
            // The title follows the buttons instead of standing in the middle.
            font::draw(s, m.f(84.0), (th + asc - desc) / 2, Face::Bold, m.font, &text, color, clip);
        } else {
            draw_centered(s, w / 2, (th + asc - desc) / 2, Face::Bold, m.font, &text, color, clip);
        }
    }
}

pub(super) fn reuse(old: &mut Surface, w: i32, h: i32, color: u32) -> Surface {
    let (w, h) = (w.max(1), h.max(1));
    let mut px = core::mem::take(&mut old.px);
    px.clear();
    px.resize((w * h) as usize, color);
    Surface { w, h, px }
}

fn draw_window(w: &mut Window, m: &M, active: bool, tab_bar: Option<(Rect, usize)>) {
    let s = &mut w.surface;
    let hover = w.hover;
    let pressed = w.pressed;
    let pal = theme::get();
    let bar = if active { pal.title } else { pal.title_off };
    match &mut w.app {
        App::Client(c) if c.bare => {
            c.draw(s, m);
            return;
        }
        App::Client(c) => {
            c.draw(s, m);
            let title = if c.titled() { c.title.clone() } else { String::new() };
            chrome(s, m, &title, active, hover, pressed, (!c.seamless()).then_some(bar), c.full());
        }
    }
    if let Some((bar, at)) = tab_bar {
        tabs::draw(s, m, bar, &w.tab_titles, at, active, w.tab_hover);
    }
    let b = s.bounds();
    s.rounded_border(b, m.radius, 1.0, if active { pal.edge } else { pal.edge_off });
    if pal.dark {
        s.rounded_border(b.grow(-1), m.radius - 1.0, 1.0, rgba(255, 255, 255, 30));
    }
}

fn shadow(m: &M, active: bool) -> Shadow {
    if active {
        Shadow::new(m.radius, &[(m.p(20.0), 105, m.p(14.0)), (m.p(3.0), 80, m.p(1.0))])
    } else {
        Shadow::new(m.radius, &[(m.p(12.0), 62, m.p(7.0)), (m.p(2.0), 55, m.p(1.0))])
    }
}

fn dock_icon_size(m: &M, p: &prefs::Prefs) -> i32 {
    (m.icon as f32 * (0.6 + 0.8 * p.dock_size)) as i32
}

fn magnified_size(m: &M, p: &prefs::Prefs, base: i32) -> i32 {
    ((base as f32 * (1.2 + 0.9 * p.magnify_size)).min(m.f(140.0)) as i32).max(base)
}

fn slot_icon(s: &Slot, size: i32) -> Option<Surface> {
    match s {
        Slot::Kind(Kind::Launchpad) => Some(art::launchpad_icon(size)),
        Slot::Kind(_) => Some(art::settings_icon(size)),
        Slot::App { path, title } => Some(art::app_icon_for(size, path, title)),
        Slot::Doc { name, folder: true, .. } => Some(desk_icon(files::EntryKind::Folder, name, size)),
        Slot::Doc { name, .. } => Some(desk_icon(files::kind_of(name), name, size)),
        Slot::Bin => None,
    }
}

fn dock_icons(slots: &[Slot], size: i32) -> Vec<Surface> {
    slots.iter().filter_map(|s| slot_icon(s, size)).chain([art::bin_icon(size, false), art::bin_icon(size, true)]).collect()
}

fn kept_icons(old: &[Slot], icons: Vec<Surface>, slots: &[Slot], size: i32) -> Vec<Surface> {
    let drawn: Vec<&Slot> = old.iter().filter(|s| !matches!(s, Slot::Bin)).collect();
    if icons.len() != drawn.len() + 2 {
        return dock_icons(slots, size);
    }
    let mut icons: Vec<Option<Surface>> = icons.into_iter().map(Some).collect();
    let bins: Vec<Surface> = icons.split_off(drawn.len()).into_iter().flatten().collect();
    slots
        .iter()
        .filter_map(|s| drawn.iter().position(|o| *o == s).and_then(|i| icons[i].take()).or_else(|| slot_icon(s, size)))
        .chain(bins)
        .collect()
}

fn desk_icon(kind: files::EntryKind, name: &str, size: i32) -> Surface {
    match kind {
        files::EntryKind::Drive => art::drive_icon(size, true),
        files::EntryKind::Folder => art::folder_icon(size),
        _ => bramble_draw::fileicons::file_icon(size, name),
    }
}

fn icon_key(kind: files::EntryKind, name: &str) -> (files::EntryKind, String) {
    let ext = match kind {
        files::EntryKind::Drive | files::EntryKind::Folder => String::new(),
        _ => name.rsplit_once('.').filter(|(stem, _)| !stem.is_empty()).map(|(_, e)| e.to_ascii_lowercase()).unwrap_or_default(),
    };
    (kind, ext)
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

fn drag_ghost(m: &M, count: usize, kind: files::EntryKind, name: &str) -> Ghost {
    let size = m.p(56.0);
    let mut s = Surface::new(size + m.p(12.0), size + m.p(12.0), 0);
    let clip = s.bounds();
    s.blit(&faded(&desk_icon(kind, name, size), 170), 0, m.p(12.0), clip);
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

/// The top of the Dock's panel: the Dock sits at the bottom of the screen with
/// `m.p(4.0)` to spare, its icons `dock_icon_size` tall and `m.p(6.0)` of padding
/// round them. The Apps view's sheet keeps clear of it, and the `Launchpad
/// opened` line names it beside the sheet.
pub(super) fn dock_top(screen: Rect, m: &M) -> i32 {
    screen.h - (dock_icon_size(m, &prefs::get()) + 2 * m.p(6.0)) - m.p(4.0)
}
