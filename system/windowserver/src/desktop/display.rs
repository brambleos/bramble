use alloc::string::String;
use alloc::vec::Vec;
use core::mem::ManuallyDrop;
use core::ops::{Deref, DerefMut};

use crate::gfx::{Rect, Surface};
use crate::sys;

pub const OPAQUE: u32 = 1;
pub const FADE: u32 = 4;

pub fn fade(alpha: u32) -> u32 {
    FADE | (alpha.min(255) << 8)
}

pub struct Buffer {
    pub id: u32,
    at: u64,
    len: u64,
    s: ManuallyDrop<Surface>,
}

impl Buffer {
    pub fn new(w: i32, h: i32) -> Option<Buffer> {
        let (w, h) = (w.max(1), h.max(1));
        let mut id = 0u32;
        let at = sys::call(sys::WS_DISPLAY, [sys::D_BUFFER, w as u64, h as u64, &mut id as *mut u32 as u64, 0, 0]);
        if at <= 0 {
            return None;
        }
        let n = (w * h) as usize;
        let px = unsafe { Vec::from_raw_parts(at as *mut u32, n, n) };
        Some(Buffer { id, at: at as u64, len: (n as u64 * 4).next_multiple_of(4096), s: ManuallyDrop::new(Surface { w, h, px }) })
    }
}

impl Deref for Buffer {
    type Target = Surface;
    fn deref(&self) -> &Surface {
        &self.s
    }
}

impl DerefMut for Buffer {
    fn deref_mut(&mut self) -> &mut Surface {
        &mut self.s
    }
}

impl Drop for Buffer {
    fn drop(&mut self) {
        let s = unsafe { ManuallyDrop::take(&mut self.s) };
        core::mem::forget(s.px);
        sys::call(sys::WS_DISPLAY, [sys::D_FREE, self.id as u64, 0, 0, 0, 0]);
        sys::unmap(self.at, self.len);
    }
}

pub fn flush(b: &Buffer, rects: &[Rect]) {
    for chunk in rects.chunks(256) {
        let raw: Vec<i32> = chunk.iter().flat_map(|r| [r.x, r.y, r.w, r.h]).collect();
        sys::call(sys::WS_DISPLAY, [sys::D_FLUSH, b.id as u64, raw.as_ptr() as u64, chunk.len() as u64, 0, 0]);
    }
}

pub struct Plane {
    pub buffer: u32,
    pub flags: u32,
    pub rect: Rect,
}

pub fn show(planes: &[Plane]) -> Result<u64, String> {
    let raw: Vec<u32> = planes.iter().flat_map(|p| [p.buffer, p.flags, p.rect.x as u32, p.rect.y as u32, p.rect.w as u32, p.rect.h as u32, 0, 0]).collect();
    let r = sys::call(sys::WS_DISPLAY, [sys::D_PLANES, raw.as_ptr() as u64, planes.len() as u64, 0, 0, 0]);
    if r < 0 { Err(reason().unwrap_or_else(|| alloc::format!("the kernel refused the planes ({r})"))) } else { Ok(r as u64) }
}

pub fn live() -> Option<u64> {
    let r = sys::call(sys::WS_DISPLAY, [sys::D_LIVE, 0, 0, 0, 0, 0]);
    (r >= 0).then_some(r as u64)
}

pub fn reason() -> Option<String> {
    sys::text(sys::WS_DISPLAY, sys::D_REASON, [0; 3]).filter(|t| !t.is_empty())
}

pub fn engine_start() -> Result<(), String> {
    match sys::call(sys::WS_DISPLAY, [sys::D_ENGINE, 0, 0, 0, 0, 0]) {
        0 => Ok(()),
        _ => Err(reason().unwrap_or_else(|| String::from("there is no display engine"))),
    }
}

pub fn engine_health() -> Result<(), String> {
    match sys::call(sys::WS_DISPLAY, [sys::D_ENGINE, 1, 0, 0, 0, 0]) {
        0 => Ok(()),
        _ => Err(reason().unwrap_or_else(|| String::from("the display engine stopped"))),
    }
}

pub fn engine_off() {
    sys::call(sys::WS_DISPLAY, [sys::D_ENGINE, 2, 0, 0, 0, 0]);
}

#[cfg(target_arch = "aarch64")]
pub fn clean(s: &Surface, r: Rect) {
    let r = r.intersect(&Rect::new(0, 0, s.w, s.h));
    if r.is_empty() {
        return;
    }
    let ctr: u64;
    unsafe { core::arch::asm!("mrs {}, ctr_el0", out(reg) ctr, options(nomem, nostack, preserves_flags)) };
    let line = 4usize << ((ctr >> 16) & 0xF);
    let base = s.px.as_ptr() as usize;
    for y in r.y..r.bottom() {
        let start = base + (y as usize * s.w as usize + r.x as usize) * 4;
        let end = start + r.w as usize * 4;
        let mut a = start & !(line - 1);
        while a < end {
            unsafe { core::arch::asm!("dc cvac, {}", in(reg) a, options(nostack, preserves_flags)) };
            a += line;
        }
    }
    unsafe { core::arch::asm!("dsb sy", options(nostack, preserves_flags)) };
}

// x86_64 hardware keeps the caches coherent with DMA, so there is no
// line-by-line maintenance to do on Intel; the shared surface is already
// visible to the kernel and the card.
#[cfg(target_arch = "x86_64")]
pub fn clean(_: &Surface, _: Rect) {}

pub fn sim_check(b: &Buffer) {
    sys::call(sys::WS_DISPLAY, [sys::D_SIM_CHECK, b.id as u64, 0, 0, 0, 0]);
}
