mod connect;
mod copier;
mod decoder;
mod disks;
mod files;
mod info;
mod picture;
mod progress;
mod slideshow;
mod tabs;
mod thumbs;
mod vfs;
mod viewer;

use std::fs;

pub use bramble_draw::metrics::M;
pub use bramble_draw::ui::{draw_centered, wrap};
pub use bramble_draw::{art, theme, ui};
use bramble_gui::sys::syscall;
use bramble_gui::window::{self, ALT, CMD, CTRL, Event, FULL, Key as WKey, Menu, MenuItem, SHIFT, Wake, Window};

use files::{EntryKind, Files, Request, View};
use gfx::{Face, Rect, Surface, font, rgb, rgba};
use ui::Key;

// Linux system-call numbers: the arm64 table, then the x86-64 one.
#[cfg(target_arch = "aarch64")]
const SYS_GETUID: u64 = 174;
#[cfg(target_arch = "x86_64")]
const SYS_GETUID: u64 = 102;
#[cfg(target_arch = "aarch64")]
const SYS_GETGID: u64 = 176;
#[cfg(target_arch = "x86_64")]
const SYS_GETGID: u64 = 104;

pub mod gfx {
    pub use bramble_draw::*;
}

pub mod timer {
    pub fn now() -> u64 {
        bramble_gui::sys::monotonic_us()
    }

    pub fn us_to_ticks(us: u64) -> u64 {
        us
    }
}

pub mod input {
    use std::sync::atomic::{AtomicU32, Ordering};

    pub const SHIFT: u32 = bramble_gui::window::SHIFT;
    pub const ALT: u32 = bramble_gui::window::ALT;
    pub const GUI: u32 = bramble_gui::window::CMD;

    static MODS: AtomicU32 = AtomicU32::new(0);

    pub fn modifiers() -> u32 {
        MODS.load(Ordering::Relaxed)
    }

    pub fn set(m: u32) {
        MODS.store(m, Ordering::Relaxed);
    }
}

pub mod clock {
    pub use bramble_draw::date::{MONTHS, civil};
}

pub mod prefs {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, Ordering};

    static ZONE: Mutex<Option<bramble_tz::Cache>> = Mutex::new(None);
    static H24: AtomicBool = AtomicBool::new(true);

    pub struct Prefs {
        pub clock_24h: bool,
    }

    pub fn get() -> Prefs {
        Prefs { clock_24h: H24.load(Ordering::Relaxed) }
    }

    pub fn accent() -> u32 {
        bramble_draw::theme::accent()
    }

    fn zone<R>(f: impl FnOnce(&mut bramble_tz::Cache) -> R) -> R {
        f(ZONE.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(bramble_tz::Cache::new))
    }

    pub fn local(t: u64) -> u64 {
        zone(|z| z.tz().local(t as i64).max(0) as u64)
    }

    pub fn load() -> bool {
        let text = std::fs::read_to_string("/proc/bramble/desktop").unwrap_or_default();
        let mut changed = false;
        for line in text.lines() {
            let Some((k, v)) = line.split_once('=') else { continue };
            match k {
                "dark" => changed |= bramble_draw::theme::set_dark(v == "1"),
                "accent" => {
                    if let Ok(c) = u32::from_str_radix(v, 16) {
                        let c = 0xFF00_0000 | c;
                        changed |= c != bramble_draw::theme::accent();
                        bramble_draw::theme::set_accent(c);
                    }
                }
                _ => {}
            }
        }
        changed |= zone(bramble_tz::Cache::refresh);
        let h24 = crate::vfs::ctl("files clock").trim() != "12";
        changed |= H24.swap(h24, Ordering::Relaxed) != h24;
        changed
    }
}

pub mod accounts {
    pub struct Account {
        pub name: String,
        pub uid: u32,
        pub gid: u32,
    }

    pub fn list() -> Vec<Account> {
        let mut out = Vec::new();
        for l in std::fs::read_to_string("/etc/passwd").unwrap_or_default().lines() {
            let f: Vec<&str> = l.split(':').collect();
            if f.len() >= 4 {
                out.push(Account { name: f[0].to_string(), uid: f[2].parse().unwrap_or(u32::MAX), gid: f[3].parse().unwrap_or(u32::MAX) });
            }
        }
        out
    }
}

pub mod block {
    pub use crate::vfs::Disk as Info;

    pub fn list() -> Vec<Info> {
        crate::vfs::disks()
    }
}

pub mod settings {
    pub const TOOLBAR: f32 = 52.0;
}

const FONT_DIR: &str = "/System/Library/Fonts/";
const FONTS: [&str; 4] = ["UI-Regular.ttf", "UI-Bold.ttf", "Mono-Regular.ttf", "Mono-Bold.ttf"];
const DESK_OPEN: u64 = 1038;
const BUSY_MS: i64 = 30;
const IDLE_MS: i64 = 1000;
const PREFS_US: u64 = 2_000_000;
const PROGRESS_US: u64 = 250_000;

const M_BACK: u32 = 0x11_0000;
const M_FORWARD: u32 = 0x11_0001;
const M_UP: u32 = 0x11_0002;
const M_BIN: u32 = 0x11_0003;
const M_PUT_BACK: u32 = 0x11_0004;
const M_DELETE: u32 = 0x11_0005;
const M_EMPTY: u32 = 0x11_0006;
const M_SLIDESHOW: u32 = 0x11_0007;
const M_RENAME: u32 = 0x11_0008;
const M_WALLPAPER: u32 = 0x11_0009;
const M_DOCUMENTS: u32 = 0x11_000A;
const M_DOWNLOADS: u32 = 0x11_000B;
const M_PICTURES: u32 = 0x11_000C;
const M_DISKS: u32 = 0x11_000D;
const M_LOOK: u32 = 0x11_000E;
const M_NEW_WINDOW: u32 = 0x11_000F;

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

fn key_of(k: WKey) -> Key {
    match k {
        WKey::Char(c) => Key::Char(c),
        WKey::Enter => Key::Enter,
        WKey::Back => Key::Back,
        WKey::Tab => Key::Tab,
        WKey::Esc => Key::Esc,
        WKey::Left => Key::Left,
        WKey::Right => Key::Right,
        WKey::Up => Key::Up,
        WKey::Down => Key::Down,
        WKey::Home => Key::Home,
        WKey::End => Key::End,
        WKey::PageUp => Key::PageUp,
        WKey::PageDown => Key::PageDown,
        WKey::Delete => Key::Delete,
    }
}

fn desk_open(url: &str) -> bool {
    syscall(DESK_OPEN, url.as_ptr() as u64, url.len() as u64, 0, 0) == 0
}

struct Alert {
    title: String,
    message: String,
    ok: &'static str,
    cancel: bool,
    then: Then,
    hits: Vec<(Rect, bool)>,
}

#[derive(Clone)]
enum Then {
    Nothing,
    Delete(Vec<String>),
    EmptyBin,
}

struct Popup {
    x: i32,
    y: i32,
    items: Vec<(String, u32, bool)>,
    hits: Vec<(Rect, u32)>,
}

struct Browse {
    tabs: Vec<Files>,
    cur: usize,
    tab_hover: Option<tabs::Hit>,
    alert: Option<Alert>,
    popup: Option<Popup>,
    dragging: bool,
    choices: Vec<String>,
    sheet: Option<Box<connect::Sheet>>,
    shown: String,
}

