use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use super::commands::{Ctx, Out, usage_error};
use super::net;
use crate::vfs::{self, Error, Vfs};
use crate::{app, ed25519, println, sha512};

pub const KEY: &str = "54aa8fca2973245afe44ed59889ae4e40384d9d8473c93d18268b0e0f049a209";
const DEFAULT_URL: &str = "http://62.31.7.76:8471/";
const REPO: &str = ".repo";
const INDEX: &str = ".index";
const DB: &str = ".installed";
const INDEX_MAX: usize = 1 << 20;
const APP_MAX: u64 = 64 << 20;
const FORMAT: &str = "bramble-repo 1";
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
    vfs::with(|fs| {
        let dir = folder(fs)?;
        let tmp = format!("{name}.new");
        if let Ok(old) = fs.lookup(dir, &tmp) {
            fs.remove(old, false)?;
        }
        let id = fs.create(dir, &tmp, false, 0, 0)?;
        fs.write(id, data, false)?;
        fs.flush(id)?;
        if exec {
            let _ = fs.set_mode(id, 0o755);
        }
        if fs.read(id)?.as_slice() != data {
            return Err(Error::Io);
        }
        if let Ok(old) = fs.lookup(dir, name) {
            fs.remove(old, false)?;
        }
        fs.rename(id, dir, name)?;
        fs.sync_all();
        Ok(())
    })
    .unwrap_or(Err(Error::Busy))
}

fn remove(name: &str) -> Result<(), Error> {
    vfs::with(|fs| {
        let dir = fs.resolve(vfs::ROOT, vfs::PACKAGES)?;
        let id = fs.lookup(dir, name)?;
        fs.remove(id, false)?;
        fs.sync_all();
        Ok(())
    })
    .unwrap_or(Err(Error::Busy))
}

fn recover() {
    vfs::with(|fs| {
        let Ok(dir) = fs.resolve(vfs::ROOT, vfs::PACKAGES) else { return };
        for c in fs.children(dir).unwrap_or_default() {
            let Some(n) = fs.node(c) else { continue };
            let Some(base) = n.name.strip_suffix(".new") else { continue };
            if fs.lookup(dir, base).is_ok() {
                let _ = fs.remove(c, false);
            } else {
                let _ = fs.rename(c, dir, base);
            }
        }
    });
}

fn repo() -> (String, [u8; 32]) {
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
    parse_index(text).ok()
}

fn installed() -> Vec<Installed> {
    read(DB).map(|d| parse_db(&String::from_utf8_lossy(&d))).unwrap_or_default()
}

fn base(url: &str) -> String {
    if url.ends_with('/') { url.to_string() } else { format!("{url}/") }
}

pub fn check(path: &str, data: &[u8]) -> Result<(), String> {
    let Some(file) = path.strip_prefix(vfs::PACKAGES).and_then(|p| p.strip_prefix('/')) else { return Ok(()) };
    let name = file.strip_suffix(".app").unwrap_or(file);
    let db = installed();
    let Some(entry) = db.iter().find(|i| i.name == name) else {
        return Err(format!("{file} was not installed by pkg, so it will not run"));
    };
    if sha512::digest(data) != entry.digest {
        return Err(format!("{file} has changed since it was installed (a damaged card?); run pkg install {name} to fetch it again"));
    }
    Ok(())
}

fn need_root(ctx: &Ctx, what: &str) -> bool {
    if ctx.ids().0 == 0 {
        return true;
    }
    println!("pkg: only root can {what}");
    false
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
    let fresh = parse_index(text)?;
    if let Some(old) = cached()
        && fresh.serial < old.serial
    {
        return Err(format!("the repository sent an older index (serial {} after {}); refusing it", fresh.serial, old.serial));
    }
    write(INDEX, &index, false).map_err(|e| format!("cannot save the index: {}", e.text()))?;
    Ok(fresh)
}

