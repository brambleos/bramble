use alloc::collections::VecDeque;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use crate::accounts::{self, Account};
use crate::gfx::Surface;
use crate::shell::Info;
use crate::shell::proc::{self as procs, DEC_NATURAL, DEC_PICTURE, Decoded, Opened, Proc};
use crate::sync::Owned;
use crate::{println, timer, vfs};

const MAX_FILE: u64 = 48 << 20;

pub const PATH: &str = "/System/Library/CoreServices/decode.app";
const ID: u32 = u32::MAX;
const SLICE_US: u64 = 2_000;
const TICK_US: u64 = 6_000;
const LIMIT_US: u64 = 8_000_000;
const QUEUE_MAX: usize = 64;
const DONE_MAX: usize = 32;
const DONE_BYTES: usize = 48 << 20;
/// Crash backoff: 3 crashes of decoders that lived under 30 s stop respawns
/// until the desktop is presented again or a fresh request comes much later.
const QUICK_MAX: u32 = 3;
const QUICK_US: u64 = 30_000_000;
const DORMANT_US: u64 = 60_000_000;
const USER: Account = Account { name: "nobody", uid: accounts::NOBODY_UID, gid: accounts::NOBODY_UID, home: "/" };

pub struct Picture {
    pub surface: Surface,
    #[allow(dead_code)]
    pub source: Option<(u32, u32)>,
}

pub enum Ask {
    Ready(Result<Picture, String>),
    Waiting,
}

#[derive(Clone, PartialEq, Eq)]
struct Key {
    path: String,
    w: i32,
    h: i32,
    fill: bool,
    icon: bool,
}

struct Busy {
    key: Key,
    deadline: u64,
    started: u64,
}

struct Helper {
    proc: Option<Proc>,
    info: Option<Info>,
    started: u32,
    queue: VecDeque<Key>,
    busy: Option<Busy>,
    done: VecDeque<(Key, Result<Picture, String>)>,
    /// Crash backoff: consecutive crashes of short-lived decoders.
    quick: u32,
    spawn_at: u64,
    last_end: u64,
    dormant: bool,
}

unsafe impl Send for Helper {}

static HELPER: Owned<Helper> = Owned::new(Helper { proc: None, info: None, started: 0, queue: VecDeque::new(), busy: None, done: VecDeque::new(), quick: 0, spawn_at: 0, last_end: 0, dormant: false });

struct Refuse;

impl procs::Windows for Refuse {
    fn open(&mut self, _: u32, _: &str, _: &str, _: u32, _: u32, _: u32, _: u32) -> Option<Opened> {
        None
    }
    fn present(&mut self, _: u32, _: u32, _: (u32, u32), _: (u32, u32, u32, u32), _: &mut dyn FnMut(u32, u32, &mut [u32]) -> bool) -> bool {
        false
    }
    fn title(&mut self, _: u32, _: u32, _: &str) -> bool {
        false
    }
    fn close(&mut self, _: u32, _: u32) -> bool {
        false
    }
    fn clip_set(&mut self, _: String) {}
    fn clip_get(&mut self) -> String {
        String::new()
    }
}

pub fn start(info: Info) {
    if let Some(mut h) = HELPER.take() {
        h.info = Some(info);
    }
}

pub fn stop() {
    if let Some(mut h) = HELPER.take() {
        h.proc = None;
        h.info = None;
        h.busy = None;
        h.queue.clear();
        h.done.clear();
    }
}

/// A fresh start after the crash backoff: the desktop was presented again.
#[cfg(feature = "wyse")]
pub fn resume() {
    if let Some(mut h) = HELPER.take() {
        h.dormant = false;
        h.quick = 0;
    }
}

fn key(path: &str, w: i32, h: i32, fill: bool, icon: bool) -> Key {
    if icon {
        return Key { path: String::from(path), w: 1, h: 1, fill: false, icon };
    }
    Key { path: String::from(path), w: w.max(1), h: h.max(1), fill, icon }
}

fn queue(g: &mut Helper, key: Key) -> Ask {
    if g.busy.as_ref().is_some_and(|b| b.key == key) || g.queue.contains(&key) {
        return Ask::Waiting;
    }
    if g.info.is_none() {
        return Ask::Ready(Err(String::from("The desktop is not running.")));
    }
    if g.queue.len() >= QUEUE_MAX
        && let Some(old) = g.queue.pop_front()
    {
        crate::netfs::abandon(caller(&old));
    }
    g.queue.push_back(key);
    Ask::Waiting
}

pub enum Peek {
    Waiting,
    Failed(String),
    Ready(u32, u32),
}

