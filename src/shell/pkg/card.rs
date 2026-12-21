use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::ops::Range;

use super::{DB, FILES, Installed, LIST, folder, installed, lay_out, read, take_away};
use crate::fs::pkgimg::Span;
use crate::task::pagein;
use crate::vfs::{self, Error, Vfs};
use crate::{app, fiber, println, sha512, timer};

const NEW: &str = "new";
const OLD: &str = "old";
/// One piece of a copy. The volume is let go after each, so the desktop has its turn: a
/// stick takes this in 2 to 5 ms, and a package is up to 256 MB.
pub(in crate::shell) const CHUNK: usize = 64 << 10;
/// How long a piece waits for room in the disk's queue before it is written directly.
const ROOM_US: u64 = 2_000_000;
/// How long a copy waits for its data to be on the disk before it stands still for it.
const SETTLE_US: u64 = 20_000_000;

/// The volume for one short step, and a little patience when somebody else has it.
pub(super) fn step<T>(mut f: impl FnMut(&mut Vfs) -> Result<T, Error>) -> Result<T, Error> {
    for _ in 0..1000 {
        if let Some(r) = vfs::with(&mut f) {
            return r;
        }
        if !fiber::wait(timer::deadline_us(1_000)) {
            break;
        }
    }
    Err(Error::Busy)
}

/// Write one piece and let the desktop have its turn. A full queue is waited for here and
/// not in the write, which would send megabytes to the disk before it came back. Before
/// the desktop is up there is nobody to make way for, and the write does just that.
pub(in crate::shell) fn save(id: vfs::Id, at: u64, data: &[u8]) -> Result<(), Error> {
    let end = timer::deadline_us(ROOM_US);
    while fiber::running() && timer::now() < end {
        pagein::allow(true);
        let done = vfs::with(|fs| fs.write_through(id, at, data));
        let full = pagein::take_wait().is_some();
        pagein::allow(false);
        match done {
            Some(r) if !full => {
                fiber::share();
                return r;
            }
            _ => _ = fiber::wait(timer::deadline_us(1_000)),
        }
    }
    step(|fs| fs.write_at(id, at, data))
}

/// One more piece at the end of a file, and then the desktop's turn. `local`: the file is in memory.
pub(in crate::shell) fn add(id: vfs::Id, data: &[u8], local: bool) -> Result<(), Error> {
    if !local {
        let at = step(|fs| fs.node(id).map(|n| n.len).ok_or(Error::NotFound))?;
        return save(id, at, data);
    }
    step(|fs| fs.write(id, data, true))?;
    fiber::share();
    Ok(())
}

/// `id` is on the disk when this returns; the wait is the desktop's time, not ours.
pub(in crate::shell) fn on_disk(id: vfs::Id) -> Result<(), Error> {
    let (end, mut ticket) = (timer::deadline_us(SETTLE_US), 0);
    loop {
        let until = match step(|fs| Ok(fs.fsync(id, ticket)))? {
            vfs::Synced::Done(r) => return r,
            vfs::Synced::Wait(until) => until,
            vfs::Synced::Ticket(until, k) => {
                ticket = k;
                until
            }
        };
        if timer::now() >= end || !fiber::wait(until) {
            return step(|fs| fs.flush(id));
        }
    }
}

pub(super) fn on() -> bool {
    vfs::with(|fs| fs.can_save() && fs.resolve(vfs::ROOT, vfs::PACKAGES).ok().and_then(|id| fs.volume_of(id)).is_some()).unwrap_or(false)
}

fn base(name: &str) -> String {
    format!("{name}.{FILES}")
}

fn path(file: &str) -> String {
    format!("{}/{file}", vfs::PACKAGES)
}

fn entries(tree: &app::Tree) -> Vec<(&str, u16, Range<usize>)> {
    tree.entries.iter().map(|e| (e.path.as_str(), e.mode, e.data.clone())).collect()
}

pub(super) fn tree_of(span: &Span) -> Result<app::Tree, String> {
    let mut scratch = Vec::new();
    app::tree_at(span.len(), &mut |at, buf| span.read(at, buf, &mut scratch).is_ok())
}

fn write_image(name: &str, len: u64, digest: Option<&[u8; 64]>, fill: &mut dyn FnMut(u64, &mut [u8]) -> bool) -> Result<(), String> {
    let tmp = format!("{}.{NEW}", base(name));
    let mut buf = Vec::new();
    let mut back = Vec::new();
    for b in [&mut buf, &mut back] {
        b.try_reserve_exact(CHUNK).map_err(|_| String::from("there is not enough memory to copy it"))?;
        b.resize(CHUNK, 0);
    }
    let id = step(|fs| {
        let dir = folder(fs)?;
        if let Ok(old) = fs.lookup(dir, &tmp) {
            fs.remove(old, false)?;
        }
        fs.create(dir, &tmp, false, 0, 0)
    })
    .map_err(|e| e.text().to_string())?;
    let copied = copy(id, len, digest, fill, &mut buf, &mut back);
    if copied.is_err() {
        let _ = step(|fs| fs.remove(id, false));
    }
    copied
}

