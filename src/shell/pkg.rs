use alloc::borrow::Cow;
use alloc::collections::BTreeSet;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};

use super::commands::{Ctx, Out, usage_error};
use super::net;
use crate::vfs::{self, Error, Vfs};
use crate::{app, ed25519, fiber, println, sha512, timer};

pub(super) mod card;
mod large;

pub const KEY: &str = "54aa8fca2973245afe44ed59889ae4e40384d9d8473c93d18268b0e0f049a209";
const DEFAULT_URL: &str = "http://pkg.brambleos.org/";
const REPO: &str = ".repo";
const INDEX: &str = ".index";
const DB: &str = ".installed";
const FILES: &str = "pkg";
const LIST: &str = "list";
const DEPTH: usize = 8;
const INDEX_MAX: usize = 1 << 20;
const APP_MAX: u64 = 256 << 20;
// The line that starts the list of the repository this machine reads: it
// names the machine, so a list signed for the other machine can never pass
// for it. The aarch64 one is the original line and the only one a
// repository of a single machine carries.
const FORMAT: &str = if cfg!(target_arch = "x86_64") { "bramble-repo-x86_64 1" } else { "bramble-repo 1" };
const BUNDLE: &str = "preinstall/";
const SEEDED: &str = ".preinstalled";
const META: &str = ".meta";
const META_FORMAT: &str = if cfg!(target_arch = "x86_64") { "bramble-meta-x86_64 1" } else { "bramble-meta 1" };
// The machine this kernel runs on: the aarch64 word is also what every
// package packed before the manifest key that names the machine existed is.
const MINE: &str = if cfg!(target_arch = "x86_64") { "x86_64" } else { "aarch64" };

const USAGE: &str = "usage: pkg update | list | installed | search TEXT | info NAME | install NAME... | remove NAME... | upgrade | verify | repo [URL [KEY]]";

struct Package {
    name: String,
    version: String,
    size: u64,
    digest: [u8; 64],
    path: String,
    summary: String,
}

struct Index {
    serial: u64,
    packages: Vec<Package>,
}

struct Installed {
    name: String,
    version: String,
    digest: [u8; 64],
}

#[derive(Default)]
struct Meta {
    kind: String,
    category: String,
    licence: String,
    needs: Vec<String>,
    commands: Vec<String>,
}

struct Bundled {
    name: String,
    version: String,
    digest: [u8; 64],
    tree: bool,
    file: vfs::Packed,
}

struct Held {
    name: String,
    digest: [u8; 64],
    data: &'static [u8],
}

static HELD: crate::sync::SpinLock<Vec<Held>> = crate::sync::SpinLock::new(Vec::new());

impl Bundled {
    fn data(&self) -> &'static [u8] {
        let data = self.file.data();
        let mut held = HELD.lock();
        if !data.is_empty() && !held.iter().any(|h| h.name == self.name && h.digest == self.digest) {
            held.push(Held { name: self.name.clone(), digest: self.digest, data });
        }
        data
    }
}

fn say(ctx: &mut Ctx, out: &mut Out, s: &str) {
    if !ctx.emit(out, s.as_bytes()) {
        crate::print!("{s}");
    }
}

fn good_name(n: &str) -> bool {
    !n.is_empty() && n.len() <= 32 && n.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-') && !n.starts_with('-')
}

fn version_parts(v: &str) -> Option<Vec<u32>> {
    let parts: Option<Vec<u32>> = v.split('.').map(|p| if p.is_empty() || p.len() > 9 { None } else { p.parse().ok() }).collect();
    parts.filter(|p| !p.is_empty() && p.len() <= 4)
}

fn newer(a: &str, b: &str) -> bool {
    match (version_parts(a), version_parts(b)) {
        (Some(x), Some(y)) => x > y,
        _ => false,
    }
}

fn hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

fn human(n: u64) -> String {
    if n >= 1 << 20 {
        format!("{:.1} MB", n as f32 / (1 << 20) as f32)
    } else {
        format!("{} KB", n.div_ceil(1024))
    }
}

fn parse_index(text: &str) -> Result<Index, String> {
    let mut lines = text.lines();
    if lines.next() != Some(FORMAT) {
        return Err(String::from("the index is not in a format this Bramble understands"));
    }
    let serial = lines.next().and_then(|l| l.strip_prefix("serial ")).and_then(|v| v.parse::<u64>().ok()).ok_or("the index has no serial number")?;
    let mut packages: Vec<Package> = Vec::new();
    for line in lines {
        let Some(rest) = line.strip_prefix("package ") else {
            if line.is_empty() {
                continue;
            }
            return Err(format!("the index has a line it does not understand: {line}"));
        };
        let f: Vec<&str> = rest.split('\t').collect();
        let [name, version, size, digest, path, summary] = f.as_slice() else {
            return Err(format!("the index has a broken package line: {line}"));
        };
        let size = size.parse::<u64>().ok().filter(|&n| n > 0 && n <= APP_MAX).ok_or_else(|| format!("{name}: bad size"))?;
        let digest = ed25519::from_hex::<64>(digest).ok_or_else(|| format!("{name}: bad checksum"))?;
        if !good_name(name) || version_parts(version).is_none() {
            return Err(format!("the index has a bad package name or version: {name} {version}"));
        }
        if *path != format!("pool/{name}-{version}.app") {
            return Err(format!("{name}: the download path {path} is not allowed"));
        }
        if packages.iter().any(|p| p.name == *name) {
            return Err(format!("{name} is listed twice"));
        }
        packages.push(Package { name: name.to_string(), version: version.to_string(), size, digest, path: path.to_string(), summary: summary.chars().take(200).collect() });
    }
    Ok(Index { serial, packages })
}

fn words(field: &str) -> Vec<String> {
    field.split(',').map(str::trim).filter(|w| !w.is_empty() && w.len() <= 64).take(64).map(String::from).collect()
}

fn line_text(s: &str, max: usize) -> String {
    s.chars().filter(|c| !c.is_control()).take(max).collect()
}

fn parse_meta(text: &str, serial: u64) -> Option<Vec<(String, Meta)>> {
    let mut lines = text.lines();
    if lines.next() != Some(META_FORMAT) {
        return None;
    }
    if lines.next().and_then(|l| l.strip_prefix("serial ")).and_then(|v| v.parse::<u64>().ok()) != Some(serial) {
        return None;
    }
    let mut out: Vec<(String, Meta)> = Vec::new();
    for line in lines {
        let Some(rest) = line.strip_prefix("meta ") else { continue };
        let f: Vec<&str> = rest.split('\t').collect();
        let [name, kind, category, licence, needs, commands, ..] = f.as_slice() else { continue };
        if !good_name(name) || out.iter().any(|(n, _)| n == name) {
            continue;
        }
        let kind = match *kind {
            "app" | "tool" | "library" => kind.to_string(),
            _ => String::new(),
        };
        out.push((name.to_string(), Meta { kind, category: line_text(category, 40), licence: line_text(licence, 80), needs: words(needs), commands: words(commands) }));
    }
    Some(out)
}

fn cached_meta(serial: u64) -> Vec<(String, Meta)> {
    read(META).and_then(|d| parse_meta(&String::from_utf8_lossy(&d), serial)).unwrap_or_default()
}

fn forget_meta() {
    vfs::with(|fs| {
        if let Ok(dir) = fs.resolve(vfs::ROOT, vfs::PACKAGES)
            && let Ok(id) = fs.lookup(dir, META)
        {
            let _ = fs.remove(id, false);
        }
    });
}

