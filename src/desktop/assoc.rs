use alloc::string::String;
use alloc::vec::Vec;

use super::launchpad;
use super::prefs;
use crate::{app, vfs};

const PEEK: usize = 4096;

#[derive(Clone, PartialEq, Debug)]
pub struct AppEntry {
    pub title: String,
    pub path: String,
    pub window: bool,
    pub opens: Vec<String>,
    pub single: bool,
}

pub fn ext(path: &str) -> String {
    let name = path.rsplit('/').next().unwrap_or(path);
    match name.rsplit_once('.') {
        Some((stem, e)) if !stem.is_empty() && !e.is_empty() && e.len() <= 10 => e.to_ascii_lowercase(),
        _ => String::new(),
    }
}

fn head(path: &str) -> Option<Vec<u8>> {
    let mut buf = alloc::vec![0u8; PEEK];
    let n = vfs::with(|fs| {
        let id = fs.resolve(vfs::ROOT, path).ok()?;
        fs.read_at(id, 0, &mut buf).ok()
    })??;
    buf.truncate(n);
    Some(buf)
}

pub fn apps(home: Option<&str>) -> Vec<AppEntry> {
    launchpad::installed(home)
        .into_iter()
        .map(|(title, path, window)| {
            let h = head(&path).unwrap_or_default();
            let opens = app::manifest_value(&h, "opens").map(|v| v.split(',').map(|e| String::from(e.trim())).filter(|e| !e.is_empty()).collect()).unwrap_or_default();
            let single = app::manifest_value(&h, "instances").is_some_and(|v| v == "one");
            AppEntry { title, path, window, opens, single }
        })
        .collect()
}

pub fn handlers<'a>(all: &'a [AppEntry], e: &str) -> Vec<&'a AppEntry> {
    if e.is_empty() {
        return Vec::new();
    }
    all.iter().filter(|a| a.window && a.opens.iter().any(|o| o == e)).collect()
}

pub fn chosen(e: &str) -> Option<String> {
    prefs::get().open_with.iter().find(|(x, _)| x == e).map(|(_, a)| a.clone())
}

pub fn default_for<'a>(all: &'a [AppEntry], e: &str) -> Option<&'a AppEntry> {
    if let Some(path) = chosen(e)
        && let Some(a) = all.iter().find(|a| a.path == path && a.window)
    {
        return Some(a);
    }
    handlers(all, e).into_iter().next()
}

pub fn remember(e: &str, app_path: &str) {
    if e.is_empty() {
        return;
    }
    prefs::update(|p| {
        p.open_with.retain(|(x, _)| x != e);
        p.open_with.push((String::from(e), String::from(app_path)));
    });
}