fn copy(id: vfs::Id, len: u64, digest: Option<&[u8; 64]>, fill: &mut dyn FnMut(u64, &mut [u8]) -> bool, buf: &mut [u8], back: &mut [u8]) -> Result<(), String> {
    let mut sum = sha512::Sha512::new();
    let mut at = 0u64;
    while at < len {
        let n = CHUNK.min((len - at) as usize);
        if !fill(at, &mut buf[..n]) {
            return Err(String::from("its copy in the card image could not be read"));
        }
        if digest.is_some() {
            sum.update(&buf[..n]);
        }
        save(id, at, &buf[..n]).map_err(|e| format!("cannot save: {}", e.text()))?;
        at += n as u64;
        crate::power::watchdog_pet(crate::WATCHDOG_SECONDS);
    }
    if digest.is_some_and(|d| sum.finish() != *d) {
        return Err(String::from("the copy in the card image does not match its checksum; nothing was installed"));
    }
    on_disk(id).map_err(|e| format!("cannot save: {}", e.text()))?;
    let mut sum = sha512::Sha512::new();
    at = 0;
    while at < len {
        let n = CHUNK.min((len - at) as usize);
        let got = step(|fs| fs.read_at(id, at, &mut back[..n])).map_err(|e| format!("cannot read back what was saved: {}", e.text()))?;
        let same = got == n
            && match digest {
                Some(_) => {
                    sum.update(&back[..n]);
                    true
                }
                None => fill(at, &mut buf[..n]) && back[..n] == buf[..n],
            };
        if !same {
            return Err(String::from("what was saved on the card reads back differently"));
        }
        fiber::share();
        at += n as u64;
        crate::power::watchdog_pet(crate::WATCHDOG_SECONDS);
    }
    if digest.is_some_and(|d| sum.finish() != *d) {
        return Err(String::from("what was saved on the card reads back differently"));
    }
    Ok(())
}

fn aside(fs: &Vfs, dir: vfs::Id, file: &str) -> String {
    let mut n = 0;
    loop {
        let name = if n == 0 { format!("{file}.{OLD}") } else { format!("{file}.{OLD}.{n}") };
        if fs.lookup(dir, &name).is_err() {
            return name;
        }
        n += 1;
    }
}

fn swap_in(name: &str) -> Result<Option<String>, String> {
    let file = base(name);
    vfs::with(|fs| {
        let dir = folder(fs)?;
        let gone = match fs.lookup(dir, &file) {
            Ok(id) => {
                let to = aside(fs, dir, &file);
                fs.rename(id, dir, &to)?;
                Some(path(&to))
            }
            Err(_) => None,
        };
        let id = fs.lookup(dir, &format!("{file}.{NEW}"))?;
        fs.rename(id, dir, &file)?;
        Ok(gone)
    })
    .unwrap_or(Err(Error::Busy))
    .and_then(|gone| vfs::sync().map(|()| gone))
    .map_err(|e: Error| format!("cannot save: {}", e.text()))
}

fn remove_file(at: &str) {
    let gone = vfs::with(|fs| fs.resolve(vfs::ROOT, at).is_ok_and(|id| fs.remove(id, false).is_ok()));
    if gone == Some(true) {
        let _ = vfs::sync();
    }
}

fn mount(tree: &app::Tree, span: Span, mtime: u64, gone: Option<String>) -> Result<usize, String> {
    let had = vfs::with(|fs| fs.has_layer(&tree.name)).unwrap_or(false);
    let files = vfs::with(|fs| fs.add_layer(&tree.name, span, &entries(tree), mtime, if had { gone.clone() } else { None }))
        .unwrap_or(Err(Error::Busy))
        .map_err(|e| format!("its files could not be read from the card ({})", e.text()))?;
    if !had && let Some(g) = gone {
        remove_file(&g);
    }
    Ok(files)
}

fn kept_span(name: &str) -> Result<(Span, u64), String> {
    vfs::with(|fs| fs.card_span(&path(&base(name)))).unwrap_or(Err(Error::Busy)).map_err(|e| format!("its copy on the card cannot be used in place ({})", e.text()))
}

pub(super) fn mount_kept(name: &str, version: &str, gone: Option<String>) -> Result<usize, String> {
    let (span, mtime) = kept_span(name)?;
    let tree = tree_of(&span).map_err(|why| format!("its copy on the card is {why}"))?;
    if tree.name != name || tree.version != version {
        return Err(format!("its copy on the card is {} {}, not {version}; run pkg install {name} again", tree.name, tree.version));
    }
    mount(&tree, span, mtime, gone)
}