pub fn peek(path: &str, w: i32, h: i32, fill: bool, icon: bool) -> Peek {
    let Some(mut g) = HELPER.take() else { return Peek::Waiting };
    let key = key(path, w, h, fill, icon);
    if let Some(i) = g.done.iter().position(|(k, _)| *k == key) {
        let ready = match &g.done[i].1 {
            Ok(p) => Some((p.surface.w as u32, p.surface.h as u32)),
            Err(_) => None,
        };
        return match ready {
            Some((w, h)) => Peek::Ready(w, h),
            None => match g.done.remove(i) {
                Some((_, Err(why))) => Peek::Failed(why),
                _ => Peek::Failed(String::from("The picture couldn't be read.")),
            },
        };
    }
    match queue(&mut g, key) {
        Ask::Ready(Err(why)) => Peek::Failed(why),
        _ => Peek::Waiting,
    }
}

pub fn take(path: &str, w: i32, h: i32, fill: bool, icon: bool) -> Option<Surface> {
    let mut g = HELPER.take()?;
    let key = key(path, w, h, fill, icon);
    let i = g.done.iter().position(|(k, _)| *k == key)?;
    g.done.remove(i).and_then(|(_, r)| r.ok()).map(|p| p.surface)
}

fn icon_data(path: &str) -> Result<Vec<u8>, String> {
    let head = crate::vfs::with(|fs| {
        let id = fs.resolve(crate::vfs::ROOT, path).ok()?;
        let len = fs.node(id).filter(|n| !n.is_dir())?.len;
        let mut head = Vec::new();
        head.try_reserve_exact((96 + crate::app::MANIFEST_MAX).min(len) as usize).ok()?;
        head.resize(head.capacity(), 0);
        let n = fs.read_at(id, 0, &mut head).ok()?;
        head.truncate(n);
        Some(head)
    })
    .flatten()
    .ok_or_else(|| String::from("The app couldn't be read."))?;
    crate::app::icon_png(&head).ok_or_else(|| String::from("The app has no icon."))
}

pub fn busy() -> bool {
    HELPER.take().is_some_and(|g| g.busy.is_some() || !g.queue.is_empty())
}

pub fn working() -> bool {
    HELPER.take().is_none_or(|g| !g.queue.is_empty() || g.busy.is_some() || g.proc.as_ref().is_some_and(|p| p.away()))
}

fn caller(key: &Key) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for b in key.path.bytes().chain(key.w.to_le_bytes()).chain(key.h.to_le_bytes()).chain([key.fill as u8, key.icon as u8]) {
        h = (h ^ b as u64).wrapping_mul(0x100_0000_01b3);
    }
    crate::netfs::kernel_id(h)
}

pub fn tick() -> bool {
    let Some(mut g) = HELPER.take() else { return false };
    let until = timer::deadline_us(TICK_US);
    let mut arrived = false;
    let mut held = Vec::new();
    loop {
        if g.busy.is_none() {
            let Some(key) = g.queue.pop_front() else {
                settle(&mut g);
                break;
            };
            let Some(data) = crate::netfs::attempt(caller(&key), || if key.icon { icon_data(&key.path) } else { read_file(&key.path) }) else {
                held.push(key);
                continue;
            };
            let begun = if key.icon {
                data.and_then(|data| begin(&mut g, DEC_NATURAL, 0, 0, false, &data))
            } else {
                data.and_then(|data| begin(&mut g, DEC_PICTURE, key.w as u32, key.h as u32, key.fill, &data))
            };
            if let Err(why) = begun {
                keep(&mut g, key, Err(why));
                arrived = true;
                continue;
            }
            g.busy = Some(Busy { key, deadline: timer::deadline_us(LIMIT_US), started: timer::now() });
        }
        let deadline = g.busy.as_ref().map_or(0, |b| b.deadline);
        let Some(r) = advance(&mut g, until, deadline) else { break };
        if let Some(b) = g.busy.take() {
            super::stats::picture(b.started, timer::now());
            keep(&mut g, b.key, r.and_then(picture));
            arrived = true;
        }
        if timer::now() >= until {
            break;
        }
    }
    for key in held.into_iter().rev() {
        g.queue.push_front(key);
    }
    arrived
}

fn settle(g: &mut Helper) {
    let Some(p) = g.proc.as_mut() else { return };
    if crate::smp::runners() == 0 || !p.away() {
        return;
    }
    if p.collect(&mut Refuse).is_some() && p.start_slice(SLICE_US) {
        p.post();
    }
}

fn picture(d: Decoded) -> Result<Picture, String> {
    match d {
        Decoded::Pixels(w, h, px, source) => Ok(Picture { surface: Surface { w: w as i32, h: h as i32, px }, source: (source.0 > 0 && source.1 > 0).then_some(source) }),
        Decoded::Failed(why) => Err(why),
        Decoded::Size => Err(String::from("The picture couldn't be read.")),
    }
}

