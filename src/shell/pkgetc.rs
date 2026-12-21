use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::vfs::{self, Id, Vfs};

const VENDOR: &str = "/usr/etc";
const KEPT: &str = "/private/etc";
const ETC: &str = "/etc";
const TMPFILES: &str = "/usr/lib/tmpfiles.d";
const DIR_MODE: u16 = 0o755;
const FILE_MODE: u16 = 0o644;

pub fn settle() {
    vfs::with(|fs| {
        let tops = vendor_tops(fs);
        for top in &tops {
            keep(fs, &format!("{VENDOR}/{top}"), &format!("{KEPT}/{top}"));
            link(fs, top);
        }
        unlink_gone(fs, &tops);
        tmpfiles(fs);
        crate::compat::settle(fs);
        fs.sync_all();
    });
}

fn names(fs: &Vfs, dir: Id) -> Vec<(String, Id)> {
    fs.children(dir).unwrap_or_default().into_iter().filter_map(|id| fs.node(id).map(|n| (n.name, id))).collect()
}

fn vendor_tops(fs: &Vfs) -> Vec<String> {
    match fs.resolve(vfs::ROOT, VENDOR) {
        Ok(dir) => names(fs, dir).into_iter().map(|(n, _)| n).collect(),
        Err(_) => Vec::new(),
    }
}

fn keep(fs: &Vfs, from: &str, to: &str) {
    let Ok(src) = fs.resolve_link(vfs::ROOT, from) else { return };
    let Some(node) = fs.node(src) else { return };
    if let Ok(dst) = fs.resolve(vfs::ROOT, to) {
        if node.is_dir() && fs.node(dst).is_some_and(|n| n.is_dir()) {
            for (name, _) in names(fs, src) {
                keep(fs, &format!("{from}/{name}"), &format!("{to}/{name}"));
            }
        }
        return;
    }
    if node.is_dir() {
        if let Ok(id) = fs.mkdir_all(to, 0, 0) {
            let _ = fs.set_mode(id, DIR_MODE);
            for (name, _) in names(fs, src) {
                keep(fs, &format!("{from}/{name}"), &format!("{to}/{name}"));
            }
        }
        return;
    }
    if fs.is_link(src) {
        return;
    }
    let Some((dir, name)) = to.rsplit_once('/') else { return };
    let Ok(parent) = fs.mkdir_all(dir, 0, 0) else { return };
    let Ok(data) = fs.read(src) else { return };
    if let Ok(id) = fs.create(parent, name, false, 0, 0) {
        let _ = fs.write(id, &data, false);
        let _ = fs.set_mode(id, FILE_MODE);
    }
}

fn link(fs: &Vfs, top: &str) {
    let Ok(etc) = fs.resolve(vfs::ROOT, ETC) else { return };
    if fs.lookup(etc, top).is_ok() {
        return;
    }
    let _ = fs.symlink(etc, top, &format!("{KEPT}/{top}"), 0, 0);
}

/// A package that is gone takes its name in /etc with it, unless what it pointed to still holds
/// something: the settings someone made there are reached by the same name as before.
fn unlink_gone(fs: &Vfs, tops: &[String]) {
    let Ok(etc) = fs.resolve(vfs::ROOT, ETC) else { return };
    for (name, id) in names(fs, etc) {
        let kept = format!("{KEPT}/{name}");
        let holds = fs.resolve(vfs::ROOT, &kept).ok().and_then(|d| fs.children(d).ok()).is_some_and(|c| !c.is_empty());
        if fs.is_link(id) && !tops.contains(&name) && !holds && fs.readlink(id).is_ok_and(|t| t == kept) {
            let _ = fs.remove(id, false);
        }
    }
}

fn tmpfiles(fs: &Vfs) {
    let Ok(dir) = fs.resolve(vfs::ROOT, TMPFILES) else { return };
    let mut files = names(fs, dir);
    files.sort();
    for (name, id) in files {
        if !name.ends_with(".conf") {
            continue;
        }
        let Ok(data) = fs.read(id) else { continue };
        for line in String::from_utf8_lossy(&data).lines() {
            make_dir(fs, line);
        }
    }
}

fn make_dir(fs: &Vfs, line: &str) {
    let f: Vec<&str> = line.split_whitespace().collect();
    if f.len() < 5 || f[0] != "d" || !allowed(f[1]) {
        return;
    }
    let Ok(mode) = u16::from_str_radix(f[2], 8) else { return };
    let (Some(uid), Some(gid)) = (crate::sysusers::id(f[3]), crate::sysusers::id(f[4])) else { return };
    if fs.resolve(vfs::ROOT, f[1]).is_ok() {
        return;
    }
    if let Ok(id) = fs.mkdir_all(f[1], 0, 0) {
        let _ = fs.set_owner(id, uid, gid);
        let _ = fs.set_mode(id, mode & 0o7777);
    }
}

fn allowed(path: &str) -> bool {
    (path.starts_with("/var/") || path.starts_with("/run/")) && path[1..].split('/').all(|p| !p.is_empty() && p != "." && p != "..")
}
