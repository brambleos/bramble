use alloc::vec::Vec;

use bramble_draw::metrics::M;

pub const PATH: &str = "/System/Library/CoreServices/windowserver.app";
pub const ENTRY: usize = 32;
pub const OPAQUE: u32 = 1;
pub const FRESH: u32 = 2;
pub const FADE: u32 = 4;
pub const FADE_LEVEL: u32 = 0xFF00;
pub const SIDE_MAX: u32 = 8192;
pub const REACH: i32 = 16384;
pub const FAIL_DELAY_US: u64 = 2_000_000;
pub const LOCKOUT_US: u64 = 30_000_000;
pub const LOCKOUT_AFTER: u32 = 5;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Buffer {
    pub id: u32,
    pub base: usize,
    pub w: u32,
    pub h: u32,
    pub stride: usize,
    pub stamp: u64,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Entry {
    pub buffer: u32,
    pub flags: u32,
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    pub sx: u32,
    pub sy: u32,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Placed {
    pub buffer: u32,
    pub addr: usize,
    pub len: usize,
    pub stride: usize,
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    pub opaque: bool,
    pub fresh: bool,
    pub alpha: u8,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Refusal {
    NotOwned,
    Outside,
    Empty,
    Flags,
    TooMany,
    Short,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Denied {
    NotServer,
    Busy,
}

impl Entry {
    pub fn parse(b: &[u8]) -> Option<Entry> {
        if b.len() < ENTRY {
            return None;
        }
        let u = |i: usize| u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]);
        Some(Entry { buffer: u(0), flags: u(4), x: u(8) as i32, y: u(12) as i32, w: u(16) as i32, h: u(20) as i32, sx: u(24), sy: u(28) })
    }
}

pub fn buffer(id: u32, base: usize, w: u32, h: u32, stamp: u64) -> Option<Buffer> {
    if w == 0 || h == 0 || w > SIDE_MAX || h > SIDE_MAX {
        return None;
    }
    Some(Buffer { id, base, w, h, stride: w as usize * 4, stamp })
}

impl Buffer {
    pub fn bytes(&self) -> usize {
        self.stride * self.h as usize
    }
}

pub fn place(owned: &[Buffer], e: &Entry) -> Result<Placed, Refusal> {
    let b = owned.iter().find(|b| b.id == e.buffer).ok_or(Refusal::NotOwned)?;
    if e.flags & !(OPAQUE | FRESH | FADE | FADE_LEVEL) != 0 || (e.flags & FADE != 0 && e.flags & OPAQUE == 0) || (e.flags & FADE == 0 && e.flags & FADE_LEVEL != 0) {
        return Err(Refusal::Flags);
    }
    let alpha = if e.flags & FADE != 0 { ((e.flags & FADE_LEVEL) >> 8) as u8 } else { 255 };
    if e.w <= 0 || e.h <= 0 {
        return Err(Refusal::Empty);
    }
    if e.x.unsigned_abs() > REACH as u32 || e.y.unsigned_abs() > REACH as u32 {
        return Err(Refusal::Outside);
    }
    if e.sx as u64 + e.w as u64 > b.w as u64 || e.sy as u64 + e.h as u64 > b.h as u64 {
        return Err(Refusal::Outside);
    }
    let start = e.sy as usize * b.stride + e.sx as usize * 4;
    let len = (e.h as usize - 1) * b.stride + e.w as usize * 4;
    Ok(Placed { buffer: b.id, addr: b.base + start, len, stride: b.stride, x: e.x, y: e.y, w: e.w, h: e.h, opaque: e.flags & OPAQUE != 0, fresh: e.flags & FRESH != 0, alpha })
}

pub fn plan(owned: &[Buffer], raw: &[u8], count: usize, most: usize) -> Result<Vec<Placed>, Refusal> {
    if count > most {
        return Err(Refusal::TooMany);
    }
    if raw.len() < count * ENTRY {
        return Err(Refusal::Short);
    }
    (0..count).map(|i| place(owned, &Entry::parse(&raw[i * ENTRY..]).ok_or(Refusal::Short)?)).collect()
}

pub fn flush_rect(b: &Buffer, screen: (u32, u32), r: (i32, i32, i32, i32)) -> Option<(i32, i32, i32, i32)> {
    let (w, h) = (b.w.min(screen.0) as i32, b.h.min(screen.1) as i32);
    let (x0, y0) = (r.0.max(0), r.1.max(0));
    let x1 = r.0.saturating_add(r.2.max(0)).min(w);
    let y1 = r.1.saturating_add(r.3.max(0)).min(h);
    (x1 > x0 && y1 > y0).then_some((x0, y0, x1 - x0, y1 - y0))
}

pub fn granted(by_system: bool, path: &str, uid: u32) -> bool {
    by_system && uid == 0 && path == PATH
}

pub fn claim(holder: u32, holder_alive: bool, caller: u32, permitted: bool) -> Result<u32, Denied> {
    if !permitted {
        return Err(Denied::NotServer);
    }
    if holder != 0 && holder != caller && holder_alive {
        return Err(Denied::Busy);
    }
    Ok(caller)
}

pub fn allowed(holder: u32, caller: u32, permitted: bool) -> bool {
    permitted && holder != 0 && holder == caller
}

#[derive(Clone, Copy, Default, Debug)]
pub struct Throttle {
    failures: u32,
    until: u64,
}

impl Throttle {
    pub const fn new() -> Self {
        Self { failures: 0, until: 0 }
    }

    pub fn wait(&self, now_us: u64) -> u64 {
        self.until.saturating_sub(now_us)
    }

    pub fn failed(&mut self, now_us: u64) {
        self.failures += 1;
        self.until = now_us + if self.failures >= LOCKOUT_AFTER { LOCKOUT_US } else { FAIL_DELAY_US };
    }

    pub fn passed(&mut self) {
        *self = Self::new();
    }
}

pub fn opened(scale: f32, area: (i32, i32, i32, i32), w: u32, h: u32) -> (i32, i32) {
    let m = M::scaled(scale);
    let (aw, ah) = (area.2, area.3);
    let fw = m.p(w.min(SIDE_MAX) as f32).max(m.p(120.0)).min(aw);
    let fh = (m.p(h.min(SIDE_MAX) as f32) + m.title_h).max(m.title_h + m.p(60.0)).min(ah);
    (fw.min(aw - m.p(20.0)), fh.min(ah - m.p(20.0)))
}

pub fn title_h(scale: f32) -> i32 {
    M::scaled(scale).title_h
}