pub(super) fn mount_packed(tree: &app::Tree, span: Span) -> Result<usize, String> {
    mount(tree, span, 0, None)
}

fn settle(tree: &app::Tree, gone: &[&str]) -> Result<(), String> {
    let mut paths: Vec<&str> = tree.entries.iter().map(|e| e.path.as_str()).collect();
    paths.extend_from_slice(gone);
    let done = take_away(&paths);
    let _ = vfs::sync();
    done
}

pub(super) fn put(tree: &app::Tree, data: &[u8], gone: &[&str]) -> Result<(), String> {
    write_image(&tree.name, data.len() as u64, None, &mut |at, buf| {
        let at = at as usize;
        buf.copy_from_slice(&data[at..at + buf.len()]);
        true
    })?;
    let old = swap_in(&tree.name)?;
    match mount_kept(&tree.name, &tree.version, old.clone()) {
        Ok(_) => settle(tree, gone),
        Err(why) => {
            println!("pkg: {}: {why}; its files are put in memory instead", tree.name);
            let held = vfs::with(|fs| fs.drop_layer(&tree.name, old.clone())).unwrap_or(false);
            if !held && let Some(o) = old {
                remove_file(&o);
            }
            lay_out(tree, data, gone)
        }
    }
}

fn set_aside(name: &str) -> Result<Option<String>, String> {
    let file = base(name);
    vfs::with(|fs| {
        let Ok(dir) = fs.resolve(vfs::ROOT, vfs::PACKAGES) else { return Ok(None) };
        let Ok(id) = fs.lookup(dir, &file) else { return Ok(None) };
        let to = aside(fs, dir, &file);
        fs.rename(id, dir, &to)?;
        Ok(Some(path(&to)))
    })
    .unwrap_or(Err(Error::Busy))
    .and_then(|to| vfs::sync().map(|()| to))
    .map_err(|e: Error| format!("cannot save: {}", e.text()))
}

fn bring_back(name: &str, from: &str) {
    vfs::with(|fs| {
        if let (Ok(id), Ok(dir)) = (fs.resolve(vfs::ROOT, from), fs.resolve(vfs::ROOT, vfs::PACKAGES)) {
            let _ = fs.rename(id, dir, &base(name));
        }
    });
    let _ = vfs::sync();
}

pub(super) fn put_packed(tree: &app::Tree, file: &vfs::Packed, digest: &[u8; 64], gone: &[&str]) -> Result<(), String> {
    if let Some(span) = file.span() {
        let old = set_aside(&tree.name)?;
        match mount(tree, span, 0, old.clone()) {
            Ok(_) => return settle(tree, gone),
            Err(why) => {
                if let Some(o) = &old {
                    bring_back(&tree.name, o);
                }
                println!("pkg: {}: {why}; a copy is saved on the card instead", tree.name);
            }
        }
    }
    write_image(&tree.name, file.size(), Some(digest), &mut |at, buf| file.read_at(at, buf))?;
    let old = swap_in(&tree.name)?;
    match mount_kept(&tree.name, &tree.version, old) {
        Ok(_) => settle(tree, gone),
        Err(why) => Err(why),
    }
}

pub(super) fn unmount(name: &str) -> Result<(), String> {
    let file = base(name);
    let held = vfs::with(|fs| fs.has_layer(name)).unwrap_or(false);
    let moved = vfs::with(|fs| {
        let dir = fs.resolve(vfs::ROOT, vfs::PACKAGES)?;
        let Ok(id) = fs.lookup(dir, &file) else { return Ok(None) };
        if !held {
            fs.remove(id, false)?;
            return Ok(None);
        }
        let to = aside(fs, dir, &file);
        fs.rename(id, dir, &to)?;
        Ok(Some(path(&to)))
    })
    .unwrap_or(Err(Error::Busy))
    .and_then(|to| vfs::sync().map(|()| to))
    .map_err(|e: Error| format!("{}: {}", path(&file), e.text()))?;
    if held {
        vfs::with(|fs| fs.drop_layer(name, moved));
    }
    Ok(())
}

fn version_of(fs: &Vfs, file: &str) -> Option<(String, String)> {
    let (span, _) = fs.card_span(&path(file)).ok()?;
    let mut scratch = Vec::new();
    app::tree_at(span.len(), &mut |at, buf| span.read(at, buf, &mut scratch).is_ok()).ok().map(|t| (t.name, t.version))
}

fn owner_of(file: &str) -> Option<&str> {
    let at = file.rfind(&format!(".{FILES}"))?;
    let rest = &file[at + FILES.len() + 1..];
    let tail = rest.strip_prefix(&format!(".{OLD}")).map(|t| t.strip_prefix('.').map_or(t.is_empty(), |n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())));
    (at > 0 && (rest.is_empty() || rest == format!(".{NEW}") || tail == Some(true))).then(|| &file[..at])
}

