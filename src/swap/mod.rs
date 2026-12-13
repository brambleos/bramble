mod area;

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::fmt::Write as _;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

pub use area::{Kind, MIN_PAGES, PAGE, header};
use area::Area;

use crate::process::{self, Process};
use crate::sync::{Owned, SpinLock};
use crate::{block, heap, println, timer, vfs};

pub const BATCH: usize = 32;
pub const CONF: &str = "swap.conf";
const AREAS: usize = 8;
const SHIFT: u32 = 32;
const LOW_SHIFT: u64 = 7;
const MIN_FLOOR: u64 = 2 << 20;
const MIN_CEILING: u64 = 16 << 20;
const DYING_US: u64 = 3_000_000;
const FUTILE_US: u64 = 50_000;
const MIB: u64 = 1 << 20;
const GIB: u64 = 1 << 30;
const SMALLEST: u64 = 64 << 20;
const YIELD_US: u64 = 10_000_000;

struct Areas {
    list: [Option<Area>; AREAS],
    next: i32,
}

static LIST: SpinLock<Areas> = SpinLock::new(Areas { list: [const { None }; AREAS], next: -1 });
static STAGE: Owned<Vec<u8>> = Owned::new(Vec::new());
static BUSY: AtomicBool = AtomicBool::new(false);
static FUTILE: AtomicU64 = AtomicU64::new(0);
static DYING: SpinLock<Option<(u32, u64)>> = SpinLock::new(None);
static PROTECTED: SpinLock<Vec<u32>> = SpinLock::new(Vec::new());
static WARNED: AtomicBool = AtomicBool::new(false);
static ASKING: AtomicU32 = AtomicU32::new(0);
static IO: AtomicU64 = AtomicU64::new(0);
static GATE: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Setting {
    Auto,
    Off,
    Size(u64),
}

pub struct Shown {
    pub name: String,
    pub partition: bool,
    pub size: u64,
    pub used: u64,
    pub priority: i32,
    pub failed: bool,
}

fn split(slot: u64) -> (usize, u64) {
    ((slot >> SHIFT) as usize, slot & ((1 << SHIFT) - 1))
}

pub fn area_of(slot: u64) -> usize {
    split(slot).0
}

pub fn free_memory() -> u64 {
    let (used, size) = heap::usage();
    size.saturating_sub(used) as u64
}

pub fn marks() -> (u64, u64, u64) {
    let (_, size) = heap::usage();
    let min = (size as u64 >> LOW_SHIFT).clamp(MIN_FLOOR, MIN_CEILING);
    (min, min * 2, min * 4)
}

pub fn roomy() -> bool {
    let (total, free) = totals();
    free * 2 > total
}

pub fn active() -> bool {
    LIST.lock().list.iter().flatten().any(Area::usable)
}

pub fn totals() -> (u64, u64) {
    let l = LIST.lock();
    l.list.iter().flatten().fold((0, 0), |(t, f), a| (t + (a.pages - 1) * PAGE, f + if a.failed { 0 } else { a.free() * PAGE }))
}

pub fn list() -> Vec<Shown> {
    LIST.lock()
        .list
        .iter()
        .flatten()
        .map(|a| Shown { name: a.name.clone(), partition: a.kind == Kind::Partition, size: (a.pages - 1) * PAGE, used: a.used * PAGE, priority: a.priority, failed: a.failed })
        .collect()
}

pub fn process_limit(free: u64) -> u64 {
    match totals() {
        (0, _) => free / 2,
        (_, swap_free) => heap::usage().1 as u64 + swap_free,
    }
}

pub fn holds(id: usize) -> bool {
    LIST.lock().list.iter().flatten().any(|a| a.file == Some(id))
}

pub fn files() -> Vec<usize> {
    LIST.lock().list.iter().flatten().filter_map(|a| a.file).collect()
}

pub fn uses_block(block: u32) -> bool {
    LIST.lock().list.iter().flatten().any(|a| a.dev.info.id == block)
}

pub fn alloc(want: usize, out: &mut Vec<u64>) -> usize {
    let mut l = LIST.lock();
    let mut got = 0;
    while got < want {
        let best = l.list.iter().enumerate().filter_map(|(i, a)| a.as_ref().filter(|a| a.usable()).map(|a| (i, a.priority))).max_by_key(|&(i, p)| (p, usize::MAX - i));
        let Some((i, _)) = best else { break };
        let Some(a) = l.list[i].as_mut() else { break };
        let n = a.take(want - got, (i as u64) << SHIFT, out);
        if n == 0 {
            break;
        }
        got += n;
    }
    got
}