fn update_meta(ctx: &mut Ctx, root: &str, key: &[u8; 32], serial: u64) {
    let Some((root, text)) = [format!("{root}pool/"), root.to_string()].into_iter().find_map(|at| net::fetch(ctx, &format!("{at}meta"), INDEX_MAX).ok().map(|t| (at, t))) else {
        forget_meta();
        return;
    };
    let sig = net::fetch(ctx, &format!("{root}meta.sig"), 1024).ok().and_then(|s| core::str::from_utf8(&s).ok().and_then(ed25519::from_hex::<64>));
    if !sig.is_some_and(|s| ed25519::verify(key, &text, &s)) || parse_meta(&String::from_utf8_lossy(&text), serial).is_none() {
        forget_meta();
        println!("pkg: the package details in {root}meta do not match the signed package list, so they were ignored");
        return;
    }
    if let Err(e) = write(META, &text, false) {
        println!("pkg: cannot save the package details: {}", e.text());
    }
}

fn kind_of(name: &str) -> &'static str {
    if let Some(o) = owned(name).filter(|o| !o.paths.is_empty()) {
        return if o.paths.iter().any(|p| p.starts_with("usr/bin/")) { "tool" } else { "library" };
    }
    let window = app::manifest_head(&format!("{}/{name}.app", vfs::PACKAGES))
        .and_then(|h| app::manifest_value(&h, "permissions"))
        .is_some_and(|p| p.split(',').any(|w| w.trim() == "window"));
    if window { "app" } else { "tool" }
}

fn guess_kind(summary: &str) -> &'static str {
    if summary.starts_with("Library") {
        "library"
    } else if summary.starts_with("Tool") {
        "tool"
    } else {
        ""
    }
}

fn built_in(name: &str) -> bool {
    vfs::with(|fs| ["/System/Applications", "/Applications"].iter().any(|d| fs.resolve(vfs::ROOT, &format!("{d}/{name}.app")).is_ok())).unwrap_or(false)
}

fn parse_db(text: &str) -> Vec<Installed> {
    text.lines()
        .filter_map(|l| {
            let f: Vec<&str> = l.split('\t').collect();
            let [name, version, digest] = f.as_slice() else { return None };
            Some(Installed { name: name.to_string(), version: version.to_string(), digest: ed25519::from_hex::<64>(digest)? })
        })
        .collect()
}

fn db_text(db: &[Installed]) -> String {
    let mut s = String::new();
    for i in db {
        s.push_str(&format!("{}\t{}\t{}\n", i.name, i.version, hex(&i.digest)));
    }
    s
}

fn folder(fs: &Vfs) -> Result<vfs::Id, Error> {
    match fs.resolve(vfs::ROOT, vfs::PACKAGES) {
        Ok(id) => Ok(id),
        Err(_) => {
            let id = fs.mkdir_all(vfs::PACKAGES, 0, 0)?;
            let _ = fs.set_mode(id, 0o755);
            Ok(id)
        }
    }
}

/// How many files are looked at before the desktop has its turn.
const STRIDE: usize = 64;

