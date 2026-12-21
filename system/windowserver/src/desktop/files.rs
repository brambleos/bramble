use alloc::collections::VecDeque;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use std::fs;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::{MetadataExt, PermissionsExt};

use crate::timer;
use crate::vfs;

type Error = io::Error;

const CHUNK: usize = 256 << 10;
const BUDGET_US: u64 = 12_000;
const REFRESH_US: u64 = 2_000_000;
const HIDDEN: [&str; 3] = ["System Volume Information", "$RECYCLE.BIN", "lost+found"];
pub const BIN: &str = ".Bin";
const DELETING: &str = "Deleting";
const BIN_INDEX: &str = ".places";

fn exists(p: &str) -> bool {
    fs::symlink_metadata(p).is_ok()
}

fn own(p: &str, uid: u32, gid: u32) {
    let _ = std::os::unix::fs::lchown(p, Some(uid), Some(gid));
}

fn mkdir_all(p: &str, uid: u32, gid: u32) -> Result<(), Error> {
    let mut at = String::new();
    for part in p.split('/').filter(|x| !x.is_empty()) {
        at.push('/');
        at.push_str(part);
        if !exists(&at) {
            fs::create_dir(&at)?;
            own(&at, uid, gid);
        }
    }
    Ok(())
}

fn allows(p: &str, uid: u32, gid: u32) -> bool {
    let Ok(m) = fs::metadata(p) else { return false };
    let mode = m.permissions().mode();
    uid == 0 || (m.uid() == uid && mode & 0o200 != 0) || (m.gid() == gid && mode & 0o020 != 0) || mode & 0o002 != 0
}

fn remove_all(p: &str) -> Result<(), Error> {
    let m = fs::symlink_metadata(p)?;
    if m.is_dir() { fs::remove_dir_all(p) } else { fs::remove_file(p) }
}

pub fn bin_of(home: &str) -> String {
    join(home, BIN)
}

fn read_index(bin: &str) -> Vec<(String, String)> {
    let data = fs::read(join(bin, BIN_INDEX)).unwrap_or_default();
    String::from_utf8_lossy(&data)
        .lines()
        .filter_map(|l| l.split_once('\t'))
        .map(|(n, p)| (n.to_string(), p.to_string()))
        .collect()
}