pub fn dup(slot: u64) {
    let (i, p) = split(slot);
    if let Some(Some(a)) = LIST.lock().list.get_mut(i) {
        a.dup(p);
    }
}

pub fn free(slot: u64) {
    crate::task::pagein::forget_swap(slot);
    let (i, p) = split(slot);
    if let Some(Some(a)) = LIST.lock().list.get_mut(i) {
        a.put(p);
    }
}

pub fn span(slot: u64, count: u64) -> Option<(alloc::sync::Arc<block::Handle>, u64, u64, u64)> {
    let (dev, lba, left, spp) = place(slot)?;
    Some((dev, lba, count.min(left).max(1), spp))
}

pub fn count(slot: u64) -> u16 {
    let (i, p) = split(slot);
    LIST.lock().list.get(i).and_then(Option::as_ref).map_or(0, |a| a.count(p))
}

fn place(slot: u64) -> Option<(alloc::sync::Arc<block::Handle>, u64, u64, u64)> {
    let (i, p) = split(slot);
    let l = LIST.lock();
    let a = l.list.get(i)?.as_ref()?;
    let (lba, left) = a.place(p)?;
    Some((a.dev.clone(), lba, left, a.spp()))
}

fn failed(slot: u64, why: block::Error) {
    let (i, _) = split(slot);
    let name = {
        let mut l = LIST.lock();
        let Some(Some(a)) = l.list.get_mut(i) else { return };
        if a.failed {
            return;
        }
        a.failed = true;
        a.name.clone()
    };
    println!("swap: {name}: {}; no more pages go there", why.text());
}

fn page(frame: u64) -> &'static [u8] {
    unsafe { core::slice::from_raw_parts(frame as *const u8, PAGE as usize) }
}

fn page_mut(frame: u64) -> &'static mut [u8] {
    unsafe { core::slice::from_raw_parts_mut(frame as *mut u8, PAGE as usize) }
}

fn timed<T>(f: impl FnOnce() -> T) -> T {
    let began = timer::now();
    let r = f();
    IO.fetch_add(timer::now().saturating_sub(began), Ordering::Relaxed);
    r
}

pub fn io_ticks() -> u64 {
    IO.load(Ordering::Relaxed)
}

pub fn paged(spent: u64) {
    if spent > 0 {
        GATE.fetch_max(timer::now() + spent, Ordering::Relaxed);
    }
}

pub fn gate() -> Option<u64> {
    let (now, at) = (timer::now(), GATE.load(Ordering::Relaxed));
    // The Wyse stack has no HID front yet (input reads the Pi USB pipes),
    // so there is no "user active" signal: treated as idle, the safe
    // direction for the swap yield.
    // Stage 2: must read the x86 input (USB keyboard over xHCI PCI) once the
    // HID front is wired, or idle-time swap will fight live typing.
    #[cfg(feature = "wyse")]
    let used = false;
    #[cfg(not(feature = "wyse"))]
    let used = crate::input::last_activity().is_some_and(|t| now.saturating_sub(t) < timer::us_to_ticks(YIELD_US));
    (now < at && used).then_some(at)
}

pub fn write(slots: &[u64], frames: &[u64]) -> bool {
    timed(|| write_runs(slots, frames))
}

fn write_runs(slots: &[u64], frames: &[u64]) -> bool {
    let mut stage = STAGE.take();
    let mut i = 0;
    while i < slots.len() {
        let Some((dev, lba, left, spp)) = place(slots[i]) else { return false };
        let mut n = 1;
        while i + n < slots.len() && (n as u64) < left && slots[i + n] == slots[i] + n as u64 {
            n += 1;
        }
        let r = match stage.as_mut().filter(|s| n > 1 && s.len() >= n * PAGE as usize) {
            Some(buf) => {
                for k in 0..n {
                    buf[k * PAGE as usize..(k + 1) * PAGE as usize].copy_from_slice(page(frames[i + k]));
                }
                dev.write(lba, &buf[..n * PAGE as usize])
            }
            None => (0..n).try_for_each(|k| dev.write(lba + k as u64 * spp, page(frames[i + k]))),
        };
        if let Err(e) = r {
            failed(slots[i], e);
            return false;
        }
        i += n;
    }
    true
}

