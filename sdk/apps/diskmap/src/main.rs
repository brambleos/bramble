use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use bramble_draw::art::{self, DocKind, Glyph};
use bramble_draw::metrics::M;
use bramble_draw::ui::{self, draw_centered, ellipsize, human, wrap};
use bramble_draw::{Face, Rect, Surface, font, mix, rgb, rgba, theme, with_alpha};
use bramble_gui::sys::syscall;
use bramble_gui::window::{self as gw, CMD, CTRL, Event, Key, Menu, MenuItem, Window};

const FONT_DIR: &str = "/System/Library/Fonts/";
const FONTS: [&str; 4] = ["UI-Regular.ttf", "UI-Bold.ttf", "Mono-Regular.ttf", "Mono-Bold.ttf"];
#[cfg(target_arch = "aarch64")]
const SYS_STATFS: u64 = 43;
#[cfg(target_arch = "x86_64")]
const SYS_STATFS: u64 = 137;
const BIN: &str = ".Bin";
const BIN_INDEX: &str = ".places";
const LUMP: u32 = u32::MAX;
const MAX_DEPTH: u8 = 4;
const LIST_MAX: usize = 300;
const LARGEST: usize = 100;
const WHITE: u32 = rgb(255, 255, 255);
const HOVER_MS: u64 = 4000;
const ROOT_GUESS: [&str; 16] = ["Applications", "System", "Packages", "Library", "Users", "Volumes", "home", "root", "usr", "etc", "var", "opt", "bin", "lib", "srv", "tmp"];

const PICTURES: u8 = 0;
const DOCUMENTS: u8 = 1;
const APPS: u8 = 2;
const CODE: u8 = 3;
const ARCHIVES: u8 = 4;
const OTHER: u8 = 5;
const KIND_NAMES: [&str; 6] = ["Pictures", "Documents", "Apps", "Code", "Archives", "Other"];
const KIND_ONE: [&str; 6] = ["Picture", "Document", "App", "Code", "Archive", "File"];

const MENU_BIN: u32 = 1;
const MENU_UP: u32 = 2;
const MENU_TOP: u32 = 3;
const MENU_OPEN: u32 = 4;

const ICON_FOLDER: u8 = 0;
const ICON_HOME: u8 = 1;
const ICON_DISK: u8 = 2;
const ICON_VOLUME: u8 = 3;
const ICON_BIN: u8 = 4;
const ICON_DOC: u8 = 5;
const ICON_PICTURE: u8 = 6;
const ICON_FILE: u8 = 7;

fn kind_of(name: &str, mode: u32) -> u8 {
    let ext = match name.rsplit_once('.') {
        Some((stem, e)) if !stem.is_empty() => e.to_ascii_lowercase(),
        _ => String::new(),
    };
    match ext.as_str() {
        "png" | "jpg" | "jpeg" | "gif" | "bmp" | "tif" | "tiff" | "webp" | "heic" | "heif" | "svg" | "ico" | "icns" | "ppm" | "pgm" | "pbm" | "pnm" | "qoi" | "raw" | "cr2" | "nef" | "dng" | "psd" | "tga"
        | "avif" | "xcf" => PICTURES,
        "pdf" | "txt" | "md" | "rtf" | "doc" | "docx" | "odt" | "xls" | "xlsx" | "ods" | "ppt" | "pptx" | "odp" | "csv" | "tsv" | "epub" | "pages" | "numbers" | "key" | "html" | "htm"
        | "tex" | "log" | "ps" | "eps" | "man" | "nfo" => DOCUMENTS,
        "app" | "exe" | "so" | "dylib" | "dll" | "elf" | "bin" | "ko" | "efi" | "img" | "wasm" => APPS,
        "rs" | "c" | "h" | "cc" | "cpp" | "cxx" | "hpp" | "hh" | "py" | "js" | "mjs" | "ts" | "tsx" | "jsx" | "java" | "kt" | "go" | "rb" | "sh" | "bash" | "zsh" | "swift" | "m" | "mm" | "cs"
        | "php" | "lua" | "pl" | "toml" | "yaml" | "yml" | "json" | "xml" | "css" | "scss" | "mk" | "cmake" | "s" | "asm" | "sql" | "zig" | "vim" | "el" | "lisp" | "hs" | "ml" | "ex"
        | "exs" | "erl" | "dart" | "r" | "jl" | "ld" | "lock" | "ini" | "cfg" | "conf" | "patch" | "diff" | "o" | "a" => CODE,
        "zip" | "tar" | "gz" | "tgz" | "bz2" | "tbz" | "xz" | "txz" | "zst" | "7z" | "rar" | "cpio" | "iso" | "dmg" | "lz" | "lzma" | "lz4" | "lha" | "lzh" | "cab" | "z" | "tz" | "warc"
        | "jar" | "deb" | "rpm" | "apk" | "pkg" => ARCHIVES,
        "" if matches!(name, "Makefile" | "Dockerfile" | "Rakefile" | "Gemfile" | "CMakeLists.txt") => CODE,
        "" if mode & 0o111 != 0 => APPS,
        _ => OTHER,
    }
}

fn kind_color(k: u8) -> u32 {
    let dark = theme::dark();
    match (k, dark) {
        (PICTURES, false) => rgb(168, 84, 214),
        (PICTURES, true) => rgb(184, 98, 232),
        (DOCUMENTS, false) => rgb(16, 116, 240),
        (DOCUMENTS, true) => rgb(28, 128, 250),
        (APPS, false) => rgb(38, 160, 78),
        (APPS, true) => rgb(44, 170, 86),
        (CODE, false) => rgb(236, 124, 18),
        (CODE, true) => rgb(242, 136, 28),
        (ARCHIVES, false) => rgb(162, 122, 82),
        (ARCHIVES, true) => rgb(168, 132, 96),
        (_, false) => rgb(138, 140, 150),
        (_, true) => rgb(112, 114, 124),
    }
}

fn container_color(depth: u8, kind: u8) -> u32 {
    let d = depth.min(3) as u32;
    let base = if theme::dark() {
        let v = (54 + d * 9) as u8;
        rgb(v, v, v + 4)
    } else {
        let v = (232 - d * 10) as u8;
        rgb(v, v, v + 4)
    };
    mix(base, kind_color(kind), if theme::dark() { 34 } else { 26 })
}

fn count(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

fn plural(n: u64, one: &str, many: &str) -> String {
    if n == 1 { format!("1 {one}") } else { format!("{} {many}", count(n)) }
}

fn join(dir: &str, name: &str) -> String {
    if dir.ends_with('/') { format!("{dir}{name}") } else { format!("{dir}/{name}") }
}

fn base_name(p: &str) -> &str {
    p.trim_end_matches('/').rsplit('/').next().filter(|s| !s.is_empty()).unwrap_or("/")
}

fn parent_of(p: &str) -> String {
    match p.trim_end_matches('/').rsplit_once('/') {
        Some(("", _)) | None => String::from("/"),
        Some((d, _)) => d.to_string(),
    }
}

fn unescape(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(i) = rest.find('\\') {
        out.push_str(&rest[..i]);
        match rest.get(i + 1..i + 4).and_then(|o| u8::from_str_radix(o, 8).ok()) {
            Some(b) => {
                out.push(b as char);
                rest = &rest[i + 4..];
            }
            None => {
                out.push('\\');
                rest = &rest[i + 1..];
            }
        }
    }
    out.push_str(rest);
    out
}

fn statfs(path: &str) -> (u64, u64) {
    let mut c = path.as_bytes().to_vec();
    c.push(0);
    let mut buf = [0u8; 120];
    if syscall(SYS_STATFS, c.as_ptr() as u64, buf.as_mut_ptr() as u64, 0, 0) != 0 {
        return (0, 0);
    }
    let at = |o: usize| u64::from_le_bytes(buf[o..o + 8].try_into().unwrap_or([0; 8]));
    (at(16) * at(8), at(24) * at(8))
}

fn mounts() -> Vec<(String, String)> {
    fs::read_to_string("/proc/mounts")
        .unwrap_or_default()
        .lines()
        .filter_map(|l| {
            let f: Vec<&str> = l.split_whitespace().collect();
            let path = unescape(f.get(1)?);
            let label = f.get(3).and_then(|o| o.split(',').find_map(|x| x.strip_prefix("label="))).map(unescape).filter(|l| !l.trim().is_empty());
            let name = label.unwrap_or_else(|| base_name(&path).to_string());
            Some((path, name))
        })
        .collect()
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

fn read_desktop() -> bool {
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
            _ => {}
        }
    }
    changed
}

struct Node {
    name: String,
    size: u64,
    files: u64,
    parent: u32,
    kids: Vec<u32>,
    dir: bool,
    kind: u8,
}

struct Tree {
    nodes: Vec<Node>,
    path: String,
    label: String,
    icon: u8,
    unreadable: u64,
    stopped: bool,
}

impl Tree {
    fn node(&self, id: u32) -> &Node {
        &self.nodes[id as usize]
    }

    fn path_of(&self, id: u32) -> String {
        let mut parts = Vec::new();
        let mut c = id;
        while c != 0 {
            parts.push(self.node(c).name.as_str());
            c = self.node(c).parent;
        }
        let mut out = self.path.clone();
        for p in parts.iter().rev() {
            out = join(&out, p);
        }
        out
    }

    fn chain(&self, id: u32) -> Vec<u32> {
        let mut v = vec![id];
        let mut c = id;
        while c != 0 {
            c = self.node(c).parent;
            v.push(c);
        }
        v.reverse();
        v
    }

    fn within(&self, id: u32, ancestor: u32) -> bool {
        let mut c = id;
        loop {
            if c == ancestor {
                return true;
            }
            if c == 0 {
                return false;
            }
            c = self.node(c).parent;
        }
    }

    fn find(&self, path: &str) -> Option<u32> {
        if path == self.path {
            return Some(0);
        }
        let rest = path.strip_prefix(self.path.as_str())?;
        let rest = if self.path.ends_with('/') { rest } else { rest.strip_prefix('/')? };
        let mut id = 0u32;
        for part in rest.split('/').filter(|p| !p.is_empty()) {
            id = *self.node(id).kids.iter().find(|k| self.node(**k).name == part)?;
        }
        Some(id)
    }

    fn resort(&mut self, id: u32) {
        let mut kids = std::mem::take(&mut self.nodes[id as usize].kids);
        kids.sort_by(|a, b| self.node(*b).size.cmp(&self.node(*a).size).then_with(|| self.node(*a).name.cmp(&self.node(*b).name)));
        self.nodes[id as usize].kids = kids;
    }

    fn adjust(&mut self, from: u32, size: u64, files: u64, add: bool) {
        let mut c = from;
        loop {
            let n = &mut self.nodes[c as usize];
            if add {
                n.size += size;
                n.files += files;
            } else {
                n.size = n.size.saturating_sub(size);
                n.files = n.files.saturating_sub(files);
            }
            self.resort(c);
            if c == 0 {
                break;
            }
            c = self.node(c).parent;
        }
    }

