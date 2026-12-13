use alloc::vec;
use alloc::vec::Vec;

use crate::framebuffer::Framebuffer;
use crate::gfx::{Rect, blend};
use crate::gpu;
use crate::sync::SpinLock;

pub const SIDE: i32 = 128;
const BUFFERS: usize = 3;

struct State {
    on: bool,
    shown: bool,
    x: f32,
    y: f32,
    fb: Framebuffer,
    scale: f32,
    gain: f32,
    accel: bool,
    key: u64,
    w: i32,
    h: i32,
    hot: (i32, i32),
    buffers: Vec<Vec<u32>>,
    front: usize,
    backing: Option<(usize, usize)>,
    drawn: Option<Rect>,
    frozen: u32,
    stale: bool,
    plane_rect: Option<Rect>,
}

static STATE: SpinLock<State> = SpinLock::new(State {
    on: false,
    shown: false,
    x: 0.0,
    y: 0.0,
    fb: Framebuffer::EMPTY,
    scale: 1.0,
    gain: 1.0,
    accel: false,
    key: u64::MAX,
    w: 0,
    h: 0,
    hot: (0, 0),
    buffers: Vec::new(),
    front: 0,
    backing: None,
    drawn: None,
    frozen: 0,
    stale: false,
    plane_rect: None,
});

impl State {
    fn rect(&self) -> Rect {
        Rect::new(self.x as i32 - self.hot.0, self.y as i32 - self.hot.1, self.w, self.h)
    }

    fn screen(&self) -> Rect {
        Rect::new(0, 0, self.fb.width as i32, self.fb.height as i32)
    }

    fn visible(&self) -> bool {
        self.on && self.shown && self.w > 0 && self.h > 0 && !self.buffers.is_empty()
    }

    fn plane(&self) -> Option<gpu::Plane> {
        if !self.on || self.buffers.is_empty() {
            return None;
        }
        let buf = &self.buffers[self.front];
        let stride = SIDE as usize * 4;
        if !self.visible() {
            let last = buf.as_ptr() as usize + buf.len() * 4 - 4;
            return Some(gpu::Plane { addr: last, stride, x: 0, y: 0, w: 1, h: 1, opaque: false, alpha: 255 });
        }
        let r = self.rect();
        Some(gpu::Plane { addr: buf.as_ptr() as usize, stride, x: r.x, y: r.y, w: r.w, h: r.h, opaque: false, alpha: 255 })
    }

    fn restore(&mut self) {
        let Some(r) = self.drawn.take() else { return };
        let Some((addr, stride)) = self.backing else { return };
        let fb = self.fb;
        for y in r.y..r.bottom() {
            let src = (addr + y as usize * stride + r.x as usize * 4) as *const u32;
            let dst = (fb.base + y as usize * fb.pitch as usize + r.x as usize * 4) as *mut u32;
            for i in 0..r.w as usize {
                let p = unsafe { src.add(i).read() };
                unsafe { dst.add(i).write_volatile(out(fb, p)) };
            }
        }
    }

    fn paint(&mut self) {
        if !self.visible() {
            return;
        }
        let Some((addr, stride)) = self.backing else { return };
        let full = self.rect();
        let r = full.intersect(&self.screen());
        if r.is_empty() {
            return;
        }
        let fb = self.fb;
        let img = &self.buffers[self.front];
        for y in r.y..r.bottom() {
            let src = (addr + y as usize * stride + r.x as usize * 4) as *const u32;
            let dst = (fb.base + y as usize * fb.pitch as usize + r.x as usize * 4) as *mut u32;
            let row = ((y - full.y) * SIDE + (r.x - full.x)) as usize;
            for i in 0..r.w as usize {
                let p = blend(unsafe { src.add(i).read() }, img[row + i]);
                unsafe { dst.add(i).write_volatile(out(fb, p)) };
            }
        }
        self.drawn = Some(r);
    }

    fn refresh(&mut self, old: Option<Rect>) {
        if !self.on {
            return;
        }
        if gpu::active() {
            if self.drawn.is_some() && self.frozen == 0 {
                self.restore();
            }
            let plane = self.plane();
            let from = old.or(self.plane_rect);
            self.plane_rect = plane.map(|p| Rect::new(p.x, p.y, p.w, p.h));
            gpu::move_cursor(plane, from);
            return;
        }
        if self.frozen > 0 {
            self.stale = true;
            return;
        }
        self.restore();
        self.paint();
    }
}

fn out(fb: Framebuffer, p: u32) -> u32 {
    if fb.swap_rb { (p & 0xFF00_FF00) | (p >> 16 & 0xFF) | (p & 0xFF) << 16 } else { p }
}

pub fn start(fb: Framebuffer, scale: f32) {
    let mut s = STATE.lock();
    s.on = true;
    s.shown = true;
    s.fb = fb;
    s.scale = scale;
    s.accel = !cfg!(feature = "qemu");
    s.x = (fb.width / 2) as f32;
    s.y = (fb.height / 2) as f32;
    s.drawn = None;
    s.frozen = 0;
    s.stale = false;
    s.plane_rect = None;
    if s.buffers.is_empty() {
        s.buffers = (0..BUFFERS).map(|_| vec![0u32; (SIDE * SIDE) as usize]).collect();
    }
}