fn bytes(r: &Result<Picture, String>) -> usize {
    r.as_ref().map_or(0, |p| p.surface.px.len() * 4)
}

fn keep(g: &mut Helper, key: Key, r: Result<Picture, String>) {
    let mut total: usize = g.done.iter().map(|(_, r)| bytes(r)).sum::<usize>() + bytes(&r);
    while !g.done.is_empty() && (g.done.len() >= DONE_MAX || total > DONE_BYTES) {
        if let Some((_, old)) = g.done.pop_front() {
            total -= bytes(&old);
        }
    }
    g.done.push_back((key, r));
}

fn begin(g: &mut Helper, kind: u32, w: u32, h: u32, fill: bool, data: &[u8]) -> Result<(), String> {
    let info = g.info.ok_or_else(|| String::from("The desktop is not running."))?;
    if g.proc.is_none() {
        if g.dormant {
            if timer::now().saturating_sub(g.last_end) > crate::timer::us_to_ticks(DORMANT_US) {
                g.dormant = false;
                g.quick = 0;
            } else {
                return Err(String::from("The picture decoder keeps crashing."));
            }
        }
        match Proc::decoder(ID, PATH, USER, info) {
            Ok(p) => {
                g.started += 1;
                g.spawn_at = timer::now();
                if g.started > 1 {
                    println!("desktop: picture decoder restarted as process {}", p.pid);
                }
                g.proc = Some(p);
            }
            Err(e) => {
                println!("desktop: picture decoder not started: {e}");
                return Err(String::from("The picture decoder is missing."));
            }
        }
    }
    let mut job = Vec::new();
    job.try_reserve_exact(16 + data.len()).map_err(|_| String::from("There isn't enough memory to open the picture."))?;
    for v in [kind, w, h, fill as u32] {
        job.extend_from_slice(&v.to_le_bytes());
    }
    job.extend_from_slice(data);
    let p = g.proc.as_mut().ok_or_else(|| String::from("The picture decoder is missing."))?;
    p.job = Some(job);
    p.decoded = None;
    Ok(())
}

fn advance(g: &mut Helper, until: u64, deadline: u64) -> Option<Result<Decoded, String>> {
    loop {
        let Some(p) = g.proc.as_mut() else { return Some(Err(String::from("The picture decoder is missing."))) };
        crate::power::watchdog_pet(crate::WATCHDOG_SECONDS);
        if crate::smp::runners() == 0 {
            p.step(SLICE_US, &mut Refuse);
        } else {
            p.collect(&mut Refuse);
            if p.start_slice(SLICE_US) && !p.post() {
                p.step(SLICE_US, &mut Refuse);
            }
            if p.away() && p.decoded.is_none() && p.exited.is_none() {
                crate::smp::rest(timer::deadline_us(200).min(until).min(deadline));
            }
        }
        if let Some(d) = p.decoded.take() {
            p.job = None;
            return Some(Ok(d));
        }
        if let Some(status) = p.exited {
            println!("desktop: picture decoder stopped with status {status}");
            let ran = timer::now().saturating_sub(g.spawn_at);
            g.quick = if ran < crate::timer::us_to_ticks(QUICK_US) { g.quick + 1 } else { 1 };
            g.last_end = timer::now();
            if g.quick >= QUICK_MAX && !g.dormant {
                g.dormant = true;
                println!("desktop: the picture decoder ended with status {status}, {} times in a row within 30 s of starting; it is not started again until the desktop is presented or 60 s have passed", g.quick);
            }
            g.proc = None;
            return Some(Err(String::from("The picture couldn't be read.")));
        }
        let now = timer::now();
        if now >= deadline {
            println!("desktop: picture decoder took too long; stopping it");
            p.kill(137);
            g.proc = None;
            return Some(Err(String::from("The picture took too long to read.")));
        }
        if now >= until {
            return None;
        }
    }
}

fn read_file(path: &str) -> Result<Vec<u8>, String> {
    vfs::with(|fs| {
        let id = fs.resolve(vfs::ROOT, path).map_err(|e| e.text().to_string())?;
        let n = fs.node(id).ok_or_else(|| "it is gone".to_string())?;
        if n.is_dir() {
            return Err("it is a folder".to_string());
        }
        if n.len > MAX_FILE {
            return Err(alloc::format!("it is larger than {}", vfs::human(MAX_FILE)));
        }
        fs.read(id).map_err(|e| e.text().to_string())
    })
    .unwrap_or_else(|| Err("the disk is busy".to_string()))
}