    fn detach(&mut self, id: u32) {
        let p = self.node(id).parent;
        self.nodes[p as usize].kids.retain(|k| *k != id);
        let (size, files) = (self.node(id).size, self.node(id).files);
        self.adjust(p, size, files, false);
    }

    fn attach(&mut self, id: u32, parent: u32, name: String) {
        let n = &mut self.nodes[id as usize];
        n.name = name;
        n.parent = parent;
        let (size, files) = (n.size, n.files);
        self.nodes[parent as usize].kids.push(id);
        self.adjust(parent, size, files, true);
    }

    fn dir_for(&mut self, path: &str) -> Option<u32> {
        if let Some(id) = self.find(path) {
            return self.node(id).dir.then_some(id);
        }
        let parent = self.find(&parent_of(path))?;
        let id = self.nodes.len() as u32;
        self.nodes.push(Node { name: base_name(path).to_string(), size: 0, files: 0, parent, kids: Vec::new(), dir: true, kind: OTHER });
        self.nodes[parent as usize].kids.push(id);
        Some(id)
    }

    fn kinds(&self, root: u32) -> [u64; 6] {
        let mut out = [0u64; 6];
        let mut stack = vec![root];
        while let Some(id) = stack.pop() {
            let n = self.node(id);
            if n.dir {
                stack.extend(n.kids.iter().copied());
            } else {
                out[n.kind as usize] += n.size;
            }
        }
        out
    }

    fn largest(&self, root: u32, limit: usize) -> Vec<u32> {
        let mut heap: BinaryHeap<Reverse<(u64, u32)>> = BinaryHeap::new();
        let mut stack = vec![root];
        while let Some(id) = stack.pop() {
            let n = self.node(id);
            if n.dir {
                stack.extend(n.kids.iter().copied());
                continue;
            }
            if heap.len() < limit {
                heap.push(Reverse((n.size, id)));
            } else if heap.peek().is_some_and(|Reverse((s, _))| n.size > *s) {
                heap.pop();
                heap.push(Reverse((n.size, id)));
            }
        }
        let mut v: Vec<(u64, u32)> = heap.into_iter().map(|Reverse(x)| x).collect();
        v.sort_by_key(|a| Reverse(a.0));
        v.into_iter().map(|(_, id)| id).collect()
    }
}

struct Progress {
    files: AtomicU64,
    dirs: AtomicU64,
    bytes: AtomicU64,
    top: AtomicU64,
    sub: AtomicU64,
    cancel: AtomicBool,
    current: Mutex<String>,
}

fn pair(a: usize, b: usize) -> u64 {
    (a as u64) << 32 | b as u64
}

impl Progress {
    fn new() -> Self {
        Progress {
            files: AtomicU64::new(0),
            dirs: AtomicU64::new(0),
            bytes: AtomicU64::new(0),
            top: AtomicU64::new(0),
            sub: AtomicU64::new(0),
            cancel: AtomicBool::new(false),
            current: Mutex::new(String::new()),
        }
    }

    fn fraction(&self) -> f32 {
        let t = self.top.load(Relaxed);
        let s = self.sub.load(Relaxed);
        let (ti, tn) = (t >> 32, t & 0xFFFF_FFFF);
        let (si, sn) = (s >> 32, s & 0xFFFF_FFFF);
        if tn == 0 {
            return 0.0;
        }
        let inner = if sn == 0 { 0.0 } else { si as f32 / sn as f32 };
        ((ti as f32 + inner) / tn as f32).clamp(0.0, 1.0)
    }
}

struct Item {
    name: String,
    dir: bool,
    len: u64,
    mode: u32,
    link: bool,
}

fn list(path: &str) -> Option<Vec<Item>> {
    let rd = fs::read_dir(path).ok()?;
    let mut out = Vec::new();
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let Ok(ft) = e.file_type() else { continue };
        if ft.is_dir() {
            out.push(Item { name, dir: true, len: 0, mode: 0, link: false });
            continue;
        }
        let md = e.metadata().ok().or_else(|| fs::symlink_metadata(join(path, &name)).ok());
        let (len, mode) = md.map(|m| (m.len(), m.permissions().mode())).unwrap_or((0, 0));
        out.push(Item { name, dir: false, len, mode, link: ft.is_symlink() });
    }
    Some(out)
}

fn guess_root() -> Vec<Item> {
    ROOT_GUESS
        .iter()
        .filter_map(|n| {
            let md = fs::symlink_metadata(format!("/{n}")).ok()?;
            let dir = md.is_dir();
            Some(Item { name: n.to_string(), dir, len: if dir { 0 } else { md.len() }, mode: md.permissions().mode(), link: md.file_type().is_symlink() })
        })
        .collect()
}

struct Scan<'a> {
    tree: Tree,
    p: &'a Progress,
    skip: Vec<String>,
}

impl Scan<'_> {
    fn add(&mut self, name: String, parent: u32, dir: bool, size: u64, kind: u8) -> u32 {
        let id = self.tree.nodes.len() as u32;
        self.tree.nodes.push(Node { name, size, files: 0, parent, kids: Vec::new(), dir, kind });
        self.tree.nodes[parent as usize].kids.push(id);
        id
    }

    fn walk(&mut self, path: &str, id: u32, depth: u32) {
        if self.p.cancel.load(Relaxed) {
            self.tree.stopped = true;
            return;
        }
        if let Ok(mut c) = self.p.current.lock() {
            c.clear();
            c.push_str(path);
        }
        self.p.dirs.fetch_add(1, Relaxed);
        let items = match list(path) {
            Some(v) => v,
            None if depth == 0 && path == "/" => {
                self.tree.unreadable += 1;
                guess_root()
            }
            None => {
                self.tree.unreadable += 1;
                return;
            }
        };
        let mut subdirs = Vec::new();
        for it in items {
            let full = join(path, &it.name);
            if it.dir && !it.link {
                if self.skip.contains(&full) {
                    continue;
                }
                let nid = self.add(it.name, id, true, 0, OTHER);
                subdirs.push((nid, full));
            } else {
                let kind = if it.link { OTHER } else { kind_of(&it.name, it.mode) };
                self.add(it.name, id, false, it.len, kind);
                self.p.files.fetch_add(1, Relaxed);
                self.p.bytes.fetch_add(it.len, Relaxed);
            }
        }
        let n = subdirs.len();
        for (j, (nid, full)) in subdirs.into_iter().enumerate() {
            if depth == 0 {
                self.p.top.store(pair(j, n), Relaxed);
                self.p.sub.store(0, Relaxed);
            } else if depth == 1 {
                self.p.sub.store(pair(j, n), Relaxed);
            }
            self.walk(&full, nid, depth + 1);
        }
        if depth == 0 {
            self.p.top.store(pair(n, n.max(1)), Relaxed);
        }
    }

    fn finish(mut self) -> Tree {
        let t = &mut self.tree;
        let n = t.nodes.len();
        let mut kb = vec![[0u64; 6]; n];
        for id in (0..n).rev() {
            let (dir, kind, size, files, parent) = {
                let node = &mut t.nodes[id];
                if node.dir {
                    let best = (0..6).max_by_key(|k| kb[id][*k]).unwrap_or(OTHER as usize);
                    node.kind = if kb[id][best] == 0 { OTHER } else { best as u8 };
                } else {
                    node.files = 1;
                }
                (node.dir, node.kind, node.size, node.files, node.parent)
            };
            if !dir {
                kb[id][kind as usize] += size;
            }
            if id > 0 {
                let p = parent as usize;
                t.nodes[p].size += size;
                t.nodes[p].files += files;
                let k = kb[id];
                for (a, b) in kb[p].iter_mut().zip(k) {
                    *a += b;
                }
            }
        }
        let sizes: Vec<u64> = t.nodes.iter().map(|n| n.size).collect();
        for node in t.nodes.iter_mut() {
            node.kids.sort_by(|a, b| sizes[*b as usize].cmp(&sizes[*a as usize]));
        }
        self.tree
    }
}

fn scan(path: String, label: String, icon: u8, skip: Vec<String>, p: &Progress) -> Tree {
    let root = Node { name: label.clone(), size: 0, files: 0, parent: 0, kids: Vec::new(), dir: true, kind: OTHER };
    let tree = Tree { nodes: vec![root], path: path.clone(), label, icon, unreadable: 0, stopped: false };
    let mut s = Scan { tree, p, skip };
    s.walk(&path, 0, 0);
    s.finish()
}

fn skip_list(path: &str) -> Vec<String> {
    let mut v: Vec<String> = ["/proc", "/dev", "/sys"].iter().map(|s| s.to_string()).collect();
    if path == "/" {
        v.push(String::from("/Volumes"));
    }
    v
}

fn why(e: &std::io::Error) -> String {
    match e.raw_os_error() {
        Some(18) => String::from("it is on a different disk from the Bin"),
        Some(1) | Some(13) => String::from("Disk Map isn't allowed to change that folder"),
        Some(2) => String::from("it is no longer there"),
        Some(30) => String::from("the disk is read-only"),
        Some(39) => String::from("something with that name is already in the Bin"),
        _ => e.to_string(),
    }
}

fn unique(dir: &str, name: &str) -> String {
    if fs::symlink_metadata(join(dir, name)).is_err() {
        return name.to_string();
    }
    let (stem, ext) = match name.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() => (s, format!(".{e}")),
        _ => (name, String::new()),
    };
    for n in 2..1000 {
        let candidate = format!("{stem} {n}{ext}");
        if fs::symlink_metadata(join(dir, &candidate)).is_err() {
            return candidate;
        }
    }
    format!("{stem} {}{ext}", bramble_gui::sys::now_seconds())
}

fn move_to_bin(home: &str, path: &str) -> Result<String, String> {
    let bin = join(home, BIN);
    if path == bin || path.starts_with(&format!("{bin}/")) {
        return Err(String::from("it is already in the Bin"));
    }
    if path == "/" || path == home || home.starts_with(&format!("{path}/")) {
        return Err(String::from("it holds your home folder"));
    }
    if fs::symlink_metadata(path).is_err() {
        return Err(String::from("it is no longer there"));
    }
    fs::create_dir_all(&bin).map_err(|e| format!("the Bin could not be made ({})", why(&e)))?;
    let name = unique(&bin, base_name(path));
    fs::rename(path, join(&bin, &name)).map_err(|e| why(&e))?;
    let index = join(&bin, BIN_INDEX);
    let mut lines: Vec<String> =
        fs::read_to_string(&index).unwrap_or_default().lines().filter(|l| l.split_once('\t').is_none_or(|(n, _)| n != name)).map(String::from).collect();
    lines.push(format!("{name}\t{path}"));
    let _ = fs::write(&index, lines.join("\n") + "\n");
    Ok(name)
}

