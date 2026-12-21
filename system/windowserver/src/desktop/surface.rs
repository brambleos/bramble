use alloc::rc::Rc;
use alloc::vec::Vec;

use crate::gfx::{Rect, Surface};
use crate::sys;

pub struct Mapping {
    pub id: u32,
    at: u64,
    len: u64,
    pub w: u32,
    pub h: u32,
    stride: u32,
    bytes: u32,
    count: u32,
}

impl Mapping {
    pub fn new(window: u32, id: u32, w: u32, h: u32, stride: u32, bytes: u32, count: u32) -> Option<Mapping> {
        let at = sys::call(sys::WS_RELAY, [sys::R_MAP, window as u64, id as u64, 0, 0, 0]);
        if at <= 0 {
            return None;
        }
        let len = (bytes as u64 * count.max(1) as u64).next_multiple_of(4096);
        Some(Mapping { id, at: at as u64, len, w, h, stride, bytes, count })
    }

    fn row(&self, index: u32, x: u32, y: u32, n: usize) -> Option<&[u32]> {
        if index >= self.count.max(1) || y >= self.h || x as usize + n > self.stride as usize {
            return None;
        }
        let off = index as u64 * self.bytes as u64 + (y as u64 * self.stride as u64 + x as u64) * 4;
        if off + n as u64 * 4 > self.len {
            return None;
        }
        Some(unsafe { core::slice::from_raw_parts((self.at + off) as *const u32, n) })
    }
}

impl Drop for Mapping {
    fn drop(&mut self) {
        sys::unmap(self.at, self.len);
    }
}

struct Front {
    map: Rc<Mapping>,
    index: u32,
    w: u32,
    h: u32,
}

#[derive(Default)]
pub struct Surfaces {
    front: Option<Front>,
    known: Vec<Rc<Mapping>>,
    pub on: bool,
}

impl Surfaces {
    pub fn add(&mut self, m: Mapping) {
        self.known.retain(|k| k.id != m.id);
        self.known.push(Rc::new(m));
        if self.known.len() > 3 {
            self.known.remove(0);
        }
    }

    pub fn swap(&mut self, surface: u32, index: u32, (w, h): (u32, u32)) -> Option<bool> {
        let map = self.known.iter().find(|k| k.id == surface)?.clone();
        if w == 0 || h == 0 || w > map.w || h > map.h {
            return None;
        }
        let resized = !self.on || self.front.as_ref().is_none_or(|f| f.map.id != surface || (f.w, f.h) != (w, h));
        self.known.retain(|k| k.id >= surface);
        self.front = Some(Front { map, index, w, h });
        self.on = true;
        Some(resized)
    }

    pub fn size(&self) -> Option<(i32, i32)> {
        self.front.as_ref().filter(|_| self.on).map(|f| (f.w as i32, f.h as i32))
    }

    pub fn copy_to(&self, s: &mut Surface, x: i32, y: i32, clip: Rect, opaque: bool) {
        let Some(f) = self.front.as_ref().filter(|_| self.on) else { return };
        let dst = Rect::new(x, y, f.w as i32, f.h as i32).intersect(&clip).intersect(&s.bounds());
        if dst.is_empty() {
            return;
        }
        let (sx, sy) = ((dst.x - x) as u32, (dst.y - y) as u32);
        for row in 0..dst.h {
            let at = ((dst.y + row) * s.w + dst.x) as usize;
            let line = &mut s.px[at..at + dst.w as usize];
            // One pass over the row: a video goes through here thirty times a second.
            match f.map.row(f.index, sx, sy + row as u32, dst.w as usize) {
                Some(src) if opaque => line.iter_mut().zip(src).for_each(|(p, s)| *p = s | 0xFF00_0000),
                Some(src) => line.copy_from_slice(src),
                None => line.fill(if opaque { 0xFF00_0000 } else { 0 }),
            }
        }
    }

    pub fn first_row(&self, n: usize, opaque: bool) -> Vec<u32> {
        let mut out = alloc::vec![0u32; n];
        if let Some(f) = self.front.as_ref().filter(|_| self.on) {
            let n = n.min(f.w as usize);
            if let Some(src) = f.map.row(f.index, 0, 0, n) {
                out[..n].copy_from_slice(src);
            }
            if opaque {
                out.iter_mut().for_each(|p| *p |= 0xFF00_0000);
            }
        }
        out
    }
}