fn write_index(bin: &str, list: &[(String, String)], uid: u32, gid: u32) -> Result<(), Error> {
    let path = join(bin, BIN_INDEX);
    let fresh = !exists(&path);
    let mut text = String::new();
    for (n, p) in list {
        text.push_str(n);
        text.push('\t');
        text.push_str(p);
        text.push('\n');
    }
    fs::write(&path, text.as_bytes())?;
    if fresh {
        own(&path, uid, gid);
    }
    Ok(())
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

pub enum Request {
    Alert(String, String),
    DeleteNow(Vec<String>),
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

pub fn why(e: &Error) -> &'static str {
    match e.raw_os_error() {
        Some(2) => "it no longer exists",
        Some(20) => "that is not a folder",
        Some(21) => "a folder has that name",
        Some(17) => "an item with that name already exists",
        Some(39) => "the folder is not empty",
        Some(28) => "there is not enough free space",
        Some(22) | Some(36) => "the name is not allowed",
        Some(16) => "it is in use",
        Some(1) | Some(13) => "you don't have permission",
        Some(30) => "the disk is read only",
        Some(18) => "it is on another disk",
        Some(19) | Some(6) => "the disk was removed",
        Some(27) => "the file is too large for this disk",
        Some(38) | Some(95) => "this disk can't do that",
        Some(40) => "it points at itself through too many links",
        _ => "the disk reported an error",
    }
}

fn denied() -> Error {
    Error::from_raw_os_error(13)
}

pub fn kind_of(name: &str) -> EntryKind {
    if super::picture::is_image(name) {
        EntryKind::Image
    } else if super::picture::is_text(name) {
        EntryKind::Text
    } else {
        EntryKind::Other
    }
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

fn unique(dir: &str, name: &str, copy: bool) -> String {
    if !exists(&join(dir, name)) {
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
        if !exists(&join(dir, &candidate)) {
            return candidate;
        }
    }
    format!("{stem} {}{ext}", timer::now())
}

pub struct Files {
    pub path: String,
    entries: Vec<Entry>,
    selected: Vec<bool>,
    job: Option<Job>,
    requests: Vec<Request>,
    seen: u64,
    refresh_at: u64,
    home: String,
    uid: u32,
    gid: u32,
}

impl Files {
    pub fn new(path: &str, home: &str, uid: u32, gid: u32) -> Self {
        for d in ["Documents", "Downloads", "Pictures"] {
            let p = join(home, d);
            if !exists(&p) {
                let _ = mkdir_all(&p, uid, gid);
            }
        }
        let mut f = Files { path: path.to_string(), entries: Vec::new(), selected: Vec::new(), job: None, requests: Vec::new(), seen: u64::MAX, refresh_at: 0, home: home.to_string(), uid, gid };
        f.load(true);
        f
    }

    pub fn bin(&self) -> String {
        bin_of(&self.home)
    }

    pub fn move_to_bin(&mut self, paths: &[String]) -> Vec<String> {
        let bin = self.bin();
        let (uid, gid) = (self.uid, self.gid);
        let mut elsewhere = Vec::new();
        let mut failed: Option<(String, Error)> = None;
        let mut moved = 0;
        if !exists(&bin)
            && let Err(e) = mkdir_all(&bin, uid, gid)
        {
            failed = Some((bin.clone(), e));
        }
        if failed.is_none() {
            let bin_vol = vfs::volume_of(&bin);
            let mut index = read_index(&bin);
            for p in paths {
                if *p == bin || p.starts_with(&format!("{bin}/")) {
                    elsewhere.push(p.clone());
                    continue;
                }
                if !exists(p) {
                    continue;
                }
                if vfs::volume_of(p) != bin_vol {
                    elsewhere.push(p.clone());
                    continue;
                }
                if !allows(&parent_of(p), uid, gid) {
                    failed = Some((p.clone(), denied()));
                    continue;
                }
                let name = unique(&bin, base_name(p), false);
                match fs::rename(p, join(&bin, &name)) {
                    Ok(()) => {
                        index.retain(|(n, _)| *n != name);
                        index.push((name, p.clone()));
                        super::thumbs::forget(p);
                        moved += 1;
                    }
                    Err(e) if e.raw_os_error() == Some(18) => elsewhere.push(p.clone()),
                    Err(e) => failed = Some((p.clone(), e)),
                }
            }
            if let Err(e) = write_index(&bin, &index, uid, gid) {
                failed = Some((join(&bin, BIN_INDEX), e));
            }
        }
        if moved > 0 {
            crate::println!("files: moved {moved} item(s) to the Bin");
        }
        self.load(true);
        if let Some((p, e)) = failed {
            self.alert(&format!("“{}” couldn't be moved to the Bin.", base_name(&p)), &format!("It failed because {}.", why(&e)));
        }
        elsewhere
    }

    pub fn bin_count(home: &str) -> usize {
        let Ok(dir) = fs::read_dir(bin_of(home)) else { return 0 };
        dir.filter_map(Result::ok).filter(|e| e.file_name() != BIN_INDEX).count()
    }

    pub fn empty_bin(&mut self) {
        if self.job.is_some() {
            self.alert("Files is still busy.", "Wait for it to finish, then try again.");
            return;
        }
        let bin = self.bin();
        let mut job = Job { tasks: VecDeque::new(), total: 0, done: 0, verb: DELETING, count: 0, buf: Vec::new(), select: Vec::new() };
        if let Ok(dir) = fs::read_dir(&bin) {
            let mut names: Vec<String> = dir.filter_map(Result::ok).map(|e| e.file_name().to_string_lossy().into_owned()).filter(|n| n != BIN_INDEX).collect();
            names.sort();
            for n in names {
                job.tasks.push_back(Task::Remove(join(&bin, &n)));
                job.count += 1;
                job.total += 1;
            }
        }
        if job.tasks.is_empty() {
            return;
        }
        crate::println!("files: emptying the Bin ({} items)", job.count);
        self.job = Some(job);
    }

    pub fn take_requests(&mut self) -> Vec<Request> {
        core::mem::take(&mut self.requests)
    }

    pub fn selection(&self) -> Vec<String> {
        self.entries.iter().zip(&self.selected).filter(|(_, s)| **s).map(|(e, _)| e.path.clone()).collect()
    }

    fn scan(&self, path: &str) -> Result<Vec<Entry>, Error> {
        if !fs::metadata(path)?.is_dir() {
            return Err(Error::from_raw_os_error(20));
        }
        let vols: Vec<String> = vfs::volumes().into_iter().filter(|v| !v.system).map(|v| v.path).collect();
        let mut out = Vec::new();
        for e in fs::read_dir(path)? {
            let Ok(e) = e else { continue };
            let name = e.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') || HIDDEN.contains(&name.as_str()) {
                continue;
            }
            let p = join(path, &name);
            let Ok(m) = fs::symlink_metadata(&p) else { continue };
            let kind = if vols.contains(&p) {
                EntryKind::Drive
            } else if m.is_dir() || (m.file_type().is_symlink() && fs::metadata(&p).is_ok_and(|t| t.is_dir())) {
                EntryKind::Folder
            } else {
                kind_of(&name)
            };
            out.push(Entry { name, path: p, size: m.len(), mtime: m.mtime().max(0) as u64, kind });
        }
        Ok(out)
    }

    fn load(&mut self, fresh: bool) -> bool {
        let keep = if fresh { Vec::new() } else { self.selection() };
        let path = self.path.clone();
        let mut list = match self.scan(&path) {
            Ok(v) => v,
            Err(_) => {
                let fallback = if exists(&self.home) && self.path != self.home { self.home.clone() } else { "/".to_string() };
                if fallback != self.path {
                    self.path = fallback;
                    return self.load(true);
                }
                self.entries.clear();
                self.selected.clear();
                return true;
            }
        };
        list.sort_by_key(|e| e.name.to_lowercase());
        let changed = list != self.entries;
        if changed || fresh {
            self.selected = list.iter().map(|e| keep.contains(&e.path)).collect();
            self.entries = list;
        }
        let mounts_changed = self.seen != vfs::generation();
        self.seen = vfs::generation();
        self.refresh_at = timer::now() + timer::us_to_ticks(REFRESH_US);
        changed || fresh || mounts_changed
    }

    fn select_paths(&mut self, paths: &[String]) {
        for (e, s) in self.entries.iter().zip(self.selected.iter_mut()) {
            *s = paths.contains(&e.path);
        }
    }

    pub fn tick(&mut self, now: u64, visible: bool) -> bool {
        let mut changed = false;
        if self.job.is_some() {
            changed |= self.run_job(now);
        }
        if visible && (vfs::generation() != self.seen || now >= self.refresh_at) {
            changed |= self.load(false);
        }
        changed
    }

    pub fn deadline(&self, now: u64) -> Option<u64> {
        if self.job.is_some() { Some(now) } else { Some(self.refresh_at.max(now)) }
    }

    fn alert(&mut self, title: &str, message: &str) {
        self.requests.push(Request::Alert(title.to_string(), message.to_string()));
    }

    pub fn new_folder(&mut self) {
        let (dir, uid, gid) = (self.path.clone(), self.uid, self.gid);
        let name = unique(&dir, "untitled folder", false);
        let p = join(&dir, &name);
        let r = if allows(&dir, uid, gid) { fs::create_dir(&p) } else { Err(denied()) };
        match r {
            Ok(()) => {
                own(&p, uid, gid);
                self.load(true);
                self.select_paths(&[p]);
            }
            Err(e) => self.alert("The folder couldn't be made.", &format!("It failed because {}.", why(&e))),
        }
    }

    /// Rename a file or folder that is a direct child of this folder, used by the
    /// desktop's in-place rename (Return on a selected icon). Returns the new
    /// path on success. Mounted volumes are not renamable.
    pub fn rename_entry(&mut self, old_path: &str, new_name: &str) -> Result<String, Error> {
        let new_name = new_name.trim();
        if new_name.is_empty()
            || new_name.contains('/')
            || new_name == "."
            || new_name == ".."
            || new_name == BIN
        {
            return Err(denied());
        }
        if parent_of(old_path) != self.path {
            return Err(denied());
        }
        let (uid, gid) = (self.uid, self.gid);
        // What has to be writable is the folder, not the file; the file keeps its owner.
        if !allows(&parent_of(old_path), uid, gid) {
            return Err(denied());
        }
        let to = join(&parent_of(old_path), new_name);
        if exists(&to) {
            return Err(Error::from_raw_os_error(17));
        }
        fs::rename(old_path, &to)?;
        let _ = self.load(true);
        Ok(to)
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

    /// Re-scan the directory now (for example before a keyboard-driven icon
    /// selection) so files created since the last scheduled refresh are seen.
    pub fn reload(&mut self) -> bool {
        self.load(true)
    }

    pub fn drop_into(&mut self, paths: &[String], dest: &str) {
        let paths: Vec<String> = paths.iter().filter(|p| p.as_str() != dest && !dest.starts_with(&format!("{p}/"))).cloned().collect();
        if paths.is_empty() {
            return;
        }
        let to = vfs::volume_of(dest);
        let cross = paths.iter().any(|p| vfs::volume_of(p) != to);
        crate::println!("files: dropped {} item(s) into {dest}", paths.len());
        self.transfer(&paths, dest, cross);
    }

    pub fn delete(&mut self, paths: &[String]) {
        let mut failed = None;
        let bin = self.bin();
        let (uid, gid) = (self.uid, self.gid);
        for p in paths {
            let r = if allows(&parent_of(p), uid, gid) { remove_all(p) } else { Err(denied()) };
            if r.is_ok() && parent_of(p) == bin {
                let mut index = read_index(&bin);
                index.retain(|(n, _)| n != base_name(p));
                let _ = write_index(&bin, &index, uid, gid);
            }
            super::thumbs::forget(p);
            if let Err(e) = r {
                failed = Some((p.clone(), e));
            }
        }
        self.load(true);
        if let Some((p, e)) = failed {
            self.alert(&format!("“{}” couldn't be deleted.", base_name(&p)), &format!("It failed because {}.", why(&e)));
        }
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
        if !fs::metadata(dest).is_ok_and(|m| m.is_dir()) {
            problem = Some((dest.to_string(), Error::from_raw_os_error(2)));
        } else if !allows(dest, uid, gid) {
            problem = Some((dest.to_string(), denied()));
        } else {
            let mut reserved: Vec<String> = Vec::new();
            let dest_vol = vfs::volume_of(dest);
            for p in paths {
                if !exists(p) {
                    continue;
                }
                if dest == p || dest.starts_with(&format!("{p}/")) {
                    problem = Some((p.clone(), Error::from_raw_os_error(22)));
                    continue;
                }
                let name = base_name(p).to_string();
                let same_dir = parent_of(p) == dest;
                if !copy && same_dir {
                    continue;
                }
                let mut target = unique(dest, &name, same_dir);
                let mut n = 2;
                while reserved.contains(&target) {
                    target = format!("{name} {n}");
                    n += 1;
                }
                reserved.push(target.clone());
                let dst = join(dest, &target);
                if !copy && vfs::volume_of(p) == dest_vol {
                    match fs::rename(p, &dst) {
                        Ok(()) => {
                            moved.push(dst);
                            continue;
                        }
                        Err(e) if e.raw_os_error() != Some(18) => {
                            problem = Some((p.clone(), e));
                            continue;
                        }
                        Err(_) => {}
                    }
                }
                job.select.push(dst.clone());
                plan(p, &dst, &mut job);
                if !copy {
                    job.tasks.push_back(Task::Remove(p.clone()));
                }
            }
        }
        if let Some((p, e)) = problem {
            let verb = if copy { "copied" } else { "moved" };
            self.alert(&format!("“{}” couldn't be {verb}.", base_name(&p)), &format!("It failed because {}.", why(&e)));
        }
        if !moved.is_empty() {
            self.load(true);
            if dest == self.path {
                self.select_paths(&moved);
            }
        }
        if !job.tasks.is_empty() {
            crate::println!("files: {} {} item(s), {}", job.verb.to_lowercase(), job.count, vfs::human(job.total));
            self.job = Some(job);
        }
    }

    fn step(task: &mut Task, buf: &mut [u8], done: &mut u64, uid: u32, gid: u32) -> Result<bool, (String, Error)> {
        match task {
            Task::Dir { dst } => {
                if !exists(dst) {
                    fs::create_dir(&*dst).map_err(|e| (dst.clone(), e))?;
                    own(dst, uid, gid);
                }
                Ok(true)
            }
            Task::Link { target, dst } => {
                std::os::unix::fs::symlink(&*target, &*dst).map_err(|e| (dst.clone(), e))?;
                own(dst, uid, gid);
                Ok(true)
            }
            Task::File { src, dst, off, started } => {
                let mut s = fs::File::open(&*src).map_err(|e| (src.clone(), e))?;
                let mut d = if *started {
                    fs::OpenOptions::new().write(true).open(&*dst).map_err(|e| (dst.clone(), e))?
                } else {
                    let f = fs::OpenOptions::new().write(true).create_new(true).open(&*dst).map_err(|e| (dst.clone(), e))?;
                    own(dst, uid, gid);
                    *started = true;
                    f
                };
                s.seek(SeekFrom::Start(*off)).map_err(|e| (src.clone(), e))?;
                let n = s.read(buf).map_err(|e| (src.clone(), e))?;
                if n == 0 {
                    d.flush().map_err(|e| (dst.clone(), e))?;
                    return Ok(true);
                }
                d.seek(SeekFrom::Start(*off)).map_err(|e| (dst.clone(), e))?;
                d.write_all(&buf[..n]).map_err(|e| (dst.clone(), e))?;
                *off += n as u64;
                *done += n as u64;
                Ok(false)
            }
            Task::Remove(p) => {
                if exists(p) {
                    remove_all(p).map_err(|e| (p.clone(), e))?;
                }
                Ok(true)
            }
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
            match Self::step(task, &mut job.buf, &mut job.done, uid, gid) {
                Ok(true) => {
                    job.tasks.pop_front();
                    if job.verb == DELETING {
                        job.done += 1;
                    }
                }
                Ok(false) => {}
                Err(e) => {
                    failure = Some(e);
                    break;
                }
            }
        }
        if let Some((p, e)) = failure {
            let rest = if job.verb == DELETING { "The rest is still in the Bin." } else { "Items already copied stay where they are." };
            self.alert(&format!("{} stopped at “{}”.", job.verb, base_name(&p)), &format!("It failed because {}. {rest}", why(&e)));
            self.load(true);
            return true;
        }
        if job.tasks.is_empty() {
            crate::println!("files: {} done", job.verb.to_lowercase());
            if job.verb == DELETING {
                let _ = write_index(&self.bin(), &[], uid, gid);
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
}

fn plan(src: &str, dst: &str, job: &mut Job) {
    let mut stack = vec![(src.to_string(), dst.to_string(), 0usize)];
    while let Some((from, to, depth)) = stack.pop() {
        let Ok(m) = fs::symlink_metadata(&from) else { continue };
        if m.file_type().is_symlink() {
            if let Ok(target) = fs::read_link(&from) {
                job.tasks.push_back(Task::Link { target: target.to_string_lossy().into_owned(), dst: to });
            }
            continue;
        }
        if m.is_dir() {
            job.tasks.push_back(Task::Dir { dst: to.clone() });
            if depth > 64 {
                continue;
            }
            let mut kids: Vec<String> = fs::read_dir(&from).map(|d| d.filter_map(Result::ok).map(|e| e.file_name().to_string_lossy().into_owned()).collect()).unwrap_or_default();
            kids.sort_by(|a, b| b.cmp(a));
            for name in kids {
                stack.push((join(&from, &name), join(&to, &name), depth + 1));
            }
        } else {
            job.total += m.len();
            job.tasks.push_back(Task::File { src: from, dst: to, off: 0, started: false });
        }
    }
}