fn squarify(values: &[f64], x: f64, y: f64, w: f64, h: f64) -> Vec<(f64, f64, f64, f64)> {
    let total: f64 = values.iter().sum();
    let mut out = Vec::with_capacity(values.len());
    if total <= 0.0 || w <= 0.0 || h <= 0.0 {
        return vec![(x, y, 0.0, 0.0); values.len()];
    }
    let scale = w * h / total;
    let areas: Vec<f64> = values.iter().map(|v| v * scale).collect();
    let (mut x, mut y, mut w, mut h) = (x, y, w, h);
    let worst = |row: &[f64], side: f64| {
        let s: f64 = row.iter().sum();
        let mx = row.iter().cloned().fold(0.0, f64::max);
        let mn = row.iter().cloned().fold(f64::MAX, f64::min);
        if s <= 0.0 || mn <= 0.0 {
            return f64::MAX;
        }
        (side * side * mx / (s * s)).max(s * s / (side * side * mn))
    };
    let mut i = 0;
    while i < areas.len() {
        let side = w.min(h).max(1e-9);
        let mut j = i + 1;
        let mut best = worst(&areas[i..j], side);
        while j < areas.len() {
            let next = worst(&areas[i..j + 1], side);
            if next > best {
                break;
            }
            best = next;
            j += 1;
        }
        let row = &areas[i..j];
        let sum: f64 = row.iter().sum();
        if w >= h {
            let cw = if h > 0.0 { sum / h } else { 0.0 };
            let mut yy = y;
            for a in row {
                let hh = if cw > 0.0 { a / cw } else { 0.0 };
                out.push((x, yy, cw, hh));
                yy += hh;
            }
            x += cw;
            w -= cw;
        } else {
            let rh = if w > 0.0 { sum / w } else { 0.0 };
            let mut xx = x;
            for a in row {
                let ww = if rh > 0.0 { a / rh } else { 0.0 };
                out.push((xx, y, ww, rh));
                xx += ww;
            }
            y += rh;
            h -= rh;
        }
        i = j;
    }
    out
}

#[derive(Clone, Copy)]
struct Block {
    r: Rect,
    node: u32,
    owner: u32,
    depth: u8,
    container: bool,
    kind: u8,
    head: i32,
    lump: (u32, u64),
}

fn lay(tree: &Tree, m: &M, id: u32, area: Rect, depth: u8, out: &mut Vec<Block>) {
    if area.w < 3 || area.h < 3 {
        return;
    }
    let node = tree.node(id);
    let total: u64 = node.kids.iter().map(|k| tree.node(*k).size).sum();
    if total == 0 {
        return;
    }
    let px = area.w as f64 * area.h as f64;
    let min_area = (m.f(7.0) * m.f(7.0)) as f64;
    let mut items: Vec<(f64, u32)> = Vec::new();
    let (mut rest_n, mut rest_b) = (0u32, 0u64);
    for &k in &node.kids {
        let size = tree.node(k).size;
        if size == 0 {
            continue;
        }
        if size as f64 / total as f64 * px >= min_area && items.len() < 400 {
            items.push((size as f64, k));
        } else {
            rest_n += 1;
            rest_b += size;
        }
    }
    if rest_n > 0 {
        items.push((rest_b as f64, LUMP));
        items.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
    }
    let values: Vec<f64> = items.iter().map(|i| i.0).collect();
    let rects = squarify(&values, area.x as f64, area.y as f64, area.w as f64, area.h as f64);
    let gap = if depth == 0 { m.p(2.0) } else { 1 };
    for (&(_, k), fr) in items.iter().zip(&rects) {
        let x0 = fr.0.round() as i32;
        let y0 = fr.1.round() as i32;
        let x1 = (fr.0 + fr.2).round() as i32;
        let y1 = (fr.1 + fr.3).round() as i32;
        let r = Rect::new(x0, y0, x1 - x0 - gap, y1 - y0 - gap);
        if r.w < 1 || r.h < 1 {
            continue;
        }
        if k == LUMP {
            out.push(Block { r, node: LUMP, owner: id, depth, container: false, kind: OTHER, head: 0, lump: (rest_n, rest_b) });
            continue;
        }
        let n = tree.node(k);
        let nest = n.dir && depth < MAX_DEPTH && r.w >= m.p(30.0) && r.h >= m.p(30.0) && n.kids.iter().any(|c| tree.node(*c).size > 0);
        if nest {
            let head = if r.w >= m.p(60.0) && r.h >= m.p(46.0) { m.p(19.0) } else { m.p(3.0) };
            let pad = m.p(3.0);
            out.push(Block { r, node: k, owner: id, depth, container: true, kind: n.kind, head, lump: (0, 0) });
            let inner = Rect::new(r.x + pad, r.y + head, r.w - 2 * pad + 1, r.h - head - pad + 1);
            lay(tree, m, k, inner, depth + 1, out);
        } else {
            out.push(Block { r, node: k, owner: id, depth, container: false, kind: n.kind, head: 0, lump: (0, 0) });
        }
    }
}

fn radius_for(m: &M, r: Rect) -> f32 {
    if r.w >= 10 && r.h >= 10 { m.f(3.5) } else if r.w >= 5 && r.h >= 5 { m.f(1.5) } else { 0.0 }
}

fn draw_block(s: &mut Surface, m: &M, b: &Block, tree: &Tree, clip: Rect) {
    let t = theme::get();
    let rad = radius_for(m, b.r);
    if b.container {
        s.rounded_in(b.r, rad, container_color(b.depth, b.kind), clip);
        if b.head >= m.p(12.0) {
            let n = tree.node(b.node);
            let size = m.f(11.0);
            let (asc, _) = font::metrics(Face::Bold, size);
            let base = b.r.y + (b.head + asc) / 2;
            let sz = human(n.size);
            let sw = font::measure(Face::Regular, size, &sz);
            let room = b.r.w - m.p(12.0);
            let full = font::measure(Face::Bold, size, &n.name);
            let show_size = full + sw + m.p(10.0) <= room;
            let name = ellipsize(Face::Bold, size, &n.name, room);
            font::draw(s, (b.r.x + m.p(6.0)) as f32, base, Face::Bold, size, &name, t.text, clip);
            if show_size {
                font::draw(s, (b.r.right() - m.p(6.0) - sw) as f32, base, Face::Regular, size, &sz, t.dim, clip);
            }
        }
        return;
    }
    if b.node == LUMP {
        let c = if t.dark { rgb(70, 70, 76) } else { rgb(206, 206, 212) };
        s.rounded_in(b.r, rad, c, clip);
        if b.r.w >= m.p(56.0) && b.r.h >= m.p(26.0) {
            let size = m.f(10.5);
            let (asc, _) = font::metrics(Face::Regular, size);
            let label = ellipsize(Face::Regular, size, &format!("{} more", count(b.lump.0 as u64)), b.r.w - m.p(12.0));
            font::draw(s, (b.r.x + m.p(6.0)) as f32, b.r.y + m.p(5.0) + asc, Face::Regular, size, &label, t.dim, clip);
        }
        return;
    }
    let c = kind_color(b.kind);
    let top = mix(c, WHITE, if t.dark { 34 } else { 56 });
    if rad > 0.0 {
        let part = b.r.intersect(&clip);
        if part == b.r {
            s.rounded_gradient(b.r, rad, top, c);
        } else {
            s.rounded_in(b.r, rad, c, clip);
        }
    } else {
        s.vgradient(b.r.intersect(&clip), top, c);
    }
    if b.r.w >= m.p(44.0) && b.r.h >= m.p(22.0) {
        let n = tree.node(b.node);
        let size = m.f(11.0);
        let (asc, _) = font::metrics(Face::Regular, size);
        let name = ellipsize(Face::Regular, size, &n.name, b.r.w - m.p(12.0));
        let y = b.r.y + m.p(5.0) + asc;
        font::draw(s, (b.r.x + m.p(6.0)) as f32, y, Face::Regular, size, &name, WHITE, clip);
        if b.r.h >= m.p(38.0) {
            let small = m.f(10.0);
            let line = ellipsize(Face::Regular, small, &human(n.size), b.r.w - m.p(12.0));
            font::draw(s, (b.r.x + m.p(6.0)) as f32, y + m.p(14.0), Face::Regular, small, &line, with_alpha(WHITE, 205), clip);
        }
    }
}

fn home_icon(size: i32) -> Surface {
    let mut s = art::folder_icon(size);
    let f = size as f32;
    art::glyph(&mut s, Glyph::Home, f * 0.5, f * 0.6, f * 0.3, rgb(62, 128, 200), rgb(118, 188, 244));
    s
}

fn icon_for(n: &Node) -> u8 {
    if n.dir {
        return ICON_FOLDER;
    }
    match n.kind {
        PICTURES => ICON_PICTURE,
        DOCUMENTS | CODE => ICON_DOC,
        _ => ICON_FILE,
    }
}

struct Place {
    name: String,
    path: String,
    icon: u8,
    total: u64,
    free: u64,
}

fn places(home: &str) -> Vec<Place> {
    let mut v = Vec::new();
    let (mut total, mut free) = statfs("/");
    if total == 0 {
        (total, free) = statfs("/tmp");
    }
    v.push(Place { name: String::from("Bramble"), path: String::from("/"), icon: ICON_DISK, total, free });
    let (total, free) = statfs(home);
    v.push(Place { name: String::from("Home"), path: home.to_string(), icon: ICON_HOME, total, free });
    let mut seen = Vec::new();
    for (path, name) in mounts() {
        if !path.starts_with("/Volumes/") || seen.contains(&path) {
            continue;
        }
        seen.push(path.clone());
        let (total, free) = statfs(&path);
        v.push(Place { name, path, icon: ICON_VOLUME, total, free });
    }
    v
}

#[derive(Clone, Copy, PartialEq)]
enum View {
    Start,
    Scanning,
    Map,
}

#[derive(Clone, Copy, PartialEq)]
enum Hit {
    Back,
    Crumb(u32),
    Rescan,
    Disks,
    Mode(usize),
    Row(u32),
    Bin,
    Open,
    Place(usize),
    Stop,
    Cancel,
    Confirm,
}

struct Job {
    path: String,
    label: String,
    icon: u8,
    p: Arc<Progress>,
    rx: Receiver<Tree>,
    keep: Option<String>,
    started: Instant,
}

struct Sheet {
    node: u32,
    path: String,
    name: String,
    size: u64,
    files: u64,
    dir: bool,
    error: Option<String>,
}

struct Geo {
    tb: Rect,
    map: Rect,
    legend: Rect,
    side: Rect,
    head: Rect,
    seg: Rect,
    list: Rect,
    foot: Rect,
}

fn geo(b: Rect, m: &M) -> Geo {
    let tb = Rect::new(0, 0, b.w, m.p(46.0));
    let side_w = m.p(288.0).min(b.w * 2 / 5);
    let side = Rect::new(b.w - side_w, tb.bottom(), side_w, b.h - tb.bottom());
    let legend_h = m.p(32.0);
    let pad = m.p(10.0);
    let map = Rect::new(pad, tb.bottom() + pad, side.x - 2 * pad + m.p(2.0), b.h - tb.bottom() - pad - legend_h + m.p(2.0));
    let legend = Rect::new(0, b.h - legend_h, side.x, legend_h);
    let head = Rect::new(side.x, side.y, side_w, m.p(62.0));
    let seg = Rect::new(side.x + m.p(14.0), head.bottom(), side_w - m.p(28.0), m.p(24.0));
    let foot_h = m.p(124.0);
    let foot = Rect::new(side.x, b.h - foot_h, side_w, foot_h);
    let top = seg.bottom() + m.p(10.0);
    let list = Rect::new(side.x, top, side_w, (foot.y - top).max(0));
    Geo { tb, map, legend, side, head, seg, list, foot }
}