impl Browse {
    fn f(&mut self) -> &mut Files {
        &mut self.tabs[self.cur]
    }

    fn files(&self) -> &Files {
        &self.tabs[self.cur]
    }

    fn tabs_h(&self, m: &M) -> i32 {
        if self.tabs.len() > 1 { tabs::height(m) } else { 0 }
    }
}

enum Pane {
    Browse(Box<Browse>),
    Info(Box<info::Info>),
    Viewer(Box<viewer::Viewer>),
    Disks(Box<disks::Disks>),
    Show(Option<Box<slideshow::Show>>, Vec<String>, usize),
    Progress(Box<progress::Progress>),
}

struct Win {
    win: Window,
    pane: Pane,
    dirty: bool,
    active: bool,
}

struct App {
    wins: Vec<Win>,
    home: String,
    uid: u32,
    gid: u32,
    clip: Vec<String>,
    prefs_at: u64,
    focus: Option<u32>,
    dismissed: Vec<u64>,
    progress_at: u64,
}

fn metrics(w: &Window) -> M {
    M::scaled(w.scale)
}

impl App {
    fn index(&self, id: u32) -> Option<usize> {
        self.wins.iter().position(|w| w.win.id == id)
    }

    fn add(&mut self, title: &str, w: i32, h: i32, pane: Pane) -> Option<u32> {
        let win = match Window::open(title, w, h) {
            Ok(w) => w,
            Err(e) => {
                eprintln!("files: cannot open a window ({e})");
                return None;
            }
        };
        let id = win.id;
        if matches!(pane, Pane::Browse(_)) {
            win.accept_drops();
        }
        if matches!(pane, Pane::Browse(_) | Pane::Disks(_)) {
            win.set_style(FULL);
        }
        self.wins.push(Win { win, pane, dirty: true, active: true });
        self.focus = Some(id);
        Some(id)
    }

    fn browse(&mut self, path: &str) -> Option<u32> {
        let m = M::scaled(1.0);
        let f = Files::new(&m, path, &self.home, self.uid, self.gid);
        let at = f.path.clone();
        let title = f.title();
        let id = self.add(&title, 900, 560, Pane::Browse(Box::new(Browse { tabs: vec![f], cur: 0, tab_hover: None, alert: None, popup: None, dragging: false, choices: Vec::new(), sheet: None, shown: title.clone() })))?;
        println!("files: window {id} opened at {at}");
        Some(id)
    }

    fn request(&mut self, req: &str) {
        let req = req.trim();
        if let Some(p) = req.strip_prefix("look:") {
            self.quick_look(p, kind_at(p));
        } else if let Some(p) = req.strip_prefix("info:") {
            self.open_info(p, kind_at(p));
        } else if let Some(p) = req.strip_prefix("view:") {
            self.open_viewer(p, kind_at(p), false);
        } else if req == "disks:" {
            self.open_disks();
        } else if !req.is_empty() {
            let path = if req.starts_with('/') { req.to_string() } else { self.home.clone() };
            if std::fs::metadata(&path).is_ok_and(|m| !m.is_dir()) {
                let dir = files::parent_of(&path);
                if let Some(id) = self.browse(&dir)
                    && let Some(i) = self.index(id)
                    && let Pane::Browse(b) = &mut self.wins[i].pane
                {
                    b.f().reveal_path(&path);
                }
            } else {
                self.browse(&path);
            }
        }
    }

    fn open_viewer(&mut self, path: &str, kind: EntryKind, quick: bool) {
        if let Some(i) = self.wins.iter().position(|w| matches!(&w.pane, Pane::Viewer(v) if v.path == path)) {
            if quick {
                self.wins[i].win.close();
                self.wins.remove(i);
            }
            return;
        }
        let screen = Rect::new(0, 0, 1600, 1000);
        let mut v = viewer::Viewer::open(path, kind, screen);
        v.quick = quick;
        let (w, h) = match v.image_size().or_else(|| probe_size(path, kind)) {
            Some((iw, ih)) => {
                let k = (1000.0 / iw.max(1) as f32).min(640.0 / ih.max(1) as f32).min(1.0);
                (((iw as f32 * k) as i32).max(240), ((ih as f32 * k) as i32).max(160))
            }
            None => (640, 480),
        };
        let title = v.name.clone();
        if quick {
            println!("files: quick look {path}");
        }
        if let Some(id) = self.add(&title, w, h, Pane::Viewer(Box::new(v))) {
            println!("files: viewer {id} opened {path}");
        }
    }

    fn quick_look(&mut self, path: &str, kind: EntryKind) {
        self.open_viewer(path, kind, true);
    }

    fn open_info(&mut self, path: &str, kind: EntryKind) {
        if self.wins.iter().any(|w| matches!(&w.pane, Pane::Info(x) if x.path == path)) {
            return;
        }
        let x = info::Info::new(path, kind, self.uid);
        let m = M::scaled(1.0);
        let (w, h) = (info::Info::width(&m), x.height(&m));
        let title = x.title();
        if let Some(id) = self.add(&title, w, h, Pane::Info(Box::new(x))) {
            println!("files: info window {id} {w}x{h}");
        }
    }

    fn open_disks(&mut self) {
        if self.wins.iter().any(|w| matches!(w.pane, Pane::Disks(_))) {
            return;
        }
        self.add("Disk Utility", 700, 460, Pane::Disks(Box::new(disks::Disks::new())));
    }

    fn start_show(&mut self, from: u32, paths: Vec<String>, start: usize) {
        if paths.is_empty() {
            self.alert(from, "There are no pictures to show.", "Put some PNG, JPEG, BMP or GIF pictures in this folder, then start the slideshow again.");
            return;
        }
        if self.wins.iter().any(|w| matches!(w.pane, Pane::Show(..))) {
            return;
        }
        println!("files: slideshow of {} pictures from {}", paths.len(), start.min(paths.len() - 1) + 1);
        self.add("Slideshow", 8000, 8000, Pane::Show(None, paths, start));
    }

    fn alert(&mut self, id: u32, title: &str, message: &str) {
        self.ask(id, title, message, "OK", false, Then::Nothing);
    }

    fn ask(&mut self, id: u32, title: &str, message: &str, ok: &'static str, cancel: bool, then: Then) {
        let target = self.index(id).filter(|&i| matches!(self.wins[i].pane, Pane::Browse(_))).or_else(|| self.wins.iter().position(|w| matches!(w.pane, Pane::Browse(_))));
        let Some(i) = target else {
            eprintln!("files: {title} {message}");
            return;
        };
        if let Pane::Browse(b) = &mut self.wins[i].pane {
            b.alert = Some(Alert { title: title.to_string(), message: message.to_string(), ok, cancel, then, hits: Vec::new() });
            self.wins[i].dirty = true;
        }
    }