pub fn read(slot: u64, frame: u64) -> bool {
    timed(|| read_one(slot, frame))
}

fn read_one(slot: u64, frame: u64) -> bool {
    let Some((dev, lba, _, _)) = place(slot) else { return false };
    match dev.read(lba, page_mut(frame)) {
        Ok(()) => true,
        Err(e) => {
            failed(slot, e);
            false
        }
    }
}

pub fn read_many(slot: u64, frames: &[u64]) -> usize {
    timed(|| read_run(slot, frames))
}

fn read_run(slot: u64, frames: &[u64]) -> usize {
    let Some((dev, lba, left, _)) = place(slot) else { return 0 };
    let mut stage = STAGE.take();
    let Some(buf) = stage.as_mut().filter(|s| frames.len() > 1 && left > 1 && s.len() >= 2 * PAGE as usize) else {
        return read_one(slot, frames[0]) as usize;
    };
    let n = frames.len().min(left as usize).min(buf.len() / PAGE as usize);
    match dev.read(lba, &mut buf[..n * PAGE as usize]) {
        Ok(()) => {
            for (k, &f) in frames[..n].iter().enumerate() {
                page_mut(f).copy_from_slice(&buf[k * PAGE as usize..(k + 1) * PAGE as usize]);
            }
            n
        }
        Err(e) => {
            failed(slot, e);
            0
        }
    }
}

pub fn wake() {
    BUSY.store(true, Ordering::Relaxed);
}

pub fn busy() -> bool {
    BUSY.load(Ordering::Relaxed)
}

pub fn futile() -> bool {
    timer::now() < FUTILE.load(Ordering::Relaxed)
}

pub fn found_nothing() {
    FUTILE.store(timer::deadline_us(FUTILE_US), Ordering::Relaxed);
}

fn changed() {
    FUTILE.store(0, Ordering::Relaxed);
}

pub fn poll() {
    let (_, low, high) = marks();
    let free = free_memory();
    let busy = BUSY.load(Ordering::Relaxed);
    if free >= if busy { high } else { low } || futile() {
        BUSY.store(false, Ordering::Relaxed);
        return;
    }
    if gate().is_some() {
        BUSY.store(true, Ordering::Relaxed);
        return;
    }
    let io = io_ticks();
    let done = crate::task::reclaim(BATCH);
    paged(io_ticks() - io);
    if done == (0, false) {
        found_nothing();
        BUSY.store(false, Ordering::Relaxed);
    } else {
        BUSY.store(true, Ordering::Relaxed);
    }
}

pub fn on(mut area: Area, priority: Option<i32>) -> Result<u64, String> {
    if let Some(mut s) = STAGE.take()
        && s.is_empty()
        && s.try_reserve_exact(BATCH * PAGE as usize).is_ok()
    {
        s.resize(BATCH * PAGE as usize, 0);
    }
    let mut l = LIST.lock();
    if l.list.iter().flatten().any(|a| a.name == area.name || (a.dev.info.id == area.dev.info.id && a.first_lba() == area.first_lba())) {
        return Err(String::from("it is already in use"));
    }
    let Some(i) = l.list.iter().position(Option::is_none) else { return Err(format!("at most {AREAS} swap areas can be on")) };
    area.priority = match priority {
        Some(p) => p,
        None => {
            let p = l.next;
            l.next -= 1;
            p
        }
    };
    let pages = area.pages;
    l.list[i] = Some(area);
    drop(l);
    changed();
    Ok(pages)
}

pub fn open_file(name: String, dev: block::Handle, extents: &[(u64, u64)], file: Option<usize>, system: bool) -> Result<Area, String> {
    let mut a = Area::new(name, Kind::File, dev, extents).map_err(String::from)?;
    a.file = file;
    a.system = system;
    Ok(a)
}

pub fn open_partition(name: String, dev: block::Handle, start: u64, blocks: u64) -> Result<Area, String> {
    Area::new(name, Kind::Partition, dev, &[(start, blocks)]).map_err(String::from)
}