pub(super) fn recover(boot: bool) {
    let db_ok = read(DB).is_some();
    let db = installed();
    let names: Vec<String> = vfs::with(|fs| {
        let Ok(dir) = fs.resolve(vfs::ROOT, vfs::PACKAGES) else { return Vec::new() };
        fs.children(dir).unwrap_or_default().into_iter().filter_map(|c| fs.node(c).map(|n| n.name)).collect()
    })
    .unwrap_or_default();
    let tail = format!(".{FILES}");
    let mut groups: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for n in &names {
        if let Some(pkg) = owner_of(n) {
            groups.entry(String::from(pkg)).or_default().push(n.clone());
        }
    }
    for (name, files) in groups {
        let file = format!("{name}{tail}");
        let leftovers: Vec<&String> = files.iter().filter(|f| **f != file).collect();
        let entry: Option<&Installed> = db.iter().find(|i| i.name == name);
        if vfs::with(|fs| fs.retiring(&name)).unwrap_or(true) {
            continue;
        }
        if !boot {
            for f in leftovers.iter().filter(|f| f.contains(&format!(".{OLD}"))) {
                remove_file(&path(f));
            }
            continue;
        }
        if entry.is_none() {
            if db_ok {
                for f in files.iter().map(String::as_str).chain([format!("{name}.{LIST}").as_str()]) {
                    remove_file(&path(f));
                }
                println!("pkg: {name}: removed what an interrupted install or removal left on the card");
            }
            continue;
        }
        if leftovers.is_empty() {
            continue;
        }
        let want = entry.map(|i| i.version.clone()).unwrap_or_default();
        let mut order: Vec<&String> = files.iter().filter(|f| **f == file).collect();
        order.extend(files.iter().filter(|f| f.ends_with(&format!(".{NEW}"))));
        order.extend(leftovers.iter().copied().filter(|f| f.contains(&format!(".{OLD}"))));
        let pick = vfs::with(|fs| order.iter().find(|f| version_of(fs, f).is_some_and(|(n, v)| n == name && v == want)).map(|f| (*f).clone())).flatten();
        let Some(pick) = pick else {
            println!("pkg: {name}: no copy on the card is version {want}; run pkg install {name} again");
            continue;
        };
        for f in files.iter().filter(|f| **f != pick) {
            remove_file(&path(f));
        }
        if pick != file {
            vfs::with(|fs| {
                if let Ok(dir) = fs.resolve(vfs::ROOT, vfs::PACKAGES)
                    && let Ok(id) = fs.lookup(dir, &pick)
                {
                    let _ = fs.rename(id, dir, &file);
                    fs.sync_all();
                }
            });
        }
        println!("pkg: {name}: finished what the last stop interrupted; {want} is installed");
    }
}

pub(super) fn check(name: &str, digest: &[u8; 64]) -> Option<Result<(), usize>> {
    let span = vfs::with(|fs| fs.layer_span(name)).flatten()?;
    let mut buf = Vec::new();
    buf.try_reserve_exact(CHUNK).ok()?;
    buf.resize(CHUNK, 0);
    let (mut scratch, mut sum, mut at) = (Vec::new(), sha512::Sha512::new(), 0u64);
    while at < span.len() {
        let n = CHUNK.min((span.len() - at) as usize);
        if span.read(at, &mut buf[..n], &mut scratch).is_err() {
            return Some(Err(0));
        }
        sum.update(&buf[..n]);
        fiber::share();
        at += n as u64;
        crate::power::watchdog_pet(crate::WATCHDOG_SECONDS);
    }
    if sum.finish() != *digest {
        return Some(Err(0));
    }
    let Ok(tree) = tree_of(&span) else { return Some(Err(0)) };
    let hidden = vfs::with(|fs| tree.entries.iter().filter(|e| fs.resolve_link(vfs::ROOT, &format!("/{}", e.path)).ok().and_then(|id| fs.layer_of(id)).is_none_or(|o| o != name)).count()).unwrap_or(tree.entries.len());
    Some(if hidden == 0 { Ok(()) } else { Err(hidden) })
}

pub(super) fn report() {
    let (packages, files, bytes) = vfs::layers();
    if packages > 0 {
        println!("pkg: {packages} packages are read in place from the {} ({files} files in /usr, {} not copied into memory)", if cfg!(feature = "wyse") { "disk" } else { "card" }, super::human(bytes));
    }
}

pub(super) fn exists(file: &str) -> bool {
    vfs::with(|fs| fs.resolve(vfs::ROOT, vfs::PACKAGES).and_then(|dir| fs.lookup(dir, file)).is_ok()).unwrap_or(false)
}