    fn requests(&mut self) {
        let mut all = Vec::new();
        for w in &mut self.wins {
            if let Pane::Browse(b) = &mut w.pane {
                for f in &mut b.tabs {
                    for r in f.take_requests() {
                        all.push((w.win.id, r));
                    }
                }
            }
        }
        for (id, r) in all {
            match r {
                Request::Open(path, kind) => {
                    if !desk_open(&format!("open:{path}")) && matches!(kind, EntryKind::Image | EntryKind::Text) {
                        self.open_viewer(&path, kind, false);
                    }
                }
                Request::Delete(paths) => {
                    let title = if paths.len() == 1 { format!("Are you sure you want to delete “{}”?", picture::file_name(&paths[0])) } else { format!("Are you sure you want to delete these {} items?", paths.len()) };
                    self.ask(id, &title, "This can't be undone.", "Delete", true, Then::Delete(paths));
                }
                Request::DeleteNow(paths) => {
                    let title = if paths.len() == 1 { format!("“{}” will be deleted immediately.", picture::file_name(&paths[0])) } else { format!("These {} items will be deleted immediately.", paths.len()) };
                    self.ask(id, &title, "They are on another disk, so they can't go in the Bin. This can't be undone.", "Delete", true, Then::Delete(paths));
                }
                Request::EmptyBin => self.ask_empty(id),
                Request::QuickLook(path, kind) => self.quick_look(&path, kind),
                Request::Slideshow(paths, start) => self.start_show(id, paths, start),
                Request::Alert(title, message) => self.alert(id, &title, &message),
                Request::Activity => {}
                Request::Mount(addr, creds) => {
                    if let Some(i) = self.index(id)
                        && let Pane::Browse(b) = &mut self.wins[i].pane
                        && b.sheet.is_none()
                    {
                        let (sheet, o) = connect::Sheet::open(addr, creds);
                        b.sheet = Some(Box::new(sheet));
                        self.sheet_outcome(i, o);
                    }
                }
                Request::ConnectAs(addr, creds) => {
                    if let Some(i) = self.index(id)
                        && let Pane::Browse(b) = &mut self.wins[i].pane
                        && b.sheet.is_none()
                    {
                        b.sheet = Some(Box::new(connect::Sheet::login(addr, creds)));
                    }
                }
                Request::ConnectServer => {
                    if let Some(i) = self.index(id)
                        && let Pane::Browse(b) = &mut self.wins[i].pane
                        && b.sheet.is_none()
                    {
                        b.alert = None;
                        b.sheet = Some(Box::new(connect::Sheet::connect(None)));
                    }
                }
            }
            if let Some(i) = self.index(id) {
                self.wins[i].dirty = true;
            }
        }
    }

    fn sheet_outcome(&mut self, i: usize, o: connect::Outcome) {
        let Pane::Browse(b) = &mut self.wins[i].pane else { return };
        match o {
            connect::Outcome::None => return,
            connect::Outcome::Redraw => {}
            connect::Outcome::Close => b.sheet = None,
            connect::Outcome::Mounted(points) => {
                b.sheet = None;
                if let Some(p) = points.first() {
                    b.f().go(p, true);
                }
            }
            connect::Outcome::Browse => {
                b.sheet = None;
                b.f().go(connect::NET, true);
            }
            connect::Outcome::Login(login) => {
                b.sheet = None;
                for f in &mut b.tabs {
                    f.set_login(&login);
                }
            }
        }
        self.wins[i].dirty = true;
    }

    fn ask_empty(&mut self, id: u32) {
        let n = Files::bin_count(&self.home);
        if n == 0 {
            return;
        }
        let title = if n == 1 { "Are you sure you want to permanently erase the item in the Bin?".to_string() } else { format!("Are you sure you want to permanently erase the {n} items in the Bin?") };
        self.ask(id, &title, "This can't be undone.", "Empty Bin", true, Then::EmptyBin);
    }

    fn answer(&mut self, i: usize, ok: bool) {
        self.wins[i].dirty = true;
        let Pane::Browse(b) = &mut self.wins[i].pane else { return };
        let Some(a) = b.alert.take() else { return };
        if !ok {
            return;
        }
        match a.then {
            Then::Nothing => {}
            Then::Delete(paths) => b.f().delete(&paths),
            Then::EmptyBin => b.f().empty_bin(),
        }
    }

    fn browser(&mut self, i: usize) -> Option<&mut Browse> {
        match &mut self.wins.get_mut(i)?.pane {
            Pane::Browse(b) => Some(b),
            _ => None,
        }
    }

    fn command(&mut self, i: usize, c: Cmd) {
        let id = self.wins[i].win.id;
        let (home, uid, gid) = (self.home.clone(), self.uid, self.gid);
        let clip = self.clip.clone();
        self.wins[i].dirty = true;
        let Some(b) = self.browser(i) else { return };
        let path = b.files().path.clone();
        let entries = b.files().selected_entries();
        let one = b.files().selected_entry().map(|e| (e.path.clone(), e.kind));
        match c {
            Cmd::NewWindow => {
                self.browse(&path);
            }
            Cmd::NewTab => {
                if b.tabs.len() < tabs::MAX {
                    let f = Files::new(&M::scaled(1.0), &path, &home, uid, gid);
                    println!("files: tab {} opened at {path}", b.tabs.len() + 1);
                    b.tabs.insert(b.cur + 1, f);
                    b.cur += 1;
                }
            }
            Cmd::CloseTab => {
                if b.tabs.len() > 1 {
                    b.tabs.remove(b.cur);
                    b.cur = b.cur.min(b.tabs.len() - 1);
                    println!("files: tab {} shown", b.cur + 1);
                } else {
                    self.close(i);
                }
            }
            Cmd::StepTab(d) => {
                let n = b.tabs.len() as i32;
                if n > 1 {
                    b.cur = (b.cur as i32 + d).rem_euclid(n) as usize;
                    println!("files: tab {} shown", b.cur + 1);
                }
            }
            Cmd::NewFolder => b.f().new_folder(),
            Cmd::Open => b.f().open_selected(),
            Cmd::Rename => b.f().start_rename(),
            Cmd::Delete => b.f().ask_delete(),
            Cmd::MoveToBin => b.f().trash_selected(),
            Cmd::PutBack => b.f().put_back_selected(),
            Cmd::EmptyBin => self.ask_empty(id),
            Cmd::Eject => {
                if let Some(v) = b.files().can_eject() {
                    b.f().eject(v);
                }
            }
            Cmd::GetInfo if b.files().in_network() => {}
            Cmd::Copy if b.files().in_network() => {}
            Cmd::GetInfo => {
                let mut items: Vec<(String, EntryKind)> = entries.into_iter().take(10).collect();
                if items.is_empty() {
                    items.push((path, EntryKind::Folder));
                }
                for (p, k) in items {
                    self.open_info(&p, k);
                }
            }
            Cmd::QuickLook => {
                if let Some((p, k)) = one.filter(|e| !matches!(e.1, EntryKind::Folder | EntryKind::Drive)) {
                    self.quick_look(&p, k);
                }
            }
            Cmd::Copy => {
                let sel: Vec<String> = entries.into_iter().map(|e| e.0).collect();
                if !sel.is_empty() {
                    self.clip = sel;
                }
            }
            Cmd::Paste => {
                if !clip.is_empty() {
                    b.f().paste(&clip);
                }
            }
            Cmd::SelectAll => b.f().select_all(),
            Cmd::View(v) => b.f().set_view(v),
            Cmd::Slideshow => {
                let (paths, start) = b.files().pictures();
                self.start_show(id, paths, start);
            }
            Cmd::Wallpaper => {
                if let Some((p, EntryKind::Image)) = one {
                    vfs::ctl(&format!("files wallpaper {p}"));
                }
            }
            Cmd::Back => b.f().go_back(),
            Cmd::Forward => b.f().go_forward(),
            Cmd::Up => b.f().go_up(),
            Cmd::Home => b.f().go_home(),
            Cmd::Computer => b.f().go("/", true),
            Cmd::Named(n) => b.f().go_named(n),
            Cmd::Bin => {
                let bin = b.files().bin();
                b.f().go(&bin, true);
            }
            Cmd::Disks => self.open_disks(),
            Cmd::ConnectServer => {
                if b.sheet.is_none() {
                    b.alert = None;
                    b.sheet = Some(Box::new(connect::Sheet::connect(None)));
                }
            }
            Cmd::Network => b.f().go(connect::NET, true),
            Cmd::OpenWith(n, always) => {
                let Some(app) = b.choices.get(n).cloned() else { return };
                for (p, k) in entries {
                    if matches!(k, EntryKind::Folder | EntryKind::Drive) {
                        continue;
                    }
                    if always {
                        let e = p.rsplit_once('.').map_or(String::new(), |(_, e)| e.to_ascii_lowercase());
                        vfs::ctl(&format!("files always {e}\t{app}"));
                    }
                    if app.is_empty() {
                        self.open_viewer(&p, k, false);
                    } else {
                        desk_open(&format!("open:{p}\t{app}"));
                    }
                }
            }
        }
    }