pub fn off(name: &str) -> Result<(), String> {
    let (i, need) = {
        let l = LIST.lock();
        let i = l.list.iter().position(|a| a.as_ref().is_some_and(|a| a.name == name)).ok_or_else(|| String::from("it is not a swap area that is on"))?;
        let a = l.list[i].as_ref().ok_or_else(|| String::from("it is not on"))?;
        (i, a.used * PAGE)
    };
    let (_, _, high) = marks();
    let others: u64 = LIST.lock().list.iter().enumerate().filter(|(k, _)| *k != i).filter_map(|(_, a)| a.as_ref()).filter(|a| a.usable()).map(|a| a.free() * PAGE).sum();
    let room = free_memory().saturating_sub(high) + others;
    if need > room {
        return Err(format!("there is no room to bring {} MiB back into memory ({} MiB free)", need.div_ceil(MIB), room / MIB));
    }
    set_draining(i, true);
    let r = crate::task::swap_off(i);
    let left = LIST.lock().list[i].as_ref().map_or(0, |a| a.used);
    if let Err(why) = r {
        set_draining(i, false);
        return Err(String::from(why));
    }
    if left != 0 {
        set_draining(i, false);
        return Err(format!("{left} pages are still in use"));
    }
    LIST.lock().list[i] = None;
    changed();
    Ok(())
}

fn set_draining(i: usize, on: bool) {
    if let Some(Some(a)) = LIST.lock().list.get_mut(i) {
        a.draining = on;
    }
}

pub fn proc_swaps() -> String {
    let mut s = String::from("Filename\t\t\t\tType\t\tSize\t\tUsed\t\tPriority\n");
    for a in list() {
        let name: String = a.name.chars().map(|c| if c == ' ' { '_' } else { c }).collect();
        let kind = if a.partition { "partition" } else { "file" };
        let _ = writeln!(s, "{name:<40}{kind}\t\t{}\t\t{}\t\t{}", a.size / 1024, a.used / 1024, a.priority);
    }
    s
}

pub fn parse_size(text: &str) -> Option<u64> {
    let t = text.trim();
    let (num, mult) = match t.char_indices().last()? {
        (i, 'k' | 'K') => (&t[..i], 1 << 10),
        (i, 'm' | 'M') => (&t[..i], MIB),
        (i, 'g' | 'G') => (&t[..i], GIB),
        _ => (t, 1),
    };
    num.parse::<u64>().ok()?.checked_mul(mult)
}

pub fn parse_setting(text: &str) -> Option<Setting> {
    match text.trim() {
        "auto" => Some(Setting::Auto),
        "off" => Some(Setting::Off),
        t => parse_size(t).filter(|&b| b >= SMALLEST).map(|b| Setting::Size(b & !(MIB - 1))),
    }
}

pub fn setting_text(s: Setting) -> String {
    match s {
        Setting::Auto => String::from("auto"),
        Setting::Off => String::from("off"),
        Setting::Size(b) => format!("{}M", b / MIB),
    }
}

pub fn default_setting() -> Setting {
    if cfg!(feature = "qemu") { Setting::Off } else { Setting::Auto }
}

pub fn setting() -> Setting {
    vfs::with(|v| v.load_saved(CONF, |d| core::str::from_utf8(d).ok().and_then(parse_setting).is_some()))
        .flatten()
        .and_then(|d| core::str::from_utf8(&d).ok().and_then(parse_setting))
        .unwrap_or_else(default_setting)
}

pub fn auto_size(ram: u64) -> u64 {
    match ram {
        r if r <= 2 * GIB => GIB,
        r if r <= 4 * GIB => GIB / 2,
        _ => GIB / 4,
    }
}

pub fn boot() {
    if LIST.lock().list.iter().flatten().any(|a| a.system) {
        return;
    }
    let (want, exact) = match setting() {
        Setting::Off => return,
        Setting::Auto => (auto_size(process::machine().1), false),
        Setting::Size(b) => (b, true),
    };
    for fresh in [false, true] {
        let made = vfs::with(|v| v.system_swap(want, exact, fresh, SMALLEST));
        let (dev, ext, name) = match made {
            Some(Ok(found)) => found,
            Some(Err(e)) => {
                println!("swap: no swap file on the card ({})", e.text());
                return;
            }
            None => return,
        };
        match open_file(name.clone(), dev, &ext, None, true).and_then(|a| on(a, None)) {
            Ok(pages) => {
                println!("swap: {name} on, {}", vfs::human((pages - 1) * PAGE));
                return;
            }
            Err(why) if !fresh => println!("swap: {name}: {why}; making it again"),
            Err(why) => println!("swap: {name}: {why}"),
        }
    }
}