fn install_one(ctx: &mut Ctx, out: &mut Out, p: &Package, db: &mut Vec<Installed>) -> Result<(), String> {
    let (url, _) = repo();
    say(ctx, out, &format!("Downloading {} {} ({})...", p.name, p.version, human(p.size)));
    let data = net::fetch(ctx, &format!("{}{}", base(&url), p.path), p.size as usize)?;
    if data.len() as u64 != p.size {
        say(ctx, out, "\n");
        return Err(format!("{}: got {} bytes, expected {}", p.name, data.len(), p.size));
    }
    if sha512::digest(&data) != p.digest {
        say(ctx, out, "\n");
        return Err(format!("{}: the download does not match the signed checksum; nothing was installed", p.name));
    }
    if let Err(why) = app::parse(&data) {
        say(ctx, out, "\n");
        return Err(format!("{}: not a Bramble app ({why})", p.name));
    }
    say(ctx, out, " verified.\n");
    write(&format!("{}.app", p.name), &data, true).map_err(|e| format!("{}: cannot save: {}", p.name, e.text()))?;
    db.retain(|i| i.name != p.name);
    db.push(Installed { name: p.name.clone(), version: p.version.clone(), digest: p.digest });
    db.sort_by(|a, b| a.name.cmp(&b.name));
    write(DB, db_text(db).as_bytes(), false).map_err(|e| format!("cannot record the install: {}", e.text()))?;
    say(ctx, out, &format!("Installed {} {}.\n", p.name, p.version));
    Ok(())
}

fn index_or_update(ctx: &mut Ctx, out: &mut Out) -> Result<Index, String> {
    match cached() {
        Some(i) => Ok(i),
        None => update(ctx, out),
    }
}

pub fn pkg(ctx: &mut Ctx, a: &[String], _input: Option<&[u8]>, out: &mut Out) -> i32 {
    let Some(cmd) = a.first() else {
        println!("{USAGE}");
        return 2;
    };
    let rest = &a[1..];
    recover();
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
            let mut shown = 0;
            for p in &index.packages {
                if let Some(w) = &word
                    && !p.name.contains(w.as_str())
                    && !p.summary.to_lowercase().contains(w.as_str())
                {
                    continue;
                }
                let state = match db.iter().find(|i| i.name == p.name) {
                    Some(i) if newer(&p.version, &i.version) => format!("  [installed {}, upgradable]", i.version),
                    Some(_) => String::from("  [installed]"),
                    None => String::new(),
                };
                say(ctx, out, &format!("{} {}{state}\n    {}\n", p.name, p.version, p.summary));
                shown += 1;
            }
            if shown == 0 {
                say(ctx, out, "No packages match.\n");
            }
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
            say(ctx, out, &format!("Name: {}\nVersion: {}\nSize: {}\nInstalled: {have}\nSHA-512: {}\nAbout: {}\n", p.name, p.version, human(p.size), hex(&p.digest), p.summary));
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
            let index = if cmd == "upgrade" { update(ctx, out) } else { index_or_update(ctx, out) };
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
                let Some(p) = index.packages.iter().find(|p| p.name == *name) else {
                    println!("pkg: no package called {name}; pkg search shows what there is");
                    status = 1;
                    continue;
                };
                let current = db.iter().find(|i| i.name == p.name);
                if current.is_some_and(|i| i.version == p.version && i.digest == p.digest) && read(&format!("{}.app", p.name)).is_some_and(|d| sha512::digest(&d) == p.digest) {
                    say(ctx, out, &format!("{} {} is already installed.\n", p.name, p.version));
                    continue;
                }
                if let Err(why) = install_one(ctx, out, p, &mut db) {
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
                match remove(&format!("{name}.app")) {
                    Ok(()) | Err(Error::NotFound) => {}
                    Err(e) => {
                        println!("pkg: {name}: {}", e.text());
                        status = 1;
                        continue;
                    }
                }
                db.retain(|i| i.name != *name);
                if let Err(e) = write(DB, db_text(&db).as_bytes(), false) {
                    println!("pkg: cannot record the removal: {}", e.text());
                    return 1;
                }
                say(ctx, out, &format!("Removed {name}.\n"));
            }
            ctx.end(status)
        }
        "verify" => {
            let db = installed();
            let mut bad = 0;
            for i in &db {
                let ok = read(&format!("{}.app", i.name)).is_some_and(|d| sha512::digest(&d) == i.digest);
                say(ctx, out, &format!("{} {}: {}\n", i.name, i.version, if ok { "ok" } else { "DAMAGED or missing; run pkg install again" }));
                if !ok {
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