    fn close(&mut self, i: usize) {
        if matches!(self.wins[i].pane, Pane::Progress(_)) {
            self.dismissed = copier::live().iter().map(|o| o.id).collect();
            println!("files: copy window closed");
        }
        self.wins[i].win.close();
        if let Pane::Show(..) = self.wins[i].pane {
            println!("files: slideshow ended");
        }
        self.wins.remove(i);
    }

    fn browse_key(&mut self, i: usize, k: WKey, mods: u32) {
        let cmd = mods & CMD != 0;
        if let Pane::Browse(b) = &mut self.wins[i].pane {
            if let Some(sh) = &mut b.sheet {
                let o = if cmd {
                    match k {
                        WKey::Char('v') => sh.paste(&window::clipboard()),
                        WKey::Char('.') => sh.key(Key::Esc),
                        _ => connect::Outcome::None,
                    }
                } else {
                    sh.key(key_of(k))
                };
                return self.sheet_outcome(i, o);
            }
            if b.alert.is_some() {
                match k {
                    WKey::Enter => self.answer(i, true),
                    WKey::Esc => self.answer(i, false),
                    _ => {}
                }
                return;
            }
            if b.popup.take().is_some() {
                self.wins[i].dirty = true;
                if k == WKey::Esc {
                    return;
                }
            }
        }
        if k == WKey::Tab && mods & CTRL != 0 {
            self.command(i, Cmd::StepTab(if mods & SHIFT != 0 { -1 } else { 1 }));
            return;
        }
        if cmd {
            let c = match k {
                WKey::Char(c) => c,
                WKey::Up => '↑',
                WKey::Down => '↓',
                WKey::Back | WKey::Delete => '⌫',
                _ => return,
            };
            let run = match c {
                'n' => Cmd::NewWindow,
                'N' => Cmd::NewFolder,
                't' => Cmd::NewTab,
                'w' => Cmd::CloseTab,
                'o' | '↓' => Cmd::Open,
                '↑' => Cmd::Up,
                '[' => Cmd::Back,
                ']' => Cmd::Forward,
                '{' => Cmd::StepTab(-1),
                '}' => Cmd::StepTab(1),
                '⌫' if mods & SHIFT != 0 => Cmd::EmptyBin,
                '⌫' if mods & ALT != 0 => Cmd::Delete,
                '⌫' => Cmd::MoveToBin,
                'e' => Cmd::Eject,
                'i' => Cmd::GetInfo,
                'y' => Cmd::Slideshow,
                '1' => Cmd::View(View::Icons),
                '2' => Cmd::View(View::List),
                '3' => Cmd::View(View::Gallery),
                'H' => Cmd::Home,
                'C' => Cmd::Computer,
                'c' => Cmd::Copy,
                'v' => Cmd::Paste,
                'a' => Cmd::SelectAll,
                'k' => Cmd::ConnectServer,
                'K' => Cmd::Network,
                _ => return,
            };
            self.command(i, run);
            return;
        }
        let w = &mut self.wins[i];
        let m = metrics(&w.win);
        if let Pane::Browse(b) = &mut w.pane
            && b.f().key(&m, key_of(k))
        {
            w.dirty = true;
        }
    }

    fn key(&mut self, i: usize, k: WKey, mods: u32) {
        let m = metrics(&self.wins[i].win);
        let now = timer::now();
        let close = match &mut self.wins[i].pane {
            Pane::Browse(_) => return self.browse_key(i, k, mods),
            Pane::Info(_) => k == WKey::Esc || (mods & CMD != 0 && k == WKey::Char('w')),
            Pane::Viewer(v) => {
                if (v.quick && matches!(k, WKey::Esc | WKey::Char(' '))) || (mods & CMD != 0 && k == WKey::Char('w')) {
                    true
                } else {
                    let title = v.name.clone();
                    let changed = v.key(&m, key_of(k));
                    let name = v.name.clone();
                    if changed && name != title {
                        self.wins[i].win.set_title(&name);
                    }
                    self.wins[i].dirty |= changed;
                    false
                }
            }
            Pane::Disks(d) => {
                let a = d.key(key_of(k));
                return self.disks_action(i, a);
            }
            Pane::Show(Some(sh), ..) => {
                if mods & CMD != 0 && matches!(k, WKey::Char('w' | '.' | 'y')) {
                    true
                } else {
                    match sh.key(&m, key_of(k), now) {
                        slideshow::Action::Close => true,
                        slideshow::Action::Redraw => {
                            self.wins[i].dirty = true;
                            false
                        }
                        slideshow::Action::None => false,
                    }
                }
            }
            Pane::Show(None, ..) => k == WKey::Esc,
            Pane::Progress(_) => mods & CMD != 0 && k == WKey::Char('w'),
        };
        if close {
            self.close(i);
        }
    }

    fn disks_action(&mut self, i: usize, a: disks::Action) {
        match a {
            disks::Action::None => {}
            disks::Action::Redraw => self.wins[i].dirty = true,
            disks::Action::FirstAid(vol, name) => {
                let r = vfs::with(|fs| fs.first_aid(vol)).unwrap_or_else(|| Err(String::from("the disks are busy; try again")));
                let text = match r {
                    Ok(s) if s == "checking" || s == "already checking" => format!("First Aid is checking “{name}”…"),
                    Ok(s) => format!("First Aid on “{name}”: {s}"),
                    Err(e) => format!("First Aid found a problem: {e}"),
                };
                if let Pane::Disks(d) = &mut self.wins[i].pane {
                    d.status = text;
                    d.refresh(u64::MAX);
                }
                self.wins[i].dirty = true;
            }
            disks::Action::Eject(vol) => {
                if let Err(e) = vfs::with(|fs| fs.eject(vol)).unwrap_or(Err(vfs::Error::Busy))
                    && let Pane::Disks(d) = &mut self.wins[i].pane
                {
                    d.status = format!("The disk couldn't be ejected because {}.", files::why(e));
                }
                self.wins[i].dirty = true;
            }
            disks::Action::Open(path) => {
                self.browse(&path);
            }
        }
    }

