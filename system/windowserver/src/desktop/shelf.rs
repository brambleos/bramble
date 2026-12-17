use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use std::ffi::CString;
use std::sync::{Condvar, Mutex};

use super::launchpad::{self, Launch, Launchpad};
use super::{Kind, M, art, decoder};
use crate::gfx::Surface;

const SETTLE_MS: u64 = 120;
// The numbers are per architecture, and on x86_64 these two are msync and
// mincore: asked for by these numbers the Desktop set no watch at all, failed
// every add that followed, and stopped watching the app folders.
#[cfg(target_arch = "aarch64")]
const INOTIFY_INIT1: u64 = 26;
#[cfg(target_arch = "x86_64")]
const INOTIFY_INIT1: u64 = 294;
#[cfg(target_arch = "aarch64")]
const INOTIFY_ADD_WATCH: u64 = 27;
#[cfg(target_arch = "x86_64")]
const INOTIFY_ADD_WATCH: u64 = 254;
const IN_CLOEXEC: u64 = 0o2_000_000;
const WATCH_MASK: u64 = 0x2 | 0x4 | 0x8 | 0x40 | 0x80 | 0x100 | 0x200;
const BUILTIN: [(&str, Kind, Option<&str>); 1] = [("Disk Utility", Kind::Disks, Some("Utilities"))];

pub struct Card {
    pub name: String,
    pub launch: Launch,
    pub group: Option<String>,
    pub own: bool,
    pub icon: Arc<Surface>,
    pub mini: Arc<Surface>,
    key: (u64, u64, u64, u64),
}

pub struct Shelf {
    pub cards: Vec<Arc<Card>>,
    pub hidden: usize,
    pub serial: u64,
    pub builtin: usize,
    want: Want,
}

#[derive(Clone, PartialEq)]
struct Want {
    icon: i32,
    mini: i32,
    home: Option<String>,
}

struct State {
    want: Option<Want>,
    dirty: bool,
    shelf: Option<Arc<Shelf>>,
    running: bool,
    watch: i32,
    recipe: Option<(M, Arc<Surface>)>,
    spare: Option<Launchpad>,
    spare_for: u64,
}

static STATE: Mutex<State> = Mutex::new(State { want: None, dirty: false, shelf: None, running: false, watch: -1, recipe: None, spare: None, spare_for: 0 });
static WAKE: Condvar = Condvar::new();

fn state() -> std::sync::MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn prepare(icon: i32, mini: i32, home: Option<&str>) {
    let want = Want { icon, mini, home: home.map(String::from) };
    let mut st = state();
    if st.want.as_ref() != Some(&want) || st.shelf.is_none() {
        st.want = Some(want);
        st.dirty = true;
        WAKE.notify_all();
    }
    if !st.running {
        st.running = std::thread::Builder::new().name("shelf".into()).spawn(stock_loop).is_ok();
        if !st.running {
            crate::println!("launchpad: no thread to prepare the apps in");
        }
    }
}

pub fn recipe(m: M, backdrop: Arc<Surface>) {
    let mut st = state();
    let (icon, size) = (launchpad::sizes(&m).0, (backdrop.w, backdrop.h));
    let same = st.recipe.as_ref().is_some_and(|(o, b)| launchpad::sizes(o).0 == icon && (b.w, b.h) == size);
    st.recipe = Some((m, backdrop));
    if !same {
        st.spare = None;
        st.spare_for = 0;
        st.dirty = true;
        WAKE.notify_all();
    }
}

pub fn take_spare(serial: u64) -> Option<Launchpad> {
    let mut st = state();
    if st.spare.as_ref().is_some_and(|l| l.serial() == serial) { st.spare.take() } else { None }
}

pub fn recheck() {
    let mut st = state();
    st.dirty = true;
    WAKE.notify_all();
}

pub fn watched() -> bool {
    state().watch >= 0
}

pub fn current() -> Option<Arc<Shelf>> {
    state().shelf.clone()
}

pub fn ready(icon: i32, home: Option<&str>) -> Option<Arc<Shelf>> {
    current().filter(|s| s.want.icon == icon && s.want.home.as_deref() == home)
}

pub fn serial() -> u64 {
    state().shelf.as_ref().map_or(0, |s| s.serial)
}

