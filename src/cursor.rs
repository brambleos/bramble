use alloc::vec;
use alloc::vec::Vec;

use crate::framebuffer::Framebuffer;
use crate::gfx::{Rect, blend};
use crate::gpu;
use crate::sync::SpinLock;
use core::sync::atomic::Ordering;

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

    #[cfg_attr(not(feature = "wyse"), allow(dead_code))]
    /// Hand the pointer to a driver, or take it back.  The two rules a hardware
    /// pointer always comes with: the CPU stops drawing it into the picture,
    /// and a move costs the driver two register writes on the core that
    /// handled the mouse.
    fn set_owner(&mut self, driver: Option<&'static Driver>) {
        match driver {
            Some(d) => {
                // Put the picture back before the switch, so the pointer
                // cannot be drawn twice at the handover, and drop the record of
                // what was drawn: from here the driver is the only one who knows.
                self.restore();
                self.drawn = None;
                self.stale = false;
                HW_PLANE.store(d as *const Driver as usize, Ordering::Release);
            }
            None => {
                // Straight back to the CPU's own drawing, which paints where
                // the driver's plane was.  The word goes first so the refresh
                // below cannot find the driver it is replacing.
                HW_PLANE.store(0, Ordering::Release);
                self.plane_rect = None;
                self.refresh(None);
            }
        }
    }

    /// The driver that owns the pointer, if one took it.  An atomic word rather
    /// than a lock, because this is read with the state lock held and a second
    /// lock inside it would be a deadlock waiting for the other order.
    fn owner(&self) -> Option<&'static Driver> {
        let p = HW_PLANE.load(Ordering::Acquire);
        if p == 0 {
            None
        } else {
            // Safety: only `set_owner` writes the word, and only from a
            // `&'static Driver`, which is a thin pointer to a struct of two
            // functions.
            Some(unsafe { &*(p as *const Driver) })
        }
    }

    fn refresh(&mut self, old: Option<Rect>) {
        if !self.on {
            return;
        }
        if let Some(drv) = self.owner() {
            // The driver's plane, the same `Plane` descriptor the Raspberry
            // Pi's display list gets, and the same rule that the old box has
            // to be part of the next damage.
            let plane = self.plane();
            let from = old.or(self.plane_rect);
            self.plane_rect = plane.map(|p| Rect::new(p.x, p.y, p.w, p.h));
            (drv.move_to)(plane, from);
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
            // Screen Sharing reads the pointer from the slot page: its copy
            // is made while this lock still holds the buffer it came from.
            if let Some(p) = &plane {
                let buf = &self.buffers[self.front];
                crate::winserver::vnc::cursor_touch(from, self.visible(), p.x, p.y, p.w, p.h, buf.as_ptr(), SIDE as usize);
            }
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
    // A driver that keeps its own copy of the image has to be told the picture
    // changed; the move below only says where it is.
    if let Some(d) = s.owner() {
        let p = s.plane();
        (d.redraw)(p);
    }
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

/// A viewer just came, or the pointer's state may have changed unseen: one
/// more refresh, so whatever reads the pointer from the slot page sees what
/// the screen shows.
pub fn nudge() {
    let mut s = STATE.lock();
    let old = s.plane_rect;
    s.refresh(old);
}

/// The pointer picture: key, size, hot spot, and the trimmed pixels.
pub fn picture() -> (u64, i32, i32, (i32, i32), Option<Vec<u32>>) {
    let s = STATE.lock();
    let px = s.buffers.get(s.front).map(|b| {
        let mut v = vec::Vec::with_capacity((s.w * s.h) as usize);
        for y in 0..s.h as usize {
            v.extend_from_slice(&b[y * SIDE as usize..y * SIDE as usize + s.w as usize]);
        }
        v
    });
    (s.key, s.w, s.h, s.hot, px)
}

pub fn warp(x: i32, y: i32) {
    let mut s = STATE.lock();
    let nx = x.clamp(0, (s.fb.width as i32 - 1).max(0)) as f32;
    let ny = y.clamp(0, (s.fb.height as i32 - 1).max(0)) as f32;
    if nx == s.x && ny == s.y {
        // A viewer's pointer reports where it is; the same place twice is not
        // a move, and it must not mark the pointer's box as damage or re-show
        // the display's list for nothing.
        return;
    }
    let old = s.rect();
    s.x = nx;
    s.y = ny;
    s.refresh(Some(old));
}

pub fn moved(dx: i32, dy: i32) -> (i32, i32) {
    let mut s = STATE.lock();
    if dx == 0 && dy == 0 {
        return (s.x as i32, s.y as i32);
    }
    let (fx, fy) = (dx as f32, dy as f32);
    let gain = if s.accel { (0.8 + crate::gfx::sqrt(fx * fx + fy * fy) * 0.09).min(3.0) * s.scale * s.gain } else { 1.0 };
    let nx = (s.x + fx * gain).clamp(0.0, (s.fb.width as i32 - 1).max(0) as f32);
    let ny = (s.y + fy * gain).clamp(0.0, (s.fb.height as i32 - 1).max(0) as f32);
    if nx == s.x && ny == s.y {
        // Pushed against the edge of the screen: the pointer did not go
        // anywhere, so nothing is redrawn.  A relative device keeps reporting
        // the push while the absolute target is off-screen, and that push
        // must not keep re-showing the display.
        return (s.x as i32, s.y as i32);
    }
    let old = s.rect();
    s.x = nx;
    s.y = ny;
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
    if s.frozen > 0 || !s.on || gpu::active() || s.owner().is_some() {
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

/// A driver that draws the pointer itself.  The Raspberry Pi's display engine
/// gets the job inside `gpu`, which owns its display list; a driver that lives
/// elsewhere — the Intel display trial is the one — hands over two functions
/// and is given exactly the descriptor `plane()` returns, on the core that
/// handled the mouse.  Nothing else about the pointer changes: the picture
/// stops carrying it, and a move is the driver's own two register writes.
///
/// Both are called with this module's state lock *held*, which is what lets the caller
/// hand over a descriptor that cannot change under it.  A driver may take a lock of its
/// own inside that, and nothing may take `STATE` while holding one the driver brought:
/// the order is this lock first, the driver's second.
///
/// A struct of functions rather than a trait so the word `HW_PLANE` holds is
/// thin, which is what lets `owner()` read it without a second lock.
pub struct Driver {
    /// Draw the pointer here, or hide it (`None`).  `from` is where it was, for
    /// a driver that wants the old box counted as damage.
    pub move_to: fn(plane: Option<gpu::Plane>, from: Option<Rect>),
    /// The pointer image changed: the old address is no longer the picture the
    /// user will recognise, so a driver with its own copy has to reload it.
    pub redraw: fn(plane: Option<gpu::Plane>),
}

/// The word `HW_PLANE` holds: a `*const Driver`, or zero.
static HW_PLANE: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);

/// Take the pointer over.  False when the Raspberry Pi's display engine owns
/// it, because two owners would each be right about half the frames.
#[cfg_attr(not(feature = "wyse"), allow(dead_code))]
pub fn take_plane(driver: &'static Driver) -> bool {
    let mut s = STATE.lock();
    if gpu::active() || s.owner().is_some() {
        return false;
    }
    s.set_owner(Some(driver));
    true
}

/// Give the pointer back to the CPU.  False when nobody had taken it, so a
/// caller that never got the plane cannot leave the state confused.
#[cfg_attr(not(feature = "wyse"), allow(dead_code))]
pub fn give_plane_back() -> bool {
    let mut s = STATE.lock();
    if s.owner().is_none() {
        return false;
    }
    s.set_owner(None);
    true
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