    fn context(&mut self, i: usize, x: i32, y: i32) {
        let m = metrics(&self.wins[i].win);
        let clip = !self.clip.is_empty();
        let home = self.home.clone();
        let Pane::Browse(b) = &mut self.wins[i].pane else { return };
        let th = b.tabs_h(&m);
        b.f().tabs_h = th;
        let target = b.f().context(&m, x, y);
        let f = b.files();
        let one = f.selected_entry().map(|e| e.kind);
        let sel = f.selected_entry().map(|e| (e.path.clone(), e.kind));
        let in_bin = f.in_bin();
        let in_net = f.in_network();
        let bin_full = Files::bin_count(&home) > 0;
        let it = |l: &str, id: u32, on: bool| (l.to_string(), id, on);
        let items: Vec<(String, u32, bool)> = match target {
            files::ContextTarget::None => return,
            files::ContextTarget::Items if in_net => vec![it("Open", 'o' as u32, true)],
            files::ContextTarget::Folder if in_net => vec![it("Connect to Server…", 'k' as u32, true)],
            files::ContextTarget::Drive(name) => vec![it("Open", 'o' as u32, true), it(&format!("Eject “{name}”"), 'e' as u32, true)],
            files::ContextTarget::Folder if in_bin => vec![it("Empty Bin", M_EMPTY, bin_full)],
            files::ContextTarget::Folder => vec![
                it("New Folder", 'N' as u32, true),
                it("Get Info", 'i' as u32, true),
                it(if clip { "Paste Items" } else { "Paste" }, 'v' as u32, clip),
                it("View as Icons", '1' as u32, true),
                it("View as List", '2' as u32, true),
                it("View as Gallery", '3' as u32, true),
            ],
            files::ContextTarget::Items => {
                let mut v = vec![it("Open", 'o' as u32, true)];
                b.choices.clear();
                if let Some((path, kind)) = sel.as_ref().filter(|e| !matches!(e.1, EntryKind::Folder | EntryKind::Drive)) {
                    let always = input::modifiers() & ALT != 0;
                    let mut choices: Vec<(String, String, bool)> =
                        vfs::ctl(&format!("files apps {path}")).lines().filter_map(|l| l.split_once('\t').map(|(p, r)| (p.to_string(), r.rsplit_once('\t').map_or(r, |x| x.0).to_string(), r.ends_with("\t1")))).collect();
                    if matches!(kind, EntryKind::Image | EntryKind::Text) {
                        let none = !choices.iter().any(|c| c.2);
                        choices.insert(choices.iter().take_while(|c| c.2).count(), (String::new(), String::from("Viewer"), none));
                    }
                    for (n, (p, title, def)) in choices.iter().enumerate().take(12) {
                        let mark = if *def { " (default)" } else { "" };
                        let label = if always { format!("Always Open With {title}{mark}") } else { format!("Open With {title}{mark}") };
                        v.push((label, 0x12_0000 + n as u32 + if always { 0x100 } else { 0 }, true));
                        b.choices.push(p.clone());
                    }
                }
                if one.is_some_and(|k| k != EntryKind::Drive) {
                    v.push(it("Rename", M_RENAME, true));
                }
                v.push(it("Get Info", 'i' as u32, true));
                v.push(it("Quick Look", M_LOOK, sel.as_ref().is_some_and(|e| !matches!(e.1, EntryKind::Folder | EntryKind::Drive))));
                v.push(it("Copy", 'c' as u32, true));
                if in_bin {
                    v.push(it("Put Back", M_PUT_BACK, true));
                    v.push(it("Delete Immediately…", M_DELETE, true));
                } else {
                    v.push(it("Move to Bin", '⌫' as u32, one != Some(EntryKind::Drive)));
                }
                if one == Some(EntryKind::Image) {
                    v.push(it("Start Slideshow", M_SLIDESHOW, true));
                    v.push(it("Set as Wallpaper", M_WALLPAPER, true));
                }
                if one == Some(EntryKind::Drive) {
                    v.push(it("Eject", 'e' as u32, true));
                }
                v
            }
        };
        b.popup = Some(Popup { x, y, items, hits: Vec::new() });
        self.wins[i].dirty = true;
    }

    fn menu(&mut self, i: usize, id: u32) {
        let run = match id {
            M_BACK => Cmd::Back,
            M_FORWARD => Cmd::Forward,
            M_UP => Cmd::Up,
            M_BIN => Cmd::Bin,
            M_PUT_BACK => Cmd::PutBack,
            M_DELETE => Cmd::Delete,
            M_EMPTY => Cmd::EmptyBin,
            M_SLIDESHOW => Cmd::Slideshow,
            M_RENAME => Cmd::Rename,
            M_WALLPAPER => Cmd::Wallpaper,
            M_DOCUMENTS => Cmd::Named("Documents"),
            M_DOWNLOADS => Cmd::Named("Downloads"),
            M_PICTURES => Cmd::Named("Pictures"),
            M_DISKS => Cmd::Disks,
            M_LOOK => Cmd::QuickLook,
            M_NEW_WINDOW => Cmd::NewWindow,
            n if (0x12_0000..0x12_0200).contains(&n) => Cmd::OpenWith((n & 0xFF) as usize, n & 0x100 != 0),
            n if n == '⌫' as u32 => Cmd::MoveToBin,
            c => {
                if let Some(ch) = char::from_u32(c) {
                    let mods = if ch.is_uppercase() { CMD | SHIFT } else { CMD };
                    if matches!(self.wins[i].pane, Pane::Browse(_)) {
                        self.browse_key(i, WKey::Char(ch), mods);
                    } else {
                        self.key(i, WKey::Char(ch), mods);
                    }
                }
                return;
            }
        };
        self.command(i, run);
    }

    fn event(&mut self, id: u32, e: Event) {
        if let Event::Open = e {
            while let Some(p) = window::opened() {
                self.request(&p);
            }
            return;
        }
        let Some(i) = self.index(id) else { return };
        self.wins[i].win.apply(&e);
        let m = metrics(&self.wins[i].win);
        match e {
            Event::Resize { w, h, .. } => {
                self.wins[i].dirty = true;
                if let Pane::Show(show, paths, start) = &mut self.wins[i].pane {
                    let at = show.as_ref().map_or(*start, |s| s.index());
                    *show = Some(Box::new(slideshow::Show::new(&m, paths.clone(), at, w, h, timer::now())));
                }
            }
            Event::Close => self.close(i),
            Event::Focus(on) => {
                self.wins[i].active = on;
                self.wins[i].dirty = true;
                if on {
                    self.focus = Some(id);
                }
            }
            Event::Key { key, mods } => {
                input::set(mods);
                self.key(i, key, mods);
            }
            Event::Menu(n) => self.menu(i, n),
            Event::Down { x, y, button, clicks, mods } => {
                input::set(mods);
                self.down(i, x, y, button, clicks);
            }
            Event::Move { x, y, held } => {
                if held {
                    self.drag(i, x, y);
                } else if let sw = self.wins[i].win.screen.w
                    && let Pane::Browse(b) = &mut self.wins[i].pane
                {
                    let bar = tabs_bar(&m, b, sw);
                    let hover = bar.and_then(|r| tabs::hit(&m, r, b.tabs.len(), x, y));
                    if hover != b.tab_hover {
                        b.tab_hover = hover;
                        self.wins[i].dirty = true;
                    }
                } else if let Pane::Show(Some(sh), ..) = &mut self.wins[i].pane
                    && sh.poke(&m, timer::now())
                {
                    self.wins[i].dirty = true;
                }
            }
            Event::Up { mods, .. } => {
                input::set(mods);
                if let Pane::Browse(b) = &mut self.wins[i].pane {
                    b.dragging = false;
                    if b.f().release(&m) {
                        self.wins[i].dirty = true;
                    }
                }
            }
            Event::Wheel { dy, .. } => {
                let changed = match &mut self.wins[i].pane {
                    Pane::Browse(b) => b.f().wheel(&m, dy),
                    Pane::Viewer(v) => v.wheel(&m, dy),
                    _ => false,
                };
                self.wins[i].dirty |= changed;
            }
            Event::Drop { x, y, count } => {
                let mut paths = Vec::new();
                for _ in 0..count {
                    match window::opened() {
                        Some(p) => paths.push(p),
                        None => break,
                    }
                }
                if let Pane::Browse(b) = &mut self.wins[i].pane
                    && !paths.is_empty()
                {
                    let f = b.f();
                    let dest = f.folder_at(&m, x, y).unwrap_or_else(|| f.path.clone());
                    f.drop_into(&paths, &dest);
                    self.wins[i].dirty = true;
                }
            }
            Event::Open => {}
        }
    }