struct App {
    view: View,
    home: String,
    places: Vec<Place>,
    places_at: Instant,
    job: Option<Job>,
    tree: Option<Tree>,
    root: u32,
    sel: Option<u32>,
    mode: usize,
    scroll: i32,
    rows: Vec<u32>,
    rows_key: (u32, usize, u64),
    kinds: [u64; 6],
    epoch: u64,
    blocks: Vec<Block>,
    blocks_key: (u32, Rect, u64),
    hits: Vec<(Rect, Hit)>,
    map: Rect,
    list: Rect,
    row_h: i32,
    mouse: Option<(i32, i32)>,
    moved_at: Instant,
    shown_hover: bool,
    sheet: Option<Sheet>,
    toast: Option<(String, Instant)>,
    icons: Vec<((u8, i32), Surface)>,
    base: Surface,
    dirty: bool,
    error: Option<String>,
    logged: Vec<(&'static str, String)>,
}

impl App {
    fn new() -> Self {
        read_desktop();
        let home = std::env::var("HOME").unwrap_or_else(|_| String::from("/root"));
        App {
            view: View::Start,
            places: places(&home),
            home,
            places_at: Instant::now(),
            job: None,
            tree: None,
            root: 0,
            sel: None,
            mode: 0,
            scroll: 0,
            rows: Vec::new(),
            rows_key: (u32::MAX, 0, u64::MAX),
            kinds: [0; 6],
            epoch: 0,
            blocks: Vec::new(),
            blocks_key: (u32::MAX, Rect::default(), u64::MAX),
            hits: Vec::new(),
            map: Rect::default(),
            list: Rect::default(),
            row_h: 1,
            mouse: None,
            moved_at: Instant::now(),
            shown_hover: false,
            sheet: None,
            toast: None,
            icons: Vec::new(),
            base: Surface::new(1, 1, 0),
            dirty: true,
            error: None,
            logged: Vec::new(),
        }
    }

    fn log_once(&mut self, key: &'static str, line: String) {
        match self.logged.iter_mut().find(|(k, _)| *k == key) {
            Some((_, old)) if *old == line => {}
            Some((_, old)) => {
                println!("{line}");
                *old = line;
            }
            None => {
                println!("{line}");
                self.logged.push((key, line));
            }
        }
    }

    fn icon(&mut self, which: u8, size: i32) -> &Surface {
        if let Some(i) = self.icons.iter().position(|(k, _)| *k == (which, size)) {
            return &self.icons[i].1;
        }
        let s = match which {
            ICON_HOME => home_icon(size),
            ICON_DISK => art::drive_icon(size, false),
            ICON_VOLUME => art::drive_icon(size, true),
            ICON_BIN => art::bin_icon(size, false),
            ICON_DOC => art::doc_icon(size, DocKind::Text),
            ICON_PICTURE => art::doc_icon(size, DocKind::Image),
            ICON_FILE => art::doc_icon(size, DocKind::Other),
            _ => art::folder_icon(size),
        };
        self.icons.push(((which, size), s));
        &self.icons[self.icons.len() - 1].1
    }

    fn sel_valid(&self) -> Option<u32> {
        self.sel_in(self.tree.as_ref()?)
    }

    fn sel_in(&self, tree: &Tree) -> Option<u32> {
        let sel = self.sel?;
        (sel != 0 && (sel as usize) < tree.nodes.len() && tree.within(sel, 0) && tree.within(sel, self.root) && sel != self.root).then_some(sel)
    }

    fn menus(&self) -> Vec<Menu> {
        let map = self.view == View::Map;
        let sel = self.sel_valid();
        let movable = sel.zip(self.tree.as_ref()).is_some_and(|(s, t)| self.kept(&t.path_of(s)).is_none());
        let sel_dir = sel.and_then(|s| self.tree.as_ref().map(|t| t.node(s).dir)).unwrap_or(false);
        vec![
            Menu::new(
                "File",
                vec![
                    MenuItem::key("New Scan", 'n'),
                    MenuItem::key("Rescan", 'r').enabled(map),
                    MenuItem::separator(),
                    MenuItem::new("Open Folder", MENU_OPEN).enabled(map && sel_dir),
                    MenuItem::new("Move to Bin…", MENU_BIN).enabled(map && movable),
                ],
            ),
            Menu::new(
                "View",
                vec![
                    MenuItem::new("Enclosing Folder", MENU_UP).enabled(map && self.root != 0),
                    MenuItem::new("Top Level", MENU_TOP).enabled(map && self.root != 0),
                    MenuItem::separator(),
                    MenuItem::key("This Folder", '1').checked(self.mode == 0).enabled(map),
                    MenuItem::key("Largest Files", '2').checked(self.mode == 1).enabled(map),
                ],
            ),
        ]
    }

    fn timeout(&self) -> i64 {
        if self.job.is_some() {
            return 80;
        }
        if self.shown_hover {
            let left = Duration::from_millis(HOVER_MS).saturating_sub(self.moved_at.elapsed()).as_millis() as i64;
            return left.clamp(30, 1000);
        }
        if let Some((_, at)) = &self.toast {
            let left = Duration::from_millis(2600).saturating_sub(at.elapsed()).as_millis() as i64;
            return left.clamp(30, 1000);
        }
        1000
    }

    fn poll(&mut self) -> bool {
        let mut changed = false;
        if let Some((_, at)) = &self.toast
            && at.elapsed() >= Duration::from_millis(2600)
        {
            self.toast = None;
            changed = true;
        }
        let Some(job) = &self.job else { return changed };
        match job.rx.try_recv() {
            Ok(tree) => {
                let Some(job) = self.job.take() else { return true };
                let ms = job.started.elapsed().as_millis();
                let root = &tree.nodes[0];
                println!(
                    "diskmap: scanned {} in {ms} ms: {} files, {} folders, {} bytes, {} unreadable{}",
                    tree.path,
                    root.files,
                    job.p.dirs.load(Relaxed),
                    root.size,
                    tree.unreadable,
                    if tree.stopped { ", stopped" } else { "" }
                );
                if tree.stopped {
                    self.view = View::Start;
                    self.refresh_places();
                    return true;
                }
                self.root = job.keep.as_deref().and_then(|p| tree.find(p)).filter(|id| tree.node(*id).dir).unwrap_or(0);
                self.tree = Some(tree);
                self.sel = None;
                self.scroll = 0;
                self.epoch += 1;
                self.view = View::Map;
                self.announce();
                true
            }
            Err(TryRecvError::Empty) => true,
            Err(TryRecvError::Disconnected) => {
                self.job = None;
                self.view = View::Start;
                self.error = Some(String::from("The scan stopped unexpectedly."));
                true
            }
        }
    }

    fn tick(&mut self) -> bool {
        let mut changed = read_desktop();
        if self.view == View::Start && self.places_at.elapsed() >= Duration::from_secs(3) {
            let before: Vec<String> = self.places.iter().map(|p| format!("{} {} {}", p.path, p.total, p.free)).collect();
            self.refresh_places();
            let after: Vec<String> = self.places.iter().map(|p| format!("{} {} {}", p.path, p.total, p.free)).collect();
            changed |= before != after;
        }
        changed
    }

    fn refresh_places(&mut self) {
        self.places = places(&self.home);
        self.places_at = Instant::now();
    }

    fn start(&mut self, path: String, label: String, icon: u8, keep: Option<String>) {
        if let Some(job) = &self.job {
            job.p.cancel.store(true, Relaxed);
        }
        let p = Arc::new(Progress::new());
        let (tx, rx) = mpsc::channel();
        let (p2, path2, label2) = (p.clone(), path.clone(), label.clone());
        let skip = skip_list(&path);
        let spawned = thread::Builder::new().name(String::from("scan")).stack_size(1 << 20).spawn(move || {
            let tree = scan(path2, label2, icon, skip, &p2);
            let _ = tx.send(tree);
        });
        if spawned.is_err() {
            self.error = Some(String::from("Disk Map could not start a scan."));
            return;
        }
        println!("diskmap: scanning {path}");
        self.error = None;
        self.sheet = None;
        self.job = Some(Job { path, label, icon, p, rx, keep, started: Instant::now() });
        self.view = View::Scanning;
    }

    fn scan_path(&mut self, path: String) {
        let path = if path.len() > 1 { path.trim_end_matches('/').to_string() } else { path };
        let (label, icon) = if let Some(pl) = self.places.iter().find(|p| p.path == path) {
            (pl.name.clone(), pl.icon)
        } else {
            (base_name(&path).to_string(), ICON_FOLDER)
        };
        self.start(path, label, icon, None);
    }

    fn rescan(&mut self) {
        let Some(tree) = &self.tree else { return };
        let keep = (self.root != 0).then(|| tree.path_of(self.root));
        let (path, label, icon) = (tree.path.clone(), tree.label.clone(), tree.icon);
        self.start(path, label, icon, keep);
    }

    fn stop(&mut self) {
        if let Some(job) = &self.job {
            job.p.cancel.store(true, Relaxed);
        }
    }

    fn announce(&self) {
        if let Some(tree) = &self.tree {
            println!("diskmap: showing {}", tree.path_of(self.root));
        }
    }

    fn zoom(&mut self, id: u32) {
        let Some(tree) = &self.tree else { return };
        if !tree.node(id).dir || id == self.root {
            return;
        }
        self.root = id;
        self.sel = None;
        self.scroll = 0;
        self.announce();
    }

    fn up(&mut self) -> bool {
        let Some(tree) = &self.tree else { return false };
        if self.root == 0 {
            return false;
        }
        let from = self.root;
        self.root = tree.node(from).parent;
        self.sel = Some(from);
        self.scroll = 0;
        self.announce();
        true
    }

    fn kept(&self, path: &str) -> Option<&'static str> {
        let bin = join(&self.home, BIN);
        if path == self.home || self.home.starts_with(&format!("{path}/")) {
            return Some("This holds your home folder, so it stays where it is.");
        }
        if path == bin || path.starts_with(&format!("{bin}/")) {
            return Some("This is already in the Bin.");
        }
        if !path.starts_with(&format!("{}/", self.home.trim_end_matches('/'))) {
            return Some("Disk Map can move only items in your home folder to the Bin.");
        }
        None
    }

    fn ask_bin(&mut self) -> bool {
        let Some(sel) = self.sel_valid() else { return false };
        let Some(tree) = &self.tree else { return false };
        if self.kept(&tree.path_of(sel)).is_some() {
            return false;
        }
        let n = tree.node(sel);
        self.sheet = Some(Sheet { node: sel, path: tree.path_of(sel), name: n.name.clone(), size: n.size, files: n.files, dir: n.dir, error: None });
        true
    }

