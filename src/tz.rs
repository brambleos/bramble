use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

pub use bramble_tz::{LOCALTIME, Local, ZONEINFO, valid_name};
use bramble_tz::{Source, Tz};

use crate::sync::SpinLock;
use crate::{println, ramfs, vfs};

pub const UTC: &str = "UTC";
const SAVED: &str = "timezone";
const SETTINGS: &str = "settings.txt";
const HOPS: usize = 8;

struct Zone {
    name: String,
    tz: Tz,
}

static ZONE: SpinLock<Option<Zone>> = SpinLock::new(None);

fn with<R>(f: impl FnOnce(&Zone) -> R) -> R {
    let mut g = ZONE.lock();
    f(g.get_or_insert_with(|| Zone { name: String::from(UTC), tz: Tz::utc() }))
}

pub fn offset(utc: u64) -> i32 {
    with(|z| z.tz.offset(utc as i64))
}

pub fn local(utc: u64) -> u64 {
    (utc as i64 + offset(utc) as i64).max(0) as u64
}

pub fn abbr(utc: u64) -> String {
    with(|z| z.tz.abbr(utc as i64).to_string())
}

pub fn name() -> String {
    with(|z| z.name.clone())
}

pub fn current() -> Tz {
    with(|z| z.tz.clone())
}

pub fn numeric(seconds: i32) -> String {
    let m = seconds.unsigned_abs() / 60;
    format!("{}{:02}{:02}", if seconds < 0 { '-' } else { '+' }, m / 60, m % 60)
}

fn normal(path: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for p in path.split('/') {
        match p {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            p => parts.push(p),
        }
    }
    format!("/{}", parts.join("/"))
}

fn read(path: &str) -> Option<Vec<u8>> {
    ramfs::with(|fs| {
        let mut path = normal(path);
        for _ in 0..HOPS {
            let id = fs.resolve(ramfs::ROOT, &path).ok()?;
            match fs.readlink(id) {
                Ok(target) if target.starts_with('/') => path = normal(&target),
                Ok(target) => path = normal(&format!("{}/{target}", path.rsplit_once('/').map_or("", |p| p.0))),
                Err(_) => return fs.read(id).ok().map(|d| d.into_owned()),
            }
        }
        None
    })
    .flatten()
}

pub fn load(name: &str) -> Option<Tz> {
    if !valid_name(name) {
        return None;
    }
    read(&format!("{ZONEINFO}/{name}")).and_then(|d| Tz::parse(&d))
}

pub fn for_env(spec: &str) -> Tz {
    let found = match bramble_tz::classify(spec) {
        Source::Rule(tz) => Some(tz),
        Source::Name(n) => load(n),
        Source::Path(LOCALTIME) => Some(current()),
        Source::Path(p) => p.strip_prefix(ZONEINFO).and_then(|r| r.strip_prefix('/')).and_then(load),
    };
    found.unwrap_or_else(Tz::utc)
}

pub fn names() -> Vec<String> {
    let mut list: Vec<String> = read(&format!("{ZONEINFO}/zone.tab")).map(|d| bramble_tz::tab::zones(core::str::from_utf8(&d).unwrap_or("")).map(|e| e.id.to_string()).collect()).unwrap_or_default();
    list.push(String::from(UTC));
    list.sort();
    list.dedup();
    list
}

pub fn env_value() -> String {
    let (name, footer) = with(|z| (z.name.clone(), z.tz.footer().to_string()));
    let path = format!("{ZONEINFO}/{name}");
    let visible = vfs::with(|v| v.resolve(vfs::ROOT, &path).is_ok()).unwrap_or(false);
    if visible || name == UTC {
        name
    } else if footer.is_empty() {
        String::from("UTC0")
    } else {
        footer
    }
}

fn link(name: &str) {
    let target = format!("{ZONEINFO}/{name}");
    ramfs::with(|fs| {
        let Ok(etc) = fs.resolve(ramfs::ROOT, "/etc") else { return };
        if let Ok(old) = fs.lookup(etc, "localtime") {
            let _ = fs.remove(old, false);
        }
        let _ = fs.symlink(etc, "localtime", &target, 0, 0);
    });
}

fn apply(name: &str, tz: Tz) {
    *ZONE.lock() = Some(Zone { name: name.to_string(), tz });
    link(name);
    crate::prefs::bump();
}

fn save(name: &str) -> Result<(), String> {
    let text = format!("{name}\n");
    match vfs::with(|v| if v.can_save() { v.save(SAVED, text.as_bytes()).map(|_| true) } else { Ok(false) }) {
        Some(Ok(_)) => Ok(()),
        Some(Err(e)) => Err(e.text().to_string()),
        // Which volume is busy, in this machine's words.
        None => Err(String::from(if cfg!(feature = "wyse") { "the disk is busy" } else { "the card is busy" })),
    }
}

pub fn set(name: &str) -> Result<String, String> {
    let name = name.trim();
    let tz = match load(name) {
        Some(tz) => tz,
        None if name == UTC => Tz::utc(),
        None => return Err(format!("{name} is not a time zone")),
    };
    apply(name, tz);
    let saved = save(name);
    println!("tz: time zone {name}{}", saved.as_ref().err().map_or(String::new(), |e| format!(" (not saved: {e})")));
    Ok(name.to_string())
}

fn legacy() -> Option<String> {
    let data = vfs::with(|v| v.load_saved(SETTINGS, |d| core::str::from_utf8(d).is_ok_and(|t| t.lines().any(|l| l.trim() == "end")))).flatten()?;
    let text = core::str::from_utf8(&data).ok()?;
    let get = |key: &str| text.lines().filter_map(|l| l.split_once('=')).find(|(k, _)| k.trim().eq_ignore_ascii_case(key)).map(|(_, v)| v.trim());
    match get("time zone")? {
        "fixed" => {
            let minutes: i32 = get("time zone minutes")?.parse().ok()?;
            match minutes {
                0 => Some(String::from(UTC)),
                m if m % 60 == 0 => Some(format!("Etc/GMT{:+}", -m / 60)),
                _ => None,
            }
        }
        zone => Some(zone.to_string()),
    }
}

pub fn init() {
    let saved = vfs::with(|v| v.load_saved(SAVED, |d| d.ends_with(b"\n"))).flatten();
    let saved = saved.and_then(|d| String::from_utf8(d).ok()).map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    let (name, from) = match saved {
        Some(n) => (n, if cfg!(feature = "wyse") { "the disk" } else { "the card" }),
        None => match legacy() {
            Some(n) => (n, "settings.txt"),
            None => (String::from(UTC), "default"),
        },
    };
    let (name, tz) = match load(&name) {
        Some(tz) => (name, tz),
        None => {
            if name != UTC {
                println!("tz: no zone file for {name} in {ZONEINFO}; using UTC");
            }
            (String::from(UTC), load(UTC).unwrap_or_else(Tz::utc))
        }
    };
    let now = crate::clock::now();
    println!("tz: time zone {name} ({}, UTC{}) from {from}", tz.abbr(now as i64), numeric(tz.offset(now as i64)));
    apply(&name, tz);
    if from == "settings.txt"
        && let Err(e) = save(&name)
    {
        println!("tz: could not save the time zone: {e}");
    }
}