    fn down(&mut self, i: usize, x: i32, y: i32, button: u8, clicks: u8) {
        let m = metrics(&self.wins[i].win);
        let now = timer::now();
        let sw = self.wins[i].win.screen.w;
        match &mut self.wins[i].pane {
            Pane::Browse(b) => {
                if let Some(sh) = &mut b.sheet {
                    if button == 2 {
                        return;
                    }
                    let o = sh.click(x, y, clicks >= 2);
                    return self.sheet_outcome(i, o);
                }
                if let Some(a) = &b.alert {
                    if let Some(&(_, ok)) = a.hits.iter().find(|(r, _)| r.contains(x, y)) {
                        self.answer(i, ok);
                    }
                    return;
                }
                if let Some(p) = b.popup.take() {
                    self.wins[i].dirty = true;
                    if let Some(&(_, id)) = p.hits.iter().find(|(r, _)| r.contains(x, y)) {
                        self.menu(i, id);
                    }
                    return;
                }
                if button == 2 {
                    return self.context(i, x, y);
                }
                if let Some(bar) = tabs_bar(&m, b, sw) {
                    match tabs::hit(&m, bar, b.tabs.len(), x, y) {
                        Some(tabs::Hit::Tab(k)) => {
                            b.cur = k;
                            println!("files: tab {} shown", k + 1);
                            self.wins[i].dirty = true;
                            return;
                        }
                        Some(tabs::Hit::Close(k)) => {
                            b.tabs.remove(k);
                            b.cur = b.cur.min(b.tabs.len() - 1);
                            self.wins[i].dirty = true;
                            return;
                        }
                        Some(tabs::Hit::New) => return self.command(i, Cmd::NewTab),
                        None => {}
                    }
                }
                let th = b.tabs_h(&m);
                b.f().tabs_h = th;
                if b.f().in_band(&m, x, y) {
                    return self.band(i, clicks);
                }
                if b.f().click(&m, x, y, clicks >= 2) {
                    self.wins[i].dirty = true;
                }
            }
            Pane::Info(inf) => {
                if inf.click(x, y) {
                    self.wins[i].dirty = true;
                }
            }
            Pane::Disks(d) => {
                if d.in_band(&m, x, y) {
                    return self.band(i, clicks);
                }
                let a = d.click(x, y);
                self.disks_action(i, a);
            }
            Pane::Progress(p) => {
                if let Some(id) = p.click(x, y) {
                    println!("files: stop pressed for operation {id}");
                    copier::stop(id);
                }
            }
            Pane::Show(Some(sh), ..) => match sh.click(&m, x, y, now) {
                slideshow::Action::Close => self.close(i),
                slideshow::Action::Redraw => self.wins[i].dirty = true,
                slideshow::Action::None => {}
            },
            _ => {}
        }
    }

    fn band(&mut self, i: usize, clicks: u8) {
        let w = &self.wins[i].win;
        if clicks >= 2 {
            w.zoom();
        } else {
            w.begin_move();
        }
    }

    fn drag(&mut self, i: usize, x: i32, y: i32) {
        let m = metrics(&self.wins[i].win);
        let w = &mut self.wins[i];
        let Pane::Browse(b) = &mut w.pane else { return };
        if b.f().drag(&m, x, y) {
            w.dirty = true;
        }
        if !b.dragging && b.f().dragged().is_some() {
            b.dragging = true;
            let paths = b.f().dragging_paths();
            let refs: Vec<&str> = paths.iter().map(|s| s.as_str()).collect();
            w.win.drag_files(&refs);
        }
    }

    fn tick(&mut self) {
        let now = timer::now();
        if connect::refresh(now) {
            for w in &mut self.wins {
                if let Pane::Browse(b) = &mut w.pane {
                    for f in &mut b.tabs {
                        f.network_changed();
                    }
                    w.dirty = true;
                }
            }
        }
        let mut outcomes = Vec::new();
        for (k, w) in self.wins.iter_mut().enumerate() {
            if let Pane::Browse(b) = &mut w.pane
                && let Some(sh) = &mut b.sheet
            {
                outcomes.push((k, sh.tick()));
            }
        }
        for (k, o) in outcomes {
            self.sheet_outcome(k, o);
        }
        if now >= self.prefs_at {
            self.prefs_at = now + PREFS_US;
            if prefs::load() {
                for w in &mut self.wins {
                    w.dirty = true;
                }
            }
        }
        for w in &mut self.wins {
            let m = metrics(&w.win);
            let changed = match &mut w.pane {
                Pane::Browse(b) => {
                    let mut c = false;
                    for (k, f) in b.tabs.iter_mut().enumerate() {
                        c |= f.tick(now, k == b.cur) && k == b.cur;
                    }
                    if c {
                        w.win.set_title(&b.files().title());
                    }
                    c
                }
                Pane::Viewer(v) => v.tick(),
                Pane::Disks(d) => d.refresh(now),
                Pane::Info(x) => x.tick(now, true),
                Pane::Show(Some(sh), ..) => sh.tick(&m, now),
                Pane::Show(None, ..) => false,
                Pane::Progress(_) => false,
            };
            w.dirty |= changed;
        }
        self.copies(now);
    }