    fn confirm_bin(&mut self) {
        let Some(sheet) = &mut self.sheet else { return };
        if sheet.error.is_some() {
            self.sheet = None;
            return;
        }
        match move_to_bin(&self.home, &sheet.path) {
            Ok(name) => {
                println!("diskmap: moved {} to the Bin as {name}", sheet.path);
                let (id, label) = (sheet.node, sheet.name.clone());
                self.sheet = None;
                if let Some(tree) = &mut self.tree {
                    tree.detach(id);
                    if let Some(bin) = tree.dir_for(&join(&self.home, BIN)) {
                        tree.attach(id, bin, name);
                    }
                    if tree.within(self.root, id) {
                        self.root = 0;
                    }
                }
                self.sel = None;
                self.epoch += 1;
                self.toast = Some((format!("Moved “{label}” to the Bin"), Instant::now()));
            }
            Err(e) => {
                println!("diskmap: could not move {} to the Bin: {e}", sheet.path);
                sheet.error = Some(e);
            }
        }
    }

    fn deepest(&self, x: i32, y: i32) -> Option<usize> {
        if !self.map.contains(x, y) {
            return None;
        }
        self.blocks.iter().rposition(|b| b.r.contains(x, y))
    }

    fn target(&self, i: usize, x: i32, y: i32) -> Option<usize> {
        let tree = self.tree.as_ref()?;
        let b = &self.blocks[i];
        if b.container && b.head >= 12 && y < b.r.y + b.head {
            return Some(i);
        }
        let top = self.blocks.iter().position(|b| b.depth == 0 && b.r.contains(x, y))?;
        let tb = &self.blocks[top];
        (tb.node != LUMP && tree.node(tb.node).dir && !tree.node(tb.node).kids.is_empty()).then_some(top)
    }

    fn click(&mut self, x: i32, y: i32, button: u8, clicks: u8, mods: u32) -> bool {
        let hit = self.hits.iter().rev().find(|(r, _)| r.contains(x, y)).map(|(_, h)| *h);
        if self.sheet.is_some() {
            match hit {
                Some(Hit::Cancel) => self.sheet = None,
                Some(Hit::Confirm) => self.confirm_bin(),
                _ => return false,
            }
            return true;
        }
        if let Some(h) = hit {
            return self.act(h, clicks);
        }
        if self.view != View::Map {
            return false;
        }
        let Some(i) = self.deepest(x, y) else { return false };
        let b = self.blocks[i];
        if button == 2 || mods & CTRL != 0 {
            let pick = if b.node == LUMP { None } else { Some(b.node) };
            self.sel = pick;
            return true;
        }
        if let Some(t) = self.target(i, x, y) {
            let node = self.blocks[t].node;
            self.zoom(node);
            return true;
        }
        let top = self.blocks.iter().position(|b| b.depth == 0 && b.r.contains(x, y));
        self.sel = top.map(|t| self.blocks[t].node).filter(|n| *n != LUMP);
        true
    }

    fn act(&mut self, h: Hit, clicks: u8) -> bool {
        match h {
            Hit::Back => self.up(),
            Hit::Crumb(id) => {
                if id == self.root {
                    return false;
                }
                let from = self.root;
                self.zoom(id);
                if self.tree.as_ref().is_some_and(|t| t.within(from, id)) {
                    let chain = self.tree.as_ref().map(|t| t.chain(from)).unwrap_or_default();
                    self.sel = chain.iter().position(|c| *c == id).and_then(|i| chain.get(i + 1)).copied();
                }
                true
            }
            Hit::Rescan => {
                self.rescan();
                true
            }
            Hit::Disks => {
                self.view = View::Start;
                self.refresh_places();
                true
            }
            Hit::Mode(i) => {
                if self.mode != i {
                    self.mode = i;
                    self.scroll = 0;
                }
                true
            }
            Hit::Row(id) => {
                self.sel = Some(id);
                if clicks >= 2 && self.tree.as_ref().is_some_and(|t| t.node(id).dir) {
                    self.zoom(id);
                }
                true
            }
            Hit::Bin => self.ask_bin(),
            Hit::Open => {
                if let Some(s) = self.sel_valid() {
                    self.zoom(s);
                }
                true
            }
            Hit::Place(i) => {
                if let Some(p) = self.places.get(i) {
                    let (path, label, icon) = (p.path.clone(), p.name.clone(), p.icon);
                    self.start(path, label, icon, None);
                }
                true
            }
            Hit::Stop => {
                self.stop();
                true
            }
            Hit::Cancel => {
                self.sheet = None;
                true
            }
            Hit::Confirm => {
                self.confirm_bin();
                true
            }
        }
    }

    fn step(&mut self, by: i32) -> bool {
        if self.rows.is_empty() {
            return false;
        }
        let at = self.sel.and_then(|s| self.rows.iter().position(|r| *r == s));
        let next = match at {
            Some(i) => (i as i32 + by).clamp(0, self.rows.len() as i32 - 1) as usize,
            None if by > 0 => 0,
            None => self.rows.len() - 1,
        };
        self.sel = Some(self.rows[next]);
        let top = next as i32 * self.row_h;
        if top < self.scroll {
            self.scroll = top;
        } else if top + self.row_h > self.scroll + self.list.h {
            self.scroll = top + self.row_h - self.list.h;
        }
        true
    }

    fn key(&mut self, key: Key, mods: u32) -> bool {
        if let Some(sheet) = &self.sheet {
            let failed = sheet.error.is_some();
            return match key {
                Key::Enter => {
                    self.confirm_bin();
                    true
                }
                Key::Esc => {
                    self.sheet = None;
                    true
                }
                Key::Char(' ') if failed => {
                    self.sheet = None;
                    true
                }
                _ => false,
            };
        }
        let cmd = mods & CMD != 0;
        match (self.view, key) {
            (_, Key::Char('n')) if cmd => self.act(Hit::Disks, 1),
            (View::Scanning, Key::Esc) => {
                self.stop();
                true
            }
            (View::Start, Key::Enter) => self.act(Hit::Place(1), 1),
            (View::Map, Key::Char('r')) if cmd => {
                self.rescan();
                true
            }
            (View::Map, Key::Char('1')) if cmd => self.act(Hit::Mode(0), 1),
            (View::Map, Key::Char('2')) if cmd => self.act(Hit::Mode(1), 1),
            (View::Map, Key::Back | Key::Delete) if cmd => self.ask_bin(),
            (View::Map, Key::Back) => self.up(),
            (View::Map, Key::Up) if cmd => self.up(),
            (View::Map, Key::Down | Key::Enter) if cmd || key == Key::Enter => self.act(Hit::Open, 1),
            (View::Map, Key::Up) => self.step(-1),
            (View::Map, Key::Down) => self.step(1),
            (View::Map, Key::Home) => {
                let was = self.root != 0;
                if was {
                    let t = self.tree.as_ref().map(|t| t.chain(self.root)).unwrap_or_default();
                    self.root = 0;
                    self.sel = t.get(1).copied();
                    self.announce();
                }
                was
            }
            (View::Map, Key::Esc) => {
                let had = self.sel.is_some();
                self.sel = None;
                had
            }
            _ => false,
        }
    }

    fn wheel(&mut self, x: i32, y: i32, dy: i32) -> bool {
        if !self.list.contains(x, y) {
            return false;
        }
        let max = (self.rows.len() as i32 * self.row_h - self.list.h).max(0);
        let before = self.scroll;
        self.scroll = (self.scroll - dy * self.row_h * 2).clamp(0, max);
        self.scroll != before
    }

    fn render(&mut self, s: &mut Surface, m: &M) {
        self.hits.clear();
        match self.view {
            View::Start => self.render_start(s, m),
            View::Scanning => self.render_scanning(s, m),
            View::Map => self.render_map(s, m),
        }
        if self.sheet.is_some() {
            self.render_sheet(s, m);
        }
    }

    fn render_start(&mut self, s: &mut Surface, m: &M) {
        let t = theme::get();
        let b = s.bounds();
        let clip = b;
        s.fill(b, t.window);
        let row_h = m.p(66.0);
        let n = self.places.len() as i32;
        let w = m.p(540.0).min(b.w - m.p(48.0));
        let x = (b.w - w) / 2;
        let total = m.p(96.0) + n * row_h + m.p(44.0);
        let mut y = ((b.h - total) / 2 - m.p(10.0)).max(m.p(22.0));
        draw_centered(s, b.w / 2, y + m.p(26.0), Face::Bold, m.f(20.0), "Choose what to map", t.text, clip);
        let sub = "Disk Map shows a disk or folder as blocks sized by the space each item takes.";
        let mut sy = y + m.p(50.0);
        for line in wrap(sub, Face::Regular, m.font, w) {
            draw_centered(s, b.w / 2, sy, Face::Regular, m.font, &line, t.dim, clip);
            sy += m.p(18.0);
        }
        y = sy + m.p(14.0);
        let card = Rect::new(x, y, w, n * row_h);
        s.rounded(card, m.f(10.0), t.card);
        s.rounded_border(card, m.f(10.0), 1.0, t.card_border);
        let mut log = String::from("diskmap: places");
        let places = std::mem::take(&mut self.places);
        for (i, p) in places.iter().enumerate() {
            let r = Rect::new(x, y + i as i32 * row_h, w, row_h);
            if i > 0 {
                s.fill(Rect::new(r.x + m.p(70.0), r.y, r.w - m.p(70.0), 1), t.line);
            }
            let isz = m.p(44.0);
            let icon = self.icon(p.icon, isz);
            s.blit(icon, r.x + m.p(16.0), r.y + (row_h - isz) / 2, clip);
            let tx = r.x + m.p(72.0);
            let label = "Scan";
            let br = ui::button_rect(m, r.right() - m.p(16.0), r.y, row_h, label);
            ui::button(s, m, br, label, i == 1);
            let text_w = br.x - m.p(18.0) - tx;
            let name = ellipsize(Face::Bold, m.font, &p.name, text_w);
            font::draw(s, tx as f32, r.y + m.p(24.0), Face::Bold, m.font, &name, t.text, clip);
            let detail = if p.total > 0 { format!("{} free of {} · {}", human(p.free), human(p.total), p.path) } else { p.path.clone() };
            let detail = ellipsize(Face::Regular, m.small, &detail, text_w);
            font::draw(s, tx as f32, r.y + m.p(40.0), Face::Regular, m.small, &detail, t.dim, clip);
            if p.total > 0 {
                let track = Rect::new(tx, r.y + m.p(48.0), text_w.min(m.p(300.0)), m.p(5.0).max(3));
                s.rounded(track, track.h as f32 / 2.0, t.track);
                let used = p.total.saturating_sub(p.free) as f64 / p.total as f64;
                let fw = ((track.w as f64 * used).round() as i32).clamp(track.h, track.w);
                let c = if used > 0.9 { rgb(255, 69, 58) } else if used > 0.75 { rgb(255, 159, 10) } else { theme::accent() };
                s.rounded(Rect::new(track.x, track.y, fw, track.h), track.h as f32 / 2.0, c);
            }
            self.hits.push((r, Hit::Place(i)));
            log.push_str(&format!("; {} {} at {} {}", p.name, p.path, br.x + br.w / 2, br.y + br.h / 2));
        }
        self.places = places;
        let hint_y = card.bottom() + m.p(28.0);
        let hint = self.error.clone().unwrap_or_else(|| String::from("You can also drop a folder on this window to map just that folder."));
        draw_centered(s, b.w / 2, hint_y, Face::Regular, m.small, &hint, if self.error.is_some() { rgb(255, 69, 58) } else { t.dim }, clip);
        self.log_once("places", log);
    }