pub fn stop() {
    let mut s = STATE.lock();
    if !gpu::active() {
        s.restore();
    }
    s.on = false;
    s.drawn = None;
    s.backing = None;
    s.plane_rect = None;
}

pub fn active() -> bool {
    STATE.lock().on
}

pub fn set_gain(gain: f32) {
    STATE.lock().gain = gain;
}

pub fn set_scale(scale: f32) {
    STATE.lock().scale = scale;
}

pub fn set_image(key: u64, px: &[u32], w: i32, h: i32, hot: (i32, i32)) -> bool {
    let mut s = STATE.lock();
    if s.key == key && !s.buffers.is_empty() {
        return true;
    }
    if w <= 0 || h <= 0 || w >= SIDE || h >= SIDE || px.len() < (w * h) as usize || s.buffers.is_empty() {
        return false;
    }
    let old = s.on.then(|| s.rect());
    if !gpu::active() && s.frozen == 0 {
        s.restore();
    }
    let len = (SIDE * SIDE * 4) as usize;
    let next = (1..BUFFERS).map(|k| (s.front + k) % BUFFERS).find(|&i| !gpu::showing_cursor(s.buffers[i].as_ptr() as usize, len)).unwrap_or((s.front + 1) % BUFFERS);
    let buf = &mut s.buffers[next];
    buf.fill(0);
    for y in 0..h as usize {
        buf[y * SIDE as usize..y * SIDE as usize + w as usize].copy_from_slice(&px[y * w as usize..(y + 1) * w as usize]);
    }
    crate::cache::clean(buf.as_ptr() as usize, buf.len() * 4);
    s.front = next;
    (s.key, s.w, s.h, s.hot) = (key, w, h, hot);
    s.refresh(old);
    true
}

pub fn show(on: bool) {
    let mut s = STATE.lock();
    if s.shown == on {
        return;
    }
    let old = s.on.then(|| s.rect());
    if !on && !gpu::active() && s.frozen == 0 {
        s.restore();
    }
    s.shown = on;
    s.refresh(old);
}

#[cfg_attr(not(feature = "gpu-sim"), allow(dead_code))]
pub fn shown() -> bool {
    let s = STATE.lock();
    s.on && s.shown
}

pub fn warp(x: i32, y: i32) {
    let mut s = STATE.lock();
    let old = s.rect();
    s.x = x.clamp(0, s.fb.width as i32 - 1) as f32;
    s.y = y.clamp(0, s.fb.height as i32 - 1) as f32;
    s.refresh(Some(old));
}

pub fn moved(dx: i32, dy: i32) -> (i32, i32) {
    let mut s = STATE.lock();
    if dx == 0 && dy == 0 {
        return (s.x as i32, s.y as i32);
    }
    let old = s.rect();
    let (fx, fy) = (dx as f32, dy as f32);
    let gain = if s.accel { (0.8 + crate::gfx::sqrt(fx * fx + fy * fy) * 0.09).min(3.0) * s.scale * s.gain } else { 1.0 };
    s.x = (s.x + fx * gain).clamp(0.0, (s.fb.width as i32 - 1).max(0) as f32);
    s.y = (s.y + fy * gain).clamp(0.0, (s.fb.height as i32 - 1).max(0) as f32);
    s.refresh(Some(old));
    (s.x as i32, s.y as i32)
}

pub fn set_backing(backing: Option<(usize, usize)>) {
    let mut s = STATE.lock();
    if backing.is_none() {
        s.drawn = None;
    }
    s.backing = backing;
}

pub fn begin() {
    STATE.lock().frozen += 1;
}

pub fn end() {
    let mut s = STATE.lock();
    s.frozen = s.frozen.saturating_sub(1);
    if s.frozen > 0 || !s.on || gpu::active() {
        return;
    }
    s.stale = false;
    s.restore();
    s.paint();
}

pub fn plane() -> Option<gpu::Plane> {
    let mut s = STATE.lock();
    let p = s.plane();
    s.plane_rect = p.map(|p| Rect::new(p.x, p.y, p.w, p.h));
    p
}

#[cfg_attr(not(feature = "gpu-sim"), allow(dead_code))]
pub fn draw_over(px: &mut [u32], w: i32, h: i32) {
    let s = STATE.lock();
    if !s.visible() {
        return;
    }
    let full = s.rect();
    let r = full.intersect(&Rect::new(0, 0, w, h));
    let img = &s.buffers[s.front];
    for y in r.y..r.bottom() {
        for x in r.x..r.right() {
            let d = &mut px[(y * w + x) as usize];
            *d = blend(*d, img[((y - full.y) * SIDE + (x - full.x)) as usize]);
        }
    }
}