    fn copies(&mut self, now: u64) {
        for (op, end) in copier::take_ended() {
            let owner = self.wins.iter_mut().find_map(|w| match &mut w.pane {
                Pane::Browse(b) => b.tabs.iter().position(|f| f.owns(op.id)).map(|k| (w, k)),
                _ => None,
            });
            if let Some((w, k)) = owner {
                if let Pane::Browse(b) = &mut w.pane {
                    b.tabs[k].finished(&op, end);
                }
                w.dirty = true;
            } else {
                match end {
                    copier::End::Failed(p, e) => println!("files: {} stopped at {p}: {}", op.verb.to_lowercase(), files::why(e)),
                    _ => println!("files: {} done", op.verb.to_lowercase()),
                }
            }
        }
        let live = copier::live();
        let at = self.wins.iter().position(|w| matches!(w.pane, Pane::Progress(_)));
        self.dismissed.retain(|id| live.iter().any(|o| o.id == *id));
        let shown: Vec<_> = live.iter().filter(|o| !self.dismissed.contains(&o.id)).cloned().collect();
        if shown.is_empty() {
            if let Some(i) = at {
                self.close(i);
                self.dismissed.clear();
            }
            return;
        }
        let need = shown.len();
        let i = match at {
            Some(i) if matches!(&self.wins[i].pane, Pane::Progress(p) if p.cap >= need) => i,
            _ if at.is_none() && !progress::wanted(&shown, now) => return,
            _ => {
                if let Some(i) = at {
                    self.wins[i].win.close();
                    self.wins.remove(i);
                }
                let focus = self.focus;
                if self.add("Copy", progress::WIDTH as i32, progress::height(need), Pane::Progress(Box::new(progress::Progress::new(need)))).is_none() {
                    return;
                }
                self.focus = focus.or(self.focus);
                self.progress_at = 0;
                self.wins.len() - 1
            }
        };
        let Pane::Progress(p) = &mut self.wins[i].pane else { return };
        let changed = p.update(&shown, now);
        if changed && now >= self.progress_at {
            self.progress_at = now + timer::us_to_ticks(PROGRESS_US);
            self.wins[i].dirty = true;
        } else if changed && p.len() != shown.len() {
            self.wins[i].dirty = true;
        }
    }

    fn timeout(&self) -> i64 {
        let now = timer::now();
        let mut due = now + IDLE_MS as u64 * 1000;
        for w in &self.wins {
            let d = match &w.pane {
                Pane::Browse(b) if b.sheet.as_ref().is_some_and(|s| s.busy()) => now + 50_000,
                Pane::Browse(b) => b.tabs.iter().filter_map(|f| f.deadline(now)).min().unwrap_or(due),
                Pane::Viewer(v) if v.loading() => now,
                Pane::Info(_) | Pane::Disks(_) => now + 500_000,
                Pane::Show(Some(sh), ..) => sh.deadline(now),
                _ => due,
            };
            due = due.min(d);
        }
        if copier::busy() {
            due = due.min(now + PROGRESS_US);
        }
        if decoder::busy() || decoder::finished() {
            due = due.min(now + BUSY_MS as u64 * 1000);
        }
        (due.saturating_sub(now) / 1000).clamp(if due <= now { 0 } else { 1 }, IDLE_MS as u64) as i64
    }

    fn menus(&mut self) {
        let Some(i) = self.focus.and_then(|f| self.index(f)) else { return };
        let Pane::Browse(b) = &self.wins[i].pane else {
            window::set_app_menus(&[
                Menu::new("File", vec![MenuItem::new("New Files Window", M_NEW_WINDOW).keys("⌘N"), MenuItem::separator(), MenuItem::key("Close Window", 'w')]),
                Menu::new("Go", vec![MenuItem::key("Home", 'H'), MenuItem::new("Disk Utility", M_DISKS), MenuItem::separator(), MenuItem::key("Connect to Server…", 'k')]),
            ]);
            return;
        };
        let f = b.files();
        let sel = !f.selection().is_empty();
        let one = f.selected_entry().map(|e| e.kind);
        let bin_full = Files::bin_count(&self.home) > 0;
        let shows = f.entries().iter().any(|e| e.kind == EntryKind::Image);
        let clip = self.clip.len();
        let menus = [
            Menu::new(
                "File",
                vec![
                    MenuItem::key("New Files Window", 'n'),
                    MenuItem::key("New Tab", 't'),
                    MenuItem::key("New Folder", 'N'),
                    MenuItem::separator(),
                    MenuItem::key("Open", 'o').enabled(sel),
                    MenuItem::new("Rename", M_RENAME).keys("↩").enabled(one.is_some_and(|k| k != EntryKind::Drive)),
                    MenuItem::key("Get Info", 'i'),
                    MenuItem::new("Quick Look", M_LOOK).keys("Space").enabled(one.is_some_and(|k| !matches!(k, EntryKind::Folder | EntryKind::Drive))),
                    MenuItem::new("Set as Wallpaper", M_WALLPAPER).enabled(one == Some(EntryKind::Image)),
                    MenuItem::separator(),
                    MenuItem::new("Move to Bin", '⌫' as u32).keys("⌘⌫").enabled(sel && !f.in_bin()),
                    MenuItem::new("Put Back", M_PUT_BACK).keys("⌘⌫").enabled(sel && f.in_bin()),
                    MenuItem::new("Delete Immediately…", M_DELETE).keys("⌥⌘⌫").enabled(sel),
                    MenuItem::new("Empty Bin…", M_EMPTY).keys("⇧⌘⌫").enabled(bin_full),
                    MenuItem::key("Eject", 'e').enabled(f.can_eject().is_some()),
                    MenuItem::separator(),
                    MenuItem::key("Close Window", 'w'),
                ],
            ),
            Menu::new(
                "Edit",
                vec![
                    MenuItem::key("Copy", 'c').enabled(sel),
                    MenuItem::key(&if clip == 1 { "Paste Item".to_string() } else if clip > 1 { format!("Paste {clip} Items") } else { "Paste".to_string() }, 'v').enabled(clip > 0),
                    MenuItem::key("Select All", 'a'),
                ],
            ),
            Menu::new(
                "View",
                vec![
                    MenuItem::key("as Icons", '1').checked(f.view == View::Icons),
                    MenuItem::key("as List", '2').checked(f.view == View::List),
                    MenuItem::key("as Gallery", '3').checked(f.view == View::Gallery),
                    MenuItem::separator(),
                    MenuItem::new("Slideshow", M_SLIDESHOW).keys("⌥⌘Y").enabled(shows),
                ],
            ),
            Menu::new(
                "Go",
                vec![
                    MenuItem::new("Back", M_BACK).keys("⌘[").enabled(f.can_back()),
                    MenuItem::new("Forward", M_FORWARD).keys("⌘]").enabled(f.can_forward()),
                    MenuItem::new("Enclosing Folder", M_UP).keys("⌘↑").enabled(f.path != "/"),
                    MenuItem::separator(),
                    MenuItem::key("Home", 'H'),
                    MenuItem::new("Documents", M_DOCUMENTS),
                    MenuItem::new("Downloads", M_DOWNLOADS),
                    MenuItem::new("Pictures", M_PICTURES),
                    MenuItem::new("Bin", M_BIN),
                    MenuItem::separator(),
                    MenuItem::key("Bramble", 'C'),
                    MenuItem::key("Network", 'K'),
                    MenuItem::new("Disk Utility", M_DISKS),
                    MenuItem::separator(),
                    MenuItem::key("Connect to Server…", 'k'),
                ],
            ),
        ];
        window::set_app_menus(&menus);
    }