    fn render_scanning(&mut self, s: &mut Surface, m: &M) {
        let t = theme::get();
        let b = s.bounds();
        let clip = b;
        s.fill(b, t.window);
        let Some(job) = &self.job else { return };
        let (label, icon, p) = (job.label.clone(), job.icon, job.p.clone());
        let path = job.path.clone();
        let cx = b.w / 2;
        let cy = b.h / 2;
        let isz = m.p(64.0);
        let ic = self.icon(icon, isz);
        s.blit(ic, cx - isz / 2, cy - m.p(118.0), clip);
        draw_centered(s, cx, cy - m.p(26.0), Face::Bold, m.f(17.0), &format!("Mapping “{label}”…"), t.text, clip);
        let bw = m.p(360.0).min(b.w - m.p(80.0));
        let track = Rect::new(cx - bw / 2, cy - m.p(6.0), bw, m.p(6.0));
        s.rounded(track, track.h as f32 / 2.0, t.track);
        let f = p.fraction();
        let fw = ((track.w as f32 * f) as i32).clamp(track.h, track.w);
        s.rounded(Rect::new(track.x, track.y, fw, track.h), track.h as f32 / 2.0, theme::accent());
        let stats = format!("{} · {} · {}", plural(p.files.load(Relaxed), "file", "files"), plural(p.dirs.load(Relaxed), "folder", "folders"), human(p.bytes.load(Relaxed)));
        draw_centered(s, cx, cy + m.p(24.0), Face::Regular, m.font, &stats, t.dim, clip);
        let current = p.current.lock().map(|c| c.clone()).unwrap_or_default();
        let shown = if current.is_empty() { path } else { current };
        let shown = ellipsize(Face::Regular, m.small, &shown, bw + m.p(80.0));
        draw_centered(s, cx, cy + m.p(44.0), Face::Regular, m.small, &shown, t.faint, clip);
        let label = "Stop";
        let w = font::measure(Face::Regular, m.font, label) + m.p(36.0);
        let br = Rect::new(cx - w / 2, cy + m.p(64.0), w, m.p(24.0));
        ui::button(s, m, br, label, false);
        self.hits.push((br, Hit::Stop));
    }

    fn render_map(&mut self, s: &mut Surface, m: &M) {
        let Some(tree) = self.tree.take() else {
            self.view = View::Start;
            return self.render_start(s, m);
        };
        self.refresh_rows_with(&tree);
        let t = theme::get();
        let b = s.bounds();
        let g = geo(b, m);
        s.fill(b, t.content);
        self.map = g.map;
        self.list = g.list;
        self.toolbar(s, m, g.tb, &tree);
        self.treemap(s, m, g.map, &tree);
        self.legend(s, m, g.legend, &tree);
        self.side(s, m, &g, &tree);
        if let Some((text, _)) = &self.toast {
            let size = m.font;
            let tw = font::measure(Face::Regular, size, text);
            let r = Rect::new(g.map.x + (g.map.w - tw) / 2 - m.p(16.0), g.map.bottom() - m.p(52.0), tw + m.p(32.0), m.p(30.0));
            s.rounded(r.offset(0, m.p(1.0)), r.h as f32 / 2.0, rgba(0, 0, 0, 40));
            s.rounded(r, r.h as f32 / 2.0, if t.dark { rgb(70, 70, 76) } else { rgb(44, 44, 48) });
            let (asc, desc) = font::metrics(Face::Regular, size);
            font::draw(s, (r.x + m.p(16.0)) as f32, r.y + (r.h + asc - desc) / 2, Face::Regular, size, text, WHITE, b);
        }
        self.tree = Some(tree);
    }

    fn refresh_rows_with(&mut self, tree: &Tree) {
        let key = (self.root, self.mode, self.epoch);
        if key == self.rows_key {
            return;
        }
        self.rows = if self.mode == 0 { tree.node(self.root).kids.iter().copied().take(LIST_MAX).collect() } else { tree.largest(self.root, LARGEST) };
        self.kinds = tree.kinds(self.root);
        self.rows_key = key;
    }

    fn toolbar(&mut self, s: &mut Surface, m: &M, tb: Rect, tree: &Tree) {
        let t = theme::get();
        let clip = s.bounds();
        s.fill(tb, t.toolbar);
        s.fill(Rect::new(0, tb.bottom() - 1, tb.w, 1), t.divider);
        let pad = m.p(12.0);
        let bh = m.p(24.0);
        let y = tb.y + (tb.h - 1 - bh) / 2;
        let back = Rect::new(pad, y, m.p(30.0), bh);
        let can_back = self.root != 0;
        ui::tool_button(s, m, back, "");
        ui::chevron(s, m, (back.x + back.w / 2) as f32, (back.y + back.h / 2) as f32, m.f(10.0), 0, if can_back { t.text } else { t.faint });
        if can_back {
            self.hits.push((back, Hit::Back));
        }
        let rescan = ui::button_rect(m, tb.w - pad, tb.y, tb.h - 1, "Rescan");
        ui::tool_button(s, m, rescan, "Rescan");
        self.hits.push((rescan, Hit::Rescan));
        let disks = ui::button_rect(m, rescan.x - m.p(8.0), tb.y, tb.h - 1, "All Disks");
        ui::tool_button(s, m, disks, "All Disks");
        self.hits.push((disks, Hit::Disks));
        let c = |r: Rect| format!("{} {}", r.x + r.w / 2, r.y + r.h / 2);
        self.log_once("toolbar", format!("diskmap: toolbar back at {}; all disks at {}; rescan at {}", c(back), c(disks), c(rescan)));
        let isz = m.p(18.0);
        let x0 = back.right() + m.p(12.0);
        let ic = self.icon(tree.icon, isz);
        s.blit(ic, x0, tb.y + (tb.h - 1 - isz) / 2, clip);
        let x0 = x0 + isz + m.p(6.0);
        let x1 = disks.x - m.p(16.0);
        let chain = tree.chain(self.root);
        let mut crumbs: Vec<(String, u32)> = chain.iter().map(|id| (if *id == 0 { tree.label.clone() } else { tree.node(*id).name.clone() }, *id)).collect();
        let sep = m.p(20.0);
        let size = m.font;
        let width = |c: &[(String, u32)]| -> i32 {
            c.iter().enumerate().map(|(i, (l, _))| font::measure(if i + 1 == c.len() { Face::Bold } else { Face::Regular }, size, l)).sum::<i32>() + sep * (c.len() as i32 - 1)
        };
        let avail = x1 - x0;
        if width(&crumbs) > avail && crumbs.len() > 2 {
            crumbs[1] = (String::from("…"), u32::MAX);
            while width(&crumbs) > avail && crumbs.len() > 3 {
                crumbs.remove(2);
            }
        }
        let (asc, desc) = font::metrics(Face::Regular, size);
        let base = tb.y + (tb.h - 1 + asc - desc) / 2;
        let mut x = x0;
        let n = crumbs.len();
        for (i, (label, id)) in crumbs.iter().enumerate() {
            let last = i + 1 == n;
            let face = if last { Face::Bold } else { Face::Regular };
            let room = (x1 - x).max(0);
            let shown = ellipsize(face, size, label, room);
            let w = font::measure(face, size, &shown);
            font::draw(s, x as f32, base, face, size, &shown, if last { t.text } else { t.dim }, clip);
            if !last && *id != u32::MAX {
                self.hits.push((Rect::new(x - m.p(4.0), y, w + m.p(8.0), bh), Hit::Crumb(*id)));
            }
            x += w;
            if !last {
                ui::chevron(s, m, (x + sep / 2) as f32, (tb.y + (tb.h - 1) / 2) as f32, m.f(8.0), 1, t.faint);
                x += sep;
            }
        }
    }

    fn treemap(&mut self, s: &mut Surface, m: &M, area: Rect, tree: &Tree) {
        let t = theme::get();
        let clip = area;
        let key = (self.root, area, self.epoch);
        if key != self.blocks_key {
            self.blocks.clear();
            lay(tree, m, self.root, area, 0, &mut self.blocks);
            self.blocks_key = key;
            let mut log = format!("diskmap: map {} blocks", self.blocks.len());
            for b in self.blocks.iter().filter(|b| b.depth == 0 && b.node != LUMP).take(6) {
                let n = tree.node(b.node);
                log.push_str(&format!("; {}{} at {} {}", n.name, if n.dir { "/" } else { "" }, b.r.x + b.r.w / 2, b.r.y + b.r.h / 2));
            }
            println!("{log}");
        }
        if self.blocks.is_empty() {
            let text = if tree.node(self.root).kids.is_empty() { "This folder is empty." } else { "Everything here is empty." };
            draw_centered(s, area.x + area.w / 2, area.y + area.h / 2, Face::Regular, m.f(15.0), text, t.faint, clip);
            return;
        }
        for b in &self.blocks {
            draw_block(s, m, b, tree, clip);
        }
        if let Some(sel) = self.sel
            && let Some(b) = self.blocks.iter().find(|b| b.node == sel)
        {
            let rad = radius_for(m, b.r);
            s.rounded_border_in(b.r, rad, m.f(2.5), theme::accent(), clip);
            if b.r.w > 8 && b.r.h > 8 {
                s.rounded_border_in(b.r.grow(-m.p(2.5)), (rad - m.f(2.0)).max(0.0), 1.0, with_alpha(WHITE, 200), clip);
            }
        }
    }

    fn legend(&mut self, s: &mut Surface, m: &M, r: Rect, tree: &Tree) {
        let t = theme::get();
        let clip = r;
        let size = m.small;
        let (asc, desc) = font::metrics(Face::Regular, size);
        let base = r.y + (r.h + asc - desc) / 2 - m.p(2.0);
        let mut limit = r.right() - m.p(12.0);
        if tree.unreadable > 0 {
            let note = format!("{} not readable", plural(tree.unreadable, "folder", "folders"));
            let rw = font::measure(Face::Regular, size, &note);
            font::draw(s, (limit - rw) as f32, base, Face::Regular, size, &note, t.dim, clip);
            limit -= rw + m.p(16.0);
        }
        let shown: Vec<usize> = (0..6).filter(|k| self.kinds[*k] > 0).collect();
        let gap = m.p(16.0);
        let entry = |k: usize, sizes: bool| -> i32 {
            let mut w = m.p(14.0) + font::measure(Face::Regular, size, KIND_NAMES[k]);
            if sizes {
                w += m.p(5.0) + font::measure(Face::Regular, size, &human(self.kinds[k]));
            }
            w
        };
        let start = r.x + m.p(12.0);
        let sizes = shown.iter().map(|k| entry(*k, true) + gap).sum::<i32>() <= limit - start;
        let mut x = start;
        for k in shown {
            let w = entry(k, sizes);
            if x + w > limit {
                break;
            }
            let d = m.p(9.0);
            s.rounded(Rect::new(x, base - asc / 2 - d / 2 - m.p(1.0) + desc / 2, d, d), m.f(2.5), kind_color(k as u8));
            let end = font::draw(s, (x + m.p(14.0)) as f32, base, Face::Regular, size, KIND_NAMES[k], t.text, clip);
            if sizes {
                font::draw(s, end + m.f(5.0), base, Face::Regular, size, &human(self.kinds[k]), t.dim, clip);
            }
            x += w + gap;
        }
    }

