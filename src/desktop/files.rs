use alloc::collections::VecDeque;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;

use super::art::{self, DocKind, Glyph};
use super::picture;
use super::prefs;
use super::thumbs::{self, Look};
use super::ui::{self, Key, human};
use super::{M, draw_centered, theme};
use crate::gfx::{Face, Rect, Surface, font, rgb, with_alpha};
use crate::vfs::{self, Error, Vfs};
use crate::{clock, input, timer};

pub const TOOLBAR: f32 = 52.0;
const SIDEBAR: f32 = 172.0;
const STATUS: f32 = 26.0;
const ICON: f32 = 64.0;
const SMALL: f32 = 18.0;
const CELL_W: f32 = 108.0;
const CELL_H: f32 = 104.0;
const ROW: f32 = 22.0;
const HEADER: f32 = 24.0;
const CHUNK: usize = 256 << 10;
const BUDGET_US: u64 = 12_000;
const REFRESH_US: u64 = 2_000_000;
const TYPE_US: u64 = 1_000_000;
const HIDDEN: [&str; 3] = ["System Volume Information", "$RECYCLE.BIN", "lost+found"];
pub const BIN: &str = ".Bin";
const DELETING: &str = "Deleting";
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
}

pub enum Request {
    Open(String, EntryKind),
    Delete(Vec<String>),
    Alert(String, String),
    Activity,
    DeleteNow(Vec<String>),
    EmptyBin,
    QuickLook(String, EntryKind),
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Sort {
    Name,
    Date,
    Size,
    Kind,
}

enum Task {
    Dir { dst: String },
    Link { target: String, dst: String },
    File { src: String, dst: String, off: u64, started: bool },
    Remove(String),
}

struct Job {
    tasks: VecDeque<Task>,
    total: u64,
    done: u64,
    verb: &'static str,
    count: usize,
    buf: Vec<u8>,
    select: Vec<String>,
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
    folder: [Surface; 2],
    drive: [Surface; 2],
    text: [Surface; 2],
    image: [Surface; 2],
    other: [Surface; 2],
}

impl Icons {
    fn new(m: &M) -> Self {
        let (b, s) = (m.p(ICON), m.p(SMALL));
        Icons {
            folder: [art::folder_icon(b), art::folder_icon(s)],
            drive: [art::drive_icon(b, true), art::drive_icon(s, true)],
            text: [art::doc_icon(b, DocKind::Text), art::doc_icon(s, DocKind::Text)],
            image: [art::doc_icon(b, DocKind::Image), art::doc_icon(s, DocKind::Image)],
            other: [art::doc_icon(b, DocKind::Other), art::doc_icon(s, DocKind::Other)],
        }
    }