    fn draw(&mut self) {
        for w in &mut self.wins {
            if !w.dirty || w.win.screen.w <= 1 || w.win.screen.h <= 1 {
                continue;
            }
            w.dirty = false;
            let m = metrics(&w.win);
            let mut s = Surface { w: w.win.screen.w, h: w.win.screen.h, px: std::mem::take(&mut w.win.screen.px) };
            match &mut w.pane {
                Pane::Browse(b) => {
                    let title = b.files().title();
                    if title != b.shown {
                        w.win.set_title(&title);
                        b.shown = title;
                    }
                    let th = b.tabs_h(&m);
                    b.f().tabs_h = th;
                    let active = w.active;
                    b.f().draw(&mut s, &m, active);
                    if let Some(bar) = tabs_bar(&m, b, s.w) {
                        let titles: Vec<String> = b.tabs.iter().map(|f| f.title()).collect();
                        tabs::draw(&mut s, &m, bar, &titles, b.cur, active, b.tab_hover);
                    }
                    if let Some(a) = &mut b.alert {
                        draw_alert(&mut s, &m, a);
                    }
                    if let Some(sh) = &mut b.sheet {
                        sh.draw(&mut s, &m, m.p(files::TOOLBAR) + th);
                    }
                    if let Some(p) = &mut b.popup {
                        draw_popup(&mut s, &m, p);
                    }
                }
                Pane::Info(x) => x.draw(&mut s, &m),
                Pane::Viewer(v) => v.draw(&mut s, &m),
                Pane::Disks(d) => d.draw(&mut s, &m, w.active),
                Pane::Show(Some(sh), ..) => {
                    let b = s.bounds();
                    s.copy_from(&sh.surface, 0, 0, b);
                }
                Pane::Show(None, ..) => s.fill(s.bounds(), rgb(0, 0, 0)),
                Pane::Progress(p) => {
                    let th = w.win.title_h();
                    p.draw(&mut s, &m, w.win.id, th);
                }
            }
            w.win.screen.px = s.px;
            w.win.present();
        }
    }
}

fn tabs_bar(m: &M, b: &Browse, w: i32) -> Option<Rect> {
    (b.tabs.len() > 1).then(|| files::tab_bar(m, w, tabs::height(m)))
}

fn kind_at(path: &str) -> EntryKind {
    match std::fs::metadata(path) {
        Ok(md) if md.is_dir() => EntryKind::Folder,
        _ => files::kind_of(picture::file_name(path)),
    }
}

fn probe_size(path: &str, kind: EntryKind) -> Option<(i32, i32)> {
    if kind != EntryKind::Image {
        return None;
    }
    let mut head = vec![0u8; 64 << 10];
    let n = vfs::with(|fs| fs.resolve(vfs::ROOT, path).ok().and_then(|id| fs.read_at(id, 0, &mut head).ok())).flatten()?;
    decoder::probe(&head[..n]).map(|(w, h)| (w as i32, h as i32))
}

fn draw_alert(s: &mut Surface, m: &M, a: &mut Alert) {
    let t = theme::get();
    let b = s.bounds();
    s.blend_fill(b, rgba(0, 0, 0, 60));
    let w = m.p(340.0).min(b.w - m.p(20.0));
    let lines = wrap(&a.message, Face::Regular, m.small, w - m.p(40.0));
    let h = m.p(120.0) + lines.len() as i32 * m.p(16.0);
    let r = Rect::new((b.w - w) / 2, (b.h - h) / 3, w, h);
    s.rounded(r.grow(1), m.f(12.0), t.line);
    s.rounded(r, m.f(12.0), t.window);
    let title = wrap(&a.title, Face::Bold, m.font, w - m.p(40.0));
    let mut y = r.y + m.p(30.0);
    for l in &title {
        draw_centered(s, r.x + w / 2, y, Face::Bold, m.font, l, t.text, b);
        y += m.p(18.0);
    }
    for l in &lines {
        draw_centered(s, r.x + w / 2, y + m.p(4.0), Face::Regular, m.small, l, t.dim, b);
        y += m.p(16.0);
    }
    let bh = m.p(28.0);
    let by = r.bottom() - bh - m.p(16.0);
    a.hits.clear();
    let bw = (w - m.p(48.0)) / if a.cancel { 2 } else { 1 };
    let mut x = r.x + m.p(16.0);
    if a.cancel {
        let c = Rect::new(x, by, bw, bh);
        ui::button(s, m, c, "Cancel", false);
        a.hits.push((c, false));
        x += bw + m.p(16.0);
    }
    let ok = Rect::new(x, by, bw, bh);
    ui::button(s, m, ok, a.ok, true);
    a.hits.push((ok, true));
}

fn draw_popup(s: &mut Surface, m: &M, p: &mut Popup) {
    let t = theme::get();
    let b = s.bounds();
    let row = m.p(24.0);
    let w = p.items.iter().map(|(l, _, _)| font::measure(Face::Regular, m.font, l)).max().unwrap_or(0) + m.p(40.0);
    let h = p.items.len() as i32 * row + m.p(10.0);
    let x = p.x.min(b.w - w - m.p(4.0)).max(0);
    let y = p.y.min(b.h - h - m.p(4.0)).max(0);
    let r = Rect::new(x, y, w, h);
    s.rounded(r.grow(1), m.f(8.0), t.line);
    s.rounded(r, m.f(8.0), t.window);
    let (asc, desc) = font::metrics(Face::Regular, m.font);
    p.hits.clear();
    for (k, (label, id, on)) in p.items.iter().enumerate() {
        let ir = Rect::new(x + m.p(5.0), y + m.p(5.0) + k as i32 * row, w - m.p(10.0), row);
        font::draw(s, (ir.x + m.p(12.0)) as f32, ir.y + (row + asc - desc) / 2, Face::Regular, m.font, label, if *on { t.text } else { t.dim }, b);
        if *on {
            p.hits.push((ir, *id));
        }
    }
}

#[derive(Clone, Copy)]
enum Cmd {
    NewWindow,
    NewTab,
    CloseTab,
    StepTab(i32),
    NewFolder,
    Open,
    Rename,
    Delete,
    MoveToBin,
    PutBack,
    EmptyBin,
    Eject,
    GetInfo,
    QuickLook,
    Copy,
    Paste,
    SelectAll,
    View(View),
    Slideshow,
    Wallpaper,
    Back,
    Forward,
    Up,
    Home,
    Computer,
    Named(&'static str),
    Bin,
    Disks,
    OpenWith(usize, bool),
    ConnectServer,
    Network,
}

fn main() {
    if !load_fonts() {
        eprintln!("files: cannot load the system fonts");
        std::process::exit(1);
    }
    prefs::load();
    let uid = syscall(SYS_GETUID, 0, 0, 0, 0).max(0) as u32;
    let gid = syscall(SYS_GETGID, 0, 0, 0, 0).max(0) as u32;
    let home = std::env::var("HOME").unwrap_or_else(|_| String::from("/"));
    let mut app = App { wins: Vec::new(), home: home.clone(), uid, gid, clip: Vec::new(), prefs_at: timer::now() + PREFS_US, focus: None, dismissed: Vec::new(), progress_at: 0 };
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() {
        app.request(&home);
    }
    for a in &args {
        app.request(a);
    }
    while let Some(p) = window::opened() {
        app.request(&p);
    }
    while !app.wins.is_empty() {
        app.requests();
        app.menus();
        app.draw();
        let fds: Vec<i32> = app.wins.iter().flat_map(|w| if let Pane::Browse(b) = &w.pane { b.tabs.iter().filter_map(|f| f.notify_fd()).collect() } else { Vec::new() }).collect();
        if let Wake::Event(id, e) = window::wait(app.timeout(), &fds) {
            app.event(id, e);
            for _ in 0..window::BATCH_MAX {
                let Wake::Event(id, e) = window::wait(0, &[]) else { break };
                app.event(id, e);
                if app.wins.is_empty() {
                    break;
                }
            }
        }
        app.tick();
    }
}