/// One command at a time changes what is installed, and one at a time saves a file. Both
/// let the desktop run between their pieces, so without this a second `pkg` would clear
/// away the first one's half-written file, or put the list it read before over a newer one.
struct Gate(&'static AtomicBool);

static TURN: AtomicBool = AtomicBool::new(false);
static SAVING: AtomicBool = AtomicBool::new(false);

impl Gate {
    fn open(flag: &'static AtomicBool) -> Option<Self> {
        (!flag.swap(true, Ordering::AcqRel)).then_some(Self(flag))
    }

    fn saving() -> Option<Self> {
        loop {
            if let Some(gate) = Self::open(&SAVING) {
                return Some(gate);
            }
            if !fiber::wait(timer::deadline_us(1_000)) {
                return None;
            }
        }
    }

    /// Wait for the `pkg` that is at work, or `None` after Ctrl+C.
    fn turn(ctx: &mut Ctx) -> Option<Self> {
        let mut told = false;
        loop {
            if let Some(gate) = Self::open(&TURN) {
                return Some(gate);
            }
            if !told {
                println!("pkg: waiting for another pkg to finish");
                told = true;
            }
            ctx.sleep_until(timer::deadline_us(50_000));
            if ctx.interrupted {
                return None;
            }
        }
    }
}

impl Drop for Gate {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

fn kept_on_card() -> bool {
    vfs::with(|fs| fs.resolve(vfs::ROOT, vfs::PACKAGES).ok().and_then(|id| fs.volume_of(id)).is_some()).unwrap_or(false)
}

fn read(name: &str) -> Option<Vec<u8>> {
    vfs::with(|fs| {
        let dir = fs.resolve(vfs::ROOT, vfs::PACKAGES).ok()?;
        for n in [name.to_string(), format!("{name}.new")] {
            if let Ok(id) = fs.lookup(dir, &n)
                && let Ok(data) = fs.read(id)
            {
                return Some(data);
            }
        }
        None
    })
    .flatten()
}

fn write(name: &str, data: &[u8], exec: bool) -> Result<(), Error> {
    let _gate = Gate::saving().ok_or(Error::Busy)?;
    let id = card::step(|fs| {
        let dir = folder(fs)?;
        let tmp = format!("{name}.new");
        if let Ok(old) = fs.lookup(dir, &tmp) {
            fs.remove(old, false)?;
        }
        fs.create(dir, &tmp, false, 0, 0)
    })?;
    if let Err(e) = fill(id, data) {
        // Half a file under that name would be taken for a whole one by `recover`.
        let _ = card::step(|fs| fs.remove(id, false));
        return Err(e);
    }
    card::step(|fs| {
        let dir = folder(fs)?;
        if exec {
            let _ = fs.set_mode(id, 0o755);
        }
        if let Ok(old) = fs.lookup(dir, name) {
            fs.remove(old, false)?;
        }
        fs.rename(id, dir, name)
    })?;
    vfs::sync()
}

/// Write `data` into the empty file `id`, and read back that it is there.
fn fill(id: vfs::Id, data: &[u8]) -> Result<(), Error> {
    for (i, part) in data.chunks(card::CHUNK).enumerate() {
        card::save(id, (i * card::CHUNK) as u64, part)?;
    }
    card::on_disk(id)?;
    let mut back = alloc::vec![0; data.len().min(card::CHUNK)];
    for (i, part) in data.chunks(card::CHUNK).enumerate() {
        let back = &mut back[..part.len()];
        if card::step(|fs| fs.read_at(id, (i * card::CHUNK) as u64, back))? != part.len() || back != part {
            return Err(Error::Io);
        }
        fiber::share();
    }
    Ok(())
}

fn remove(name: &str) -> Result<(), Error> {
    vfs::with(|fs| {
        let dir = fs.resolve(vfs::ROOT, vfs::PACKAGES)?;
        let id = fs.lookup(dir, name)?;
        fs.remove(id, false)
    })
    .unwrap_or(Err(Error::Busy))?;
    vfs::sync()
}

fn recover(boot: bool) {
    let images = card::on();
    let Some(gate) = Gate::saving() else { return };
    vfs::with(|fs| {
        let Ok(dir) = fs.resolve(vfs::ROOT, vfs::PACKAGES) else { return };
        for c in fs.children(dir).unwrap_or_default() {
            let Some(n) = fs.node(c) else { continue };
            let Some(base) = n.name.strip_suffix(".new") else { continue };
            if images && base.ends_with(&format!(".{FILES}")) {
                continue;
            }
            if fs.lookup(dir, base).is_ok() {
                let _ = fs.remove(c, false);
            } else {
                let _ = fs.rename(c, dir, base);
            }
        }
    });
    drop(gate);
    if images {
        card::recover(boot);
    }
}

pub(crate) fn repo() -> (String, [u8; 32]) {
    let builtin = ed25519::from_hex::<32>(KEY).unwrap_or([0; 32]);
    let text = read(REPO).map(|d| String::from_utf8_lossy(&d).into_owned()).unwrap_or_default();
    let mut words = text.split_whitespace();
    match (words.next(), words.next().and_then(ed25519::from_hex::<32>)) {
        (Some(url), Some(key)) => (url.to_string(), key),
        (Some(url), None) => (url.to_string(), builtin),
        _ => (DEFAULT_URL.to_string(), builtin),
    }
}

fn cached() -> Option<Index> {
    let data = read(INDEX)?;
    let text = core::str::from_utf8(&data).ok()?;
    parse_index(text).ok().map(large::with_kept)
}

fn installed() -> Vec<Installed> {
    read(DB).map(|d| parse_db(&String::from_utf8_lossy(&d))).unwrap_or_default()
}

/// The root of the repository this machine reads: the URL, with its trailing
/// slash made certain, and, on x86_64, the folder the server keeps that
/// machine's repository in. The aarch64 address has no folder, which is the
/// address every URL already in use has.
fn base(url: &str) -> String {
    let s = if url.ends_with('/') { url.to_string() } else { format!("{url}/") };
    if cfg!(target_arch = "x86_64") {
        format!("{s}x86_64/")
    } else {
        s
    }
}

fn kept(name: &str) -> Option<Vec<u8>> {
    read(&format!("{name}.app")).or_else(|| read(&format!("{name}.{FILES}")))
}

fn kept_len(name: &str) -> Option<u64> {
    vfs::with(|fs| {
        let dir = fs.resolve(vfs::ROOT, vfs::PACKAGES).ok()?;
        let names = [format!("{name}.app"), format!("{name}.app.new"), format!("{name}.{FILES}"), format!("{name}.{FILES}.new")];
        names.iter().find_map(|n| fs.lookup(dir, n).ok().and_then(|id| fs.node(id)).map(|n| n.len))
    })
    .flatten()
}

fn verified(i: &Installed) -> Option<Cow<'static, [u8]>> {
    let held = HELD.lock().iter().find(|h| h.name == i.name && h.digest == i.digest).map(|h| h.data);
    let data = match held {
        Some(d) if kept_len(&i.name) == Some(d.len() as u64) => Cow::Borrowed(d),
        Some(_) => return None,
        None => Cow::Owned(kept(&i.name)?),
    };
    (sha512::digest(&data) == i.digest).then_some(data)
}

fn kept_tree(name: &str) -> Option<(app::Tree, Vec<u8>)> {
    let data = read(&format!("{name}.{FILES}"))?;
    let tree = app::tree(&data).ok()?;
    Some((tree, data))
}

fn damaged_files(tree: &app::Tree, data: &[u8]) -> usize {
    vfs::with(|fs| {
        tree.entries
            .iter()
            .filter(|e| {
                let ok = fs.resolve_link(vfs::ROOT, &format!("/{}", e.path)).ok().filter(|&id| fs.node(id).is_some_and(|n| !n.is_dir() && n.len as usize == e.data.len()));
                ok.and_then(|id| fs.read(id).ok()).is_none_or(|have| have.as_slice() != &data[e.data.clone()])
            })
            .count()
    })
    .unwrap_or(tree.entries.len())
}

fn intact(name: &str, digest: &[u8; 64]) -> bool {
    if let Some(r) = card::check(name, digest) {
        return r.is_ok();
    }
    let Some(data) = kept(name) else { return false };
    if sha512::digest(&data) != *digest {
        return false;
    }
    !app::is_tree(&data) || app::tree(&data).is_ok_and(|t| damaged_files(&t, &data) == 0)
}

struct Owned {
    needs: Vec<String>,
    paths: BTreeSet<String>,
}

fn safe(path: &str) -> bool {
    path.starts_with("usr/") && path.split('/').all(|p| !p.is_empty() && p != "." && p != "..")
}

fn owned(name: &str) -> Option<Owned> {
    if let Some(d) = read(&format!("{name}.{LIST}")) {
        let text = String::from_utf8_lossy(&d);
        let needs = text.lines().find_map(|l| l.strip_prefix("needs")).map(|r| r.split_whitespace().map(String::from).collect()).unwrap_or_default();
        return Some(Owned { needs, paths: text.lines().filter(|l| safe(l)).map(String::from).collect() });
    }
    kept_tree(name).map(|(t, _)| Owned { needs: t.depends.clone(), paths: t.entries.iter().map(|e| e.path.clone()).collect() })
}

fn own(name: &str, needs: &[String], paths: &BTreeSet<String>) -> Result<(), String> {
    let mut text = format!("needs {}\n", needs.join(" "));
    for p in paths {
        text.push_str(p);
        text.push('\n');
    }
    write(&format!("{name}.{LIST}"), text.as_bytes(), false).map_err(|e| format!("cannot record its files: {}", e.text()))
}

fn needs(from: &str, target: &str, depth: usize) -> bool {
    depth == 0 || owned(from).is_some_and(|o| o.needs.iter().any(|d| d == target || needs(d, target, depth - 1)))
}

fn needs_of(name: &str, db: &[Installed]) -> Vec<String> {
    if let Some(o) = owned(name) {
        return o.needs;
    }
    let Some(index) = cached() else { return Vec::new() };
    let mine = db.iter().find(|i| i.name == name).map(|i| i.digest);
    if !index.packages.iter().any(|p| p.name == name && Some(p.digest) == mine) {
        return Vec::new();
    }
    cached_meta(index.serial).into_iter().find(|(n, _)| n == name).map(|(_, m)| m.needs).unwrap_or_default()
}

fn missing_needs(name: &str, db: &[Installed]) -> Vec<String> {
    needs_of(name, db).into_iter().filter(|d| !db.iter().any(|i| i.name == *d)).collect()
}

fn owner(path: &str, db: &[Installed], except: &str) -> Option<String> {
    db.iter().filter(|i| i.name != except).find(|i| owned(&i.name).is_some_and(|o| o.paths.contains(path))).map(|i| i.name.clone())
}

fn clashes(tree: &app::Tree, mine: &BTreeSet<String>, db: &[Installed]) -> Result<(), String> {
    for e in tree.entries.iter().filter(|e| !mine.contains(&e.path)) {
        let full = format!("/{}", e.path);
        let found = vfs::with(|fs| fs.resolve_link(vfs::ROOT, &full).ok().map(|id| (fs.lower(id), fs.layer_of(id)))).unwrap_or(Some((false, None)));
        if let Some((_, Some(o))) = found.as_ref().filter(|(_, o)| o.as_ref().is_some_and(|o| *o != tree.name)) {
            return Err(format!("{}: {full} belongs to {o}; nothing was installed", tree.name));
        }
        if found.is_some_and(|(lower, _)| !lower) {
            return Err(match owner(&e.path, db, &tree.name) {
                Some(o) => format!("{}: {full} belongs to {o}; nothing was installed", tree.name),
                None => format!("{}: {full} is already there and pkg did not put it there; nothing was installed", tree.name),
            });
        }
        fiber::share();
    }
    Ok(())
}

fn prune(fs: &Vfs, dirs: BTreeSet<String>) {
    let mut dirs: Vec<String> = dirs.into_iter().collect();
    dirs.sort_by_key(|d| core::cmp::Reverse(d.len()));
    for d in dirs {
        if let Ok(id) = fs.resolve_link(vfs::ROOT, &d)
            && fs.node(id).is_some_and(|n| n.is_dir())
            && fs.children(id).is_ok_and(|k| k.is_empty())
        {
            let _ = fs.remove(id, false);
        }
    }
}

fn parents(path: &str, into: &mut BTreeSet<String>) {
    let mut at = path;
    while let Some((dir, _)) = at.rsplit_once('/') {
        if dir.matches('/').count() < 2 {
            break;
        }
        into.insert(String::from(dir));
        at = dir;
    }
}

fn take_away(paths: &[&str]) -> Result<(), String> {
    let mut dirs = BTreeSet::new();
    for some in paths.chunks(STRIDE) {
        vfs::with(|fs| {
            for p in some {
                let full = format!("/{p}");
                if let Ok(id) = fs.resolve_link(vfs::ROOT, &full)
                    && fs.node(id).is_some_and(|n| !n.is_dir())
                    && !fs.lower(id)
                {
                    fs.remove(id, false).map_err(|e| format!("{full}: {}", e.text()))?;
                }
                parents(&full, &mut dirs);
            }
            Ok(())
        })
        .unwrap_or_else(|| Err(busy()))?;
        fiber::share();
    }
    vfs::with(|fs| prune(fs, dirs));
    Ok(())
}

fn busy() -> String {
    String::from("the file system is busy")
}

fn failed(path: &str, err: vfs::Error) -> String {
    format!("{path}: {}", err.text())
}

fn lay_out(tree: &app::Tree, data: &[u8], gone: &[&str]) -> Result<(), String> {
    take_away(gone)?;
    for e in &tree.entries {
        let full = format!("/{}", e.path);
        let (dir, name) = full.rsplit_once('/').unwrap_or(("/", &full));
        vfs::with(|fs| {
            let parent = fs.mkdir_all(dir, 0, 0).map_err(|err| failed(dir, err))?;
            let id = match fs.lookup(parent, name) {
                Ok(id) => fs.raise(id, false).map_err(|err| failed(&full, err))?,
                Err(_) => fs.create(parent, name, false, 0, 0).map_err(|err| failed(&full, err))?,
            };
            fs.write(id, &data[e.data.clone()], false).map_err(|err| failed(&full, err))?;
            let _ = fs.set_mode(id, e.mode);
            Ok(())
        })
        .unwrap_or_else(|| Err(busy()))?;
        fiber::share();
    }
    let _ = vfs::sync();
    Ok(())
}

fn unlay(paths: &BTreeSet<String>) -> Result<(), String> {
    let paths: Vec<&str> = paths.iter().map(String::as_str).collect();
    let done = take_away(&paths);
    let _ = vfs::sync();
    done
}

fn bundle() -> (Option<vfs::Packed>, Vec<Bundled>) {
    let mut files = vfs::packed(BUNDLE);
    let list = files.remove("installed").and_then(|f| f.read()).map(|d| parse_db(&String::from_utf8_lossy(&d))).unwrap_or_default();
    let packages = list
        .into_iter()
        .filter_map(|i| {
            let file = files.remove(&format!("{}-{}.app", i.name, i.version))?;
            Some(Bundled { tree: app::is_tree(&file.head(4096)), file, name: i.name, version: i.version, digest: i.digest })
        })
        .collect();
    (files.remove("index"), packages)
}

fn in_memory() -> bool {
    vfs::with(|fs| match fs.resolve(vfs::ROOT, "/usr") {
        Ok(id) => fs.volume_of(id).is_none(),
        Err(_) => !fs.persistent(),
    })
    .unwrap_or(false)
}

fn missing(paths: &BTreeSet<String>) -> bool {
    vfs::with(|fs| paths.iter().any(|p| !fs.resolve_link(vfs::ROOT, &format!("/{p}")).is_ok_and(|id| !fs.lower(id)))).unwrap_or(true)
}

fn put_back(tree: &app::Tree, data: &'static [u8], fresh: bool) -> Result<usize, String> {
    if !in_memory() {
        if !fresh && !missing(&tree.entries.iter().map(|e| e.path.clone()).collect()) {
            return Ok(0);
        }
        return lay_out(tree, data, &[]).map(|()| tree.entries.len());
    }
    let placed = crate::ramfs::with(|r| {
        let mut placed = 0;
        for e in &tree.entries {
            let full = format!("/{}", e.path);
            let id = match r.resolve(crate::ramfs::ROOT, &full) {
                Ok(id) if fresh => id,
                Ok(_) => continue,
                Err(_) => {
                    let (dir, name) = full.rsplit_once('/').unwrap_or(("/", &full));
                    let parent = r.mkdir_all(dir, 0, 0).map_err(|err| failed(dir, err))?;
                    r.create(parent, name, false, 0, 0).map_err(|err| failed(&full, err))?
                }
            };
            r.set_static(id, &data[e.data.clone()]).map_err(|err| failed(&full, err))?;
            let _ = r.set_mode(id, e.mode);
            placed += 1;
        }
        Ok(placed)
    })
    .unwrap_or(Err(String::from("the file system is busy")));
    vfs::changed();
    placed
}

fn bundled_tree(b: &Bundled) -> Result<app::Tree, String> {
    match b.file.span().filter(|_| card::on()) {
        Some(span) => card::tree_of(&span),
        None => app::tree(b.data()),
    }
}

fn unpack_card(b: &Bundled, db: &mut Vec<Installed>) -> Result<(), String> {
    let tree = bundled_tree(b).map_err(|why| format!("{}: {why}", b.name))?;
    if tree.name != b.name {
        return Err(format!("{}: the package calls itself {}; nothing was installed", b.name, tree.name));
    }
    let old = owned(&b.name).map(|o| o.paths).unwrap_or_default();
    clashes(&tree, &old, db)?;
    let new: BTreeSet<String> = tree.entries.iter().map(|e| e.path.clone()).collect();
    own(&b.name, &tree.depends, &old.union(&new).cloned().collect()).map_err(|why| format!("{}: {why}", b.name))?;
    let gone: Vec<&str> = old.difference(&new).map(String::as_str).collect();
    if let Err(why) = card::put_packed(&tree, &b.file, &b.digest, &gone) {
        println!("pkg: {}: {why}; its files are put in memory instead", b.name);
        if sha512::digest(b.data()) != b.digest {
            return Err(format!("{}: the copy in the card image does not match its checksum; nothing was installed", b.name));
        }
        let tree = app::tree(b.data()).map_err(|why| format!("{}: {why}", b.name))?;
        unlay(&gone.iter().map(|g| String::from(*g)).collect()).map_err(|why| format!("{}: {why}", b.name))?;
        put_back(&tree, b.data(), true).map_err(|why| format!("{}: {why}", b.name))?;
    }
    let _ = own(&b.name, &tree.depends, &new);
    db.retain(|i| i.name != b.name);
    db.push(Installed { name: b.name.clone(), version: b.version.clone(), digest: b.digest });
    db.sort_by(|a, b| a.name.cmp(&b.name));
    write(DB, db_text(db).as_bytes(), false).map_err(|e| format!("{}: cannot record the install: {}", b.name, e.text()))
}

fn unpack(b: &Bundled, db: &mut Vec<Installed>) -> Result<(), String> {
    if b.tree && card::on() {
        return unpack_card(b, db);
    }
    if sha512::digest(b.data()) != b.digest {
        return Err(format!("{}: the copy in the card image does not match its checksum; nothing was installed", b.name));
    }
    if app::is_tree(b.data()) {
        let tree = app::tree(b.data()).map_err(|why| format!("{}: {why}", b.name))?;
        if tree.name != b.name {
            return Err(format!("{}: the package calls itself {}; nothing was installed", b.name, tree.name));
        }
        let old = owned(&b.name).map(|o| o.paths).unwrap_or_default();
        clashes(&tree, &old, db)?;
        let new: BTreeSet<String> = tree.entries.iter().map(|e| e.path.clone()).collect();
        own(&b.name, &tree.depends, &old.union(&new).cloned().collect()).map_err(|why| format!("{}: {why}", b.name))?;
        write(&format!("{}.{FILES}", b.name), b.data(), false).map_err(|e| format!("{}: cannot save: {}", b.name, e.text()))?;
        unlay(&old.difference(&new).cloned().collect()).map_err(|why| format!("{}: {why}", b.name))?;
        put_back(&tree, b.data(), true).map_err(|why| format!("{}: {why}", b.name))?;
        let _ = own(&b.name, &tree.depends, &new);
    } else {
        app::parse(b.data()).map_err(|why| format!("{}: not a Bramble app ({why})", b.name))?;
        write(&format!("{}.app", b.name), b.data(), true).map_err(|e| format!("{}: cannot save: {}", b.name, e.text()))?;
    }
    db.retain(|i| i.name != b.name);
    db.push(Installed { name: b.name.clone(), version: b.version.clone(), digest: b.digest });
    db.sort_by(|a, b| a.name.cmp(&b.name));
    write(DB, db_text(db).as_bytes(), false).map_err(|e| format!("{}: cannot record the install: {}", b.name, e.text()))
}

fn seed(bundled: &[Bundled], index: Option<&vfs::Packed>, db: &mut Vec<Installed>) {
    let done: Vec<String> = read(SEEDED).map(|d| String::from_utf8_lossy(&d).lines().map(String::from).collect()).unwrap_or_default();
    let mut todo: Vec<&Bundled> = bundled
        .iter()
        .filter(|b| match db.iter().find(|i| i.name == b.name) {
            // The same version with other contents is a rebuild that came with a new system
            // image. A tree of it is read in place from that image, so the old one's files
            // are gone and the record has to follow.
            Some(i) => done.contains(&b.name) && (newer(&b.version, &i.version) || (b.version == i.version && b.digest != i.digest)),
            None => !done.contains(&b.name),
        })
        .collect();
    if todo.is_empty() {
        return;
    }
    // The Wyse carries its package image on its own disk, not on an SD card.
    let media = if cfg!(feature = "wyse") { "disk" } else { "card" };
    if !kept_on_card() || !vfs::with(|fs| fs.can_save()).unwrap_or(false) {
        println!("pkg: there is no writable {media}, so the {} packages in the {media} image are not installed", todo.len());
        return;
    }
    println!("pkg: installing {} packages from the {media} image", todo.len());
    if let Some(text) = index.and_then(vfs::Packed::read)
        && let Some(fresh) = core::str::from_utf8(&text).ok().and_then(|t| parse_index(t).ok())
        && cached().is_none_or(|old| old.serial < fresh.serial)
    {
        let _ = write(INDEX, &text, false);
    }
    let (total, mut seeded, mut count) = (todo.len(), done, 0);
    loop {
        let before = todo.len();
        todo.retain(|b| {
            let needs = if b.tree { bundled_tree(b).map(|t| t.depends).unwrap_or_default() } else { Vec::new() };
            if !needs.iter().all(|d| db.iter().any(|i| i.name == *d)) {
                return true;
            }
            crate::power::watchdog_pet(crate::WATCHDOG_SECONDS);
            // The progress splash is out of the wyse build.
            #[cfg(not(feature = "wyse"))]
            crate::splash::installing(count, total);
            match unpack(b, db) {
                Ok(()) => {
                    count += 1;
                    if !seeded.contains(&b.name) {
                        seeded.push(b.name.clone());
                    }
                }
                Err(why) => println!("pkg: {why}"),
            }
            false
        });
        if todo.len() == before {
            break;
        }
    }
    for b in &todo {
        println!("pkg: {}: a package it needs could not be installed, so it was not either", b.name);
    }
    let mut text = seeded.join("\n");
    text.push('\n');
    if let Err(e) = write(SEEDED, text.as_bytes(), false) {
        println!("pkg: cannot record what came from the card image: {}", e.text());
    }
    // The progress splash is out of the wyse build.
    #[cfg(not(feature = "wyse"))]
    crate::splash::installing(total, total);
    println!("pkg: installed {count} of {total} packages from the {media} image");
}

fn serve(i: &Installed, bundled: &[Bundled]) -> Option<Result<usize, String>> {
    if vfs::with(|fs| fs.has_layer(&i.name)).unwrap_or(false) {
        return Some(Ok(0));
    }
    let packed = bundled.iter().find(|b| b.name == i.name && b.digest == i.digest && b.tree).and_then(|b| b.file.span());
    let from_pack = packed.map(|span| card::tree_of(&span).and_then(|t| if t.version == i.version { card::mount_packed(&t, span) } else { Err(String::from("the card image has another version")) }));
    if let Some(Ok(n)) = from_pack {
        return Some(Ok(n));
    }
    if !card::exists(&format!("{}.{FILES}", i.name)) {
        return None;
    }
    match card::mount_kept(&i.name, &i.version, None) {
        Ok(n) => Some(Ok(n)),
        Err(why) => {
            println!("pkg: {}: {why}; its files are put in memory instead", i.name);
            None
        }
    }
}

pub fn restore() {
    recover(true);
    let (index, bundled) = bundle();
    let mut db = installed();
    if !bundled.is_empty() {
        seed(&bundled, index.as_ref(), &mut db);
    }
    let images = card::on();
    let (mut files, mut packages, mut trouble) = (0, 0, Vec::new());
    for i in &db {
        if images {
            match serve(i, &bundled) {
                Some(Ok(_)) => continue,
                Some(Err(why)) => {
                    trouble.push(format!("{}: {why}", i.name));
                    continue;
                }
                None => {}
            }
        }
        let put = match bundled.iter().find(|b| b.name == i.name && b.digest == i.digest && b.tree) {
            Some(b) => app::tree(b.data()).and_then(|t| put_back(&t, b.data(), false)),
            None => match owned(&i.name) {
                Some(o) if missing(&o.paths) => kept_tree(&i.name)
                    .filter(|(_, d)| sha512::digest(d) == i.digest)
                    .ok_or_else(|| {
                        if images && !card::exists(&format!("{}.{FILES}", i.name)) {
                            format!("it was read from {} on the card, which is gone; run pkg install again", vfs::PACKS)
                        } else {
                            String::from("its kept copy is missing or damaged; run pkg install again")
                        }
                    })
                    .and_then(|(t, d)| lay_out(&t, &d, &[]).map(|()| t.entries.len())),
                _ => Ok(0),
            },
        };
        match put {
            Ok(0) => {}
            Ok(n) => {
                files += n;
                packages += 1;
            }
            Err(why) => trouble.push(format!("{}: {why}", i.name)),
        }
    }
    if files > 0 {
        println!("pkg: put {files} files of {packages} packages back in /usr");
    }
    card::report();
    if let Some(first) = trouble.first() {
        println!("pkg: the files of {} packages could not be put back in /usr; {first}", trouble.len());
    }
    super::pkgetc::settle();
    super::link_programs();
}

pub fn check(path: &str, data: &crate::app::Program) -> Result<(), String> {
    let Some(file) = path.strip_prefix(vfs::PACKAGES).and_then(|p| p.strip_prefix('/')) else { return Ok(()) };
    let name = file.strip_suffix(".app").unwrap_or(file);
    let db = installed();
    let Some(entry) = db.iter().find(|i| i.name == name) else {
        return Err(format!("{file} was not installed by pkg, so it will not run"));
    };
    if data.digest().is_none_or(|d| d != entry.digest) {
        return Err(format!("{file} has changed since it was installed (a damaged card?); run pkg install {name} to fetch it again"));
    }
    let missing = missing_needs(name, &db);
    if missing.is_empty() {
        return Ok(());
    }
    let (verb, them) = if missing.len() == 1 { ("is", "it") } else { ("are", "them") };
    Err(format!("{file} needs {}, which {verb} not installed; run pkg install {name} to add {them}", missing.join(", ")))
}

fn need_root(ctx: &Ctx, what: &str) -> bool {
    if ctx.ids().0 == 0 {
        return true;
    }
    println!("pkg: only root can {what}");
    false
}

pub(crate) fn upgradable(ctx: &mut Ctx, out: &mut Out, refresh: bool) -> Result<Vec<String>, String> {
    let index = if refresh { update(ctx, out)? } else { cached().ok_or("no package list yet; run pkg update")? };
    let db = installed();
    Ok(index.packages.iter().filter(|p| db.iter().any(|i| i.name == p.name && newer(&p.version, &i.version))).map(|p| format!("{} {}", p.name, p.version)).collect())
}

fn update(ctx: &mut Ctx, out: &mut Out) -> Result<Index, String> {
    let (url, key) = repo();
    if url.is_empty() {
        return Err(String::from("no repository is set; run pkg repo URL"));
    }
    let root = base(&url);
    say(ctx, out, &format!("Fetching {root}index\n"));
    let index = net::fetch(ctx, &format!("{root}index"), INDEX_MAX)?;
    let sig = net::fetch(ctx, &format!("{root}index.sig"), 1024)?;
    let sig = core::str::from_utf8(&sig).ok().and_then(ed25519::from_hex::<64>).ok_or("the index signature is unreadable")?;
    if !ed25519::verify(&key, &index, &sig) {
        return Err(String::from("the index signature does not match the repository key; nothing was changed"));
    }
    let text = core::str::from_utf8(&index).map_err(|_| String::from("the index is not text"))?;
    let mut fresh = parse_index(text)?;
    if let Some(old) = cached()
        && fresh.serial < old.serial
    {
        return Err(format!("the repository sent an older index (serial {} after {}); refusing it", fresh.serial, old.serial));
    }
    write(INDEX, &index, false).map_err(|e| format!("cannot save the index: {}", e.text()))?;
    large::update(ctx, &root, &key, &mut fresh)?;
    update_meta(ctx, &root, &key, fresh.serial);
    Ok(fresh)
}

fn install_needs(ctx: &mut Ctx, out: &mut Out, name: &str, wanted: &[String], index: &Index, db: &mut Vec<Installed>, busy: &mut Vec<String>) -> Result<(), String> {
    for d in wanted {
        if db.iter().any(|i| i.name == *d) {
            if needs(d, name, DEPTH) {
                return Err(format!("{name}: {d} already needs {name}, so they would need each other; nothing was installed"));
            }
            continue;
        }
        let Some(dep) = index.packages.iter().find(|x| x.name == *d) else {
            return Err(format!("{name} needs {d}, which the repository does not have; nothing was installed"));
        };
        say(ctx, out, &format!("{name} needs {d}.\n"));
        install_one(ctx, out, dep, index, db, busy)?;
    }
    Ok(())
}

fn install_one(ctx: &mut Ctx, out: &mut Out, p: &Package, index: &Index, db: &mut Vec<Installed>, busy: &mut Vec<String>) -> Result<(), String> {
    if busy.contains(&p.name) || busy.len() >= DEPTH {
        return Err(format!("{}: its dependencies go round in a loop: {}", p.name, busy.join(" -> ")));
    }
    let (url, _) = repo();
    say(ctx, out, &format!("Downloading {} {} ({})...", p.name, p.version, human(p.size)));
    *FETCHING.lock() = Some((p.name.clone(), 0, p.size));
    let mut sum = sha512::Sha512::new();
    let data = net::fetch_package(ctx, &format!("{}{}", base(&url), p.path), p.size, &mut |d, n| {
        sum.update(d);
        if let Some(f) = FETCHING.lock().as_mut() {
            f.1 = n as u64;
        }
    });
    *FETCHING.lock() = None;
    let data = data?;
    if data.len() as u64 != p.size {
        say(ctx, out, "\n");
        return Err(format!("{}: got {} bytes, expected {}", p.name, data.len(), p.size));
    }
    if sum.finish() != p.digest {
        say(ctx, out, "\n");
        return Err(format!("{}: the download does not match the signed checksum; nothing was installed", p.name));
    }
    install_data(ctx, out, p, index, db, busy, &data)
}

/// The install of a package whose bytes are already in hand, whether they
/// came down the wire from the list or were pointed at by hand as a file.
/// The machine the package was packed for is checked here, at install time
/// and nowhere else: an app that starts and a package read back from the
/// card never ask. The list of this machine holds only packages for it, but
/// a file can be pointed at by hand.
fn install_data(ctx: &mut Ctx, out: &mut Out, p: &Package, index: &Index, db: &mut Vec<Installed>, busy: &mut Vec<String>, data: &[u8]) -> Result<(), String> {
    // The value of the arch key in the manifest, or aarch64 when the key is
    // absent, which is what a package packed before the key existed means.
    let machine = match app::manifest_value(data, "arch").as_deref() {
        None | Some("aarch64") => Some("aarch64"),
        Some("x86_64") => Some("x86_64"),
        Some(_) => None, // a value I do not know; the parse below says what is wrong
    };
    if let Some(machine) = machine {
        if machine != MINE {
            say(ctx, out, "\n");
            return Err(format!("{} is for {machine} machines; this one is {MINE}", p.name));
        }
    }
    if !app::is_tree(&data) {
        if let Err(why) = app::parse_shared(&data) {
            say(ctx, out, "\n");
            return Err(format!("{}: not a Bramble app ({why})", p.name));
        }
        say(ctx, out, " verified.\n");
        let wanted = cached_meta(index.serial).into_iter().find(|(n, _)| *n == p.name).map(|(_, m)| m.needs).unwrap_or_default();
        busy.push(p.name.clone());
        let done = install_needs(ctx, out, &p.name, &wanted, index, db, busy);
        busy.pop();
        done?;
        write(&format!("{}.app", p.name), &data, true).map_err(|e| format!("{}: cannot save: {}", p.name, e.text()))?;
        if let Some(old) = owned(&p.name) {
            unlay(&old.paths).map_err(|why| format!("{}: {why}; run pkg install {} again", p.name, p.name))?;
        }
        let _ = remove(&format!("{}.{FILES}", p.name));
        let _ = remove(&format!("{}.{LIST}", p.name));
        if !wanted.is_empty() {
            own(&p.name, &wanted, &BTreeSet::new()).map_err(|why| format!("{}: {why}", p.name))?;
        }
        return record(ctx, out, p, db, "");
    }
    let tree = app::tree(&data).map_err(|why| format!("{}: {why}", p.name));
    say(ctx, out, if tree.is_ok() { " verified.\n" } else { "\n" });
    let tree = tree?;
    if tree.name != p.name || tree.version != p.version {
        return Err(format!("{}: the package calls itself {} {}; nothing was installed", p.name, tree.name, tree.version));
    }
    busy.push(p.name.clone());
    let done = install_needs(ctx, out, &p.name, &tree.depends, index, db, busy);
    busy.pop();
    done?;
    let old = owned(&p.name).map(|o| o.paths).unwrap_or_default();
    clashes(&tree, &old, db)?;
    let new: BTreeSet<String> = tree.entries.iter().map(|e| e.path.clone()).collect();
    let fresh = old.is_empty();
    let images = card::on();
    let undo = |why: String| {
        if !fresh {
            return format!("{}: {why}; run pkg install {} again", p.name, p.name);
        }
        if images {
            let _ = card::unmount(&p.name);
        }
        let _ = unlay(&new);
        let _ = remove(&format!("{}.{FILES}", p.name));
        let _ = remove(&format!("{}.{LIST}", p.name));
        format!("{}: {why}; nothing was installed", p.name)
    };
    own(&p.name, &tree.depends, &old.union(&new).cloned().collect()).map_err(&undo)?;
    let gone: Vec<&str> = old.difference(&new).map(String::as_str).collect();
    if images {
        card::put(&tree, &data, &gone).map_err(&undo)?;
    } else {
        write(&format!("{}.{FILES}", p.name), &data, false).map_err(|e| undo(format!("cannot save: {}", e.text())))?;
        lay_out(&tree, &data, &gone).map_err(&undo)?;
    }
    let _ = own(&p.name, &tree.depends, &new);
    let _ = remove(&format!("{}.app", p.name));
    record(ctx, out, p, db, &format!(" ({} files in /usr)", tree.entries.len()))
}

/// Install a package from a file the user pointed at by hand: the file is
/// read from this machine and gets the same verification a downloaded
/// package gets, and it is refused when it was packed for the other
/// machine.
fn install_local(ctx: &mut Ctx, out: &mut Out, path: &str, db: &mut Vec<Installed>) -> Result<(), String> {
    let data = super::commands::read_file(ctx, path).map_err(|e| format!("{path}: {}", e.text()))?;
    if data.is_empty() || (data.len() as u64) > APP_MAX {
        return Err(format!("{path}: a package is 1 to {APP_MAX} bytes, this is {}", data.len()));
    }
    let name = app::manifest_value(&data, "name").unwrap_or_default();
    let version = app::manifest_value(&data, "version").unwrap_or_default();
    let p = Package { name, version, size: data.len() as u64, digest: sha512::digest(&data), path: String::from(path), summary: String::new() };
    install_data(ctx, out, &p, &Index { serial: 0, packages: Vec::new() }, db, &mut Vec::new(), &data)
}

fn record(ctx: &mut Ctx, out: &mut Out, p: &Package, db: &mut Vec<Installed>, note: &str) -> Result<(), String> {
    db.retain(|i| i.name != p.name);
    db.push(Installed { name: p.name.clone(), version: p.version.clone(), digest: p.digest });
    db.sort_by(|a, b| a.name.cmp(&b.name));
    write(DB, db_text(db).as_bytes(), false).map_err(|e| format!("cannot record the install: {}", e.text()))?;
    say(ctx, out, &format!("Installed {} {}.{note}\n", p.name, p.version));
    Ok(())
}

fn index_or_update(ctx: &mut Ctx, out: &mut Out) -> Result<Index, String> {
    match cached() {
        Some(i) => Ok(i),
        None => update(ctx, out),
    }
}

pub fn pkg(ctx: &mut Ctx, a: &[String], input: Option<&[u8]>, out: &mut Out) -> i32 {
    let code = run(ctx, a, input, out);
    super::pkgetc::settle();
    super::link_programs();
    code
}

fn run(ctx: &mut Ctx, a: &[String], _input: Option<&[u8]>, out: &mut Out) -> i32 {
    let Some(cmd) = a.first() else {
        println!("{USAGE}");
        return 2;
    };
    let rest = &a[1..];
    let changes = matches!(cmd.as_str(), "install" | "upgrade" | "remove" | "verify") || (cmd == "repo" && !rest.is_empty());
    let turn = if changes { Gate::turn(ctx) } else { Gate::open(&TURN) };
    if turn.is_some() {
        recover(false);
    } else if changes {
        return ctx.end(1);
    }
    // A list on its way through a pager must not hold up an install.
    let _turn = turn.filter(|_| changes);
    let fail = |ctx: &Ctx, why: &str| {
        if !why.is_empty() && why != "interrupted" {
            println!("pkg: {why}");
        }
        ctx.end(1)
    };
    match cmd.as_str() {
        "update" => {
            if !need_root(ctx, "update the package list") {
                return 1;
            }
            match update(ctx, out) {
                Ok(index) => {
                    let db = installed();
                    let up = index.packages.iter().filter(|p| db.iter().any(|i| i.name == p.name && newer(&p.version, &i.version))).count();
                    say(ctx, out, &format!("{} packages (serial {}), {} can be upgraded.\n", index.packages.len(), index.serial, up));
                    if !kept_on_card() {
                        say(ctx, out, "There is no writable card, so packages last until restart.\n");
                    }
                    ctx.end(0)
                }
                Err(why) => fail(ctx, &why),
            }
        }
        "list" | "search" => {
            let Some(index) = cached() else { return fail(ctx, "no package list yet; run pkg update") };
            let word = rest.first().map(|w| w.to_lowercase());
            if cmd == "search" && word.is_none() {
                usage_error("pkg", "search needs a word");
                return 2;
            }
            let db = installed();
            let rows: Vec<(&Package, Option<&Installed>)> = index
                .packages
                .iter()
                .filter(|p| word.as_ref().is_none_or(|w| p.name.contains(w.as_str()) || p.summary.to_lowercase().contains(w.as_str())))
                .map(|p| (p, db.iter().find(|i| i.name == p.name)))
                .collect();
            if rows.is_empty() {
                say(ctx, out, "No packages match.\n");
                return ctx.end(0);
            }
            let label = |p: &Package, i: Option<&Installed>| match i {
                Some(i) => format!("{} {}", p.name, i.version),
                None => format!("{} {}", p.name, p.version),
            };
            let pad = rows.iter().map(|(p, i)| label(p, *i).len()).max().unwrap_or(0);
            let width = if matches!(out, Out::Console) { crate::console::screen_size().map(|(c, _)| c) } else { None };
            let (mut have, mut old) = (0, 0);
            for (p, i) in &rows {
                let (mark, note) = match i {
                    Some(i) if newer(&p.version, &i.version) => {
                        old += 1;
                        ("\u{2713}", format!(" ({} available)", p.version))
                    }
                    Some(_) => ("\u{2713}", String::new()),
                    None => (" ", String::new()),
                };
                if i.is_some() {
                    have += 1;
                }
                let mut line = format!("{mark} {:pad$}  {}{note}", label(p, *i), p.summary);
                if let Some(w) = width
                    && line.chars().count() > w
                    && w > pad + 8
                {
                    line = line.chars().take(w - 2).collect::<String>() + "\u{2026}";
                }
                say(ctx, out, &format!("{line}\n"));
            }
            let mut tail = format!("\n{} package{}, {have} installed (\u{2713})", rows.len(), if rows.len() == 1 { "" } else { "s" });
            if old > 0 {
                tail.push_str(&format!(", {old} can be upgraded with pkg upgrade"));
            }
            say(ctx, out, &format!("{tail}.\n"));
            ctx.end(0)
        }
        "installed" => {
            let db = installed();
            if db.is_empty() {
                say(ctx, out, "No packages are installed.\n");
            }
            for i in &db {
                say(ctx, out, &format!("{} {}\n", i.name, i.version));
            }
            ctx.end(0)
        }
        "info" => {
            let [name] = rest else {
                usage_error("pkg", "info needs one package name");
                return 2;
            };
            let Some(index) = cached() else { return fail(ctx, "no package list yet; run pkg update") };
            let Some(p) = index.packages.iter().find(|p| p.name == *name) else { return fail(ctx, &format!("no package called {name}")) };
            let have = installed().into_iter().find(|i| i.name == p.name).map_or(String::from("no"), |i| i.version);
            let mut text = format!("Name: {}\nVersion: {}\nSize: {}\nArch: {MINE}\nInstalled: {have}\nSHA-512: {}\nAbout: {}\n", p.name, p.version, human(p.size), hex(&p.digest), p.summary);
            if let Some((_, m)) = cached_meta(index.serial).into_iter().find(|(n, _)| *n == p.name) {
                for (label, value) in [("Category", m.category), ("Licence", m.licence), ("Needs", m.needs.join(", ")), ("Commands", m.commands.join(", "))] {
                    if !value.is_empty() {
                        text.push_str(&format!("{label}: {value}\n"));
                    }
                }
            }
            say(ctx, out, &text);
            ctx.end(0)
        }
        "install" | "upgrade" => {
            if !need_root(ctx, "install packages") {
                return 1;
            }
            if cmd == "install" && rest.is_empty() {
                usage_error("pkg", "install needs at least one package name");
                return 2;
            }
            // An argument with a slash in it is a path: the package is the file it
            // names, read from this machine. The list is only wanted when
            // something is installed from it.
            let all_files = cmd == "install" && !rest.is_empty() && rest.iter().all(|n| n.contains('/'));
            let index = if all_files {
                Ok(Index { serial: 0, packages: Vec::new() })
            } else if cmd == "upgrade" {
                update(ctx, out)
            } else {
                index_or_update(ctx, out)
            };
            let index = match index {
                Ok(i) => i,
                Err(why) => return fail(ctx, &why),
            };
            let mut db = installed();
            let names: Vec<String> = if cmd == "upgrade" {
                index.packages.iter().filter(|p| db.iter().any(|i| i.name == p.name && newer(&p.version, &i.version))).map(|p| p.name.clone()).collect()
            } else {
                rest.to_vec()
            };
            if names.is_empty() {
                say(ctx, out, "Everything is up to date.\n");
                return ctx.end(0);
            }
            let mut status = 0;
            for name in &names {
                if name.contains('/') {
                    if let Err(why) = install_local(ctx, out, name, &mut db) {
                        status = fail(ctx, &why);
                        if status == 130 {
                            return 130;
                        }
                    }
                    continue;
                }
                let Some(p) = index.packages.iter().find(|p| p.name == *name) else {
                    println!("pkg: no package called {name}; pkg search shows what there is");
                    status = 1;
                    continue;
                };
                let current = db.iter().find(|i| i.name == p.name);
                if current.is_some_and(|i| i.version == p.version && i.digest == p.digest) && intact(&p.name, &p.digest) && missing_needs(&p.name, &db).is_empty() {
                    say(ctx, out, &format!("{} {} is already installed.\n", p.name, p.version));
                    continue;
                }
                if let Err(why) = install_one(ctx, out, p, &index, &mut db, &mut Vec::new()) {
                    status = fail(ctx, &why);
                    if status == 130 {
                        return 130;
                    }
                }
            }
            if !kept_on_card() {
                say(ctx, out, "There is no writable card, so packages last until restart.\n");
            }
            ctx.end(status)
        }
        "remove" => {
            if !need_root(ctx, "remove packages") {
                return 1;
            }
            if rest.is_empty() {
                usage_error("pkg", "remove needs at least one package name");
                return 2;
            }
            let mut db = installed();
            let mut status = 0;
            for name in rest {
                if !db.iter().any(|i| i.name == *name) {
                    println!("pkg: {name} is not installed");
                    status = 1;
                    continue;
                }
                let users: Vec<&str> = db.iter().filter(|i| i.name != *name && owned(&i.name).is_some_and(|o| o.needs.contains(name))).map(|i| i.name.as_str()).collect();
                if !users.is_empty() {
                    println!("pkg: {name} is needed by {}; remove that first", users.join(", "));
                    status = 1;
                    continue;
                }
                let images = card::on();
                if images && let Some(at) = db.iter().position(|i| i.name == *name) {
                    let was = db.remove(at);
                    if let Err(e) = write(DB, db_text(&db).as_bytes(), false) {
                        db.insert(at, was);
                        println!("pkg: cannot record the removal: {}", e.text());
                        return 1;
                    }
                    if let Err(why) = card::unmount(name) {
                        println!("pkg: {name}: {why}");
                    }
                }
                if let Some(o) = owned(name)
                    && let Err(why) = unlay(&o.paths)
                {
                    println!("pkg: {name}: {why}");
                    status = 1;
                    continue;
                }
                let mut failed = false;
                for file in [format!("{name}.app"), format!("{name}.{FILES}"), format!("{name}.{LIST}")] {
                    match remove(&file) {
                        Ok(()) | Err(Error::NotFound) => {}
                        Err(e) => {
                            println!("pkg: {name}: {}", e.text());
                            failed = true;
                        }
                    }
                }
                if failed {
                    status = 1;
                    continue;
                }
                if !images {
                    db.retain(|i| i.name != *name);
                    if let Err(e) = write(DB, db_text(&db).as_bytes(), false) {
                        println!("pkg: cannot record the removal: {}", e.text());
                        return 1;
                    }
                }
                say(ctx, out, &format!("Removed {name}.\n"));
            }
            ctx.end(status)
        }
        "verify" => {
            let db = installed();
            let mut bad = 0;
            for i in &db {
                let state = match card::check(&i.name, &i.digest) {
                    Some(Ok(())) => String::from("ok"),
                    Some(Err(0)) => String::from("DAMAGED or missing; run pkg install again"),
                    Some(Err(n)) => format!("{n} files changed or missing; run pkg install {} again", i.name),
                    None => {
                        let data = verified(i);
                        let files = data.as_deref().filter(|d| app::is_tree(d)).map(|d| app::tree(d).map_or(1, |t| damaged_files(&t, d)));
                        match (data.is_some(), files) {
                            (false, _) => String::from("DAMAGED or missing; run pkg install again"),
                            (true, Some(n)) if n > 0 => format!("{n} files changed or missing; run pkg install {} again", i.name),
                            _ => String::from("ok"),
                        }
                    }
                };
                say(ctx, out, &format!("{} {}: {state}\n", i.name, i.version));
                if state != "ok" {
                    bad += 1;
                }
            }
            say(ctx, out, &format!("{} checked, {bad} damaged.\n", db.len()));
            ctx.end(if bad > 0 { 1 } else { 0 })
        }
        "repo" => {
            if rest.is_empty() {
                let (url, key) = repo();
                let url = if url.is_empty() { String::from("(none set)") } else { url };
                say(ctx, out, &format!("Repository: {url}\nKey: {}{}\n", hex(&key), if hex(&key) == KEY { " (built in)" } else { "" }));
                return ctx.end(0);
            }
            if !need_root(ctx, "change the repository") {
                return 1;
            }
            let url = &rest[0];
            if !url.starts_with("http://") || url.contains(char::is_whitespace) {
                usage_error("pkg", "the repository must be an http:// address");
                return 2;
            }
            let mut line = url.clone();
            if let Some(k) = rest.get(1) {
                if ed25519::from_hex::<32>(k).is_none() {
                    usage_error("pkg", "the key must be 64 hex digits");
                    return 2;
                }
                line.push(' ');
                line.push_str(k);
            }
            line.push('\n');
            if let Err(e) = write(REPO, line.as_bytes(), false) {
                return fail(ctx, &format!("cannot save the repository: {}", e.text()));
            }
            vfs::with(|fs| {
                if let Ok(dir) = fs.resolve(vfs::ROOT, vfs::PACKAGES)
                    && let Ok(id) = fs.lookup(dir, INDEX)
                {
                    let _ = fs.remove(id, false);
                }
            });
            say(ctx, out, "Repository set. Run pkg update to fetch its package list.\n");
            ctx.end(0)
        }
        _ => {
            println!("{USAGE}");
            2
        }
    }
}

static FETCHING: crate::sync::SpinLock<Option<(String, u64, u64)>> = crate::sync::SpinLock::new(None);

pub fn listing(me: &crate::accounts::Account) -> String {
    let (url, _) = repo();
    let index = cached();
    let db = installed();
    let serial = index.as_ref().map(|i| i.serial);
    let meta = serial.map(cached_meta).unwrap_or_default();
    let mut out = format!(
        "repo\t{}\nserial\t{}\ncard\t{}\nroot\t{}\nsudo\t{}\n",
        line_text(&url, 200),
        serial.map(|s| s.to_string()).unwrap_or_default(),
        u8::from(kept_on_card()),
        u8::from(me.uid == 0),
        u8::from(crate::accounts::may_sudo(me))
    );
    let listed = index.map(|i| i.packages).unwrap_or_default();
    let mut row = |name: &str, version: &str, size: u64, summary: &str| {
        let have = db.iter().find(|i| i.name == name);
        let m = meta.iter().find(|(n, _)| n == name).map(|(_, m)| m);
        let kind = match (m.map(|m| m.kind.as_str()).filter(|k| !k.is_empty()), have) {
            (Some(k), _) => k,
            (None, Some(_)) => kind_of(name),
            (None, None) => guess_kind(summary),
        };
        let up = have.is_some_and(|i| !version.is_empty() && newer(version, &i.version));
        out.push_str(&format!(
            "pkg\t{name}\t{version}\t{size}\t{}\t{}\t{kind}\t{}\t{}\t{}\t{}\t{}\t{}\n",
            have.map_or("", |i| i.version.as_str()),
            u8::from(up),
            m.map_or("", |m| m.category.as_str()),
            m.map_or("", |m| m.licence.as_str()),
            m.map(|m| m.needs.join(",")).unwrap_or_default(),
            m.map(|m| m.commands.join(",")).unwrap_or_default(),
            u8::from(have.is_none() && built_in(name)),
            line_text(summary, 200)
        ));
    };
    for p in &listed {
        row(&p.name, &p.version, p.size, &p.summary);
    }
    for i in db.iter().filter(|i| !listed.iter().any(|p| p.name == i.name)) {
        row(&i.name, "", 0, "");
    }
    out
}

pub fn progress() -> String {
    match FETCHING.lock().as_ref() {
        Some((name, got, total)) => format!("fetch\t{name}\t{got}\t{total}\n"),
        None => String::from("idle\n"),
    }
}