    fn side(&mut self, s: &mut Surface, m: &M, g: &Geo, tree: &Tree) {
        let t = theme::get();
        let clip = s.bounds();
        s.fill(g.side, t.window);
        s.fill(Rect::new(g.side.x, g.side.y, 1, g.side.h), t.divider);
        let root = tree.node(self.root);
        let isz = m.p(34.0);
        let which = if self.root == 0 { tree.icon } else { ICON_FOLDER };
        let ic = self.icon(which, isz);
        s.blit(ic, g.head.x + m.p(14.0), g.head.y + (g.head.h - isz) / 2 - m.p(2.0), clip);
        let tx = g.head.x + m.p(14.0) + isz + m.p(10.0);
        let tw = g.head.right() - m.p(14.0) - tx;
        let title = if self.root == 0 { tree.label.clone() } else { root.name.clone() };
        let title = ellipsize(Face::Bold, m.f(15.0), &title, tw);
        font::draw(s, tx as f32, g.head.y + m.p(28.0), Face::Bold, m.f(15.0), &title, t.text, clip);
        let info = format!("{} · {}", human(root.size), plural(root.files, "file", "files"));
        let info = ellipsize(Face::Regular, m.small, &info, tw);
        font::draw(s, tx as f32, g.head.y + m.p(45.0), Face::Regular, m.small, &info, t.dim, clip);
        let segs = ui::segmented(s, m, g.seg, &["This Folder", "Largest Files"], self.mode);
        let mut log = String::from("diskmap: modes");
        for (i, r) in segs.into_iter().enumerate() {
            log.push_str(&format!(" {} {}", r.x + r.w / 2, r.y + r.h / 2));
            self.hits.push((r, Hit::Mode(i)));
        }
        self.log_once("modes", log);
        self.row_h = m.p(40.0);
        let list = g.list;
        let lclip = list;
        let max_scroll = (self.rows.len() as i32 * self.row_h - list.h).max(0);
        self.scroll = self.scroll.clamp(0, max_scroll);
        let biggest = self.rows.iter().map(|id| tree.node(*id).size).max().unwrap_or(0).max(1);
        let total = root.size.max(1);
        let rows = std::mem::take(&mut self.rows);
        let first = (self.scroll / self.row_h).max(0) as usize;
        let mut log = String::from("diskmap: rows");
        let mut logged = 0;
        for (i, id) in rows.iter().enumerate().skip(first) {
            let y = list.y + i as i32 * self.row_h - self.scroll;
            if y >= list.bottom() {
                break;
            }
            let n = tree.node(*id);
            let r = Rect::new(list.x + m.p(8.0), y, list.w - m.p(16.0), self.row_h);
            let selected = self.sel == Some(*id);
            if selected {
                s.rounded_in(r, m.f(6.0), theme::accent(), lclip);
            }
            let fg = if selected { WHITE } else { t.text };
            let dim = if selected { with_alpha(WHITE, 215) } else { t.dim };
            let ix = r.x + m.p(8.0);
            let isz = m.p(22.0);
            if n.dir {
                let ic = self.icon(ICON_FOLDER, isz);
                s.blit(ic, ix, r.y + (r.h - isz) / 2, lclip);
            } else {
                let sq = m.p(14.0);
                let sr = Rect::new(ix + (isz - sq) / 2, r.y + (r.h - sq) / 2, sq, sq);
                s.rounded_in(sr, m.f(3.5), kind_color(n.kind), lclip);
                if selected {
                    s.rounded_border_in(sr, m.f(3.5), 1.0, with_alpha(WHITE, 200), lclip);
                }
            }
            let tx = ix + isz + m.p(9.0);
            let sz = human(n.size);
            let sw = font::measure(Face::Regular, m.small, &sz);
            let right = r.right() - m.p(10.0);
            let name = ellipsize(Face::Regular, m.font, &n.name, right - sw - m.p(10.0) - tx);
            font::draw(s, tx as f32, r.y + m.p(17.0), Face::Regular, m.font, &name, fg, lclip);
            font::draw(s, (right - sw) as f32, r.y + m.p(17.0), Face::Regular, m.small, &sz, dim, lclip);
            let sub = if self.mode == 1 {
                let p = tree.path_of(n.parent);
                let rel = p.strip_prefix(&tree.path_of(self.root)).unwrap_or(&p).trim_start_matches('/').to_string();
                if rel.is_empty() { String::from("in this folder") } else { format!("in {rel}") }
            } else if n.dir {
                plural(n.files, "file", "files")
            } else {
                KIND_ONE[n.kind as usize].to_string()
            };
            let pct = n.size as f64 * 100.0 / total as f64;
            let pct_text = if n.size == 0 { String::from("0%") } else if pct < 1.0 { String::from("<1%") } else { format!("{}%", pct.round() as u64) };
            let bar_w = m.p(44.0);
            let bar = Rect::new(right - bar_w, r.y + m.p(26.0), bar_w, m.p(4.0).max(3));
            s.rounded_in(bar, bar.h as f32 / 2.0, if selected { with_alpha(WHITE, 70) } else { t.track }, lclip);
            let fw = ((bar.w as f64 * n.size as f64 / biggest as f64).round() as i32).clamp(bar.h, bar.w);
            s.rounded_in(Rect::new(bar.x, bar.y, fw, bar.h), bar.h as f32 / 2.0, if selected { WHITE } else { kind_color(n.kind) }, lclip);
            let pw = font::measure(Face::Regular, m.f(10.0), &pct_text);
            let sub_room = bar.x - m.p(10.0) - pw - m.p(8.0) - tx;
            let sub = ellipsize(Face::Regular, m.f(10.5), &sub, sub_room);
            font::draw(s, tx as f32, r.y + m.p(31.0), Face::Regular, m.f(10.5), &sub, dim, lclip);
            font::draw(s, (bar.x - m.p(8.0) - pw) as f32, r.y + m.p(31.0), Face::Regular, m.f(10.0), &pct_text, dim, lclip);
            let vis = r.intersect(&list);
            if !vis.is_empty() {
                self.hits.push((vis, Hit::Row(*id)));
            }
            if logged < 8 && vis.h == r.h {
                log.push_str(&format!("; {} at {} {}", n.name, r.x + r.w / 2, r.y + r.h / 2));
                logged += 1;
            }
        }
        if rows.is_empty() {
            draw_centered(s, list.x + list.w / 2, list.y + m.p(30.0), Face::Regular, m.font, if self.mode == 1 { "No files here" } else { "Nothing here" }, t.faint, lclip);
        }
        if max_scroll > 0 {
            let content = rows.len() as i32 * self.row_h;
            let th = (list.h * list.h / content).max(m.p(24.0));
            let ty = list.y + (list.h - th) * self.scroll / max_scroll;
            s.rounded_in(Rect::new(list.right() - m.p(6.0), ty, m.p(4.0), th), m.f(2.0), with_alpha(t.dim, 120), lclip);
        }
        self.rows = rows;
        self.log_once("rows", log);
        self.details(s, m, g.foot, tree);
    }

    fn details(&mut self, s: &mut Surface, m: &M, f: Rect, tree: &Tree) {
        let t = theme::get();
        let clip = s.bounds();
        s.fill(f, t.window);
        s.fill(Rect::new(f.x + 1, f.y, f.w - 1, 1), t.line);
        let pad = m.p(14.0);
        let Some(sel) = self.sel_in(tree) else {
            if self.rows.is_empty() {
                return;
            }
            let mut y = f.y + m.p(30.0);
            for line in wrap("Select an item in the list, or right-click a block in the map, to see where it is and move it to the Bin.", Face::Regular, m.small, f.w - 2 * pad) {
                draw_centered(s, f.x + f.w / 2, y, Face::Regular, m.small, &line, t.dim, clip);
                y += m.p(15.0);
            }
            return;
        };
        let n = tree.node(sel);
        let isz = m.p(32.0);
        let which = icon_for(n);
        let ic = self.icon(which, isz);
        s.blit(ic, f.x + pad, f.y + m.p(14.0), clip);
        let tx = f.x + pad + isz + m.p(10.0);
        let tw = f.right() - pad - tx;
        let name = ellipsize(Face::Bold, m.font, &n.name, tw);
        font::draw(s, tx as f32, f.y + m.p(27.0), Face::Bold, m.font, &name, t.text, clip);
        let info = if n.dir { format!("Folder · {} · {}", human(n.size), plural(n.files, "file", "files")) } else { format!("{} · {}", KIND_ONE[n.kind as usize], human(n.size)) };
        let info = ellipsize(Face::Regular, m.small, &info, tw);
        font::draw(s, tx as f32, f.y + m.p(43.0), Face::Regular, m.small, &info, t.dim, clip);
        let path = ellipsize(Face::Regular, m.small, &format!("in {}", parent_of(&tree.path_of(sel))), f.w - 2 * pad);
        font::draw(s, (f.x + pad) as f32, f.y + m.p(68.0), Face::Regular, m.small, &path, t.dim, clip);
        let by = f.bottom() - m.p(14.0) - m.p(24.0);
        let full = tree.path_of(sel);
        let mut log = format!("diskmap: selected {full}");
        let mut left = f.right() - pad;
        let kept = self.kept(&full);
        if kept.is_none() {
            let label = "Move to Bin…";
            let br = ui::button_rect(m, left, by, m.p(24.0), label);
            ui::button(s, m, br, label, false);
            self.hits.push((br, Hit::Bin));
            log.push_str(&format!(" bin at {} {}", br.x + br.w / 2, br.y + br.h / 2));
            left = br.x - m.p(8.0);
        }
        if n.dir {
            let open = "Open";
            let or = ui::button_rect(m, left, by, m.p(24.0), open);
            ui::button(s, m, or, open, false);
            self.hits.push((or, Hit::Open));
            log.push_str(&format!(" open at {} {}", or.x + or.w / 2, or.y + or.h / 2));
            left = or.x - m.p(10.0);
        }
        if let Some(why) = kept {
            let lines = wrap(why, Face::Regular, m.f(10.5), left - f.x - pad);
            let n = lines.len().min(3) as i32;
            let mut y = by + m.p(12.0) + m.p(4.0) - (n - 1) * m.p(13.0) / 2;
            for line in lines.iter().take(3) {
                font::draw(s, (f.x + pad) as f32, y, Face::Regular, m.f(10.5), line, t.faint, clip);
                y += m.p(13.0);
            }
            log.push_str(" kept");
        }
        self.log_once("details", log);
    }

