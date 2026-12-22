use std::format;
use std::string::{String, ToString};
use std::vec;
use std::vec::Vec;

use crate::art::{self, Glyph};
use crate::copier::{self, DELETING, End, Op, Plan, Task};
use crate::connect::{self, NET};
use bramble_draw::fileicons;
use std::cell::RefCell;
use std::rc::Rc;

// Linux system-call numbers: the arm64 table, then the x86-64 one.
#[cfg(target_arch = "aarch64")]
const SYS_CLOSE: u64 = 57;
#[cfg(target_arch = "x86_64")]
const SYS_CLOSE: u64 = 3;
#[cfg(target_arch = "aarch64")]
const SYS_INOTIFY_INIT1: u64 = 26;
#[cfg(target_arch = "x86_64")]
const SYS_INOTIFY_INIT1: u64 = 294;
#[cfg(target_arch = "aarch64")]
const SYS_INOTIFY_ADD_WATCH: u64 = 27;
#[cfg(target_arch = "x86_64")]
const SYS_INOTIFY_ADD_WATCH: u64 = 254;
#[cfg(target_arch = "aarch64")]
const SYS_INOTIFY_RM_WATCH: u64 = 28;
#[cfg(target_arch = "x86_64")]
const SYS_INOTIFY_RM_WATCH: u64 = 255;
#[cfg(target_arch = "aarch64")]
const SYS_READ: u64 = 63;
#[cfg(target_arch = "x86_64")]
const SYS_READ: u64 = 0;
use crate::picture;
use crate::prefs;
use crate::thumbs::{self, Look};
use crate::ui::{self, Key, human};
use crate::{M, draw_centered, theme};
use crate::gfx::{Face, Rect, Surface, font, rgb, with_alpha};
use crate::vfs::{self, Error, Vfs};
use crate::{clock, input, timer};
use bramble_gui::sys::syscall;
use bramble_gui::window;

pub const TOOLBAR: f32 = 52.0;
const SIDEBAR: f32 = 172.0;
const STATUS: f32 = 26.0;
const ICON: f32 = 64.0;
const SMALL: f32 = 18.0;
const CELL_W: f32 = 108.0;
const CELL_H: f32 = 104.0;
const ROW: f32 = 22.0;
const HEADER: f32 = 24.0;
const STRIP: f32 = 92.0;
const FILM: f32 = 76.0;
const BUDGET_US: u64 = 12_000;
const REFRESH_US: u64 = 2_000_000;
const WATCHED_US: u64 = 30_000_000;
const TYPE_US: u64 = 700_000;
const BUSY_LOAD_US: u64 = 500_000;
const BUSY_TICK_US: u64 = 100_000;
const BAR: f32 = 34.0;
const NET_POLL_US: u64 = 100_000;
const NET_THUMB_MAX: u64 = 512 << 10;
const WATCH_MASK: u64 = 0xfcc;
const IN_NONBLOCK_CLOEXEC: u64 = 0o4000 | 0o2000000;
const HIDDEN: [&str; 3] = ["System Volume Information", "$RECYCLE.BIN", "lost+found"];
pub const BIN: &str = ".Bin";
const BIN_INDEX: &str = ".places";

pub fn bin_of(home: &str) -> String {
    join(home, BIN)
}

fn read_index(fs: &Vfs, bin: &str) -> Vec<(String, String)> {
    let Ok(id) = fs.resolve(vfs::ROOT, &join(bin, BIN_INDEX)) else { return Vec::new() };
    let data = fs.read(id).unwrap_or_default();
    String::from_utf8_lossy(&data)
        .lines()
        .filter_map(|l| l.split_once('\t'))
        .map(|(n, p)| (n.to_string(), p.to_string()))
        .collect()
}

