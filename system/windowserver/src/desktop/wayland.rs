use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use std::io::Write;
use std::os::unix::fs::MetadataExt;

use super::Desktop;
use crate::accounts::Account;
use crate::timer;

pub const PATH: &str = "/System/Library/CoreServices/wayland.app";
const QUICK_US: u64 = 30_000_000;
const QUICK_MAX: u32 = 3;
const RUN: &str = "/run/user";
const PREFS_DIR: [&str; 2] = ["Library", "Library/Preferences"];
const PREFS: &str = "Library/Preferences/Wayland.conf";
const LOW: &str = "wayland-low";
const SEEN: &str = "wayland-seen";
const SYNC_US: u64 = 2_000_000;
const MOST: u64 = 64 << 10;

pub type Stamp = Option<(i64, i64, u64)>;

fn stamp(p: &str) -> Stamp {
    let m = std::fs::symlink_metadata(p).ok()?;
    Some((m.mtime(), m.mtime_nsec(), m.len()))
}

fn owned(p: &str, uid: u32, dir: bool) -> bool {
    std::fs::symlink_metadata(p).is_ok_and(|m| m.uid() == uid && if dir { m.is_dir() } else { m.is_file() && m.len() <= MOST })
}

fn read_owned(p: &str, uid: u32) -> String {
    if owned(p, uid, false) { std::fs::read_to_string(p).unwrap_or_default() } else { String::new() }
}

fn plain(id: &str) -> bool {
    !id.is_empty() && id.len() <= 200 && !id.chars().any(char::is_control)
}

fn replace(path: &str, text: &str, user: Account) -> std::io::Result<()> {
    let tmp = format!("{path}.new");
    let _ = std::fs::remove_file(&tmp);
    let mut f = std::fs::OpenOptions::new().write(true).create_new(true).open(&tmp)?;
    f.write_all(text.as_bytes())?;
    drop(f);
    let _ = std::os::unix::fs::lchown(&tmp, Some(user.uid), Some(user.gid));
    std::fs::rename(&tmp, path)
}

fn prefs_dir(home: &str, user: Account) -> bool {
    owned(home, user.uid, true)
        && PREFS_DIR.iter().all(|d| {
            let p = format!("{home}/{d}");
            if std::fs::symlink_metadata(&p).is_err() && std::fs::create_dir(&p).is_ok() {
                let _ = std::os::unix::fs::lchown(&p, Some(user.uid), Some(user.gid));
            }
            owned(&p, user.uid, true)
        })
}

impl Desktop {
    pub(super) fn start_wayland(&mut self, user: Account) {
        let installed = std::fs::metadata(PATH).is_ok();
        if installed && !self.procs.iter().any(|p| p.path == PATH && p.exited.is_none()) {
            self.wayland_at = timer::now();
            self.launch(PATH, &[], user);
            self.wayland_files = [None; 3];
            self.wayland_sync = 0;
            self.wayland_lists(timer::now());
        }
    }

    pub(super) fn wayland_lists(&mut self, now: u64) {
        if now < self.wayland_sync || self.kiosk.is_some() {
            return;
        }
        self.wayland_sync = now + timer::us_to_ticks(SYNC_US);
        let Some(user) = self.user else { return };
        let run = format!("{RUN}/{}", user.uid);
        if !owned(&run, user.uid, true) {
            return;
        }
        let home = user.home.trim_end_matches('/');
        let (prefs, seen, low) = (format!("{home}/{PREFS}"), format!("{run}/{SEEN}"), format!("{run}/{LOW}"));
        let key = [stamp(&prefs), stamp(&seen), stamp(&low)];
        if key == self.wayland_files {
            return;
        }
        let mut text = read_owned(&prefs, user.uid);
        let mut new: Vec<&str> = Vec::new();
        let ran = read_owned(&seen, user.uid);
        for id in ran.lines().filter(|id| plain(id)) {
            if !new.contains(&id) && !text.lines().any(|l| l.strip_prefix("seen=") == Some(id)) {
                new.push(id);
            }
        }
        if !new.is_empty() && prefs_dir(home, user) && (stamp(&prefs).is_none() || owned(&prefs, user.uid, false)) {
            if !text.is_empty() && !text.ends_with('\n') {
                text.push('\n');
            }
            for id in new {
                text.push_str(&format!("seen={id}\n"));
            }
            if replace(&prefs, &text, user).is_err() {
                return;
            }
        }
        let list: String = text.lines().filter_map(|l| l.strip_prefix("low=")).filter(|id| plain(id)).map(|id| format!("{id}\n")).collect();
        if read_owned(&low, user.uid) != list || stamp(&low).is_none() {
            let _ = replace(&low, &list, user);
        }
        self.wayland_files = [stamp(&prefs), stamp(&seen), stamp(&low)];
    }

    pub(super) fn wayland_ended(&mut self, path: &str, status: i32) {
        if path != PATH || self.kiosk.is_some() {
            return;
        }
        let Some(user) = self.user else { return };
        let ran = timer::ticks_to_us(timer::now().saturating_sub(self.wayland_at));
        self.wayland_quick = if ran < QUICK_US { self.wayland_quick + 1 } else { 1 };
        if self.wayland_quick > QUICK_MAX {
            crate::println!("desktop: the Wayland bridge ended with status {status}, {} times in a row within 30 s of starting; it is not started again until the next login", self.wayland_quick);
            return;
        }
        crate::println!("desktop: the Wayland bridge ended with status {status}; starting it again");
        self.start_wayland(user);
    }
}