    fn render_sheet(&mut self, s: &mut Surface, m: &M) {
        let Some(sheet) = &self.sheet else { return };
        let t = theme::get();
        let b = s.bounds();
        let clip = b;
        s.blend_fill(b, rgba(0, 0, 0, if t.dark { 70 } else { 36 }));
        let w = m.p(440.0).min(b.w - m.p(40.0));
        let pad = m.p(20.0);
        let isz = m.p(56.0);
        let tx_off = pad + isz + m.p(16.0);
        let text_w = w - tx_off - pad;
        let title = match &sheet.error {
            Some(_) => format!("“{}” couldn't be moved to the Bin.", sheet.name),
            None => format!("Move “{}” to the Bin?", sheet.name),
        };
        let message = match &sheet.error {
            Some(e) => format!("It couldn't be moved because {e}."),
            None => {
                let what = if sheet.dir { format!("This folder holds {} and takes up {}.", plural(sheet.files, "file", "files"), human(sheet.size)) } else { format!("This file takes up {}.", human(sheet.size)) };
                format!("{what} You can put it back from the Bin in Files until the Bin is emptied.")
            }
        };
        let title_lines = wrap(&title, Face::Bold, m.font, text_w);
        let msg_lines = wrap(&message, Face::Regular, m.small, text_w);
        let text_h = title_lines.len() as i32 * m.p(18.0) + m.p(6.0) + msg_lines.len() as i32 * m.p(15.0);
        let h = pad + text_h.max(isz) + m.p(20.0) + m.p(24.0) + pad;
        let r = Rect::new((b.w - w) / 2, -m.p(10.0), w, h + m.p(10.0));
        for i in 1..=4 {
            let g = r.grow(m.p(i as f32 * 2.0)).offset(0, m.p(4.0));
            s.rounded(g, m.f(12.0 + i as f32 * 2.0), rgba(0, 0, 0, if t.dark { 30 } else { 12 }));
        }
        s.rounded(r, m.f(12.0), t.alert | 0xFF00_0000);
        s.rounded_border(r, m.f(12.0), 1.0, t.menu_border);
        let top = r.y + m.p(10.0);
        let which = if sheet.error.is_some() { ICON_FILE } else { ICON_BIN };
        let ic = self.icon(which, isz);
        s.blit(ic, r.x + pad, top + pad, clip);
        let Some(sheet) = &self.sheet else { return };
        let tx = r.x + tx_off;
        let mut y = top + pad + m.p(14.0);
        for line in &title_lines {
            font::draw(s, tx as f32, y, Face::Bold, m.font, line, t.text, clip);
            y += m.p(18.0);
        }
        y += m.p(4.0);
        for line in &msg_lines {
            font::draw(s, tx as f32, y, Face::Regular, m.small, line, t.text, clip);
            y += m.p(15.0);
        }
        let by = r.bottom() - pad - m.p(24.0);
        let bh = m.p(24.0);
        let ok = if sheet.error.is_some() { "OK" } else { "Move to Bin" };
        let okw = (font::measure(Face::Regular, m.font, ok) + m.p(28.0)).max(m.p(88.0));
        let okr = Rect::new(r.right() - pad - okw, by, okw, bh);
        ui::button(s, m, okr, ok, true);
        self.hits.push((okr, Hit::Confirm));
        let mut log = format!("diskmap: sheet {} confirm at {} {}", sheet.path, okr.x + okr.w / 2, okr.y + okr.h / 2);
        if sheet.error.is_none() {
            let cancel = "Cancel";
            let cw = (font::measure(Face::Regular, m.font, cancel) + m.p(28.0)).max(m.p(88.0));
            let cr = Rect::new(okr.x - m.p(10.0) - cw, by, cw, bh);
            ui::button(s, m, cr, cancel, false);
            self.hits.push((cr, Hit::Cancel));
            log.push_str(&format!(" cancel at {} {}", cr.x + cr.w / 2, cr.y + cr.h / 2));
        }
        self.log_once("sheet", log);
    }

    fn hover_active(&self) -> bool {
        self.view == View::Map
            && self.sheet.is_none()
            && self.moved_at.elapsed() < Duration::from_millis(HOVER_MS)
            && self.mouse.is_some_and(|(x, y)| self.map.contains(x, y))
    }

    fn overlay(&self, s: &mut Surface, m: &M) {
        if !self.hover_active() {
            return;
        }
        let Some((x, y)) = self.mouse else { return };
        let Some(tree) = &self.tree else { return };
        let Some(i) = self.deepest(x, y) else { return };
        let t = theme::get();
        let clip = self.map;
        let b = self.blocks[i];
        if let Some(ti) = self.target(i, x, y) {
            let tb = self.blocks[ti];
            s.rounded_border_in(tb.r, radius_for(m, tb.r), m.f(2.0), theme::accent(), clip);
        }
        if !b.container {
            let rad = radius_for(m, b.r);
            s.rounded_in(b.r, rad, rgba(255, 255, 255, if t.dark { 46 } else { 70 }), clip);
            s.rounded_border_in(b.r, rad, m.f(1.5), with_alpha(WHITE, 230), clip);
        }
        let (title, info, path) = if b.node == LUMP {
            (format!("{} smaller items", count(b.lump.0 as u64)), human(b.lump.1), tree.path_of(b.owner))
        } else {
            let n = tree.node(b.node);
            let info = if n.dir { format!("Folder · {} · {}", human(n.size), plural(n.files, "file", "files")) } else { format!("{} · {}", KIND_ONE[n.kind as usize], human(n.size)) };
            (n.name.clone(), info, tree.path_of(b.node))
        };
        let maxw = m.p(380.0);
        let pad = m.p(9.0);
        let title = ellipsize(Face::Bold, m.font, &title, maxw);
        let path = ellipsize(Face::Regular, m.small, &path, maxw);
        let w = font::measure(Face::Bold, m.font, &title).max(font::measure(Face::Regular, m.small, &info)).max(font::measure(Face::Regular, m.small, &path)) + 2 * pad;
        let h = m.p(58.0);
        let bounds = s.bounds();
        let mut tx = x + m.p(14.0);
        let mut ty = y + m.p(18.0);
        if tx + w > bounds.w - m.p(4.0) {
            tx = x - w - m.p(10.0);
        }
        if ty + h > bounds.h - m.p(4.0) {
            ty = y - h - m.p(10.0);
        }
        let r = Rect::new(tx.max(m.p(4.0)), ty.max(m.p(4.0)), w, h);
        s.rounded(r.grow(1).offset(0, m.p(2.0)), m.f(8.0), rgba(0, 0, 0, if t.dark { 60 } else { 26 }));
        s.rounded(r, m.f(7.0), t.tooltip | 0xFF00_0000);
        s.rounded_border(r, m.f(7.0), 1.0, t.menu_border);
        font::draw(s, (r.x + pad) as f32, r.y + m.p(19.0), Face::Bold, m.font, &title, t.text, bounds);
        font::draw(s, (r.x + pad) as f32, r.y + m.p(34.0), Face::Regular, m.small, &info, t.dim, bounds);
        font::draw(s, (r.x + pad) as f32, r.y + m.p(49.0), Face::Regular, m.small, &path, t.dim, bounds);
    }
}

fn present(win: &mut Window, app: &mut App) {
    if win.screen.w <= 1 || win.screen.h <= 1 {
        return;
    }
    let m = M::scaled(win.scale);
    let (w, h) = (win.screen.w, win.screen.h);
    if app.base.w != w || app.base.h != h {
        app.base = Surface::new(w, h, 0);
        app.dirty = true;
    }
    if app.dirty {
        let mut base = std::mem::replace(&mut app.base, Surface::new(1, 1, 0));
        app.render(&mut base, &m);
        app.base = base;
        app.dirty = false;
    }
    win.screen.px.copy_from_slice(&app.base.px);
    let mut s = Surface { w, h, px: std::mem::take(&mut win.screen.px) };
    app.overlay(&mut s, &m);
    win.screen.px = s.px;
    app.shown_hover = app.hover_active();
    win.present();
}

fn main() {
    if !load_fonts() {
        eprintln!("diskmap: cannot load the system fonts");
        std::process::exit(1);
    }
    let mut win = match Window::open("Disk Map", 980, 640) {
        Ok(w) => w,
        Err(e) => {
            eprintln!("diskmap: cannot open a window ({e})");
            std::process::exit(1);
        }
    };
    win.accept_drops();
    let mut app = App::new();
    win.set_menus(&app.menus());
    println!("diskmap: opened in window {}", win.id);
    if let Some(arg) = std::env::args().nth(1).filter(|a| a.starts_with('/')) {
        app.scan_path(arg);
    }
    present(&mut win, &mut app);
    let mut pending = false;
    while win.open {
        let event = win.next(app.timeout());
        let mut redraw = app.poll();
        let mut overlay = false;
        match event {
            None => {
                redraw |= app.tick();
                overlay = app.shown_hover && !app.hover_active();
            }
            Some(e) => match e {
                Event::Close => break,
                Event::Resize { w, h, .. } => {
                    println!("diskmap: content {w}x{h}");
                    read_desktop();
                    redraw = true;
                }
                Event::Focus(on) => {
                    read_desktop();
                    if !on {
                        app.mouse = None;
                    }
                    redraw = true;
                }
                Event::Move { x, y, .. } => {
                    app.mouse = Some((x, y));
                    app.moved_at = Instant::now();
                    overlay = app.hover_active() || app.shown_hover;
                }
                Event::Down { x, y, button, clicks, mods } => {
                    app.mouse = Some((x, y));
                    app.moved_at = Instant::now();
                    redraw |= app.click(x, y, button, clicks, mods);
                }
                Event::Wheel { x, y, dy } => redraw |= app.wheel(x, y, dy),
                Event::Open | Event::Drop { .. } => {
                    let mut got = None;
                    while let Some(p) = gw::opened() {
                        got = Some(p);
                    }
                    if let Some(p) = got {
                        println!("diskmap: asked to map {p}");
                        app.scan_path(p);
                        redraw = true;
                    }
                }
                Event::Menu(MENU_BIN) => redraw |= app.ask_bin(),
                Event::Menu(MENU_UP) => redraw |= app.up(),
                Event::Menu(MENU_TOP) => redraw |= app.key(Key::Home, 0),
                Event::Menu(MENU_OPEN) => redraw |= app.act(Hit::Open, 1),
                Event::Menu(_) | Event::Key { .. } => match e.shortcut() {
                    Event::Key { key: Key::Char('w' | 'q'), mods } if mods & CMD != 0 => break,
                    Event::Key { key, mods } => redraw |= app.key(key, mods),
                    _ => {}
                },
                _ => {}
            },
        }
        if redraw {
            app.dirty = true;
        }
        pending |= redraw || overlay;
        if pending && !win.more() {
            present(&mut win, &mut app);
            pending = false;
        }
        win.set_menus(&app.menus());
    }
    app.stop();
    win.close();
}
