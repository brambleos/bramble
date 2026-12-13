use alloc::string::String;
use alloc::vec::Vec;

use alloc::format;

use crate::{app, prefs, vfs};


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
    crate::app::manifest_head(path)
}

pub struct Installed {
    pub title: String,
    pub path: String,
    pub window: bool,
    pub hidden: bool,
}

fn peek(path: &str) -> Option<Installed> {
    let head = app::manifest_head(path)?;
    let perms = app::manifest_value(&head, "permissions").unwrap_or_default();
    Some(Installed {
        title: app::display_name(&head, path),
        path: String::from(path),
        window: perms.split(',').any(|p| p.trim() == "window"),
        hidden: app::manifest_value(&head, "launchpad").is_some_and(|v| v == "no"),
    })
}

pub fn installed_apps(home: Option<&str>) -> Vec<Installed> {
    let mut dirs: Vec<String> = alloc::vec![String::from("/System/Applications"), String::from("/Applications"), String::from(vfs::PACKAGES)];
    if let Some(h) = home {
        dirs.push(format!("{}/Applications", h.trim_end_matches('/')));
    }
    let mut found: Vec<Installed> = Vec::new();
    for dir in dirs {
        let names = vfs::with(|fs| {
            let id = fs.resolve(vfs::ROOT, &dir).ok()?;
            let kids = fs.children(id).ok()?;
            Some(kids.into_iter().filter_map(|k| fs.node(k)).filter(|n| !n.is_dir() && n.name.ends_with(".app")).map(|n| n.name).collect::<Vec<_>>())
        })
        .flatten()
        .unwrap_or_default();
        for name in names {
            let path = format!("{}/{}", dir.trim_end_matches('/'), name);
            let Some(a) = peek(&path) else { continue };
            if found.iter().any(|f| f.title == a.title) {
                continue;
            }
            found.push(a);
        }
    }
    found.sort_by_key(|f| f.title.to_lowercase());
    found
}

pub fn apps(home: Option<&str>) -> Vec<AppEntry> {
    installed_apps(home)
        .into_iter()
        .map(|Installed { title, path, window, .. }| {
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
    handlers(all, e).into_iter().min_by_key(|a| !built_in(&a.path))
}

fn built_in(path: &str) -> bool {
    path.starts_with("/System/Applications/") || path.starts_with("/Applications/")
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