fn write_index(fs: &Vfs, bin: &str, list: &[(String, String)], uid: u32, gid: u32) -> Result<(), Error> {
    let dir = fs.resolve(vfs::ROOT, bin)?;
    let id = match fs.lookup(dir, BIN_INDEX) {
        Ok(id) => id,
        Err(_) => fs.create(dir, BIN_INDEX, false, uid, gid)?,
    };
    let mut text = String::new();
    for (n, p) in list {
        text.push_str(n);
        text.push('\t');
        text.push_str(p);
        text.push('\n');
    }
    fs.truncate(id, 0)?;
    fs.write(id, text.as_bytes(), false)
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum View {
    Icons,
    List,
    Gallery,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum EntryKind {
    Folder,
    Drive,
    Image,
    Text,
    Other,
}

#[derive(Clone, PartialEq)]
pub struct Entry {
    pub name: String,
    pub path: String,
    pub size: u64,
    pub mtime: u64,
    pub kind: EntryKind,
}

impl Entry {
    fn dir(&self) -> bool {
        matches!(self.kind, EntryKind::Folder | EntryKind::Drive)
    }
}

#[derive(Clone)]
struct Place {
    label: String,
    path: String,
    glyph: Glyph,
    eject: Option<usize>,
    section: u8,
    offline: bool,
}

pub enum Request {
    Open(String, EntryKind),
    Delete(Vec<String>),
    Alert(String, String),
    Activity,
    DeleteNow(Vec<String>),
    EmptyBin,
    QuickLook(String, EntryKind),
    Slideshow(Vec<String>, usize),
    Mount(connect::Address, connect::Creds),
    ConnectAs(connect::Address, connect::Creds),
    ConnectServer,
}

#[derive(Clone, PartialEq)]
enum NetState {
    Loading,
    Ready,
    NeedAuth,
    Failed(String),
}

struct NetView {
    name: String,
    addr: Option<connect::Address>,
    creds: connect::Creds,
    job: Option<u64>,
    state: NetState,
    shares: Vec<(String, String)>,
}

impl NetView {
    fn list(&mut self) {
        let Some(addr) = &self.addr else { return };
        self.state = NetState::Loading;
        match connect::start_shares(addr, &self.creds) {
            Ok(id) => {
                println!("files: listing shares on {} as {}", addr.server_url(), self.creds.who());
                self.job = Some(id);
            }
            Err((k, t)) => self.state = NetState::Failed(connect::explain(&k, &t, addr).0),
        }
    }
}

impl Drop for NetView {
    fn drop(&mut self) {
        if let Some(id) = self.job.take() {
            connect::cancel(id);
        }
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Sort {
    Name,
    Date,
    Size,
    Kind,
}

#[derive(Clone)]
enum Press {
    Item { index: usize, x: i32, y: i32, was_selected: bool },
    Band { x: i32, y: i32 },
}

struct Dragging {
    paths: Vec<String>,
    x: i32,
    y: i32,
    target: Option<String>,
}

struct Icons {
    folder: [Rc<Surface>; 2],
    drive: [Rc<Surface>; 2],
    net: [Rc<Surface>; 2],
    server: [Rc<Surface>; 2],
    sizes: [i32; 2],
    docs: RefCell<Vec<(String, bool, Rc<Surface>)>>,
}

fn ext_key(name: &str) -> String {
    name.rsplit_once('.').filter(|(stem, _)| !stem.is_empty()).map(|(_, e)| e.to_ascii_lowercase()).unwrap_or_default()
}

impl Icons {
    fn new(m: &M) -> Self {
        let (b, s) = (m.p(ICON), m.p(SMALL));
        Icons {
            folder: [Rc::new(art::folder_icon(b)), Rc::new(art::folder_icon(s))],
            drive: [Rc::new(art::drive_icon(b, true)), Rc::new(art::drive_icon(s, true))],
            net: [Rc::new(art::network_drive_icon(b)), Rc::new(art::network_drive_icon(s))],
            server: [Rc::new(art::server_icon(b)), Rc::new(art::server_icon(s))],
            sizes: [b, s],
            docs: RefCell::new(Vec::new()),
        }
    }

    fn of(&self, k: EntryKind, name: &str, small: bool) -> Rc<Surface> {
        let i = usize::from(small);
        match k {
            EntryKind::Folder => self.folder[i].clone(),
            EntryKind::Drive => self.drive[i].clone(),
            _ => {
                let key = ext_key(name);
                let mut docs = self.docs.borrow_mut();
                if let Some((_, _, icon)) = docs.iter().find(|(e, sm, _)| *e == key && *sm == small) {
                    return icon.clone();
                }
                let icon = Rc::new(fileicons::file_icon(self.sizes[i], name));
                docs.push((key, small, icon.clone()));
                icon
            }
        }
    }
}

pub fn why(e: Error) -> &'static str {
    match e {
        Error::NotFound => "it no longer exists",
        Error::NotDirectory => "that is not a folder",
        Error::IsDirectory => "a folder has that name",
        Error::Exists => "an item with that name already exists",
        Error::NotEmpty => "the folder is not empty",
        Error::NoSpace => "there is not enough free space",
        Error::InvalidName => "the name is not allowed",
        Error::Busy => "it is in use",
        Error::Permission => "you don't have permission",
        Error::ReadOnly => "the disk is read only",
        Error::CrossDevice => "it is on another disk",
        Error::Io => "the disk reported an error",
        Error::Gone => "the disk was removed",
        Error::TooBig => "the file is too large for this disk",
        Error::Unsupported => "this disk can't do that",
        Error::Loop => "it points at itself through too many links",
    }
}

fn is_share(kind: &str) -> bool {
    kind == "smbfs" || kind == "nfs"
}

pub fn kind_of(name: &str) -> EntryKind {
    if picture::is_image(name) {
        EntryKind::Image
    } else if picture::is_text(name) {
        EntryKind::Text
    } else {
        EntryKind::Other
    }
}

fn kind_text(e: &Entry) -> String {
    match e.kind {
        EntryKind::Folder => "Folder".to_string(),
        EntryKind::Drive => "Disk".to_string(),
        _ => match e.name.rsplit_once('.') {
            Some((_, ext)) if !ext.is_empty() && ext.len() <= 5 => {
                let up = ext.to_ascii_uppercase();
                match e.kind {
                    EntryKind::Image => format!("{up} image"),
                    EntryKind::Text => format!("{up} text"),
                    _ => format!("{up} file"),
                }
            }
            _ => if e.kind == EntryKind::Text { "Text" } else { "Document" }.to_string(),
        },
    }
}

pub fn date_text(t: u64) -> String {
    if t == 0 {
        return "--".to_string();
    }
    let c = clock::civil(prefs::local(t));
    let p = prefs::get();
    let time = if p.clock_24h { format!("{:02}:{:02}", c.hour, c.minute) } else { format!("{}:{:02} {}", (c.hour + 11) % 12 + 1, c.minute, if c.hour < 12 { "AM" } else { "PM" }) };
    format!("{} {} {} at {time}", c.day, clock::MONTHS[(c.month - 1) as usize], c.year)
}

pub fn parent_of(path: &str) -> String {
    match path.trim_end_matches('/').rsplit_once('/') {
        Some(("", _)) | None => "/".to_string(),
        Some((p, _)) => p.to_string(),
    }
}

pub fn join(dir: &str, name: &str) -> String {
    if dir == "/" { format!("/{name}") } else { format!("{}/{name}", dir.trim_end_matches('/')) }
}

fn base_name(path: &str) -> &str {
    if path == "/" { "Bramble" } else { path.trim_end_matches('/').rsplit('/').next().unwrap_or(path) }
}

fn valid(name: &str) -> bool {
    !name.is_empty() && name != "." && name != ".." && !name.contains('/') && name.len() <= 255 && !name.chars().any(|c| c.is_control())
}

fn unique(fs: &Vfs, dir: vfs::Id, name: &str, copy: bool) -> String {
    if fs.lookup(dir, name).is_err() {
        return name.to_string();
    }
    let (stem, ext) = match name.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() => (s, format!(".{e}")),
        _ => (name, String::new()),
    };
    for n in 1..1000 {
        let candidate = match (copy, n) {
            (true, 1) => format!("{stem} copy{ext}"),
            (true, _) => format!("{stem} copy {n}{ext}"),
            (false, _) => format!("{stem} {}{ext}", n + 1),
        };
        if fs.lookup(dir, &candidate).is_err() {
            return candidate;
        }
    }
    format!("{stem} {}{ext}", timer::now())
}

pub fn tab_bar(m: &M, w: i32, h: i32) -> Rect {
    let side = m.p(SIDEBAR);
    Rect::new(side, m.p(TOOLBAR), w - side, h)
}

/// The height of the glass capsules a toolbar's buttons lie on.
const CAPSULE: f32 = 36.0;

fn nav_rects(m: &M, side: i32) -> [Rect; 2] {
    if theme::glass() {
        let a = Rect::new(side + m.p(12.0), (m.p(TOOLBAR) - m.p(CAPSULE)) / 2, m.p(36.0), m.p(CAPSULE));
        return [a, a.offset(a.w, 0)];
    }
    let y = (m.p(TOOLBAR) - m.p(26.0)) / 2;
    let a = Rect::new(side + m.p(12.0), y, m.p(26.0), m.p(26.0));
    [a, a.offset(m.p(30.0), 0)]
}

fn empty_rect(m: &M, w: i32) -> Rect {
    let v = view_rect(m, w);
    Rect::new(v.x - m.p(76.0), v.y, m.p(64.0), v.h)
}

fn view_rect(m: &M, w: i32) -> Rect {
    if theme::glass() {
        return Rect::new(w - m.p(12.0) - m.p(122.0), (m.p(TOOLBAR) - m.p(CAPSULE)) / 2, m.p(122.0), m.p(CAPSULE));
    }
    Rect::new(w - m.p(14.0) - m.p(108.0), (m.p(TOOLBAR) - m.p(24.0)) / 2, m.p(108.0), m.p(24.0))
}

fn play_rect(m: &M, w: i32) -> Rect {
    let v = view_rect(m, w);
    let pw = if theme::glass() { v.h } else { m.p(34.0) };
    Rect::new(v.x - m.p(10.0) - pw, v.y, pw, v.h)
}

struct Big {
    path: String,
    mtime: u64,
    area: (i32, i32),
    pic: Result<Surface, String>,
    dims: Option<(u32, u32)>,
}

/// An in-progress rename of a file: which entry (re-looked-up after every
/// folder load, because a re-read can change what an index means), the file's
/// path (kept so the entry is found again after such a load, and the rename
/// given up if the file is gone), the editable stem, the kept extension
/// (re-appended on commit), and whether the name is still marked so that the
/// next typed key replaces it (as in macOS Finder).
struct Rename {
    i: usize,
    path: String,
    stem: String,
    ext: String,
    sel: bool,
}

pub struct Files {
    pub path: String,
    back: Vec<String>,
    fwd: Vec<String>,
    pub view: View,
    entries: Vec<Entry>,
    selected: Vec<bool>,
    anchor: Option<usize>,
    scroll: i32,
    places: Vec<(Rect, Place)>,
    rename: Option<Rename>,
    ops: Vec<u64>,
    busy_load_at: u64,
    requests: Vec<Request>,
    icons: Icons,
    press: Option<Press>,
    band: Option<Rect>,
    dragging: Option<Dragging>,
    sort: (Sort, bool),
    size: (i32, i32),
    seen: u64,
    refresh_at: u64,
    typed: (String, u64),
    home: String,
    uid: u32,
    gid: u32,
    free: Option<u64>,
    missing: bool,
    pub tabs_h: i32,
    thumb_want: Vec<String>,
    big: Option<Big>,
    big_wait: Option<(String, i32, i32)>,
    m: M,
    net: Option<NetView>,
    net_vols: Vec<String>,
    offline: Option<String>,
    places_log: String,
    bar_button: Option<Rect>,
    bar_log: String,
    notify: i64,
    watching: Option<(String, i64)>,
}

impl Drop for Files {
    fn drop(&mut self) {
        if self.notify >= 0 {
            syscall(SYS_CLOSE, self.notify as u64, 0, 0, 0);
        }
    }
}

impl Files {
    pub fn new(m: &M, path: &str, home: &str, uid: u32, gid: u32) -> Self {
        let mut f = Files {
            path: String::new(),
            back: Vec::new(),
            fwd: Vec::new(),
            view: View::Icons,
            entries: Vec::new(),
            selected: Vec::new(),
            anchor: None,
            scroll: 0,
            places: Vec::new(),
            rename: None,
            ops: Vec::new(),
            busy_load_at: 0,
            requests: Vec::new(),
            icons: Icons::new(m),
            press: None,
            band: None,
            dragging: None,
            sort: (Sort::Name, true),
            size: (0, 0),
            seen: u64::MAX,
            refresh_at: 0,
            typed: (String::new(), 0),
            home: home.to_string(),
            uid,
            gid,
            free: None,
            missing: false,
            tabs_h: 0,
            thumb_want: Vec::new(),
            big: None,
            big_wait: None,
            notify: syscall(SYS_INOTIFY_INIT1, IN_NONBLOCK_CLOEXEC, 0, 0, 0),
            watching: None,
            m: *m,
            net: None,
            net_vols: Vec::new(),
            offline: None,
            places_log: String::new(),
            bar_button: None,
            bar_log: String::new(),
        };
        let home_dir = f.home.clone();
        vfs::with(|fs| {
            for d in ["Documents", "Downloads", "Pictures"] {
                let p = join(&home_dir, d);
                if fs.resolve(vfs::ROOT, &p).is_err() {
                    let _ = fs.mkdir_all(&p, uid, gid);
                }
            }
        });
        f.go(path, false);
        f
    }

    pub fn title(&self) -> String {
        if let Some(name) = self.path.strip_prefix(NET) {
            return if name.is_empty() { "Network".to_string() } else { name.to_string() };
        }
        if self.in_bin() {
            "Bin".to_string()
        } else if self.path == self.home {
            self.home_label()
        } else {
            base_name(&self.path).to_string()
        }
    }

    pub fn bin(&self) -> String {
        bin_of(&self.home)
    }

    pub fn in_bin(&self) -> bool {
        self.path == self.bin()
    }

    pub fn move_to_bin(&mut self, paths: &[String]) -> Vec<String> {
        let bin = self.bin();
        let (uid, gid) = (self.uid, self.gid);
        let mut elsewhere = Vec::new();
        let mut failed: Option<(String, Error)> = None;
        let mut moved = 0;
        vfs::with(|fs| {
            let bin_id = match fs.resolve(vfs::ROOT, &bin) {
                Ok(id) => id,
                Err(_) => match fs.mkdir_all(&bin, uid, gid) {
                    Ok(id) => id,
                    Err(e) => {
                        failed = Some((bin.clone(), e));
                        return;
                    }
                },
            };
            let bin_vol = fs.volume_of(bin_id);
            let mut index = read_index(fs, &bin);
            for p in paths {
                if *p == bin || p.starts_with(&format!("{bin}/")) {
                    elsewhere.push(p.clone());
                    continue;
                }
                let Ok(src) = fs.resolve_link(vfs::ROOT, p) else { continue };
                if fs.volume_of(src) != bin_vol {
                    elsewhere.push(p.clone());
                    continue;
                }
                let parent_ok = fs.resolve(vfs::ROOT, &parent_of(p)).ok().and_then(|d| fs.node(d)).is_some_and(|n| uid == 0 || n.allows(uid, gid, 2));
                if !parent_ok {
                    failed = Some((p.clone(), Error::Permission));
                    continue;
                }
                let name = unique(fs, bin_id, base_name(p), false);
                match fs.rename(src, bin_id, &name) {
                    Ok(()) => {
                        index.retain(|(n, _)| *n != name);
                        index.push((name, p.clone()));
                        thumbs::forget(p);
                        moved += 1;
                    }
                    Err(e) => failed = Some((p.clone(), e)),
                }
            }
            if let Err(e) = write_index(fs, &bin, &index, uid, gid) {
                failed = Some((join(&bin, BIN_INDEX), e));
            }
        });
        if moved > 0 {
            println!("files: moved {moved} item(s) to the Bin");
        }
        self.load(true);
        if let Some((p, e)) = failed {
            self.alert(&format!("“{}” couldn't be moved to the Bin.", base_name(&p)), &format!("It failed because {}.", why(e)));
        }
        elsewhere
    }

    pub fn put_back(&mut self, paths: &[String]) {
        let bin = self.bin();
        let (uid, gid) = (self.uid, self.gid);
        let mut failed: Option<(String, String)> = None;
        let mut done = 0;
        vfs::with(|fs| {
            let Ok(bin_id) = fs.resolve(vfs::ROOT, &bin) else { return };
            let mut index = read_index(fs, &bin);
            for p in paths {
                let name = base_name(p).to_string();
                let Some(at) = index.iter().position(|(n, _)| *n == name) else {
                    failed = Some((name, "its original place isn't known".to_string()));
                    continue;
                };
                let original = index[at].1.clone();
                let dir = parent_of(&original);
                let dir_id = match fs.resolve(vfs::ROOT, &dir) {
                    Ok(id) => id,
                    Err(_) => match fs.mkdir_all(&dir, uid, gid) {
                        Ok(id) => id,
                        Err(e) => {
                            failed = Some((name, why(e).to_string()));
                            continue;
                        }
                    },
                };
                let Ok(src) = fs.lookup(bin_id, &name) else { continue };
                let target = unique(fs, dir_id, base_name(&original), false);
                match fs.rename(src, dir_id, &target) {
                    Ok(()) => {
                        index.remove(at);
                        done += 1;
                    }
                    Err(e) => failed = Some((name, why(e).to_string())),
                }
            }
            let _ = write_index(fs, &bin, &index, uid, gid);
        });
        println!("files: put back {done} item(s)");
        self.load(true);
        if let Some((n, e)) = failed {
            self.alert(&format!("“{n}” couldn't be put back."), &format!("It failed because {e}."));
        }
    }

    pub fn bin_count(home: &str) -> usize {
        let bin = bin_of(home);
        vfs::with(|fs| {
            let Ok(id) = fs.resolve(vfs::ROOT, &bin) else { return 0 };
            fs.children(id).unwrap_or_default().into_iter().filter(|c| fs.node(*c).is_some_and(|n| n.name != BIN_INDEX)).count()
        })
        .unwrap_or(0)
    }

    pub fn empty_bin(&mut self) {
        if copier::live().iter().any(|o| o.verb == DELETING) {
            self.alert("The Bin is already being emptied.", "Wait for it to finish, then try again.");
            return;
        }
        let bin = self.bin();
        let mut job = Plan::new(DELETING, 0, &bin);
        vfs::with(|fs| {
            let Ok(id) = fs.resolve(vfs::ROOT, &bin) else { return };
            for c in fs.children(id).unwrap_or_default() {
                if let Some(n) = fs.node(c).filter(|n| n.name != BIN_INDEX) {
                    job.tasks.push_back(Task::Remove(join(&bin, &n.name)));
                    job.count += 1;
                    job.total += 1;
                }
            }
        });
        if job.tasks.is_empty() {
            return;
        }
        println!("files: emptying the Bin ({} items)", job.count);
        self.ops.push(copier::start(job));
        self.requests.push(Request::Activity);
    }


    fn home_label(&self) -> String {
        base_name(&self.home).to_string()
    }

    pub fn take_requests(&mut self) -> Vec<Request> {
        std::mem::take(&mut self.requests)
    }

    pub fn selection(&self) -> Vec<String> {
        self.entries.iter().zip(&self.selected).filter(|(_, s)| **s).map(|(e, _)| e.path.clone()).collect()
    }

    pub fn selected_entries(&self) -> Vec<(String, EntryKind)> {
        self.entries.iter().zip(&self.selected).filter(|(_, s)| **s).map(|(e, _)| (e.path.clone(), e.kind)).collect()
    }

    pub fn selected_entry(&self) -> Option<&Entry> {
        let mut it = self.entries.iter().zip(&self.selected).filter(|(_, s)| **s);
        let first = it.next()?;
        if it.next().is_some() { None } else { Some(first.0) }
    }

    pub fn can_eject(&self) -> Option<usize> {
        let target = self.selected_entry().filter(|e| e.kind == EntryKind::Drive).map(|e| e.path.clone()).unwrap_or_else(|| self.path.clone());
        vfs::with(|fs| fs.volumes().into_iter().filter(|v| !v.system).find(|v| target == v.path || target.starts_with(&format!("{}/", v.path))).map(|v| v.id)).flatten()
    }

    pub fn in_network(&self) -> bool {
        self.path.starts_with(NET)
    }

    pub fn network_changed(&mut self) -> bool {
        if self.path == NET {
            self.load(true);
        }
        true
    }

    fn enter_network(&mut self, path: &str) {
        let name = path.strip_prefix(NET).unwrap_or("").to_string();
        if self.net.as_ref().is_some_and(|n| n.name == name) {
            return;
        }
        self.net = None;
        let mut nv = NetView { name: name.clone(), addr: None, creds: connect::Creds::default(), job: None, state: NetState::Ready, shares: Vec::new() };
        if !name.is_empty() {
            match connect::server_named(&name) {
                Some(srv) => {
                    let addr = srv.address();
                    if addr.smb {
                        nv.creds.user = connect::saved_users(&addr).into_iter().next();
                    }
                    nv.addr = Some(addr);
                    nv.list();
                }
                None => nv.state = NetState::Failed(format!("“{name}” is no longer on the network.")),
            }
        }
        self.net = Some(nv);
    }

    pub fn set_login(&mut self, login: &connect::Login) {
        let Some(nv) = &mut self.net else { return };
        if nv.addr.as_ref().is_none_or(|a| a.server() != login.addr.server()) {
            return;
        }
        if let Some(id) = nv.job.take() {
            connect::cancel(id);
        }
        nv.creds = login.creds.clone();
        nv.shares = login.shares.clone();
        nv.state = NetState::Ready;
        println!("files: {} now connected as {}", nv.name, nv.creds.who());
        self.load(true);
    }

    pub fn go(&mut self, path: &str, record: bool) {
        println!("files: at {path}");
        let path = if path.is_empty() { "/".to_string() } else { path.to_string() };
        if record && path != self.path {
            self.back.push(self.path.clone());
            self.fwd.clear();
        }
        if path.starts_with(NET) {
            self.enter_network(&path);
        } else {
            self.net = None;
        }
        if path == self.bin() {
            let (uid, gid) = (self.uid, self.gid);
            vfs::with(|fs| {
                if fs.resolve(vfs::ROOT, &path).is_err() {
                    let _ = fs.mkdir_all(&path, uid, gid);
                }
            });
        }
        crate::decoder::forget(&self.path);
        self.path = path;
        self.scroll = 0;
        self.rename = None;
        self.anchor = None;
        self.thumb_want.clear();
        self.big_wait = None;
        self.load(true);
    }

    pub fn go_back(&mut self) {
        if let Some(p) = self.back.pop() {
            self.fwd.push(self.path.clone());
            self.go(&p, false);
        }
    }

    pub fn go_forward(&mut self) {
        if let Some(p) = self.fwd.pop() {
            self.back.push(self.path.clone());
            self.go(&p, false);
        }
    }

    pub fn go_up(&mut self) {
        if self.in_network() {
            let up = if self.path == NET { "/" } else { NET };
            self.go(up, true);
            return;
        }
        if self.path != "/" {
            let child = self.path.clone();
            let p = parent_of(&self.path);
            self.go(&p, true);
            self.select_paths(&[child]);
        }
    }

    pub fn go_home(&mut self) {
        let h = self.home.clone();
        self.go(&h, true);
    }

    pub fn go_named(&mut self, name: &str) {
        let p = join(&self.home, name);
        self.go(&p, true);
    }

    pub fn can_back(&self) -> bool {
        !self.back.is_empty()
    }

    pub fn can_forward(&self) -> bool {
        !self.fwd.is_empty()
    }

    fn network_entries(&self) -> Vec<Entry> {
        match &self.net {
            Some(NetView { addr: None, name, .. }) if name.is_empty() => {
                let servers = connect::servers().into_iter().map(|s| Entry { name: s.name.clone(), path: s.place(), size: 0, mtime: 0, kind: EntryKind::Folder });
                let shares = self.net_vols.iter().map(|p| Entry { name: base_name(p).to_string(), path: p.clone(), size: 0, mtime: 0, kind: EntryKind::Drive });
                servers.chain(shares).collect()
            }
            Some(NetView { addr: Some(a), shares, state: NetState::Ready, .. }) => {
                shares.iter().map(|(n, _)| Entry { name: n.clone(), path: a.with_share(n).url(), size: 0, mtime: 0, kind: EntryKind::Folder }).collect()
            }
            _ => Vec::new(),
        }
    }

    fn load_network(&mut self, keep: Vec<String>, fresh: bool) -> bool {
        self.net_vols = vfs::with(|fs| fs.volumes()).unwrap_or_default().into_iter().filter(|v| is_share(&v.kind)).map(|v| v.path).collect();
        let mut list = self.network_entries();
        self.sort_list(&mut list);
        let changed = list != self.entries || self.free.is_some() || self.offline.is_some();
        self.missing = false;
        self.free = None;
        self.offline = None;
        if changed || fresh {
            self.selected = list.iter().map(|e| keep.contains(&e.path)).collect();
            self.entries = list;
        }
        self.seen = vfs::generation();
        self.refresh_at = timer::now() + timer::us_to_ticks(REFRESH_US);
        changed || fresh
    }

    fn load(&mut self, fresh: bool) -> bool {
        let keep = if fresh { Vec::new() } else { self.selection() };
        if self.in_network() {
            return self.load_network(keep, fresh);
        }
        let path = self.path.clone();
        let all = vfs::with(|fs| fs.volumes()).unwrap_or_default();
        let inside = |v: &&vfs::Volume| path == v.path || path.starts_with(&format!("{}/", v.path));
        let here = all.iter().filter(|v| !v.system && inside(v)).max_by_key(|v| v.path.len());
        self.net_vols = all.iter().filter(|v| is_share(&v.kind)).map(|v| v.path.clone()).collect();
        let share = here.filter(|v| is_share(&v.kind)).map(|v| v.path.clone());
        let result = vfs::with(|fs| {
            let id = fs.resolve(vfs::ROOT, &path)?;
            if !fs.node(id).is_some_and(|n| n.is_dir()) {
                return Err(Error::NotDirectory);
            }
            let vols: Vec<String> = all.iter().filter(|v| !v.system).map(|v| v.path.clone()).collect();
            let free = fs.volume_of(id).and_then(|v| all.iter().find(|x| x.id == v)).map(|v| v.free).or_else(|| {
                let (used, quota, _, _) = fs.usage();
                Some(quota.saturating_sub(used) as u64)
            });
            let mut out = Vec::new();
            for c in fs.children(id)? {
                let Some(n) = fs.node(c) else { continue };
                if n.name.starts_with('.') || HIDDEN.contains(&n.name.as_str()) {
                    continue;
                }
                let p = join(&path, &n.name);
                let kind = if vols.contains(&p) {
                    EntryKind::Drive
                } else if n.is_dir() || (n.kind == vfs::Kind::Link && fs.resolve(id, &n.name).ok().and_then(|t| fs.node(t)).is_some_and(|t| t.is_dir())) {
                    EntryKind::Folder
                } else {
                    kind_of(&n.name)
                };
                out.push(Entry { name: n.name.clone(), path: p, size: n.len, mtime: n.mtime, kind });
            }
            Ok((out, free))
        });
        let offline = share.and_then(|p| vfs::with(|fs| fs.volumes()).unwrap_or_default().into_iter().find(|v| v.path == p).and_then(|v| v.health));
        if offline != self.offline {
            println!("files: {path} {}", offline.as_deref().unwrap_or("is back online"));
            self.offline = offline;
        }
        let (mut list, free) = match result {
            Some(Ok(v)) => v,
            Some(Err(_)) if self.offline.is_some() => {
                self.missing = true;
                self.entries.clear();
                self.selected.clear();
                self.refresh_at = timer::now() + timer::us_to_ticks(REFRESH_US);
                return true;
            }
            Some(Err(_)) => {
                let home_ok = vfs::with(|fs| fs.resolve(vfs::ROOT, &self.home).is_ok()).unwrap_or(false);
                let fallback = if home_ok && self.path != self.home { self.home.clone() } else { "/".to_string() };
                if fallback != self.path {
                    self.path = fallback;
                    return self.load(true);
                }
                self.missing = true;
                self.entries.clear();
                self.selected.clear();
                return true;
            }
            None => return false,
        };
        self.missing = false;
        self.watch();
        self.sort_list(&mut list);
        let changed = list != self.entries || free != self.free;
        if changed || fresh {
            self.selected = list.iter().map(|e| keep.contains(&e.path)).collect();
            self.entries = list;
            self.free = free;
            // The re-read can change what an index means (a copy or a delete that
            // ends re-reads the folder): look the entry up again by path, and give
            // the rename up if the file is gone.
            if let Some(r) = &mut self.rename {
                match self.entries.iter().position(|e| e.path == r.path) {
                    Some(j) => r.i = j,
                    None => self.rename = None,
                }
            }
        }
        let mounts_changed = self.seen != vfs::generation();
        self.seen = vfs::generation();
        self.refresh_at = timer::now() + timer::us_to_ticks(self.refresh_us());
        changed || fresh || mounts_changed
    }

    fn sort_list(&self, list: &mut [Entry]) {
        let (by, asc) = self.sort;
        list.sort_by(|a, b| {
            let name = || a.name.to_lowercase().cmp(&b.name.to_lowercase());
            let o = match by {
                Sort::Name => name(),
                Sort::Date => a.mtime.cmp(&b.mtime).then_with(name),
                Sort::Size => (if a.dir() { 0 } else { a.size + 1 }).cmp(&(if b.dir() { 0 } else { b.size + 1 })).then_with(name),
                Sort::Kind => kind_text(a).cmp(&kind_text(b)).then_with(name),
            };
            if asc { o } else { o.reverse() }
        });
    }

    fn select_paths(&mut self, paths: &[String]) {
        for (e, s) in self.entries.iter().zip(self.selected.iter_mut()) {
            *s = paths.contains(&e.path);
        }
        self.anchor = self.selected.iter().position(|&s| s);
        if let Some(i) = self.anchor {
            self.reveal(i);
        }
    }

    fn poll_network(&mut self) -> bool {
        let Some(nv) = &mut self.net else { return false };
        let Some(id) = nv.job else { return false };
        match connect::poll(id) {
            connect::Reply::Pending => return false,
            connect::Reply::Done(body) => {
                nv.job = None;
                nv.shares = connect::shares_of(&body);
                nv.state = NetState::Ready;
                println!("files: {} has {} share(s): {}", nv.name, nv.shares.len(), nv.shares.iter().map(|s| s.0.as_str()).collect::<Vec<_>>().join(", "));
            }
            connect::Reply::Failed(kind, text) => {
                nv.job = None;
                let smb = nv.addr.as_ref().is_some_and(|a| a.smb);
                nv.state = if smb && matches!(kind.as_str(), "NeedPassword" | "Auth" | "Denied") {
                    NetState::NeedAuth
                } else {
                    let fallback = connect::Address { smb, user: None, host: nv.name.clone(), port: None, path: String::new(), query: String::new() };
                    NetState::Failed(connect::explain(&kind, &text, nv.addr.as_ref().unwrap_or(&fallback)).0)
                };
                println!("files: {} could not list its shares: {kind} {text}", nv.name);
            }
        }
        self.load(true);
        true
    }

    pub fn notify_fd(&self) -> Option<i32> {
        (self.notify >= 0).then_some(self.notify as i32)
    }

    fn remote(&self) -> bool {
        self.net_vols.iter().any(|v| self.path == *v || self.path.starts_with(&format!("{v}/")))
    }

    fn thumb_ok(&self, e: &Entry) -> bool {
        e.kind == EntryKind::Image && (e.size <= NET_THUMB_MAX || !self.remote())
    }

    fn refresh_us(&self) -> u64 {
        let watched = self.watching.as_ref().is_some_and(|(p, wd)| *wd >= 0 && *p == self.path);
        if watched && !self.remote() && self.offline.is_none() { WATCHED_US } else { REFRESH_US }
    }

    fn watch(&mut self) {
        if self.notify < 0 || self.watching.as_ref().is_some_and(|(p, _)| *p == self.path) {
            return;
        }
        if let Some((_, wd)) = self.watching.take()
            && wd >= 0
        {
            syscall(SYS_INOTIFY_RM_WATCH, self.notify as u64, wd as u64, 0, 0);
        }
        let path = format!("{}\0", self.path);
        let wd = syscall(SYS_INOTIFY_ADD_WATCH, self.notify as u64, path.as_ptr() as u64, WATCH_MASK, 0);
        self.watching = Some((self.path.clone(), wd));
    }

    fn notified(&mut self) -> bool {
        if self.notify < 0 {
            return false;
        }
        let mut buf = [0u8; 4096];
        let mut any = false;
        while syscall(SYS_READ, self.notify as u64, buf.as_mut_ptr() as u64, buf.len() as u64, 0) > 0 {
            any = true;
        }
        any
    }

    pub fn tick(&mut self, now: u64, visible: bool) -> bool {
        if self.notified() {
            self.refresh_at = now;
        }
        let mut changed = self.poll_network();
        let busy = copier::busy();
        if visible && (!busy || now >= self.busy_load_at) && (vfs::generation() != self.seen || now >= self.refresh_at) && self.rename.is_none() && self.dragging.is_none() {
            changed |= self.load(false);
            self.busy_load_at = now + timer::us_to_ticks(BUSY_LOAD_US);
        }
        if visible && self.ops.is_empty() {
            let size = self.m.p(ICON);
            let end = now + timer::us_to_ticks(BUDGET_US);
            let mut waiting = Vec::new();
            while !self.thumb_want.is_empty() {
                let p = self.thumb_want.remove(0);
                if let Some(e) = self.entries.iter().find(|e| e.path == p) {
                    if thumbs::make(&e.path, e.mtime, size) {
                        changed = true;
                    } else {
                        waiting.push(p);
                    }
                }
                if timer::now() >= end {
                    break;
                }
            }
            self.thumb_want.extend(waiting);
        }
        if let Some((p, w, h)) = &self.big_wait
            && crate::decoder::ready(p, *w, *h, false)
        {
            self.big_wait = None;
            changed = true;
        }
        changed
    }

    pub fn deadline(&self, now: u64) -> Option<u64> {
        if self.net.as_ref().is_some_and(|n| n.job.is_some()) {
            return Some(now + timer::us_to_ticks(NET_POLL_US));
        }
        if !self.ops.is_empty() {
            return Some(now + timer::us_to_ticks(BUSY_TICK_US));
        }
        if !self.thumb_want.is_empty() || self.big_wait.is_some() { Some(now) } else { Some(self.refresh_at.max(now)) }
    }

    fn bar_h(&self, m: &M) -> i32 {
        if self.net.is_some() || self.offline.is_some() { m.p(BAR) } else { 0 }
    }

    fn bar_rect(&self, m: &M) -> Rect {
        let side = m.p(SIDEBAR);
        Rect::new(side, m.p(TOOLBAR) + self.tabs_h, self.size.0 - side, self.bar_h(m))
    }

    fn bar_text(&self) -> Option<(String, Option<&'static str>, bool)> {
        if let Some(why) = &self.offline {
            return Some((format!("{why}…"), None, true));
        }
        let nv = self.net.as_ref()?;
        if nv.addr.is_none() {
            if let NetState::Failed(why) = &nv.state {
                return Some((why.clone(), Some("Connect to Server…"), true));
            }
            let n = connect::servers().len();
            let text = if n == 0 { String::from("Looking for SMB and NFS servers on this network…") } else { format!("{n} file server{} found on this network", if n == 1 { "" } else { "s" }) };
            return Some((text, Some("Connect to Server…"), false));
        }
        Some(match &nv.state {
            NetState::Loading => (format!("Connecting to “{}”…", nv.name), None, false),
            NetState::Ready => (format!("Connected as: {}", nv.creds.who()), Some("Connect As…"), false),
            NetState::NeedAuth => (format!("“{}” needs a name and password to show its shares.", nv.name), Some("Connect As…"), true),
            NetState::Failed(why) => (why.clone(), Some("Connect As…"), true),
        })
    }

    fn content(&self, m: &M) -> Rect {
        let side = m.p(SIDEBAR);
        let top = m.p(TOOLBAR) + self.tabs_h + self.bar_h(m);
        Rect::new(side, top, self.size.0 - side, self.size.1 - top - m.p(STATUS))
    }

    fn cols(&self, m: &M) -> i32 {
        ((self.content(m).w - m.p(16.0)) / m.p(CELL_W)).max(1)
    }

    fn item_rect(&self, m: &M, i: usize) -> Rect {
        let c = self.content(m);
        match self.view {
            View::Icons => {
                let cols = self.cols(m);
                let cw = (c.w - m.p(16.0)) / cols;
                let (col, row) = (i as i32 % cols, i as i32 / cols);
                Rect::new(c.x + m.p(8.0) + col * cw, c.y + m.p(10.0) + row * m.p(CELL_H) - self.scroll, cw, m.p(CELL_H))
            }
            View::List => Rect::new(c.x, c.y + m.p(HEADER) + i as i32 * m.p(ROW) - self.scroll, c.w, m.p(ROW)),
            View::Gallery => Rect::new(c.x + m.p(10.0) + i as i32 * m.p(FILM) - self.scroll, c.bottom() - m.p(STRIP) + m.p(8.0), m.p(FILM), m.p(STRIP) - m.p(16.0)),
        }
    }

    fn hit_rect(&self, m: &M, i: usize) -> Rect {
        let r = self.item_rect(m, i);
        match self.view {
            View::Icons => {
                let icon = m.p(ICON);
                let label_w = font::measure(Face::Regular, m.small, &self.entries[i].name).min(r.w - m.p(8.0)) + m.p(10.0);
                let top = Rect::new(r.x + (r.w - icon) / 2 - m.p(4.0), r.y + m.p(2.0), icon + m.p(8.0), icon + m.p(4.0));
                top.union(&Rect::new(r.x + (r.w - label_w) / 2, r.y + icon + m.p(6.0), label_w, m.p(32.0)))
            }
            View::List | View::Gallery => r,
        }
    }

    fn total_h(&self, m: &M) -> i32 {
        match self.view {
            View::Icons => {
                let rows = (self.entries.len() as i32 + self.cols(m) - 1) / self.cols(m);
                rows * m.p(CELL_H) + m.p(20.0)
            }
            View::List => m.p(HEADER) + self.entries.len() as i32 * m.p(ROW) + m.p(8.0),
            View::Gallery => self.entries.len() as i32 * m.p(FILM) + m.p(20.0),
        }
    }

    fn view_len(&self, m: &M) -> i32 {
        let c = self.content(m);
        if self.view == View::Gallery { c.w } else { c.h }
    }

    pub fn pictures(&self) -> (Vec<String>, usize) {
        let picked: Vec<usize> = (0..self.entries.len()).filter(|&i| self.selected[i] && self.entries[i].kind == EntryKind::Image).collect();
        let list: Vec<usize> = if picked.len() > 1 { picked } else { (0..self.entries.len()).filter(|&i| self.entries[i].kind == EntryKind::Image).collect() };
        let start = self.anchor.and_then(|a| list.iter().position(|&i| i == a)).unwrap_or(0);
        (list.iter().map(|&i| self.entries[i].path.clone()).collect(), start)
    }

    fn has_pictures(&self) -> bool {
        self.entries.iter().any(|e| e.kind == EntryKind::Image)
    }

    fn reveal(&mut self, i: usize) {
        let m = self.m;
        if self.size.1 == 0 {
            return;
        }
        let c = self.content(&m);
        let r = self.item_rect(&m, i);
        if self.view == View::Gallery {
            if r.x < c.x {
                self.scroll -= c.x + m.p(10.0) - r.x;
            } else if r.right() > c.right() {
                self.scroll += r.right() - c.right() + m.p(10.0);
            }
            self.scroll = self.scroll.max(0);
            return;
        }
        let top = c.y + if self.view == View::List { m.p(HEADER) } else { 0 };
        if r.y < top {
            self.scroll -= top - r.y;
        } else if r.bottom() > c.bottom() {
            self.scroll += r.bottom() - c.bottom();
        }
        self.scroll = self.scroll.max(0);
    }

    fn at(&self, m: &M, x: i32, y: i32) -> Option<usize> {
        let c = self.content(m);
        if !c.contains(x, y) || (self.view == View::List && y < c.y + m.p(HEADER)) {
            return None;
        }
        (0..self.entries.len()).find(|&i| self.hit_rect(m, i).contains(x, y))
    }

    fn place_at(&self, x: i32, y: i32) -> Option<&Place> {
        self.places.iter().find(|(r, _)| r.contains(x, y)).map(|(_, p)| p)
    }

    pub fn wheel(&mut self, m: &M, d: i32) -> bool {
        let max = (self.total_h(m) - self.view_len(m)).max(0);
        let next = (self.scroll - d * m.p(40.0)).clamp(0, max);
        if next != self.scroll {
            self.scroll = next;
            return true;
        }
        false
    }

    fn clear(&mut self) {
        self.selected.iter_mut().for_each(|s| *s = false);
    }

    pub fn select_all(&mut self) {
        self.selected.iter_mut().for_each(|s| *s = true);
    }

    pub fn in_band(&self, m: &M, x: i32, y: i32) -> bool {
        let side = m.p(SIDEBAR);
        let tb = m.p(TOOLBAR);
        if y >= tb || self.rename.is_some() {
            return false;
        }
        if x < side {
            return self.place_at(x, y).is_none();
        }
        let nav = nav_rects(m, side);
        let mut controls = vec![nav[0], nav[1], view_rect(m, self.size.0)];
        if !self.in_bin() && self.has_pictures() {
            controls.push(play_rect(m, self.size.0));
        }
        if self.in_bin() {
            controls.push(empty_rect(m, self.size.0));
        }
        !controls.iter().any(|r| r.contains(x, y))
    }

    pub fn click(&mut self, m: &M, x: i32, y: i32, double: bool) -> bool {
        self.commit_rename();
        let side = m.p(SIDEBAR);
        if y < m.p(TOOLBAR) && x >= side {
            let nav = nav_rects(m, side);
            if nav[0].contains(x, y) {
                self.go_back();
                return true;
            }
            if nav[1].contains(x, y) {
                self.go_forward();
                return true;
            }
            let v = view_rect(m, self.size.0);
            if v.contains(x, y) {
                self.set_view([View::Icons, View::List, View::Gallery][((x - v.x) * 3 / v.w).clamp(0, 2) as usize]);
                return true;
            }
            if !self.in_bin() && self.has_pictures() && play_rect(m, self.size.0).contains(x, y) {
                let (paths, start) = self.pictures();
                self.requests.push(Request::Slideshow(paths, start));
                return true;
            }
            if self.in_bin() && empty_rect(m, self.size.0).contains(x, y) && !self.entries.is_empty() {
                self.requests.push(Request::EmptyBin);
                return true;
            }
            return false;
        }
        if let Some(b) = self.bar_button
            && b.contains(x, y)
            && let Some(nv) = &self.net
        {
            match &nv.addr {
                Some(addr) => {
                    println!("files: connect as… for {}", nv.name);
                    self.requests.push(Request::ConnectAs(addr.clone(), nv.creds.clone()));
                }
                None => {
                    println!("files: connect to server from Network");
                    self.requests.push(Request::ConnectServer);
                }
            }
            return true;
        }
        if x < side {
            if let Some(p) = self.place_at(x, y).cloned() {
                let eject_hit = p.eject.is_some() && x >= side - m.p(30.0);
                if eject_hit {
                    self.eject(p.eject.unwrap_or(0));
                } else {
                    self.go(&p.path, true);
                }
                return true;
            }
            return false;
        }
        let c = self.content(m);
        if self.view == View::List && y >= c.y && y < c.y + m.p(HEADER) {
            let col = self.list_cols(m);
            let by = if x < col[1] {
                Sort::Name
            } else if x < col[2] {
                Sort::Date
            } else if x < col[3] {
                Sort::Size
            } else {
                Sort::Kind
            };
            self.sort = if self.sort.0 == by { (by, !self.sort.1) } else { (by, true) };
            let mut list = std::mem::take(&mut self.entries);
            let sel = self.selection();
            self.sort_list(&mut list);
            self.entries = list;
            self.select_paths(&sel);
            return true;
        }
        if !c.contains(x, y) {
            return false;
        }
        let mods = input::modifiers();
        match self.at(m, x, y) {
            Some(i) => {
                if double {
                    self.open(i);
                    return true;
                }
                let was = self.selected[i];
                if mods & input::SHIFT != 0 && self.anchor.is_some() {
                    let a = self.anchor.unwrap_or(i);
                    let (lo, hi) = (a.min(i), a.max(i));
                    for (k, s) in self.selected.iter_mut().enumerate() {
                        *s = (lo..=hi).contains(&k);
                    }
                } else if mods & input::GUI != 0 {
                    self.selected[i] = !was;
                    self.anchor = Some(i);
                } else {
                    if !was {
                        self.clear();
                        self.selected[i] = true;
                    }
                    self.anchor = Some(i);
                }
                self.press = Some(Press::Item { index: i, x, y, was_selected: was });
            }
            None => {
                if mods & (input::SHIFT | input::GUI) == 0 {
                    self.clear();
                }
                self.press = Some(Press::Band { x, y: y + self.scroll });
            }
        }
        true
    }

    pub fn drag(&mut self, m: &M, x: i32, y: i32) -> bool {
        if self.in_network() && matches!(self.press, Some(Press::Item { .. })) {
            return false;
        }
        match self.press.clone() {
            Some(Press::Item { index, x: px, y: py, .. }) => {
                if index >= self.entries.len() {
                    return false;
                }
                if self.dragging.is_none() && ((x - px).abs() > m.p(5.0) || (y - py).abs() > m.p(5.0)) {
                    if !self.selected[index] {
                        self.clear();
                        self.selected[index] = true;
                    }
                    self.dragging = Some(Dragging { paths: self.selection(), x, y, target: None });
                }
                if self.dragging.is_some() {
                    let target = self.drop_target(m, x, y);
                    if let Some(d) = &mut self.dragging {
                        d.x = x;
                        d.y = y;
                        d.target = target;
                    }
                    return true;
                }
                false
            }
            Some(Press::Band { x: bx, y: by }) => {
                let c = self.content(m);
                let (x, y) = (x.clamp(c.x, c.right()), y.clamp(c.y, c.bottom()));
                let (ay, cy) = (by - self.scroll, y);
                let band = Rect::new(bx.min(x), ay.min(cy), (bx - x).abs(), (ay - cy).abs());
                self.band = Some(band);
                for i in 0..self.entries.len() {
                    let hit = !self.hit_rect(m, i).intersect(&band).is_empty();
                    self.selected[i] = hit;
                }
                if y >= c.bottom() - m.p(4.0) {
                    self.wheel(m, -1);
                } else if y <= c.y + m.p(4.0) {
                    self.wheel(m, 1);
                }
                true
            }
            None => false,
        }
    }

    fn drop_target(&self, m: &M, x: i32, y: i32) -> Option<String> {
        let d = self.dragging.as_ref()?;
        let target = if x < m.p(SIDEBAR) {
            self.place_at(x, y).map(|p| p.path.clone()).filter(|p| !p.starts_with(NET))?
        } else {
            if self.in_network() {
                return None;
            }
            let i = self.at(m, x, y)?;
            let e = &self.entries[i];
            if !e.dir() || self.selected[i] {
                return None;
            }
            e.path.clone()
        };
        if d.paths.iter().any(|p| *p == target || target.starts_with(&format!("{p}/")) || parent_of(p) == target) {
            return None;
        }
        Some(target)
    }

    pub fn release(&mut self, m: &M) -> bool {
        let press = self.press.take();
        let had_band = self.band.take().is_some();
        if let Some(d) = self.dragging.take() {
            if let Some(t) = d.target {
                self.transfer(&d.paths, &t, false);
            }
            return true;
        }
        if let Some(Press::Item { index, was_selected: true, .. }) = press
            && index < self.selected.len()
            && input::modifiers() & (input::SHIFT | input::GUI) == 0
            && self.selection().len() > 1
        {
            self.clear();
            self.selected[index] = true;
        }
        let _ = m;
        had_band || press.is_some()
    }

    fn open(&mut self, i: usize) {
        let e = self.entries[i].clone();
        if let Some(nv) = &self.net
            && let Some(addr) = &nv.addr
        {
            let a = addr.with_share(&e.name);
            println!("files: open share {} on {}", e.name, nv.name);
            self.requests.push(Request::Mount(a, nv.creds.clone()));
            return;
        }
        if e.dir() {
            self.go(&e.path, true);
        } else {
            self.requests.push(Request::Open(e.path, e.kind));
        }
    }

    pub fn open_selected(&mut self) {
        let sel: Vec<usize> = (0..self.entries.len()).filter(|&i| self.selected[i]).collect();
        if let [i] = sel[..] {
            self.open(i);
        } else {
            for i in sel {
                let e = self.entries[i].clone();
                if !e.dir() {
                    self.requests.push(Request::Open(e.path, e.kind));
                }
            }
        }
    }

    pub fn set_view(&mut self, v: View) {
        if v != self.view {
            println!("files: view {v:?}");
            self.view = v;
            self.scroll = 0;
            if let Some(i) = self.anchor {
                self.reveal(i);
            }
        }
    }

    pub fn start_rename(&mut self) {
        if self.in_network() {
            return;
        }
        if let Some(i) = (0..self.entries.len()).find(|&i| self.selected[i])
            && self.entries[i].kind != EntryKind::Drive
        {
            let e = self.entries[i].clone();
            // Only the stem of a file is editable: the extension (from the last dot,
            // when the name has one that is not a leading dot) is kept and
            // re-appended on commit, matching macOS where the name without its
            // extension is selected; an .app is split as now. A plain folder has
            // no extension at all, so its whole name is editable.
            let (stem, ext) = if e.kind == EntryKind::Folder && !e.name.ends_with(".app") {
                (e.name.clone(), String::new())
            } else {
                match e.name.rfind('.') {
                    Some(j) if j > 0 => (e.name[..j].to_string(), e.name[j..].to_string()),
                    _ => (e.name.clone(), String::new()),
                }
            };
            self.rename = Some(Rename { i, path: e.path, stem, ext, sel: true });
            self.reveal(i);
            println!("files: rename started");
        }
    }

    fn commit_rename(&mut self) {
        let Some(r) = self.rename.take() else { return };
        // The rename keeps the file's path, not just its index: the folder may
        // have been re-read since it started, and the index can mean another file.
        let Some(e) = self.entries.iter().find(|e| e.path == r.path).cloned() else {
            return;
        };
        // Compared before the spaces are trimmed: "a .txt" left as it is stays "a .txt".
        if format!("{}{}", r.stem, r.ext) == e.name {
            println!("files: rename ended, the name is the same");
            return;
        }
        let stem = r.stem.trim().to_string();
        if stem.is_empty() {
            self.alert("The name can't be empty.", "Type a name, then press Return.");
            println!("files: rename refused: an empty name");
            return;
        }
        if !valid(&stem) {
            self.alert(&format!("The name “{stem}” can't be used."), "A name can't contain “/” and can't be “.” or “..”.");
            println!("files: rename refused: the name can't be used");
            return;
        }
        let name = format!("{stem}{}", r.ext);
        if name == e.name {
            println!("files: rename ended, the name is the same");
            return;
        }
        let parent = self.path.clone();
        let res = vfs::with(|fs| {
            let id = fs.resolve_link(vfs::ROOT, &e.path)?;
            let dir = fs.resolve(vfs::ROOT, &parent)?;
            if let Ok(other) = fs.lookup(dir, &name)
                && other != id
            {
                return Err(Error::Exists);
            }
            fs.rename(id, dir, &name)
        });
        match res {
            Some(Ok(())) => {
                self.load(true);
                self.select_paths(&[join(&parent, &name)]);
                println!("files: renamed");
            }
            Some(Err(err)) => {
                self.alert(&format!("“{}” couldn't be renamed.", e.name), &format!("It failed because {}.", why(err)));
                println!("files: rename refused: {}", why(err));
            }
            None => {}
        }
    }

    /// True while an in-progress rename is up; the window's Cmd-key handling uses
    /// this so that, while a name is being typed, no file shortcut reaches the item.
    pub fn renaming(&self) -> bool {
        self.rename.is_some()
    }

    /// Ends the in-progress rename keeping the name typed so far (as a click
    /// elsewhere does), for the window's Cmd-key handling; true if an alert came
    /// up over the ending, in which case the shortcut must not go on to its work.
    pub fn end_rename(&mut self) -> bool {
        let alerts = self.requests.iter().filter(|r| matches!(r, Request::Alert(_, _))).count();
        self.commit_rename();
        self.requests.iter().filter(|r| matches!(r, Request::Alert(_, _))).count() > alerts
    }

    /// Field commands for the in-progress rename, invoked from the window's Cmd-key
    /// handling: ⌘⌫ clears the field, ⌘A marks the whole name with its extension,
    /// ⌘C and ⌘V work on the text through the window's clipboard.
    pub fn field_clear(&mut self) {
        if let Some(r) = &mut self.rename {
            r.stem.clear();
            r.sel = false;
        }
    }

    pub fn field_select_all(&mut self) {
        if let Some(r) = &mut self.rename {
            // The extension joins the marked part, so that the next key replaces
            // the whole name, as on the Mac.
            r.stem.push_str(&r.ext);
            r.ext.clear();
            r.sel = true;
        }
    }

    pub fn field_copy(&mut self) {
        if let Some(r) = &mut self.rename {
            window::set_clipboard(&r.stem);
            println!("files: copied the name to the clipboard");
        }
    }

    pub fn field_paste(&mut self) {
        if let Some(r) = &mut self.rename {
            let t = window::clipboard();
            // Only the first line of the clipboard, with no control characters, kept
            // inside the 255-byte limit of a name.
            // A marked stem is replaced; otherwise the text is added at the end.
            if r.sel {
                r.stem.clear();
                r.sel = false;
            }
            for c in t.split('\n').next().unwrap_or("").chars().filter(|c| !c.is_control()) {
                if r.stem.len() + r.ext.len() + c.len_utf8() > 255 {
                    break;
                }
                r.stem.push(c);
            }
            println!("files: pasted from the clipboard");
        }
    }

    fn alert(&mut self, title: &str, message: &str) {
        self.requests.push(Request::Alert(title.to_string(), message.to_string()));
    }

    pub fn new_folder(&mut self) {
        if self.in_network() {
            return;
        }
        let (dir, uid, gid) = (self.path.clone(), self.uid, self.gid);
        let r = vfs::with(|fs| {
            let d = fs.resolve(vfs::ROOT, &dir)?;
            let name = unique(fs, d, "untitled folder", false);
            fs.create(d, &name, true, uid, gid)?;
            Ok(name)
        });
        match r {
            Some(Ok(name)) => {
                self.load(true);
                self.select_paths(&[join(&dir, &name)]);
                self.start_rename();
            }
            Some(Err(e)) => self.alert("The folder couldn't be made.", &format!("It failed because {}.", why(e))),
            None => {}
        }
    }

    pub fn ask_delete(&mut self) {
        if self.in_network() {
            return;
        }
        let sel: Vec<String> = self.entries.iter().zip(&self.selected).filter(|(e, s)| **s && e.kind != EntryKind::Drive).map(|(e, _)| e.path.clone()).collect();
        if !sel.is_empty() {
            self.requests.push(Request::Delete(sel));
        }
    }

    pub fn trash_selected(&mut self) {
        if self.in_network() {
            return;
        }
        if self.in_bin() {
            self.put_back_selected();
            return;
        }
        let sel: Vec<String> = self.entries.iter().zip(&self.selected).filter(|(e, s)| **s && e.kind != EntryKind::Drive).map(|(e, _)| e.path.clone()).collect();
        if sel.is_empty() {
            return;
        }
        self.trash(&sel);
    }

    pub fn trash(&mut self, paths: &[String]) {
        let rest = self.move_to_bin(paths);
        if !rest.is_empty() {
            self.requests.push(Request::DeleteNow(rest));
        }
    }

    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    pub fn reveal_path(&mut self, p: &str) {
        self.select_paths(&[p.to_string()]);
    }

    pub fn dragging_paths(&self) -> Vec<String> {
        self.dragging.as_ref().map(|d| d.paths.clone()).unwrap_or_default()
    }

    pub fn dragged(&self) -> Option<(usize, EntryKind)> {
        let d = self.dragging.as_ref()?;
        let kind = self.entries.iter().find(|e| d.paths.first() == Some(&e.path)).map_or(EntryKind::Other, |e| e.kind);
        Some((d.paths.len(), kind))
    }

    pub fn folder_at(&self, m: &M, x: i32, y: i32) -> Option<String> {
        if x < m.p(SIDEBAR) {
            return self.place_at(x, y).map(|p| p.path.clone()).filter(|p| !p.starts_with(NET));
        }
        if self.in_network() {
            return None;
        }
        let i = self.at(m, x, y)?;
        self.entries[i].dir().then(|| self.entries[i].path.clone())
    }

    pub fn drop_into(&mut self, paths: &[String], dest: &str) {
        if dest.starts_with(NET) {
            return;
        }
        let paths: Vec<String> = paths.iter().filter(|p| p.as_str() != dest && !dest.starts_with(&format!("{p}/"))).cloned().collect();
        if paths.is_empty() {
            return;
        }
        let cross = vfs::with(|fs| {
            let to = fs.resolve(vfs::ROOT, dest).ok().map(|d| fs.volume_of(d));
            paths.iter().any(|p| fs.resolve_link(vfs::ROOT, p).ok().map(|s| fs.volume_of(s)) != to)
        })
        .unwrap_or(false);
        println!("files: dropped {} item(s) into {dest}", paths.len());
        self.transfer(&paths, dest, cross);
    }

    pub fn put_back_selected(&mut self) {
        let sel = self.selection();
        if !sel.is_empty() && self.in_bin() {
            self.put_back(&sel);
        }
    }

    pub fn delete(&mut self, paths: &[String]) {
        let mut failed = None;
        let bin = self.bin();
        let (uid, gid) = (self.uid, self.gid);
        for p in paths {
            let r = vfs::with(|fs| {
                let id = fs.resolve_link(vfs::ROOT, p)?;
                fs.remove(id, true)?;
                if parent_of(p) == bin {
                    let mut index = read_index(fs, &bin);
                    index.retain(|(n, _)| n != base_name(p));
                    let _ = write_index(fs, &bin, &index, uid, gid);
                }
                Ok(())
            });
            thumbs::forget(p);
            if let Some(Err(e)) = r {
                failed = Some((p.clone(), e));
            }
        }
        self.load(true);
        if let Some((p, e)) = failed {
            self.alert(&format!("“{}” couldn't be deleted.", base_name(&p)), &format!("It failed because {}.", why(e)));
        }
    }

    pub fn eject(&mut self, id: usize) {
        let what = vfs::with(|fs| fs.path(id)).unwrap_or_default();
        match vfs::with(|fs| fs.eject(id)) {
            Some(Ok(_)) => {
                println!("files: ejected {what}");
                if vfs::with(|fs| fs.resolve(vfs::ROOT, &self.path).is_err()).unwrap_or(false) {
                    let h = self.home.clone();
                    self.go(&h, false);
                } else {
                    self.load(true);
                }
            }
            Some(Err(e)) => self.alert("The disk couldn't be ejected.", &format!("It failed because {}. Close files on it and try again.", why(e))),
            None => self.alert("The disk couldn't be ejected.", "It is busy. Wait for copying to finish and try again."),
        }
    }

    pub fn paste(&mut self, paths: &[String]) {
        if self.in_network() {
            return;
        }
        let dest = self.path.clone();
        self.transfer(paths, &dest, true);
    }

    fn transfer(&mut self, paths: &[String], dest: &str, copy: bool) {
        let (uid, gid) = (self.uid, self.gid);
        let mut job = Plan::new(if copy { copier::COPYING } else { copier::MOVING }, paths.len(), dest);
        let mut moved = Vec::new();
        let mut problem: Option<(String, Error)> = None;
        vfs::with(|fs| {
            let Ok(dir) = fs.resolve(vfs::ROOT, dest) else {
                problem = Some((dest.to_string(), Error::NotFound));
                return;
            };
            if uid != 0 && !fs.node(dir).is_some_and(|n| n.allows(uid, gid, 2)) {
                problem = Some((dest.to_string(), Error::Permission));
                return;
            }
            let mut reserved: Vec<String> = Vec::new();
            for p in paths {
                let Ok(src) = fs.resolve_link(vfs::ROOT, p) else { continue };
                if fs.is_ancestor(src, dir) {
                    problem = Some((p.clone(), Error::InvalidName));
                    continue;
                }
                let name = base_name(p).to_string();
                let same_dir = parent_of(p) == dest;
                if !copy && same_dir {
                    continue;
                }
                let mut target = unique(fs, dir, &name, same_dir);
                let mut n = 2;
                while reserved.contains(&target) {
                    target = format!("{name} {n}");
                    n += 1;
                }
                reserved.push(target.clone());
                if !copy && fs.volume_of(src) == fs.volume_of(dir) {
                    match fs.rename(src, dir, &target) {
                        Ok(()) => moved.push(join(dest, &target)),
                        Err(e) => problem = Some((p.clone(), e)),
                    }
                    continue;
                }
                let dst = join(dest, &target);
                job.select.push(dst.clone());
                plan(fs, src, &dst, &mut job);
                if !copy {
                    job.tasks.push_back(Task::Remove(p.clone()));
                }
            }
        });
        if let Some((p, e)) = problem {
            let verb = if copy { "copied" } else { "moved" };
            self.alert(&format!("“{}” couldn't be {verb}.", base_name(&p)), &format!("It failed because {}.", why(e)));
        }
        if !moved.is_empty() {
            self.load(true);
            if dest == self.path {
                self.select_paths(&moved);
            }
        }
        if !job.tasks.is_empty() {
            println!("files: {} {} item(s), {}", job.verb.to_lowercase(), job.count, human(job.total));
            self.ops.push(copier::start(job));
            self.requests.push(Request::Activity);
        }
    }

    pub fn owns(&self, id: u64) -> bool {
        self.ops.contains(&id)
    }

    pub fn finished(&mut self, op: &Op, end: End) {
        self.ops.retain(|&i| i != op.id);
        let verb = op.verb.to_lowercase();
        match end {
            End::Failed(p, e) => {
                let rest = if op.verb == DELETING { "The rest is still in the Bin." } else { "Items already copied stay where they are." };
                println!("files: {verb} stopped at {p}: {}", why(e));
                self.alert(&format!("{} stopped at “{}”.", op.verb, base_name(&p)), &format!("It failed because {}. {rest}", why(e)));
                self.load(true);
            }
            End::Stopped(half) => {
                match half {
                    Some(h) => println!("files: {verb} stopped, removed the unfinished {h}"),
                    None => println!("files: {verb} stopped"),
                }
                self.load(true);
            }
            End::Done => {
                println!("files: {verb} done");
                if op.verb == DELETING {
                    let bin = self.bin();
                    let (uid, gid) = (self.uid, self.gid);
                    vfs::with(|fs| {
                        let _ = write_index(fs, &bin, &[], uid, gid);
                    });
                }
                self.load(true);
                if !op.select.is_empty() && op.select.iter().all(|p| parent_of(p) == self.path) {
                    let select = op.select.clone();
                    self.select_paths(&select);
                }
            }
        }
    }

    pub fn key(&mut self, m: &M, k: Key) -> bool {
        if let Some(r) = &mut self.rename {
            match k {
                Key::Enter => self.commit_rename(),
                Key::Esc => {
                    self.rename = None;
                    println!("files: rename cancelled");
                }
                Key::Back | Key::Delete if r.sel => {
                    r.stem.clear();
                    r.sel = false;
                }
                Key::Back => {
                    r.stem.pop();
                }
                Key::Char(c) if !c.is_control() => {
                    if r.sel {
                        r.stem.clear();
                        r.sel = false;
                    }
                    if r.stem.len() + r.ext.len() + c.len_utf8() <= 255 {
                        r.stem.push(c);
                    }
                }
                // End and the right arrow put the caret at the end of the whole name:
                // the extension joins the editable part, not marked, so that
                // Backspace then goes into the extension.
                Key::Right | Key::End => {
                    r.stem.push_str(&r.ext);
                    r.ext.clear();
                    r.sel = false;
                }
                // Left and Home keep the in-progress rename and its extension as it
                // stands: they neither cancel it nor change the name being typed.
                Key::Left | Key::Home => {}
                _ => return false,
            }
            return true;
        }
        let n = self.entries.len();
        if n == 0 {
            return false;
        }
        let cur = self.anchor.filter(|&i| i < n);
        let cols = match self.view {
            View::Icons => self.cols(m) as usize,
            View::List => 1,
            View::Gallery => 0,
        };
        let next = match k {
            Key::Enter => {
                self.start_rename();
                return true;
            }
            Key::Right if self.view != View::List => cur.map_or(0, |i| (i + 1).min(n - 1)),
            Key::Left if self.view != View::List => cur.map_or(0, |i| i.saturating_sub(1)),
            Key::Down | Key::Up if cols == 0 => return false,
            Key::Down => cur.map_or(0, |i| if i + cols < n { i + cols } else { i }),
            Key::Up => cur.map_or(0, |i| i.saturating_sub(cols)),
            Key::Home => 0,
            Key::End => n - 1,
            Key::Char(' ') if timer::now() > self.typed.1 => {
                if let Some(e) = self.selected_entry().filter(|e| !e.dir()) {
                    self.requests.push(Request::QuickLook(e.path.clone(), e.kind));
                    return true;
                }
                return false;
            }
            Key::Char(c) if !c.is_control() => {
                let now = timer::now();
                if now > self.typed.1 {
                    self.typed.0.clear();
                }
                self.typed.0.push(c.to_ascii_lowercase());
                self.typed.1 = now + timer::us_to_ticks(TYPE_US);
                let prefix = self.typed.0.clone();
                match self.entries.iter().position(|e| e.name.to_lowercase().starts_with(&prefix)) {
                    Some(i) => i,
                    None => return false,
                }
            }
            _ => return false,
        };
        let extend = input::modifiers() & input::SHIFT != 0 && matches!(k, Key::Up | Key::Down | Key::Left | Key::Right);
        if extend {
            self.selected[next] = true;
        } else {
            self.clear();
            self.selected[next] = true;
        }
        self.anchor = Some(next);
        self.reveal(next);
        true
    }

    fn list_cols(&self, m: &M) -> [i32; 4] {
        let c = self.content(m);
        let w = c.w;
        let kind_w = m.p(110.0).min(w / 5);
        let size_w = m.p(80.0).min(w / 6);
        let date_w = m.p(170.0).min(w / 3);
        let x3 = c.right() - kind_w;
        let x2 = x3 - size_w;
        let x1 = x2 - date_w;
        [c.x, x1, x2, x3]
    }

    fn refresh_places(&mut self, m: &M) {
        let place = |label: &str, path: String, glyph: Glyph, section: u8| Place { label: label.to_string(), path, glyph, eject: None, section, offline: false };
        let mut places = vec![
            place(&self.home_label(), self.home.clone(), Glyph::Home, 0),
            place("Documents", join(&self.home, "Documents"), Glyph::Doc, 0),
            place("Downloads", join(&self.home, "Downloads"), Glyph::Download, 0),
            place("Pictures", join(&self.home, "Pictures"), Glyph::Picture, 0),
            place("Bin", self.bin(), Glyph::Bin, 0),
            place("Bramble", "/".to_string(), Glyph::Computer, 1),
        ];
        for v in vfs::with(|fs| fs.volumes()).unwrap_or_default().into_iter().filter(|v| !v.system) {
            let share = is_share(&v.kind);
            let glyph = if share { Glyph::NetDrive } else { Glyph::Drive };
            places.push(Place { label: v.name.clone(), path: v.path.clone(), glyph, eject: Some(v.id), section: 1, offline: share && v.health.is_some() });
        }
        places.push(place("Network", NET.to_string(), Glyph::Globe, 1));
        for srv in connect::servers() {
            places.push(place(&srv.name, srv.place(), Glyph::Display, 2));
        }
        let side = m.p(SIDEBAR);
        let mut y = m.p(TOOLBAR) + m.p(4.0);
        let mut section = 255;
        self.places.clear();
        for p in places {
            if p.section != section {
                section = p.section;
                y += m.p(24.0);
            }
            self.places.push((Rect::new(m.p(8.0), y, side - m.p(16.0), m.p(26.0)), p));
            y += m.p(26.0);
        }
        let log: Vec<String> = self.places.iter().map(|(r, p)| format!("{}{}@{},{}", p.label, if p.offline { " (interrupted)" } else { "" }, r.x + r.w / 2, r.y + r.h / 2)).collect();
        let log = log.join("|");
        if log != self.places_log {
            println!("files: sidebar {log}");
            self.places_log = log;
        }
    }

    fn icon_for(&self, e: &Entry, small: bool) -> Rc<Surface> {
        let i = usize::from(small);
        if e.path.starts_with(NET) {
            self.icons.server[i].clone()
        } else if e.kind == EntryKind::Drive && self.net_vols.contains(&e.path) {
            self.icons.net[i].clone()
        } else {
            self.icons.of(e.kind, &e.name, small)
        }
    }

    fn draw_bar(&mut self, s: &mut Surface, m: &M) {
        self.bar_button = None;
        let Some((text, button, warn)) = self.bar_text() else {
            self.bar_log.clear();
            return;
        };
        let t = theme::get();
        let r = self.bar_rect(m);
        if r.h <= 0 {
            return;
        }
        s.fill(r, t.window);
        if warn {
            s.blend_fill(r, with_alpha(rgb(255, 159, 10), if t.dark { 46 } else { 40 }));
        }
        s.fill(Rect::new(r.x, r.bottom() - 1, r.w, 1), t.line);
        let (asc, desc) = font::metrics(Face::Regular, m.font);
        let mut x = r.x + m.p(14.0);
        if warn {
            let cx = (x + m.p(7.0)) as f32;
            let cy = (r.y + r.h / 2) as f32;
            s.circle(cx, cy, m.f(7.5), rgb(255, 159, 10));
            s.fill(Rect::new(cx as i32 - m.p(1.0), cy as i32 - m.p(4.5), m.p(2.0).max(1), m.p(5.5)), rgb(255, 255, 255));
            s.fill(Rect::new(cx as i32 - m.p(1.0), cy as i32 + m.p(2.5), m.p(2.0).max(1), m.p(2.0).max(1)), rgb(255, 255, 255));
            x += m.p(22.0);
        } else if self.net.as_ref().is_some_and(|n| n.state == NetState::Loading) {
            let cx = (x + m.p(7.0)) as f32;
            let cy = (r.y + r.h / 2) as f32;
            let turn = (timer::now() / 90_000 % 8) as f32;
            for k in 0..8 {
                let a = (k as f32 + turn) * core::f32::consts::PI / 4.0;
                let fade = 40 + (k * 26) as u32;
                s.line(cx + crate::gfx::cos(a) * m.f(3.0), cy + crate::gfx::sin(a) * m.f(3.0), cx + crate::gfx::cos(a) * m.f(7.0), cy + crate::gfx::sin(a) * m.f(7.0), m.f(1.8), with_alpha(t.dim, fade.min(255)));
            }
            x += m.p(22.0);
        }
        let right = match button {
            Some(label) => {
                let br = ui::button_rect(m, r.right() - m.p(12.0), r.y, r.h, label);
                ui::button(s, m, br, label, false);
                self.bar_button = Some(br);
                br.x - m.p(12.0)
            }
            None => r.right() - m.p(12.0),
        };
        let line = ui::ellipsize(Face::Regular, m.font, &text, right - x);
        font::draw(s, x as f32, r.y + (r.h + asc - desc) / 2, Face::Regular, m.font, &line, t.text, r);
        let log = match self.bar_button {
            Some(b) => format!("{text} button {} {}", b.x + b.w / 2, b.y + b.h / 2),
            None => text,
        };
        if log != self.bar_log {
            println!("files: bar {log}");
            self.bar_log = log;
        }
    }

    pub fn draw(&mut self, s: &mut Surface, m: &M, active: bool) {
        if self.m.s != m.s {
            self.m = *m;
            self.icons = Icons::new(m);
        }
        self.size = (s.w, s.h);
        self.refresh_places(m);
        let b = s.bounds();
        let side = m.p(SIDEBAR);
        let tb = m.p(TOOLBAR);
        let accent = prefs::accent();
        let clip = b;
        let t = theme::get();
        s.fill(b, t.content);
        let c = self.content(m);
        match self.view {
            View::Icons => self.draw_icons(s, m, c, active),
            View::List => self.draw_list(s, m, c, active),
            View::Gallery => self.draw_gallery(s, m, c, active),
        }
        if self.entries.is_empty() {
            let msg = match &self.net {
                Some(NetView { addr: None, name, .. }) if name.is_empty() => "No file servers have been found on the network yet.",
                Some(NetView { addr: None, .. }) => "",
                Some(NetView { state: NetState::Loading, .. }) => "",
                Some(NetView { state: NetState::Ready, .. }) => "This server has no shared folders you can use.",
                Some(_) => "Choose Connect As… to sign in to this server.",
                None if self.offline.is_some() => "The server is not answering. Files will show this folder when it is back.",
                None if self.missing => "This folder can't be opened.",
                None => "This folder is empty.",
            };
            draw_centered(s, c.x + c.w / 2, c.y + c.h / 2, Face::Regular, m.font, msg, theme::get().dim, clip);
            if self.path == NET {
                let hint = ui::ellipsize(Face::Regular, m.small, "To reach a server by its address, use Connect to Server (⌘K).", c.w - m.p(24.0));
                draw_centered(s, c.x + c.w / 2, c.y + c.h / 2 + m.p(22.0), Face::Regular, m.small, &hint, theme::get().dim, clip);
            }
        }
        if let Some(band) = self.band {
            s.blend_fill(band.intersect(&c), with_alpha(accent, 40));
            s.rounded_border(band.intersect(&c), 0.0, 1.0, with_alpha(accent, 160));
        }
        self.draw_bar(s, m);
        let st = Rect::new(side, b.h - m.p(STATUS), b.w - side, m.p(STATUS));
        s.fill(st, t.window);
        s.fill(Rect::new(st.x, st.y, st.w, 1), t.line);
        let (asc, desc) = font::metrics(Face::Regular, m.small);
        let base = st.y + (st.h + asc - desc) / 2;
        let count = self.entries.len();
        let picked = self.selected.iter().filter(|&&s| s).count();
        let mut text = if picked > 0 { format!("{picked} of {count} selected") } else { format!("{count} item{}", if count == 1 { "" } else { "s" }) };
        if self.offline.is_some() {
            text = String::from("Server connection interrupted");
        }
        if let Some(f) = self.free {
            text.push_str(&format!(", {} available", human(f)));
        }
        draw_centered(s, st.x + st.w / 2, base, Face::Regular, m.small, &text, theme::get().dim, clip);
        s.fill(Rect::new(side, 0, b.w - side, tb), if active { t.toolbar } else { t.toolbar_off });
        if !theme::glass() {
            s.fill(Rect::new(side, tb - 1, b.w - side, 1), t.line);
        }
        let nav = nav_rects(m, side);
        let glass = theme::glass();
        if glass {
            ui::capsule(s, m, nav[0].union(&nav[1]));
        }
        for (i, r) in nav.iter().enumerate() {
            let on = if i == 0 { self.can_back() } else { self.can_forward() };
            ui::chevron(s, m, (r.x + r.w / 2) as f32, (r.y + r.h / 2) as f32, m.f(11.0), i as i32, if on { t.glyph } else { t.faint });
        }
        let v = view_rect(m, b.w);
        let segs = ui::segmented_bar(s, m, v, 3, self.view as usize);
        let ink = t.glyph;
        let g0 = segs[0];
        for k in 0..4 {
            let (dx, dy) = (k % 2, k / 2);
            s.fill(Rect::new(g0.x + g0.w / 2 - m.p(6.0) + dx * m.p(7.0), g0.y + g0.h / 2 - m.p(6.0) + dy * m.p(7.0), m.p(5.0), m.p(5.0)), ink);
        }
        let g1 = segs[1];
        for k in 0..3 {
            s.fill(Rect::new(g1.x + g1.w / 2 - m.p(7.0), g1.y + g1.h / 2 - m.p(5.0) + k * m.p(4.5), m.p(14.0), m.p(1.6).max(1)), ink);
        }
        let g2 = segs[2];
        s.rounded_border(Rect::new(g2.x + g2.w / 2 - m.p(8.0), g2.y + g2.h / 2 - m.p(7.0), m.p(16.0), m.p(10.0)), m.f(1.5), m.f(1.4), ink);
        for k in 0..3 {
            s.fill(Rect::new(g2.x + g2.w / 2 - m.p(8.0) + k * m.p(6.0), g2.y + g2.h / 2 + m.p(5.0), m.p(4.0), m.p(2.5).max(1)), ink);
        }
        let mut title_right = v.x;
        if !self.in_bin() && self.has_pictures() {
            let pr = play_rect(m, b.w);
            if glass {
                ui::capsule(s, m, pr);
            } else {
                ui::button(s, m, pr, "", false);
            }
            let (cx, cy) = ((pr.x + pr.w / 2) as f32, (pr.y + pr.h / 2) as f32);
            let u = m.f(1.0);
            crate::gfx::fill_polygon(s, &[(cx - 4.0 * u, cy - 6.0 * u), (cx + 6.0 * u, cy), (cx - 4.0 * u, cy + 6.0 * u)], ink, pr);
            title_right = pr.x;
        }
        if self.in_bin() {
            let e = empty_rect(m, b.w);
            if glass {
                ui::capsule(s, m, e);
                let (asc, desc) = font::metrics(Face::Regular, m.font);
                draw_centered(s, e.x + e.w / 2, e.y + (e.h + asc - desc) / 2, Face::Regular, m.font, "Empty", t.text, clip);
            } else {
                ui::button(s, m, e, "Empty", false);
            }
            title_right = e.x;
        }
        let title = ui::ellipsize(Face::Bold, m.f(15.0), &self.title(), title_right - nav[1].right() - m.p(24.0));
        let (tasc, tdesc) = font::metrics(Face::Bold, m.f(15.0));
        font::draw(s, (nav[1].right() + m.p(12.0)) as f32, (tb + tasc - tdesc) / 2, Face::Bold, m.f(15.0), &title, if active { t.text } else { t.dim }, clip);
        s.fill(Rect::new(0, 0, side, b.h), if active { t.sidebar } else { t.sidebar_off });
        s.fill(Rect::new(side - 1, 0, 1, b.h), t.divider);
        let (asc, desc) = font::metrics(Face::Regular, m.font);
        let mut last = 255;
        let target = self.dragging.as_ref().and_then(|d| d.target.clone());
        for (r, p) in &self.places {
            if p.section != last {
                last = p.section;
                let h = ["Favourites", "Locations", "Shared"].get(p.section as usize).copied().unwrap_or("");
                font::draw(s, (r.x + m.p(6.0)) as f32, r.y - m.p(7.0), Face::Bold, m.f(11.0), h, theme::get().dim, clip);
            }
            let here = p.path == self.path;
            let drop = target.as_deref() == Some(p.path.as_str());
            if here || drop {
                s.rounded(*r, m.f(if theme::glass() { 8.0 } else { 6.0 }), if drop { with_alpha(accent, 70) } else { t.hover });
            }
            let gx = (r.x + m.p(16.0)) as f32;
            let gy = (r.y + r.h / 2) as f32;
            let side_bg = if active { t.sidebar } else { t.sidebar_off };
            let bg = if here || drop { crate::gfx::blend(side_bg, t.hover) } else { side_bg };
            art::glyph(s, p.glyph, gx, gy, m.f(14.0), accent, bg);
            let lw = r.w - m.p(36.0) - if p.eject.is_some() { m.p(24.0) } else { 0 } - if p.offline { m.p(18.0) } else { 0 };
            let label = ui::ellipsize(Face::Regular, m.font, &p.label, lw);
            let end = font::draw(s, (r.x + m.p(30.0)) as f32, r.y + (r.h + asc - desc) / 2, Face::Regular, m.font, &label, if p.offline { t.dim } else { t.text }, clip);
            if p.offline {
                let (cx, cy) = (end + m.f(10.0), (r.y + r.h / 2) as f32);
                s.circle(cx, cy, m.f(6.0), rgb(255, 159, 10));
                let k = m.p(1.5).max(1);
                s.fill(Rect::new(cx as i32 - k / 2, cy as i32 - m.p(3.5), k, m.p(4.0)), rgb(255, 255, 255));
                s.fill(Rect::new(cx as i32 - k / 2, cy as i32 + m.p(1.5), k, k), rgb(255, 255, 255));
            }
            if p.eject.is_some() {
                ui::eject_glyph(s, (r.right() - m.p(12.0)) as f32, (r.y + r.h / 2) as f32, m.f(10.0), t.dim);
            }
        }
        if let Some(d) = &self.dragging {
            let n = d.paths.len();
            let first = self.entries.iter().find(|e| d.paths.first() == Some(&e.path)).map_or((EntryKind::Other, ""), |e| (e.kind, e.name.as_str()));
            let icon = self.icons.of(first.0, first.1, false);
            let mut ghost = Surface::new(icon.w, icon.h, 0);
            for (o, p) in ghost.px.iter_mut().zip(&icon.px) {
                *o = with_alpha(*p, 170);
            }
            s.blit(&ghost, d.x - icon.w / 2, d.y - icon.h / 2, clip);
            if n > 1 {
                let t = format!("{n}");
                let tw = font::measure(Face::Bold, m.small, &t);
                let br = Rect::new(d.x + icon.w / 2 - tw - m.p(8.0), d.y - icon.h / 2, tw + m.p(12.0), m.p(18.0));
                s.rounded(br, m.f(9.0), rgb(255, 59, 48));
                let (a2, d2) = font::metrics(Face::Bold, m.small);
                font::draw(s, (br.x + m.p(6.0)) as f32, br.y + (br.h + a2 - d2) / 2, Face::Bold, m.small, &t, rgb(255, 255, 255), clip);
            }
        }
    }

    fn draw_icons(&mut self, s: &mut Surface, m: &M, c: Rect, active: bool) {
        let accent = prefs::accent();
        let target = self.dragging.as_ref().and_then(|d| d.target.clone());
        let icon = m.p(ICON);
        let (asc, desc) = font::metrics(Face::Regular, m.small);
        let line = m.p(15.0);
        let mut want = Vec::new();
        for i in 0..self.entries.len() {
            let r = self.item_rect(m, i);
            if r.bottom() < c.y || r.y > c.bottom() {
                continue;
            }
            let e = &self.entries[i];
            let sel = self.selected[i];
            let ir = Rect::new(r.x + (r.w - icon) / 2, r.y + m.p(4.0), icon, icon);
            if sel || target.as_deref() == Some(e.path.as_str()) {
                s.rounded(ir.grow(m.p(3.0)).intersect(&c), m.f(6.0), theme::get().hover);
            }
            let mut drawn = false;
            if self.thumb_ok(e) {
                let look = thumbs::draw(&e.path, e.mtime, icon, |p| {
                    let r = Rect::new(ir.x + (icon - p.w) / 2, ir.y + (icon - p.h) / 2, p.w, p.h);
                    s.fill(r.grow(1).intersect(&c), theme::get().divider);
                    s.blit(p, r.x, r.y, c);
                });
                drawn = look == Look::Drawn;
                if look == Look::Missing {
                    want.push(e.path.clone());
                }
            }
            if !drawn {
                s.blit(&self.icon_for(e, false), ir.x, ir.y, c);
            }
            let renaming = self.rename.as_ref().filter(|r| r.i == i).map(|r| (r.stem.clone(), r.ext.clone(), r.sel));
            let text = renaming.as_ref().map_or_else(|| e.name.clone(), |(stem, ext, _)| format!("{stem}{ext}"));
            let lines = match &renaming {
                Some(..) => vec![text.clone()],
                None => wrap2(&e.name, m.small, r.w - m.p(10.0)),
            };
            let mut y = ir.bottom() + m.p(6.0);
            let widest = lines.iter().map(|l| font::measure(Face::Regular, m.small, l)).max().unwrap_or(0);
            let pill = Rect::new(r.x + (r.w - widest) / 2 - m.p(5.0), y, widest + m.p(10.0), line * lines.len() as i32 + m.p(3.0));
            if let Some((stem, ext, sel)) = &renaming {
                let full = format!("{stem}{ext}");
                let tw = font::measure(Face::Regular, m.small, &full);
                let fw = (tw + m.p(14.0)).clamp(m.p(60.0), r.w + m.p(20.0));
                let field = Rect::new(r.x + (r.w - fw) / 2, y - m.p(1.0), fw, line + m.p(5.0));
                s.fill(field.intersect(&c), theme::get().field);
                s.rounded_border(field.grow(m.p(2.0)).intersect(&c.grow(m.p(3.0))), m.f(4.0), m.f(2.5), with_alpha(accent, 130));
                let tx = field.x + (field.w - tw) / 2;
                if *sel {
                    // The part without the extension is marked; the extension stays normal.
                    let stem_w = font::measure(Face::Regular, m.small, stem);
                    s.blend_fill(Rect::new(tx - m.p(1.0), field.y + m.p(2.0), stem_w + m.p(2.0), field.h - m.p(4.0)).intersect(&c), with_alpha(accent, 80));
                }
                font::draw(s, tx as f32, field.y + (field.h + asc - desc) / 2, Face::Regular, m.small, &full, theme::get().text, c);
                if !*sel {
                    s.fill(Rect::new(tx + tw + m.p(1.0), field.y + m.p(3.0), m.p(1.0).max(1), field.h - m.p(6.0)).intersect(&c), accent);
                }
                continue;
            }
            if sel {
                s.rounded(pill.intersect(&c), m.f(4.0), if active { accent } else { theme::get().selection_off });
            }
            for l in &lines {
                let tw = font::measure(Face::Regular, m.small, l);
                let color = if sel && active { rgb(255, 255, 255) } else { theme::get().text };
                font::draw(s, (r.x + (r.w - tw) / 2) as f32, y + (line + asc - desc) / 2 + m.p(1.0), Face::Regular, m.small, l, color, c);
                y += line;
            }
        }
        for p in want {
            if !self.thumb_want.contains(&p) {
                self.thumb_want.push(p);
            }
        }
    }

    fn draw_gallery(&mut self, s: &mut Surface, m: &M, c: Rect, active: bool) {
        let accent = prefs::accent();
        let t = theme::get();
        let strip = Rect::new(c.x, c.bottom() - m.p(STRIP), c.w, m.p(STRIP));
        let info_h = m.p(44.0);
        let view = Rect::new(c.x + m.p(16.0), c.y + m.p(14.0), c.w - m.p(32.0), strip.y - c.y - m.p(14.0) - info_h);
        let pick = self.anchor.filter(|&i| i < self.entries.len() && self.selected[i]).or_else(|| (!self.entries.is_empty()).then_some(0));
        if let Some(i) = pick {
            let e = self.entries[i].clone();
            let mut detail = kind_text(&e);
            if e.kind == EntryKind::Image && view.w > m.p(16.0) && view.h > m.p(16.0) {
                let fresh = |b: &Big| b.path == e.path && b.mtime == e.mtime && b.area == (view.w, view.h);
                if !self.big.as_ref().is_some_and(fresh) {
                    match crate::decoder::request(&e.path, view.w, view.h, false) {
                        crate::decoder::Ask::Ready(r) => {
                            self.big_wait = None;
                            let (pic, dims) = match r {
                                Ok(p) => (Ok(p.surface), p.source),
                                Err(why) => (Err(why), None),
                            };
                            self.big = Some(Big { path: e.path.clone(), mtime: e.mtime, area: (view.w, view.h), pic, dims });
                        }
                        crate::decoder::Ask::Waiting => self.big_wait = Some((e.path.clone(), view.w, view.h)),
                    }
                }
                if !self.big.as_ref().is_some_and(fresh) {
                    draw_centered(s, view.x + view.w / 2, view.y + view.h / 2, Face::Regular, m.small, "Loading…", t.dim, c);
                }
                if let Some(b) = self.big.as_ref().filter(|b| fresh(b)) {
                    match &b.pic {
                        Ok(p) => {
                            let r = Rect::new(view.x + (view.w - p.w) / 2, view.y + (view.h - p.h) / 2, p.w, p.h);
                            s.fill(r.grow(1).intersect(&c), t.divider);
                            s.blit(p, r.x, r.y, c);
                        }
                        Err(msg) => draw_centered(s, view.x + view.w / 2, view.y + view.h / 2, Face::Regular, m.small, msg, t.dim, c),
                    }
                    if let Some((w, h)) = b.dims {
                        detail.push_str(&format!(" · {w} × {h}"));
                    }
                }
            } else {
                let ic = self.icon_for(&e, false);
                s.blit(&ic, view.x + (view.w - ic.w) / 2, view.y + (view.h - ic.h) / 2, c);
            }
            if !e.dir() {
                detail.push_str(&format!(" · {}", human(e.size)));
            }
            detail.push_str(&format!(" · {}", date_text(e.mtime)));
            let y = view.bottom() + m.p(18.0);
            let name = ui::ellipsize(Face::Bold, m.font, &e.name, c.w - m.p(40.0));
            draw_centered(s, c.x + c.w / 2, y, Face::Bold, m.font, &name, t.text, c);
            let detail = ui::ellipsize(Face::Regular, m.small, &detail, c.w - m.p(40.0));
            draw_centered(s, c.x + c.w / 2, y + m.p(18.0), Face::Regular, m.small, &detail, t.dim, c);
        }
        s.fill(strip, t.window);
        s.fill(Rect::new(strip.x, strip.y, strip.w, 1), t.line);
        let icon = m.p(ICON);
        let mut want = Vec::new();
        for i in 0..self.entries.len() {
            let r = self.item_rect(m, i);
            if r.right() < strip.x || r.x > strip.right() {
                continue;
            }
            let e = &self.entries[i];
            let tr = Rect::new(r.x + (r.w - icon) / 2, r.y + (r.h - icon) / 2, icon, icon);
            let shown = self.selected[i] || pick == Some(i);
            if shown {
                s.rounded(tr.grow(m.p(4.0)).intersect(&strip), m.f(7.0), if active { with_alpha(accent, 70) } else { t.hover });
            }
            let mut drawn = false;
            if self.thumb_ok(e) {
                let look = thumbs::draw(&e.path, e.mtime, icon, |p| {
                    s.blit(p, tr.x + (icon - p.w) / 2, tr.y + (icon - p.h) / 2, strip);
                });
                drawn = look == Look::Drawn;
                if look == Look::Missing {
                    want.push(e.path.clone());
                }
            }
            if !drawn {
                s.blit(&self.icon_for(e, false), tr.x, tr.y, strip);
            }
            if shown {
                s.rounded_border(tr.grow(m.p(4.0)).intersect(&strip), m.f(7.0), m.f(2.0), if active { accent } else { t.dim });
            }
        }
        for p in want {
            if !self.thumb_want.contains(&p) {
                self.thumb_want.push(p);
            }
        }
    }

    fn draw_list(&mut self, s: &mut Surface, m: &M, c: Rect, active: bool) {
        let accent = prefs::accent();
        let target = self.dragging.as_ref().and_then(|d| d.target.clone());
        let cols = self.list_cols(m);
        let (asc, desc) = font::metrics(Face::Regular, m.font);
        let row = m.p(ROW);
        let body = Rect::new(c.x, c.y + m.p(HEADER), c.w, c.h - m.p(HEADER));
        let first = ((self.scroll / row).max(0)) as usize;
        let mut i = first;
        loop {
            let r = self.item_rect(m, i);
            if r.y > body.bottom() {
                break;
            }
            if i % 2 == 1 {
                s.fill(r.intersect(&body), theme::get().stripe);
            }
            if i >= self.entries.len() {
                i += 1;
                if i > first + 200 {
                    break;
                }
                continue;
            }
            let e = &self.entries[i];
            let sel = self.selected[i];
            let drop = target.as_deref() == Some(e.path.as_str());
            if sel || drop {
                let hi = Rect::new(r.x + m.p(6.0), r.y, r.w - m.p(12.0), r.h);
                s.rounded(hi.intersect(&body), m.f(5.0), if drop { with_alpha(accent, 70) } else if active { accent } else { theme::get().selection_off });
            }
            let color = if sel && active { rgb(255, 255, 255) } else { theme::get().text };
            let dim = if sel && active { rgb(240, 240, 255) } else { theme::get().dim };
            let base = r.y + (r.h + asc - desc) / 2;
            let ic = self.icon_for(e, true);
            s.blit(&ic, cols[0] + m.p(14.0), r.y + (r.h - ic.h) / 2, body);
            let name_x = cols[0] + m.p(38.0);
            let renaming = self.rename.as_ref().filter(|r| r.i == i).map(|r| (r.stem.clone(), r.ext.clone(), r.sel));
            if let Some((stem, ext, sel)) = renaming {
                let full = format!("{stem}{ext}");
                let tw = font::measure(Face::Regular, m.font, &full);
                let field = Rect::new(name_x - m.p(4.0), r.y + m.p(1.0), cols[1] - name_x - m.p(8.0), r.h - m.p(2.0));
                s.fill(field.intersect(&body), theme::get().field);
                s.rounded_border(field.grow(m.p(2.0)).intersect(&body), m.f(4.0), m.f(2.5), with_alpha(accent, 130));
                if sel {
                    // The part without the extension is marked; the extension stays normal.
                    let stem_w = font::measure(Face::Regular, m.font, &stem);
                    s.blend_fill(Rect::new(name_x - m.p(1.0), field.y + m.p(2.0), stem_w + m.p(2.0), field.h - m.p(4.0)).intersect(&body), with_alpha(accent, 80));
                }
                font::draw(s, name_x as f32, base, Face::Regular, m.font, &full, theme::get().text, body);
                if !sel {
                    s.fill(Rect::new(name_x + tw + m.p(1.0), field.y + m.p(3.0), m.p(1.0).max(1), field.h - m.p(6.0)).intersect(&body), accent);
                }
            } else {
                let name = ui::ellipsize(Face::Regular, m.font, &e.name, cols[1] - name_x - m.p(10.0));
                font::draw(s, name_x as f32, base, Face::Regular, m.font, &name, color, body);
            }
            let date = ui::ellipsize(Face::Regular, m.font, &date_text(e.mtime), cols[2] - cols[1] - m.p(10.0));
            font::draw(s, (cols[1] + m.p(6.0)) as f32, base, Face::Regular, m.font, &date, dim, body);
            let size = if e.dir() { "--".to_string() } else { human(e.size) };
            let sw = font::measure(Face::Regular, m.font, &size);
            font::draw(s, (cols[3] - m.p(12.0) - sw) as f32, base, Face::Regular, m.font, &size, dim, body);
            let kind = ui::ellipsize(Face::Regular, m.font, &kind_text(e), c.right() - cols[3] - m.p(12.0));
            font::draw(s, (cols[3] + m.p(6.0)) as f32, base, Face::Regular, m.font, &kind, dim, body);
            i += 1;
        }
        let head = Rect::new(c.x, c.y, c.w, m.p(HEADER));
        s.fill(head, theme::get().content);
        s.fill(Rect::new(head.x, head.bottom() - 1, head.w, 1), theme::get().line);
        let (a2, d2) = font::metrics(Face::Regular, m.small);
        let names = ["Name", "Date Modified", "Size", "Kind"];
        let sorts = [Sort::Name, Sort::Date, Sort::Size, Sort::Kind];
        for k in 0..4 {
            let on = self.sort.0 == sorts[k];
            let face = if on { Face::Bold } else { Face::Regular };
            let tw = font::measure(face, m.small, names[k]);
            let x = match k {
                0 => cols[0] + m.p(14.0),
                2 => cols[3] - m.p(12.0) - tw - if on { m.p(16.0) } else { 0 },
                _ => cols[k] + m.p(6.0),
            };
            font::draw(s, x as f32, head.y + (head.h + a2 - d2) / 2, face, m.small, names[k], theme::get().dim, head);
            if on {
                ui::chevron(s, m, (x + tw + m.p(9.0)) as f32, (head.y + head.h / 2) as f32, m.f(7.0), if self.sort.1 { 3 } else { 2 }, theme::get().dim);
            }
            if k > 0 {
                s.fill(Rect::new(cols[k], head.y + m.p(5.0), 1, head.h - m.p(10.0)), theme::get().line);
            }
        }
    }

    pub fn context(&mut self, m: &M, x: i32, y: i32) -> ContextTarget {
        if x < m.p(SIDEBAR) {
            if let Some(p) = self.place_at(x, y)
                && p.eject.is_some()
            {
                return ContextTarget::Drive(p.label.clone());
            }
            return ContextTarget::None;
        }
        if !self.content(m).contains(x, y) {
            return ContextTarget::None;
        }
        match self.at(m, x, y) {
            Some(i) => {
                if !self.selected[i] {
                    self.clear();
                    self.selected[i] = true;
                    self.anchor = Some(i);
                }
                ContextTarget::Items
            }
            None => {
                self.clear();
                ContextTarget::Folder
            }
        }
    }
}

pub enum ContextTarget {
    None,
    Items,
    Folder,
    Drive(String),
}

fn plan(fs: &Vfs, src: vfs::Id, dst: &str, job: &mut Plan) {
    let mut stack = vec![(src, dst.to_string(), 0usize)];
    while let Some((id, to, depth)) = stack.pop() {
        let Some(n) = fs.node(id) else { continue };
        if n.kind == vfs::Kind::Link {
            if let Ok(target) = fs.readlink(id) {
                job.tasks.push_back(Task::Link { target, dst: to });
            }
            continue;
        }
        if n.is_dir() {
            job.tasks.push_back(Task::Dir(to.clone()));
            if depth > 64 {
                continue;
            }
            let mut kids: Vec<(String, vfs::Id)> = fs.children(id).unwrap_or_default().into_iter().filter_map(|c| fs.node(c).map(|k| (k.name, c))).collect();
            kids.sort_by(|a, b| b.0.cmp(&a.0));
            for (name, c) in kids {
                stack.push((c, join(&to, &name), depth + 1));
            }
        } else {
            job.total += n.len;
            job.tasks.push_back(Task::File { src: fs.path(id), dst: to });
        }
    }
}

fn wrap2(text: &str, size: f32, width: i32) -> Vec<String> {
    if font::measure(Face::Regular, size, text) <= width {
        return vec![text.to_string()];
    }
    let chars: Vec<char> = text.chars().collect();
    let mut cut = chars.len();
    while cut > 1 && font::measure(Face::Regular, size, &chars[..cut].iter().collect::<String>()) > width {
        cut -= 1;
    }
    let mut first: String = chars[..cut].iter().collect();
    if let Some(sp) = first.rfind([' ', '-', '_', '.'])
        && sp > first.len() / 3
    {
        first.truncate(sp + 1);
    }
    let rest: String = text[first.len()..].to_string();
    vec![first.trim_end().to_string(), middle(&rest, size, width)]
}

fn middle(text: &str, size: f32, width: i32) -> String {
    if font::measure(Face::Regular, size, text) <= width {
        return text.to_string();
    }
    let chars: Vec<char> = text.chars().collect();
    let ext = text.rfind('.').filter(|&d| text.len() - d <= 6).map_or(0, |d| text[d..].chars().count());
    let tail = (ext + if ext > 0 { 3 } else { 4 }).min(chars.len());
    let mut from = chars.len() - tail;
    while from < chars.len() - ext && matches!(chars[from], ' ' | '.' | '-' | '_') {
        from += 1;
    }
    let end: String = chars[from..].iter().collect();
    let mut cut = chars.len() - tail;
    while cut > 0 {
        let head: String = chars[..cut].iter().collect();
        let t = format!("{}…{end}", head.trim_end_matches([' ', '.', '-', '_']));
        if font::measure(Face::Regular, size, &t) <= width {
            return t;
        }
        cut -= 1;
    }
    ui::ellipsize(Face::Regular, size, text, width)
}