pub fn asking(pid: u32) {
    ASKING.store(pid, Ordering::Relaxed);
}

pub fn protect(pid: u32) {
    let mut p = PROTECTED.lock();
    if p.len() >= 64 {
        p.remove(0);
    }
    p.push(pid);
}

fn system(p: &Process, all: &[Process], protected: &[u32]) -> bool {
    let launchd = |pid: u32| all.iter().any(|q| q.pid == pid && q.name == "launchd");
    matches!(p.kind, process::Kind::Kernel | process::Kind::Shell) || p.zombie || p.name == "launchd" || protected.contains(&p.pid) || (p.uid == 0 && launchd(p.ppid))
}

fn measure(all: &[Process], own: u64) {
    let (used, size) = heap::usage();
    let (largest, pages, kept, frames) = heap::holes();
    let (min, low, high) = marks();
    let (swap, swap_free) = totals();
    let mut s = format!(
        "swap: at the kill: {} KiB free of a {} MiB heap, {} MiB of RAM outside it (marks {}/{}/{} KiB), {} pages placeable, largest hole {} KiB, {} KiB on size lists, {} on the frame list; swap {} of {} MiB used, {} KiB swap-cached; page cache {} KiB; {}; the faulting program {} MiB;",
        (size - used) >> 10,
        size >> 20,
        process::machine().1.saturating_sub(size as u64) >> 20,
        min >> 10,
        low >> 10,
        high >> 10,
        pages,
        largest >> 10,
        kept >> 10,
        frames,
        (swap - swap_free) >> 20,
        swap >> 20,
        crate::task::swap_cached() >> 10,
        crate::task::cache_bytes() >> 10,
        if futile() { "reclaim futile" } else { "reclaim not futile" },
        own >> 20
    );
    let mut big: Vec<&Process> = all.iter().collect();
    big.sort_unstable_by_key(|p| core::cmp::Reverse(p.mem));
    for p in big.iter().take(8) {
        let _ = write!(s, " {} {} {} MiB,", p.pid, p.name, p.mem >> 20);
    }
    let sum: u64 = all.iter().map(|p| p.mem).sum();
    let _ = write!(s, " all processes {} MiB", sum >> 20);
    println!("{s}");
}

pub fn oom(own: u64, exe: &str) -> bool {
    let now = timer::now();
    let pending = *DYING.lock();
    if let Some((pid, until)) = pending {
        if now < until && process::exists(pid) {
            return true;
        }
        *DYING.lock() = None;
    }
    let protected = PROTECTED.lock().clone();
    let all = process::list();
    measure(&all, own);
    let victim = all.iter().filter(|p| !system(p, &all, &protected) && p.mem > own).max_by_key(|p| p.mem);
    if let Some(v) = victim {
        println!("swap: out of memory: killed {} ({}), {} MiB", v.pid, v.name, v.mem.div_ceil(MIB));
        if v.kind == process::Kind::Window {
            crate::shell::procfs::signal("oom", 0, v.pid as i64, 9);
        } else {
            process::post(v.pid, 9, 0, 0);
        }
        *DYING.lock() = Some((v.pid, timer::deadline_us(DYING_US)));
        return true;
    }
    let name = exe.rsplit('/').next().unwrap_or(exe);
    let name = name.strip_suffix(".app").filter(|n| !n.is_empty()).unwrap_or(name);
    let asking = ASKING.load(Ordering::Relaxed);
    match all.iter().find(|p| p.pid == asking && p.name == name) {
        Some(p) => println!("swap: out of memory: killed {} ({name}), {} MiB", p.pid, own.div_ceil(MIB)),
        None => println!("swap: out of memory: killed {name}, {} MiB", own.div_ceil(MIB)),
    }
    if totals().0 == 0 && !WARNED.swap(true, Ordering::Relaxed) {
        println!("swap: no swap is on; turn it on with swapctl default auto");
    }
    false
}