fn stock_loop() {
    decoder::quiet();
    let watch = bramble_gui::sys::syscall(INOTIFY_INIT1, IN_CLOEXEC, 0, 0, 0) as i32;
    if watch >= 0 && std::thread::Builder::new().name("shelf-watch".into()).spawn(move || watch_loop(watch)).is_ok() {
        state().watch = watch;
    } else {
        crate::println!("launchpad: app folders are not watched, so the Launchpad checks them when it opens");
    }
    loop {
        let want = {
            let mut st = state();
            while !st.dirty {
                st = WAKE.wait(st).unwrap_or_else(|e| e.into_inner());
            }
            st.dirty = false;
            st.want.clone()
        };
        let Some(want) = want else { continue };
        let watch = state().watch;
        if watch >= 0 {
            for dir in launchpad::folders(want.home.as_deref()).into_iter().chain(want.home.clone()) {
                if let Ok(c) = CString::new(dir) {
                    bramble_gui::sys::syscall(INOTIFY_ADD_WATCH, watch as u64, c.as_ptr() as u64, WATCH_MASK, 0);
                }
            }
        }
        let old = current().filter(|s| s.want == want);
        let started = crate::timer::now();
        let (shelf, made) = stock(old.as_deref(), &want);
        let unchanged = old.is_some() && made == 0 && old.as_ref().is_some_and(|o| same(o, &shelf));
        let shelf = match (unchanged, old) {
            (true, Some(o)) => o,
            _ => {
                let serial = current().map_or(0, |s| s.serial) + 1;
                Arc::new(Shelf { serial, ..shelf })
            }
        };
        let recipe = {
            let st = state();
            st.recipe.clone().filter(|_| st.spare_for != shelf.serial)
        };
        let spare = recipe.map(|(m, back)| Launchpad::new(&m, back, Some(&shelf)));
        if unchanged && spare.is_none() {
            continue;
        }
        let us = crate::timer::now().saturating_sub(started);
        let (apps, hidden) = (shelf.cards.len() - shelf.builtin, shelf.hidden);
        let mut st = state();
        if st.want.as_ref() != Some(&want) {
            continue;
        }
        if spare.is_some() {
            st.spare = spare;
            st.spare_for = shelf.serial;
        }
        if unchanged {
            continue;
        }
        st.shelf = Some(shelf);
        drop(st);
        crate::sys::ring();
        crate::println!("launchpad: prepared {apps} apps in {}.{} ms ({made} icons made, {hidden} hidden)", us / 1000, us % 1000 / 100);
    }
}

fn watch_loop(fd: i32) {
    let mut buf = alloc::vec![0u8; 4096];
    loop {
        let n = bramble_gui::sys::read(fd, &mut buf);
        if n <= 0 {
            crate::println!("launchpad: stopped watching the app folders ({n})");
            state().watch = -1;
            return;
        }
        let mut at = 0usize;
        let mut wanted = false;
        while at + 16 <= n as usize {
            let len = u32::from_le_bytes([buf[at + 12], buf[at + 13], buf[at + 14], buf[at + 15]]) as usize;
            let name = buf.get(at + 16..at + 16 + len).unwrap_or_default();
            let name = &name[..name.iter().position(|&b| b == 0).unwrap_or(name.len())];
            wanted |= name.ends_with(b".app") || name == b"Applications" || name.is_empty();
            at += 16 + len;
        }
        if wanted {
            std::thread::sleep(std::time::Duration::from_millis(SETTLE_MS));
            recheck();
        }
    }
}

fn same(a: &Shelf, b: &Shelf) -> bool {
    a.hidden == b.hidden && a.cards.len() == b.cards.len() && a.cards.iter().zip(&b.cards).all(|(x, y)| Arc::ptr_eq(x, y))
}

fn today() -> u64 {
    super::prefs::local(crate::clock::now()) / 86_400
}

fn stock(old: Option<&Shelf>, want: &Want) -> (Shelf, usize) {
    let mut made = 0;
    let mut cards: Vec<Arc<Card>> = Vec::new();
    for (i, &(name, k, group)) in BUILTIN.iter().enumerate() {
        if let Some(c) = old.and_then(|o| o.cards.get(i)).filter(|c| c.launch == Launch::Builtin(k)) {
            cards.push(c.clone());
            continue;
        }
        let icon = match k {
            Kind::Disks => art::disks_icon(want.icon),
            _ => art::settings_icon(want.icon),
        };
        let mini = art::scale(&icon, want.mini, want.mini);
        made += 1;
        cards.push(Arc::new(Card { name: String::from(name), launch: Launch::Builtin(k), group: group.map(String::from), own: false, icon: Arc::new(icon), mini: Arc::new(mini), key: (0, 0, 0, 0) }));
    }
    let builtin = cards.len();
    let mut hidden = 0;
    let day = today();
    for a in launchpad::apps(want.home.as_deref()) {
        if a.hidden {
            hidden += 1;
            continue;
        }
        let key = (a.stamp.0, a.stamp.1, a.stamp.2, if a.path == art::CALENDAR_APP { day } else { 0 });
        let launch = Launch::App { path: a.path.clone(), window: a.window };
        if let Some(c) = old.and_then(|o| o.cards[o.builtin..].iter().find(|c| c.launch == launch && c.key == key && c.name == a.title && c.group == a.group)) {
            cards.push(c.clone());
            continue;
        }
        let icon = art::app_icon_for(want.icon, &a.path, &a.title);
        let mini = art::scale(&icon, want.mini, want.mini);
        let own = art::has_app_icon(&a.path);
        made += 1;
        cards.push(Arc::new(Card { name: a.title, launch, group: a.group, own, icon: Arc::new(icon), mini: Arc::new(mini), key }));
    }
    (Shelf { cards, hidden, serial: 0, builtin, want: want.clone() }, made)
}
