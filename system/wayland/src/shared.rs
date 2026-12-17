use bramble_gui::sys::{syscall, syscall6};

use crate::draw::Rect;

const WIN_SURFACE: u64 = 1047;
const WIN_SWAP: u64 = 1048;
#[cfg(target_arch = "aarch64")]
const SYS_MUNMAP: u64 = 215;
#[cfg(target_arch = "x86_64")]
const SYS_MUNMAP: u64 = 11;
const PAGE: usize = 4096;
const BUFFERS: usize = 2;

pub struct Shared {
    base: *mut u32,
    w: i32,
    h: i32,
    bytes: usize,
    back: usize,
    stale: [Rect; BUFFERS],
}

impl Shared {
    pub fn open(win: u32, w: i32, h: i32) -> Option<Shared> {
        let at = syscall6(WIN_SURFACE, win as u64, w as u64, h as u64, w as u64, 0, 0);
        if at <= 0 {
            return None;
        }
        let bytes = (w as usize * h as usize * 4).next_multiple_of(PAGE);
        let full = Rect::new(0, 0, w, h);
        Some(Shared { base: at as *mut u32, w, h, bytes, back: 0, stale: [full; BUFFERS] })
    }

    pub fn fits(&self, w: i32, h: i32) -> bool {
        (self.w, self.h) == (w, h)
    }

    pub fn swap(&mut self, win: u32, px: &[u32], stride: i32, (w, h): (i32, i32), damage: Rect) -> bool {
        let sw = self.w;
        self.render(win, (w, h), damage, |buffer, r| {
            for y in r.y..r.y + r.h {
                let from = (y * stride + r.x) as usize;
                let to = (y * sw + r.x) as usize;
                buffer[to..to + r.w as usize].copy_from_slice(&px[from..from + r.w as usize]);
            }
        })
    }

    pub fn render(&mut self, win: u32, (w, h): (i32, i32), damage: Rect, draw: impl FnOnce(&mut [u32], Rect)) -> bool {
        let r = self.stale[self.back].union(&damage).intersect(&Rect::new(0, 0, w.min(self.w), h.min(self.h)));
        let buffer = unsafe { std::slice::from_raw_parts_mut(self.base.byte_add(self.back * self.bytes), (self.w * self.h) as usize) };
        draw(buffer, r);
        for (i, s) in self.stale.iter_mut().enumerate() {
            *s = if i == self.back { Rect::default() } else { s.union(&damage) };
        }
        let rect = [damage.x as u32, damage.y as u32, damage.w as u32, damage.h as u32];
        let next = syscall6(WIN_SWAP, win as u64, self.back as u64, w as u64, h as u64, rect.as_ptr() as u64, 0);
        if next < 0 {
            return false;
        }
        self.back = next as usize % BUFFERS;
        true
    }
}

impl Drop for Shared {
    fn drop(&mut self) {
        syscall(SYS_MUNMAP, self.base as u64, (self.bytes * BUFFERS) as u64, 0, 0);
    }
}