    fn of(&self, k: EntryKind, small: bool) -> &Surface {
        let i = usize::from(small);
        match k {
            EntryKind::Folder => &self.folder[i],
            EntryKind::Drive => &self.drive[i],
            EntryKind::Image => &self.image[i],
            EntryKind::Text => &self.text[i],
            EntryKind::Other => &self.other[i],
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

pub fn draggable(m: &M, frame: Rect, x: i32, y: i32) -> bool {
    if y >= m.p(TOOLBAR) || y < 0 || x < 0 {
        return false;
    }
    let side = m.p(SIDEBAR);
    !(nav_rects(m, side)[0].contains(x, y) || nav_rects(m, side)[1].contains(x, y) || view_rect(m, frame.w).contains(x, y) || empty_rect(m, frame.w).contains(x, y))
}

pub fn tab_bar(m: &M, w: i32, h: i32) -> Rect {
    let side = m.p(SIDEBAR);
    Rect::new(side, m.p(TOOLBAR), w - side, h)
}

fn nav_rects(m: &M, side: i32) -> [Rect; 2] {
    let y = (m.p(TOOLBAR) - m.p(26.0)) / 2;
    let a = Rect::new(side + m.p(12.0), y, m.p(26.0), m.p(26.0));
    [a, a.offset(m.p(30.0), 0)]
}

fn empty_rect(m: &M, w: i32) -> Rect {
    let v = view_rect(m, w);
    Rect::new(v.x - m.p(76.0), v.y, m.p(64.0), v.h)
}

fn view_rect(m: &M, w: i32) -> Rect {
    Rect::new(w - m.p(14.0) - m.p(72.0), (m.p(TOOLBAR) - m.p(24.0)) / 2, m.p(72.0), m.p(24.0))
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
    rename: Option<(usize, String)>,
    rename_whole: bool,
    job: Option<Job>,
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
    m: M,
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
            rename_whole: false,
            job: None,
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
            m: *m,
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
            crate::println!("files: moved {moved} item(s) to the Bin");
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
        crate::println!("files: put back {done} item(s)");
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
        if self.job.is_some() {
            self.alert("Files is still busy.", "Wait for it to finish, then try again.");
            return;
        }
        let bin = self.bin();
        let mut job = Job { tasks: VecDeque::new(), total: 0, done: 0, verb: DELETING, count: 0, buf: Vec::new(), select: Vec::new() };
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
        crate::println!("files: emptying the Bin ({} items)", job.count);
        self.job = Some(job);
        self.requests.push(Request::Activity);
    }


    fn home_label(&self) -> String {
        base_name(&self.home).to_string()
    }

    pub fn take_requests(&mut self) -> Vec<Request> {
        core::mem::take(&mut self.requests)
    }

    pub fn busy(&self) -> bool {
        self.job.is_some()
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

    pub fn go(&mut self, path: &str, record: bool) {
        let path = if path.is_empty() { "/".to_string() } else { path.to_string() };
        if record && path != self.path {
            self.back.push(self.path.clone());
            self.fwd.clear();
        }
        if path == self.bin() {
            let (uid, gid) = (self.uid, self.gid);
            vfs::with(|fs| {
                if fs.resolve(vfs::ROOT, &path).is_err() {
                    let _ = fs.mkdir_all(&path, uid, gid);
                }
            });
        }
        self.path = path;
        self.scroll = 0;
        self.rename = None;
        self.anchor = None;
        self.thumb_want.clear();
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

    fn load(&mut self, fresh: bool) -> bool {
        let keep = if fresh { Vec::new() } else { self.selection() };
        let path = self.path.clone();
        let result = vfs::with(|fs| {
            let id = fs.resolve(vfs::ROOT, &path)?;
            if !fs.node(id).is_some_and(|n| n.is_dir()) {
                return Err(Error::NotDirectory);
            }
            let vols: Vec<String> = fs.volumes().into_iter().filter(|v| !v.system).map(|v| v.path).collect();
            let free = fs.volume_of(id).and_then(|v| fs.volumes().into_iter().find(|x| x.id == v)).map(|v| v.free).or_else(|| {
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
        let (mut list, free) = match result {
            Some(Ok(v)) => v,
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
        self.sort_list(&mut list);
        let changed = list != self.entries || free != self.free;
        if changed || fresh {
            self.selected = list.iter().map(|e| keep.contains(&e.path)).collect();
            self.entries = list;
            self.free = free;
            if let Some((i, _)) = &self.rename
                && *i >= self.entries.len()
            {
                self.rename = None;
            }
        }
        let mounts_changed = self.seen != vfs::generation();
        self.seen = vfs::generation();
        self.refresh_at = timer::now() + timer::us_to_ticks(REFRESH_US);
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

    pub fn tick(&mut self, now: u64, visible: bool) -> bool {
        let mut changed = false;
        if self.job.is_some() {
            changed |= self.run_job(now);
        }
        if visible && (vfs::generation() != self.seen || now >= self.refresh_at) && self.rename.is_none() && self.dragging.is_none() {
            changed |= self.load(false);
        }
        if visible && self.job.is_none() {
            let size = self.m.p(ICON);
            let end = now + timer::us_to_ticks(BUDGET_US);
            while !self.thumb_want.is_empty() {
                let p = self.thumb_want.remove(0);
                if let Some(e) = self.entries.iter().find(|e| e.path == p) {
                    thumbs::make(&e.path, e.mtime, size);
                    changed = true;
                }
                if timer::now() >= end {
                    break;
                }
            }
        }
        changed
    }

    pub fn deadline(&self, now: u64) -> Option<u64> {
        if self.job.is_some() || !self.thumb_want.is_empty() { Some(now) } else { Some(self.refresh_at.max(now)) }
    }

    fn content(&self, m: &M) -> Rect {
        let side = m.p(SIDEBAR);
        let top = m.p(TOOLBAR) + self.tabs_h;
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
            View::List => r,
        }
    }

    fn total_h(&self, m: &M) -> i32 {
        match self.view {
            View::Icons => {
                let rows = (self.entries.len() as i32 + self.cols(m) - 1) / self.cols(m);
                rows * m.p(CELL_H) + m.p(20.0)
            }
            View::List => m.p(HEADER) + self.entries.len() as i32 * m.p(ROW) + m.p(8.0),
        }
    }

    fn reveal(&mut self, i: usize) {
        let m = self.m;
        if self.size.1 == 0 {
            return;
        }
        let c = self.content(&m);
        let r = self.item_rect(&m, i);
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
        let c = self.content(m);
        let max = (self.total_h(m) - c.h).max(0);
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
                self.set_view(if x < v.x + v.w / 2 { View::Icons } else { View::List });
                return true;
            }
            if self.in_bin() && empty_rect(m, self.size.0).contains(x, y) && !self.entries.is_empty() {
                self.requests.push(Request::EmptyBin);
                return true;
            }
            return false;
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
            let mut list = core::mem::take(&mut self.entries);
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
            self.place_at(x, y).map(|p| p.path.clone())?
        } else {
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
            self.view = v;
            self.scroll = 0;
            if let Some(i) = self.anchor {
                self.reveal(i);
            }
        }
    }

    pub fn start_rename(&mut self) {
        if let Some(i) = (0..self.entries.len()).find(|&i| self.selected[i])
            && self.entries[i].kind != EntryKind::Drive
        {
            self.rename = Some((i, self.entries[i].name.clone()));
            self.rename_whole = true;
            self.reveal(i);
        }
    }

    fn commit_rename(&mut self) {
        let Some((i, text)) = self.rename.take() else { return };
        let Some(e) = self.entries.get(i).cloned() else { return };
        let name = text.trim().to_string();
        if name == e.name || name.is_empty() {
            return;
        }
        if !valid(&name) {
            self.alert(&format!("The name “{name}” can't be used."), "Use a name without a slash.");
            return;
        }
        let parent = self.path.clone();
        let r = vfs::with(|fs| {
            let id = fs.resolve_link(vfs::ROOT, &e.path)?;
            let dir = fs.resolve(vfs::ROOT, &parent)?;
            if let Ok(other) = fs.lookup(dir, &name)
                && other != id
            {
                return Err(Error::Exists);
            }
            fs.rename(id, dir, &name)
        });
        match r {
            Some(Ok(())) => {
                self.load(true);
                self.select_paths(&[join(&parent, &name)]);
            }
            Some(Err(err)) => self.alert(&format!("“{}” couldn't be renamed.", e.name), &format!("It failed because {}.", why(err))),
            None => {}
        }
    }

    fn alert(&mut self, title: &str, message: &str) {
        self.requests.push(Request::Alert(title.to_string(), message.to_string()));
    }

    pub fn new_folder(&mut self) {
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
        let sel: Vec<String> = self.entries.iter().zip(&self.selected).filter(|(e, s)| **s && e.kind != EntryKind::Drive).map(|(e, _)| e.path.clone()).collect();
        if !sel.is_empty() {
            self.requests.push(Request::Delete(sel));
        }
    }

    pub fn trash_selected(&mut self) {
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

    pub fn stop_rename(&mut self) {
        self.rename = None;
    }

    pub fn take_drag(&mut self) -> Option<Vec<String>> {
        self.dragging.take().map(|d| d.paths)
    }

    pub fn dragged(&self) -> Option<(usize, EntryKind)> {
        let d = self.dragging.as_ref()?;
        let kind = self.entries.iter().find(|e| d.paths.first() == Some(&e.path)).map_or(EntryKind::Other, |e| e.kind);
        Some((d.paths.len(), kind))
    }

    pub fn folder_at(&self, m: &M, x: i32, y: i32) -> Option<String> {
        if x < m.p(SIDEBAR) {
            return self.place_at(x, y).map(|p| p.path.clone());
        }
        let i = self.at(m, x, y)?;
        self.entries[i].dir().then(|| self.entries[i].path.clone())
    }

    pub fn drop_into(&mut self, paths: &[String], dest: &str) {
        let paths: Vec<String> = paths.iter().filter(|p| p.as_str() != dest && !dest.starts_with(&format!("{p}/"))).cloned().collect();
        if paths.is_empty() {
            return;
        }
        let cross = vfs::with(|fs| {
            let to = fs.resolve(vfs::ROOT, dest).ok().map(|d| fs.volume_of(d));
            paths.iter().any(|p| fs.resolve_link(vfs::ROOT, p).ok().map(|s| fs.volume_of(s)) != to)
        })
        .unwrap_or(false);
        crate::println!("files: dropped {} item(s) into {dest}", paths.len());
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
        match vfs::with(|fs| fs.eject(id)) {
            Some(Ok(_)) => {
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
        let dest = self.path.clone();
        self.transfer(paths, &dest, true);
    }

    fn transfer(&mut self, paths: &[String], dest: &str, copy: bool) {
        if self.job.is_some() {
            self.alert("Files is still copying.", "Wait for the copy to finish, then try again.");
            return;
        }
        let (uid, gid) = (self.uid, self.gid);
        let mut job = Job { tasks: VecDeque::new(), total: 0, done: 0, verb: if copy { "Copying" } else { "Moving" }, count: paths.len(), buf: Vec::new(), select: Vec::new() };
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
            crate::println!("files: {} {} item(s), {}", job.verb.to_lowercase(), job.count, human(job.total));
            self.job = Some(job);
            self.requests.push(Request::Activity);
        }
    }

    fn run_job(&mut self, now: u64) -> bool {
        let Some(mut job) = self.job.take() else { return false };
        let end = now + timer::us_to_ticks(BUDGET_US);
        let (uid, gid) = (self.uid, self.gid);
        let mut failure: Option<(String, Error)> = None;
        if job.buf.is_empty() {
            job.buf = vec![0u8; CHUNK];
        }
        while timer::now() < end {
            let Some(task) = job.tasks.front_mut() else { break };
            let step = vfs::with(|fs| -> Result<bool, (String, Error)> {
                match task {
                    Task::Dir { dst } => {
                        let (parent, name) = (parent_of(dst), base_name(dst).to_string());
                        let p = fs.resolve(vfs::ROOT, &parent).map_err(|e| (dst.clone(), e))?;
                        match fs.lookup(p, &name) {
                            Ok(_) => {}
                            Err(_) => {
                                fs.create(p, &name, true, uid, gid).map_err(|e| (dst.clone(), e))?;
                            }
                        }
                        Ok(true)
                    }
                    Task::Link { target, dst } => {
                        let p = fs.resolve(vfs::ROOT, &parent_of(dst)).map_err(|e| (dst.clone(), e))?;
                        fs.symlink(p, base_name(dst), target, uid, gid).map_err(|e| (dst.clone(), e))?;
                        Ok(true)
                    }
                    Task::File { src, dst, off, started } => {
                        let s = fs.resolve(vfs::ROOT, src).map_err(|e| (src.clone(), e))?;
                        let d = if *started {
                            fs.resolve(vfs::ROOT, dst).map_err(|e| (dst.clone(), e))?
                        } else {
                            let p = fs.resolve(vfs::ROOT, &parent_of(dst)).map_err(|e| (dst.clone(), e))?;
                            let id = fs.create(p, base_name(dst), false, uid, gid).map_err(|e| (dst.clone(), e))?;
                            *started = true;
                            id
                        };
                        let n = fs.read_at(s, *off, &mut job.buf).map_err(|e| (src.clone(), e))?;
                        if n == 0 {
                            fs.flush(d).map_err(|e| (dst.clone(), e))?;
                            return Ok(true);
                        }
                        let r = if fs.volume_of(d).is_none() { fs.write(d, &job.buf[..n], *off > 0) } else { fs.write_at(d, *off, &job.buf[..n]) };
                        r.map_err(|e| (dst.clone(), e))?;
                        *off += n as u64;
                        job.done += n as u64;
                        Ok(false)
                    }
                    Task::Remove(p) => {
                        if let Ok(id) = fs.resolve_link(vfs::ROOT, p) {
                            fs.remove(id, true).map_err(|e| (p.clone(), e))?;
                        }
                        Ok(true)
                    }
                }
            });
            match step {
                Some(Ok(true)) => {
                    job.tasks.pop_front();
                    if job.verb == DELETING {
                        job.done += 1;
                    }
                }
                Some(Ok(false)) => {}
                Some(Err(e)) => {
                    failure = Some(e);
                    break;
                }
                None => break,
            }
        }
        crate::power::watchdog_pet(crate::WATCHDOG_SECONDS);
        if let Some((p, e)) = failure {
            let rest = if job.verb == DELETING { "The rest is still in the Bin." } else { "Items already copied stay where they are." };
            self.alert(&format!("{} stopped at “{}”.", job.verb, base_name(&p)), &format!("It failed because {}. {rest}", why(e)));
            self.load(true);
            return true;
        }
        if job.tasks.is_empty() {
            crate::println!("files: {} done", job.verb.to_lowercase());
            if job.verb == DELETING {
                let bin = self.bin();
                let (uid, gid) = (self.uid, self.gid);
                vfs::with(|fs| {
                    let _ = write_index(fs, &bin, &[], uid, gid);
                });
            }
            let select = core::mem::take(&mut job.select);
            self.load(true);
            if select.iter().all(|p| parent_of(p) == self.path) {
                self.select_paths(&select);
            }
            return true;
        }
        self.job = Some(job);
        true
    }

    pub fn key(&mut self, m: &M, k: Key) -> bool {
        if let Some((_, text)) = &mut self.rename {
            match k {
                Key::Enter => self.commit_rename(),
                Key::Esc => self.rename = None,
                Key::Back | Key::Delete if self.rename_whole => text.clear(),
                Key::Back => {
                    text.pop();
                }
                Key::Char(c) if !c.is_control() && (self.rename_whole || text.len() < 255) => {
                    if self.rename_whole {
                        text.clear();
                    }
                    text.push(c);
                }
                Key::Left | Key::Right | Key::Home | Key::End => {}
                _ => return false,
            }
            self.rename_whole = false;
            return true;
        }
        let n = self.entries.len();
        if n == 0 {
            return false;
        }
        let cur = self.anchor.filter(|&i| i < n);
        let cols = if self.view == View::Icons { self.cols(m) as usize } else { 1 };
        let next = match k {
            Key::Enter => {
                self.start_rename();
                return true;
            }
            Key::Right if self.view == View::Icons => cur.map_or(0, |i| (i + 1).min(n - 1)),
            Key::Left if self.view == View::Icons => cur.map_or(0, |i| i.saturating_sub(1)),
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
        let mut places = vec![
            Place { label: self.home_label(), path: self.home.clone(), glyph: Glyph::Home, eject: None, section: 0 },
            Place { label: "Documents".to_string(), path: join(&self.home, "Documents"), glyph: Glyph::Doc, eject: None, section: 0 },
            Place { label: "Downloads".to_string(), path: join(&self.home, "Downloads"), glyph: Glyph::Download, eject: None, section: 0 },
            Place { label: "Pictures".to_string(), path: join(&self.home, "Pictures"), glyph: Glyph::Picture, eject: None, section: 0 },
            Place { label: "Bin".to_string(), path: self.bin(), glyph: Glyph::Bin, eject: None, section: 0 },
            Place { label: "Bramble".to_string(), path: "/".to_string(), glyph: Glyph::Computer, eject: None, section: 1 },
        ];
        for v in vfs::with(|fs| fs.volumes()).unwrap_or_default().into_iter().filter(|v| !v.system) {
            places.push(Place { label: v.name.clone(), path: v.path.clone(), glyph: Glyph::Drive, eject: Some(v.id), section: 1 });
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
    }

    pub fn draw(&mut self, s: &mut Surface, m: &M, active: bool) {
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
        }
        if self.entries.is_empty() {
            let msg = if self.missing { "This folder can't be opened." } else { "This folder is empty." };
            draw_centered(s, c.x + c.w / 2, c.y + c.h / 2, Face::Regular, m.font, msg, theme::get().dim, clip);
        }
        if let Some(band) = self.band {
            s.blend_fill(band.intersect(&c), with_alpha(accent, 40));
            s.rounded_border(band.intersect(&c), 0.0, 1.0, with_alpha(accent, 160));
        }
        let st = Rect::new(side, b.h - m.p(STATUS), b.w - side, m.p(STATUS));
        s.fill(st, t.window);
        s.fill(Rect::new(st.x, st.y, st.w, 1), t.line);
        let (asc, desc) = font::metrics(Face::Regular, m.small);
        let base = st.y + (st.h + asc - desc) / 2;
        let count = self.entries.len();
        let picked = self.selected.iter().filter(|&&s| s).count();
        let mut text = if picked > 0 { format!("{picked} of {count} selected") } else { format!("{count} item{}", if count == 1 { "" } else { "s" }) };
        if let Some(f) = self.free {
            text.push_str(&format!(", {} available", human(f)));
        }
        if let Some(job) = &self.job {
            let pct = (job.done * 100).checked_div(job.total).unwrap_or(0);
            let label = format!("{} {} item{}… {pct}%", job.verb, job.count, if job.count == 1 { "" } else { "s" });
            font::draw(s, (st.x + m.p(12.0)) as f32, base, Face::Regular, m.small, &label, theme::get().text, clip);
            let bar = Rect::new(st.right() - m.p(170.0), st.y + st.h / 2 - m.p(3.0), m.p(156.0), m.p(6.0));
            s.rounded(bar, m.f(3.0), t.track);
            let w = (bar.w as u64 * pct.min(100) / 100) as i32;
            if w > 0 {
                s.rounded(Rect::new(bar.x, bar.y, w.max(bar.h), bar.h), m.f(3.0), accent);
            }
        } else {
            draw_centered(s, st.x + st.w / 2, base, Face::Regular, m.small, &text, theme::get().dim, clip);
        }
        s.fill(Rect::new(side, 0, b.w - side, tb), if active { t.toolbar } else { t.toolbar_off });
        s.fill(Rect::new(side, tb - 1, b.w - side, 1), t.line);
        let nav = nav_rects(m, side);
        for (i, r) in nav.iter().enumerate() {
            let on = if i == 0 { self.can_back() } else { self.can_forward() };
            ui::chevron(s, m, (r.x + r.w / 2) as f32, (r.y + r.h / 2) as f32, m.f(11.0), i as i32, if on { t.glyph } else { t.faint });
        }
        let v = view_rect(m, b.w);
        let segs = ui::segmented(s, m, v, &["", ""], if self.view == View::Icons { 0 } else { 1 });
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
        let mut title_right = v.x;
        if self.in_bin() {
            let e = empty_rect(m, b.w);
            ui::button(s, m, e, "Empty", false);
            title_right = e.x;
        }
        let title = ui::ellipsize(Face::Bold, m.f(14.0), &self.title(), title_right - nav[1].right() - m.p(24.0));
        font::draw(s, (nav[1].right() + m.p(14.0)) as f32, tb / 2 + m.p(5.0), Face::Bold, m.f(14.0), &title, theme::get().text, clip);
        s.fill(Rect::new(0, 0, side, b.h), if active { t.sidebar } else { t.sidebar_off });
        s.fill(Rect::new(side - 1, 0, 1, b.h), t.divider);
        let (asc, desc) = font::metrics(Face::Regular, m.font);
        let mut last = 255;
        let target = self.dragging.as_ref().and_then(|d| d.target.clone());
        for (r, p) in &self.places {
            if p.section != last {
                last = p.section;
                let h = if p.section == 0 { "Favourites" } else { "Locations" };
                font::draw(s, (r.x + m.p(6.0)) as f32, r.y - m.p(7.0), Face::Bold, m.f(11.0), h, theme::get().dim, clip);
            }
            let here = p.path == self.path;
            let drop = target.as_deref() == Some(p.path.as_str());
            if here || drop {
                s.rounded(*r, m.f(6.0), if drop { with_alpha(accent, 70) } else { t.hover });
            }
            let gx = (r.x + m.p(16.0)) as f32;
            let gy = (r.y + r.h / 2) as f32;
            let side_bg = if active { t.sidebar } else { t.sidebar_off };
            let bg = if here || drop { crate::gfx::blend(side_bg, t.hover) } else { side_bg };
            art::glyph(s, p.glyph, gx, gy, m.f(14.0), accent, bg);
            let lw = r.w - m.p(36.0) - if p.eject.is_some() { m.p(24.0) } else { 0 };
            let label = ui::ellipsize(Face::Regular, m.font, &p.label, lw);
            font::draw(s, (r.x + m.p(30.0)) as f32, r.y + (r.h + asc - desc) / 2, Face::Regular, m.font, &label, theme::get().text, clip);
            if p.eject.is_some() {
                ui::eject_glyph(s, (r.right() - m.p(12.0)) as f32, (r.y + r.h / 2) as f32, m.f(10.0), t.dim);
            }
        }
        if let Some(d) = &self.dragging {
            let n = d.paths.len();
            let first = self.entries.iter().find(|e| d.paths.first() == Some(&e.path)).map_or(EntryKind::Other, |e| e.kind);
            let icon = self.icons.of(first, false);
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
            if e.kind == EntryKind::Image {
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
                s.blit(self.icons.of(e.kind, false), ir.x, ir.y, c);
            }
            let renaming = self.rename.as_ref().filter(|(k, _)| *k == i).map(|(_, t)| t.clone());
            let lines = match &renaming {
                Some(t) => vec![t.clone()],
                None => wrap2(&e.name, m.small, r.w - m.p(10.0)),
            };
            let mut y = ir.bottom() + m.p(6.0);
            let widest = lines.iter().map(|l| font::measure(Face::Regular, m.small, l)).max().unwrap_or(0);
            let pill = Rect::new(r.x + (r.w - widest) / 2 - m.p(5.0), y, widest + m.p(10.0), line * lines.len() as i32 + m.p(3.0));
            if let Some(t) = &renaming {
                let fw = (font::measure(Face::Regular, m.small, t) + m.p(14.0)).clamp(m.p(60.0), r.w + m.p(20.0));
                let field = Rect::new(r.x + (r.w - fw) / 2, y - m.p(1.0), fw, line + m.p(5.0));
                s.fill(field.intersect(&c), theme::get().field);
                s.rounded_border(field.grow(m.p(2.0)).intersect(&c.grow(m.p(3.0))), m.f(4.0), m.f(2.5), with_alpha(accent, 130));
                let tw = font::measure(Face::Regular, m.small, t);
                let tx = field.x + (field.w - tw) / 2;
                if self.rename_whole {
                    s.blend_fill(Rect::new(tx - m.p(1.0), field.y + m.p(2.0), tw + m.p(2.0), field.h - m.p(4.0)).intersect(&c), with_alpha(accent, 80));
                }
                font::draw(s, tx as f32, field.y + (field.h + asc - desc) / 2, Face::Regular, m.small, t, theme::get().text, c);
                if !self.rename_whole {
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
            let ic = self.icons.of(e.kind, true);
            s.blit(ic, cols[0] + m.p(14.0), r.y + (r.h - ic.h) / 2, body);
            let name_x = cols[0] + m.p(38.0);
            let renaming = self.rename.as_ref().filter(|(k, _)| *k == i).map(|(_, t)| t.clone());
            if let Some(t) = renaming {
                let field = Rect::new(name_x - m.p(4.0), r.y + m.p(1.0), cols[1] - name_x - m.p(8.0), r.h - m.p(2.0));
                s.fill(field.intersect(&body), theme::get().field);
                s.rounded_border(field.grow(m.p(2.0)).intersect(&body), m.f(4.0), m.f(2.5), with_alpha(accent, 130));
                let tw = font::measure(Face::Regular, m.font, &t);
                if self.rename_whole {
                    s.blend_fill(Rect::new(name_x - m.p(1.0), field.y + m.p(2.0), tw + m.p(2.0), field.h - m.p(4.0)).intersect(&body), with_alpha(accent, 80));
                }
                font::draw(s, name_x as f32, base, Face::Regular, m.font, &t, theme::get().text, body);
                if !self.rename_whole {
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
            let x = cols[k] + if k == 0 { m.p(14.0) } else { m.p(6.0) };
            let on = self.sort.0 == sorts[k];
            font::draw(s, x as f32, head.y + (head.h + a2 - d2) / 2, if on { Face::Bold } else { Face::Regular }, m.small, names[k], theme::get().dim, head);
            if on {
                let tw = font::measure(Face::Bold, m.small, names[k]);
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
                && let Some(id) = p.eject
            {
                return ContextTarget::Drive(id, p.label.clone());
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
    Drive(usize, String),
}

fn plan(fs: &Vfs, src: vfs::Id, dst: &str, job: &mut Job) {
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
            job.tasks.push_back(Task::Dir { dst: to.clone() });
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
            job.tasks.push_back(Task::File { src: fs.path(id), dst: to, off: 0, started: false });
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
    vec![first.trim_end().to_string(), ui::ellipsize(Face::Regular, size, &rest, width)]
}
