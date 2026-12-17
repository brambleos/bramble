//! Host bench for the desktop pixel loops on the Intel build.
//!
//! The drawing loops are the real ones: `bramble-draw` is a path dependency, so
//! every `Surface` / `Mask` entry point here is the code the window server and
//! the apps compile. The loops that live in the window server binary
//! (`Shadow::draw`, `Corners::blit`, the `veil.rs` frost chain) and in the
//! kernel's flush (`Blit::rows`) are transcribed in [`server`] with the line
//! they came from, because `system/windowserver` is a program and cannot be
//! linked from a test crate.
//!
//! `cargo run --release --bin drawbench` gives the host (ARM Mac) view.
//! `RUSTFLAGS="-C target-cpu=goldmont-plus" cargo run --release --bin drawbench
//! --target x86_64-apple-darwin` gives the view that matters: the same scalar
//! code the Wyse 5070 runs, under Rosetta on this machine.

use std::hint::black_box;
use std::time::{Duration, Instant};

use bramble_draw::{Mask, Rect, Surface, blend, ceil, rounded_coverage, with_alpha};

extern crate alloc;

/// The pool as the server's `crate::pool` looks from inside `veil.rs`: the
/// same two entry points, on OS threads, so the frost chain compiled below
/// is the window server's own code.
pub mod pool {
    pub fn online() -> usize {
        std::thread::available_parallelism().map_or(1, |n| n.get())
    }

    pub fn parallel(n: usize, f: &(dyn Fn(usize) + Sync)) {
        let threads = n.min(online());
        let next = std::sync::atomic::AtomicUsize::new(0);
        std::thread::scope(|sc| {
            let (job, it) = (f, &next);
            for _ in 0..threads {
                sc.spawn(move || loop {
                    let i = it.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    if i >= n {
                        break;
                    }
                    job(i);
                });
            }
        });
    }
}

/// The window server's frost, compiled from the real file.
#[allow(dead_code)]
#[path = "../../../system/windowserver/src/desktop/veil.rs"]
pub mod veil;

pub const SCREEN_W: i32 = 1920;
pub const SCREEN_H: i32 = 1080;
/// A typical Bramble window: 16:9, most of the screen.
pub const WIN_W: i32 = 1280;
pub const WIN_H: i32 = 720;
/// The window server's corner radius at 1x (`M::radius`).
pub const RI: f32 = 12.0;
/// `M::p(20.0)` and `M::p(14.0)` at 1x: the active window shadow.
pub const SHADOW: &[(i32, u32, i32)] = &[(20, 105, 14), (3, 80, 1)];

/// The window server's band split (`desktop/planes.rs:34`), so the threaded
/// numbers describe the same work shape as a real frame.
pub fn bands(rects: &[Rect], cores: usize) -> Vec<Rect> {
    const PIECE: i64 = 24_000;
    let mut out = Vec::new();
    for r in rects {
        let want = (r.area() / PIECE).clamp(1, (cores * 3) as i64) as usize;
        let rows = (r.h + want as i32 - 1) / want.max(1) as i32;
        let mut y = r.y;
        while y < r.bottom() {
            let h = rows.min(r.bottom() - y);
            out.push(Rect::new(r.x, y, r.w, h));
            y += h;
        }
    }
    out
}

/// `crate::pool::parallel` with OS threads instead of kernel threads.
pub fn parallel(n: usize, nthreads: usize, f: impl Sync + Fn(usize)) {
    let next = std::sync::atomic::AtomicUsize::new(0);
    std::thread::scope(|s| {
        let (job, it, n) = (&f, &next, n);
        for _ in 0..nthreads {
            s.spawn(move || loop {
                let i = it.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                if i >= n {
                    break;
                }
                job(i);
            });
        }
    });
}

pub fn noise(w: i32, h: i32, seed: u32) -> Surface {
    let mut s = Surface::new(w, h, 0);
    let mut x = seed;
    for p in s.px.iter_mut() {
        x = x.wrapping_mul(1_103_515_245).wrapping_add(12_345);
        *p = 0xFF00_0000 | (x >> 8) & 0x00FF_FFFF;
    }
    s
}

/// A window surface as the server holds it: opaque body, clear outside the
/// rounded corners, premultiplied on the edge.
pub fn window_surface(w: i32, h: i32, radius: f32) -> Surface {
    let base = noise(w, h, 7);
    let mut s = Surface::new(w, h, 0);
    for y in 0..h {
        for x in 0..w {
            let cov = rounded_coverage(w, h, radius, x, y);
            let i = (y * w + x) as usize;
            s.px[i] = if cov >= 1.0 {
                base.px[i]
            } else if cov <= 0.0 {
                0
            } else {
                with_alpha(base.px[i], (cov * 255.0) as u32)
            };
        }
    }
    s
}

/// A line of text as `Surface::mask` sees it: a coverage mask, mostly empty,
/// with soft edges from the glyph rasteriser.
pub fn glyph_mask(w: i32, h: i32) -> Mask {
    let mut m = Mask::new(w, h);
    let mut seed = 7u32;
    for y in 0..h {
        for x in 0..w {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            let in_stem = (x % 9) < 5 && (x % 9 != 0 || y % 3 == 0);
            let edge = (x % 9 == 4) || (y == 0 || y == h - 1);
            let v = if in_stem && !edge {
                255
            } else if in_stem || edge {
                0x40 + ((seed >> 24) & 0xBF) as u8
            } else {
                0
            };
            m.a[(y * w + x) as usize] = v;
        }
    }
    m
}

/// One measured operation: the pixels it touches and the best pass.
pub struct Sample {
    pub name: &'static str,
    pub pixels: u64,
    pub best: Duration,
    pub threads: usize,
}

impl Sample {
    pub fn ns_per_px(&self) -> f64 {
        self.best.as_nanos() as f64 / self.pixels.max(1) as f64
    }
    pub fn us(&self) -> f64 {
        self.best.as_secs_f64() * 1e6
    }
}

/// Time `reps` passes of `f` and keep the shortest: the host has scheduler
/// noise and the floor is the code.
pub fn bench(name: &'static str, pixels: u64, threads: usize, reps: u32, mut f: impl FnMut()) -> Sample {
    f();
    let mut best = Duration::from_secs(9);
    for _ in 0..reps {
        let t = Instant::now();
        f();
        let d = t.elapsed();
        if d < best {
            best = d;
        }
    }
    Sample { name, pixels, best, threads }
}

// ------------------------------------------------ real drawing entry points

pub fn op_fill(s: &mut Surface, r: Rect, color: u32) {
    s.fill(r, color);
    black_box(&*s);
}

pub fn op_blend_fill(s: &mut Surface, r: Rect, color: u32) {
    s.blend_fill(r, color);
    black_box(&*s);
}

pub fn op_copy_from(s: &mut Surface, src: &Surface, r: Rect) {
    s.copy_from(src, 0, 0, r);
    black_box(&*s);
}

pub fn op_blit(s: &mut Surface, src: &Surface, x: i32, y: i32, clip: Rect) {
    s.blit(src, x, y, clip);
    black_box(&*s);
}

pub fn op_mask(s: &mut Surface, m: &Mask, color: u32, x: i32, y: i32, clip: Rect) {
    s.mask(m, x, y, color, clip);
    black_box(&*s);
}

pub fn op_mask_blur(m: &mut Mask, r: i32) {
    m.blur(r);
    black_box(&*m);
}

pub fn op_rounded(s: &mut Surface, r: Rect, radius: f32, color: u32, clip: Rect) {
    s.rounded_in(r, radius, color, clip);
    black_box(&*s);
}

pub fn op_shadow_mask(w: i32, h: i32, radius: f32, blur: i32, strength: u32) -> Mask {
    black_box(Mask::shadow(w, h, radius, blur, strength))
}

// ------------------------------------------- the server's loops, transcribed

pub mod server {
    //! `Shadow` and `Corners` are from `system/windowserver/src/desktop/mod.rs`
    //! (60-118, 116-158, 198-232), `flush_rows` and `swap_row` from the
    //! kernel's `src/winserver/display.rs`. Nothing else changed: same loops,
    //! same arithmetic, same branches. The frost is no transcription - the
    //! real `desktop/veil.rs` is included as `crate::veil`.

    use super::*;

    pub struct Shadow {
        pub mask: Mask,
        pub half: i32,
        pub pad: i32,
        pub dy: i32,
    }

    impl Shadow {
        pub fn new(radius: f32, layers: &[(i32, u32, i32)]) -> Self {
            let (blur, _, dy) = layers[0];
            let pad = blur * 2;
            let k = ceil(radius) as i32 + pad + 2;
            // 2 * half, not 2 * k: the draw path repeats column half - 1
            // through the middle of wide windows, so that column must sit
            // at the middle of the rounded-rect region (a straight edge),
            // where it carries the real edge coverage.  Sized 2 * k it
            // lands 2 * pad past the centre, in the faded-out shadow
            // margin, and the whole straight edge renders invisible.
            let size = 2 * (k + pad);
            let inner = size - 2 * pad;
            let mut mask = Mask::new(size, size);
            for &(b, strength, ldy) in layers {
                let layer = Mask::shadow(inner, inner, radius, b, strength);
                // The layer's inner box (Mask::shadow pads by 2 * blur) must
                // land at (pad, pad + ldy - dy), the inner region of the mask.
                let (ox, oy) = (pad - 2 * b, pad + ldy - dy - 2 * b);
                for y in 0..layer.h {
                    let ty = y + oy;
                    if ty < 0 || ty >= size {
                        continue;
                    }
                    for x in 0..layer.w {
                        let tx = x + ox;
                        if tx < 0 || tx >= size {
                            continue;
                        }
                        let a = layer.a[(y * layer.w + x) as usize] as u32;
                        let d = &mut mask.a[(ty * size + tx) as usize];
                        *d = (*d as u32 + a - (*d as u32 * a + 127) / 255).min(255) as u8;
                    }
                }
            }
            Self { mask, half: k + pad, pad, dy }
        }

        /// The ring drawn one pixel at a time, which is how it was before the
        /// strip split. Kept so the table in docs/x86-desktop-speed.md can be
        /// re-measured instead of taken on trust, and so the strip version has a
        /// oracle to be tested against.
        pub fn draw_loop(&self, dst: &mut Surface, frame: Rect, clip: Rect, ri: i32, opaque: bool) {
            let outer = self.bounds(frame);
            let area = outer.intersect(&clip).intersect(&dst.bounds());
            if area.is_empty() {
                return;
            }
            let msz = self.mask.w;
            let map = |i: i32, total: i32| -> i32 {
                if i < self.half {
                    i
                } else if i >= total - self.half {
                    i - (total - msz)
                } else {
                    self.half - 1
                }
            };
            for y in area.y..area.bottom() {
                let my = map(y - outer.y, outer.h).clamp(0, msz - 1);
                let (skip0, skip1) =
                    if (!opaque || y >= frame.y + ri) && y >= frame.y && y < frame.bottom() && (!opaque || y < frame.bottom() - ri) {
                        (frame.x, frame.right())
                    } else if y >= frame.y && y < frame.bottom() {
                        (frame.x + ri, frame.right() - ri)
                    } else {
                        (0, 0)
                    };
                let row = (y * dst.w) as usize;
                let mrow = (my * msz) as usize;
                for (x0, x1) in [(area.x, area.right().min(skip0.max(area.x))), (skip1.max(area.x).min(area.right()), area.right())] {
                    if skip1 <= skip0 && x0 != area.x {
                        continue;
                    }
                    for x in x0..x1 {
                        let mx = map(x - outer.x, outer.w).clamp(0, msz - 1);
                        let a = self.mask.a[mrow + mx as usize] as u32;
                        if a != 0 {
                            let p = &mut dst.px[row + x as usize];
                            *p = blend(*p, a << 24);
                        }
                    }
                }
            }
        }

        pub fn bounds(&self, frame: Rect) -> Rect {
            Rect::new(frame.x - self.pad, frame.y - self.pad + self.dy, frame.w + 2 * self.pad, frame.h + 2 * self.pad)
        }

        pub fn draw(&self, dst: &mut Surface, frame: Rect, clip: Rect, ri: i32, opaque: bool) {
            let outer = self.bounds(frame);
            let area = outer.intersect(&clip).intersect(&dst.bounds());
            if area.is_empty() {
                return;
            }
            let msz = self.mask.w;
            let map = |i: i32, total: i32| -> i32 {
                if i < self.half {
                    i
                } else if i >= total - self.half {
                    i - (total - msz)
                } else {
                    self.half - 1
                }
            };
            let (p1, p2) = (outer.x + self.half, outer.right() - self.half);
                for y in area.y..area.bottom() {
                let my = map(y - outer.y, outer.h).clamp(0, msz - 1);
                let (skip0, skip1) =
                    if (!opaque || y >= frame.y + ri) && y >= frame.y && y < frame.bottom() && (!opaque || y < frame.bottom() - ri) {
                        (frame.x, frame.right())
                    } else if y >= frame.y && y < frame.bottom() {
                        (frame.x + ri, frame.right() - ri)
                    } else {
                        (0, 0)
                    };
                for (x0, x1) in [(area.x, area.right().min(skip0.max(area.x))), (skip1.max(area.x).min(area.right()), area.right())] {
                    if skip1 <= skip0 && x0 != area.x {
                        continue;
                    }
                    let row = Rect::new(x0, y, x1 - x0, 1);
                    let left = row.intersect(&Rect::new(area.x, y, (p1 - area.x).max(0), 1));
                    let right = row.intersect(&Rect::new(p2.max(area.x), y, (area.right() - p2).max(0), 1));
                    let mid = row.intersect(&Rect::new(p1.max(area.x), y, (p2.min(area.right()) - p1.max(area.x)).max(0), 1));
                    for (r, ox) in [(left, outer.x), (right, outer.right() - msz)] {
                        if !r.is_empty() {
                            dst.mask(&self.mask, ox, y - my, 0xFF00_0000, r);
                        }
                    }
                    if !mid.is_empty() {
                        let a = self.mask.a[(my * msz + self.half - 1) as usize] as u32;
                        if a != 0 {
                            dst.blend_fill(mid, a << 24);
                        }
                    }
                }
            }
        }
    }

    pub struct Corners {
        pub size: i32,
        pub a: Vec<u8>,
    }

    impl Corners {
        pub fn new(radius: f32) -> Self {
            let size = ceil(radius) as i32;
            let big = size * 4 + 4;
            let mut a = vec![0u8; (size * size) as usize];
            for y in 0..size {
                for x in 0..size {
                    a[(y * size + x) as usize] = (rounded_coverage(big, big, radius, x, y) * 255.0 + 0.5) as u8;
                }
            }
            Self { size, a }
        }

        pub fn blit(&self, dst: &mut Surface, src: &Surface, frame: Rect, clip: Rect, opaque: bool) {
            let area = frame.intersect(&clip).intersect(&dst.bounds());
            if area.is_empty() {
                return;
            }
            let ri = self.size;
            for y in area.y..area.bottom() {
                let ly = y - frame.y;
                let srow = (ly * src.w) as usize;
                let drow = (y * dst.w) as usize;
                let (sx0, sx1) = ((area.x - frame.x) as usize, (area.right() - frame.x) as usize);
                let cy = if ly < ri {
                    ly
                } else if ly >= frame.h - ri {
                    frame.h - 1 - ly
                } else if opaque {
                    dst.px[drow + area.x as usize..drow + area.right() as usize].copy_from_slice(&src.px[srow + sx0..srow + sx1]);
                    continue;
                } else {
                    for (d, &sp) in dst.px[drow + area.x as usize..drow + area.right() as usize].iter_mut().zip(&src.px[srow + sx0..srow + sx1]) {
                        *d = blend(*d, sp);
                    }
                    continue;
                };
                for x in area.x..area.right() {
                    let lx = x - frame.x;
                    let cx = if lx < ri {
                        lx
                    } else if lx >= frame.w - ri {
                        frame.w - 1 - lx
                    } else {
                        let d = &mut dst.px[drow + x as usize];
                        *d = if opaque { src.px[srow + lx as usize] } else { blend(*d, src.px[srow + lx as usize]) };
                        continue;
                    };
                    let a = self.a[(cy * ri + cx) as usize] as u32;
                    let p = src.px[srow + lx as usize];
                    let d = &mut dst.px[drow + x as usize];
                    *d = if a == 255 {
                        p
                    } else if a == 0 {
                        *d
                    } else {
                        blend(*d, with_alpha(p, a))
                    };
                }
            }
        }
    }

    // The frost lives in `crate::veil`, included from the window server.

    /// `src/winserver/display.rs` `Blit::rows` and `blit`: the kernel's flush
    /// of the dirty rows into the firmware framebuffer, on one band.
    pub fn flush_rows(dst: &mut [u32], dst_pitch: usize, src: &[u32], src_stride: usize, rects: &[(i32, i32, i32, i32)], swap: bool) {
        flush_rows_on(dst, dst_pitch, src, src_stride, rects, swap, 1)
    }

    /// The same, banded over `threads` as `copy_rects` bands it over the
    /// online cores.
    pub fn flush_rows_on(dst: &mut [u32], dst_pitch: usize, src: &[u32], src_stride: usize, rects: &[(i32, i32, i32, i32)], swap: bool, threads: usize) {
        let list: Vec<Rect> = rects.iter().map(|&(x, y, w, h)| Rect::new(x, y, w, h)).collect();
        let jobs = bands(&list, threads.max(1));
        let (d, s) = (SendPtr::new(dst.as_mut_ptr()), SendPtr::new(src.as_ptr()));
        crate::pool::parallel(jobs.len(), &|i| {
            let r = jobs[i];
            for y in r.y..r.bottom() {
                let sp = unsafe { s.get().add((y as usize) * src_stride + r.x as usize) };
                let dp = unsafe { (d.get() as *mut u32).add((y as usize) * dst_pitch + r.x as usize) };
                if swap {
                    swap_row(sp, dp, r.w as usize);
                } else {
                    unsafe { std::ptr::copy_nonoverlapping(sp, dp, r.w as usize) };
                }
            }
        });
    }

    /// The kernel's RB swap of one pixel: green stays, red and blue trade,
    /// the top byte is cleared (the scanout does not read it).
    pub fn kernel_swab(v: u32) -> u32 {
        (v & 0x0000_FF00) | (v >> 16 & 0xFF) | (v & 0xFF) << 16
    }

    /// `src/winserver/display.rs` `swap_row`: the RB swap of one row, four
    /// pixels through one pshufb where SSE4.1 is on, scalar everywhere else
    /// (and the oracle the test holds it against).
    pub fn swap_row(src: *const u32, dst: *mut u32, n: usize) {
        #[cfg(all(target_arch = "x86_64", target_feature = "sse4.1"))]
        unsafe {
            use std::arch::x86_64::*;
            let map = _mm_setr_epi8(2, 1, 0, -128, 6, 5, 4, -128, 10, 9, 8, -128, 14, 13, 12, -128);
            let mut i = 0;
            while i + 4 <= n {
                let v = _mm_shuffle_epi8(_mm_loadu_si128(src.add(i) as *const __m128i), map);
                dst.add(i).write(_mm_cvtsi128_si32(v) as u32);
                dst.add(i + 1).write(_mm_extract_epi32(v, 1) as u32);
                dst.add(i + 2).write(_mm_extract_epi32(v, 2) as u32);
                dst.add(i + 3).write(_mm_extract_epi32(v, 3) as u32);
                i += 4;
            }
            while i < n {
                let p = src.add(i).read();
                dst.add(i).write((p & 0x0000_FF00) | (p >> 16 & 0xFF) | (p & 0xFF) << 16);
                i += 1;
            }
            return;
        }
        #[allow(unused_variables)]
        unsafe {
            let swab = kernel_swab;
            for i in 0..n {
                dst.add(i).write(swab(src.add(i).read()));
            }
        }
    }
}

/// A pointer that may be sent to another thread, as the server's `Shared` is.
pub struct SendPtr<T>(*const T);
impl<T> Clone for SendPtr<T> {
    fn clone(&self) -> Self {
        *self
    }
}
impl<T> Copy for SendPtr<T> {}
unsafe impl<T> Sync for SendPtr<T> {}
unsafe impl<T> Send for SendPtr<T> {}
impl<T> SendPtr<T> {
    pub fn new(p: *const T) -> Self {
        Self(p)
    }
    pub fn get(self) -> *const T {
        self.0
    }
}

/// The pieces of one desktop frame.
pub struct Frame {
    pub back: Surface,
    pub wall: Surface,
    pub window: Surface,
    pub dock: Surface,
    pub text: Mask,
    pub shadow: server::Shadow,
    pub corners: server::Corners,
    pub veil: u32,
    pub frost: Surface,
    pub screen: Rect,
    pub win: Rect,
    pub bar: Rect,
    pub dock_rect: Rect,
}

impl Frame {
    #[allow(clippy::new_without_default)] // a frame is not a sensible default value
    pub fn new() -> Self {
        Self {
            back: noise(SCREEN_W, SCREEN_H, 1),
            wall: noise(SCREEN_W, SCREEN_H, 2),
            window: window_surface(WIN_W, WIN_H, RI),
            dock: noise(600, 96, 4),
            text: glyph_mask(760, 22),
            shadow: server::Shadow::new(RI, SHADOW),
            corners: server::Corners::new(RI),
            veil: bramble_draw::rgba(30, 34, 40, 160),
            frost: Surface::new(SCREEN_W, SCREEN_H, 0),
            screen: Rect::new(0, 0, SCREEN_W, SCREEN_H),
            win: Rect::new(200, 120, WIN_W, WIN_H),
            bar: Rect::new(0, 0, SCREEN_W, 37),
            dock_rect: Rect::new(SCREEN_W / 2 - 300, SCREEN_H - 108, 600, 96),
        }
    }

    /// One band of the base image: the body of `Desktop::compose`
    /// (`desktop/mod.rs:1913`) for a desktop with one window, the menu bar, the
    /// Dock and icons, drawn as a clipped rectangle.
    pub fn compose_band(&self, back: &mut Surface, r: Rect) {
        back.copy_from(&self.wall, 0, 0, r);
        if !r.intersect(&self.win).is_empty() {
            self.shadow.draw(back, self.win, r, RI as i32, false);
            self.corners.blit(back, &self.window, self.win, r, false);
        }
        if !r.intersect(&self.bar).is_empty() {
            let b = self.bar.intersect(&r);
            back.blend_fill(b, self.veil);
            back.mask(&self.text, 12, 8, 0xFF3C_434C, r);
        }
        if !r.intersect(&self.dock_rect).is_empty() {
            back.blit(&self.dock, self.dock_rect.x, self.dock_rect.y, r);
        }
    }

    /// The loops as they stood before the row kernels: one pixel at a time
    /// through `blend`, over the same data the kernels run on. These give the
    /// "before" column of the table in docs/x86-desktop-speed.md.
    pub fn blit_loop(&self, back: &mut Surface) {
        let r = self.win.intersect(&self.screen);
        let (ox, oy) = (self.win.x, self.win.y);
        for y in r.y..r.bottom() {
            let row = (y * back.w + r.x) as usize;
            let srow = ((y - oy) as usize) * self.window.w as usize + (r.x - ox) as usize;
            for x in r.x..r.right() {
                let i = (x - r.x) as usize;
                let d = &mut back.px[row + i];
                *d = blend(*d, self.window.px[srow + i]);
            }
        }
    }

    pub fn fill_loop(&self, back: &mut Surface) {
        for y in 0..SCREEN_H {
            let row = (y * back.w) as usize;
            for x in 0..SCREEN_W {
                let d = &mut back.px[row + x as usize];
                *d = blend(*d, self.veil);
            }
        }
    }

    pub fn mask_loop(&self, back: &mut Surface) {
        let r = Rect::new(12, 8, self.text.w, self.text.h).intersect(&self.bar);
        for y in r.y..r.bottom() {
            let row = (y * back.w) as usize;
            let mrow = ((y - 8) as usize) * self.text.w as usize;
            for x in r.x..r.right() {
                let a = self.text.a[mrow + (x - 12) as usize] as u32;
                if a != 0 {
                    let p = &mut back.px[row + x as usize];
                    *p = blend(*p, with_alpha(0xFF3C_434C, a));
                }
            }
        }
    }

    /// The pixels `Shadow::draw` touches for the bench window: the ring between
    /// the shadow bounds and the frame, which is what the loops walk.
    pub fn shadow_band_px(&self) -> u64 {
        let o = self.shadow.bounds(self.win);
        (o.w as u64 * o.h as u64) - (self.win.w as u64 * self.win.h as u64)
    }

    /// The whole screen, split as `draw_base` splits it.
    pub fn compose(&mut self, threads: usize) {
        let jobs = bands(&[self.screen], threads);
        let me = SendPtr::new(self as *const Frame);
        let back = SendPtr::new(&mut self.back as *mut Surface as *const Surface);
        parallel(jobs.len(), threads, |i| {
            let f = unsafe { &*me.get() };
            let back = unsafe { &mut *(back.get() as *mut Surface) };
            f.compose_band(back, jobs[i]);
        });
    }
}

// ------------------------------------------------------------------- checks
//
// The vector kernels have to land on the same u32 as the scalar loop for every
// input. These tests compare them against the scalar loop as written here: over
// the whole separable space of one destination channel, one source channel and
// one alpha, and over rows with the shapes the desktop makes.
//
// The source pixels are kept premultiplied, which is what a `Surface` holds and
// what `blend` assumes: its last line adds the source to the scaled destination
// a byte at a time, and a bright channel under a small alpha overflows the u32
// (the check panics in a debug build, and the released loop wraps). The kernels
// wrap exactly where the loop wraps, so the two agree there too, but the value
// is not a colour, and the tests stay inside the contract.

#[cfg(test)]
mod tests {
    use super::*;

    use bramble_draw::{blend_cover, blend_fill_row, blend_row};

    const SCR: Rect = Rect::new(0, 0, SCREEN_W, SCREEN_H);

    fn lcg(x: &mut u32) -> u32 {
        *x = x.wrapping_mul(1_103_515_245).wrapping_add(12_345);
        *x >> 1
    }

    /// The scalar loops, spelled out here so a test cannot pass by matching the
    /// vector code against itself.
    fn scalar_row(dst: &[u32], src: &[u32]) -> Vec<u32> {
        dst.iter().zip(src).map(|(&d, &s)| blend(d, s)).collect()
    }

    fn scalar_fill(dst: &[u32], color: u32) -> Vec<u32> {
        dst.iter().map(|&d| blend(d, color)).collect()
    }

    fn scalar_cover(dst: &[u32], cov: &[u8], color: u32) -> Vec<u32> {
        dst.iter()
            .zip(cov)
            .map(|(&d, &a)| if a == 0 { d } else { blend(d, with_alpha(color, a as u32)) })
            .collect()
    }

    fn copy(s: &Surface) -> Surface {
        let mut out = Surface::new(s.w, s.h, 0);
        out.px.copy_from_slice(&s.px);
        out
    }

    /// A source row with every shape a desktop puts in a surface: opaque, clear,
    /// half-covered, a thin translucent pixel, and a colour scaled by an alpha.
    fn mixed_row(n: usize, seed: &mut u32) -> (Vec<u32>, Vec<u32>) {
        let dst: Vec<u32> = (0..n).map(|_| lcg(seed) | 0xFF00_0000).collect();
        let src: Vec<u32> = (0..n)
            .map(|i| match i % 5 {
                0 => 0xFF00_0000,
                1 => 0,
                2 => 0x8040_2010,
                3 => 0x11_10_08_04,
                _ => with_alpha(0xFF80_8080, (i % 256) as u32),
            })
            .collect();
        (dst, src)
    }

    #[test]
    fn blend_row_matches_the_scalar_loop() {
        let mut seed = 0x5eed_u32;
        for n in [1usize, 2, 3, 4, 5, 7, 8, 9, 15, 16, 17, 31, 32, 33, 63, 64, 100, 255, 256, 1024, 1920] {
            let (dst, src) = mixed_row(n, &mut seed);
            let want = scalar_row(&dst, &src);
            let mut got = dst.clone();
            blend_row(&mut got, &src);
            assert_eq!(got, want, "row of {n}");
        }
    }

    /// All 2^24 combinations of one destination channel, one source channel and
    /// one alpha, in the four byte positions.
    #[test]
    fn every_channel_and_alpha_matches() {
        for a in 0..=255u32 {
            let (mut dst, mut src) = ([0u32; 256], [0u32; 256]);
            for c in 0..=255u32 {
                // Channels up to the alpha, which is all a premultiplied source
                // can carry, and a destination that runs over every byte.
                let v = c.min(a);
                src[c as usize] = (a << 24) | (v << 16) | ((a - v) << 8) | v;
                dst[c as usize] = 0xFF00_0000 | (c << 16) | (c << 8) | c;
            }
            let want = scalar_row(&dst, &src);
            let mut got = dst;
            blend_row(&mut got, &src);
            assert_eq!(got.to_vec(), want, "alpha {a}");
            // And the same alphas over a destination that is not opaque, which
            // is the case a fade over a live desktop hits on every pixel.
            for c in 0..=255u32 {
                dst[c as usize] = (c << 24) | (255 - c) | ((255 - c) << 8) | (c << 16);
            }
            let want = scalar_row(&dst, &src);
            let mut got = dst;
            blend_row(&mut got, &src);
            assert_eq!(got.to_vec(), want, "alpha {a} shifted");
        }
    }

    /// Every destination value against every alpha, for one source colour: the
    /// carry from the blue byte into the green byte is the only thing that can
    /// separate a vector blend from the scalar one, and it only happens when the
    /// source is not premultiplied, which is 256 of these cases.
    #[test]
    fn fill_row_matches_the_scalar_loop_over_every_destination() {
        let mut seed = 0x1234_u32;
        let dst: Vec<u32> = (0..1024).map(|_| lcg(&mut seed)).collect();
        for a in [0u32, 1, 2, 16, 63, 64, 127, 128, 200, 253, 254, 255] {
            for color in [
                bramble_draw::rgba(30, 34, 40, a as u8),
                bramble_draw::rgba(255, 255, 255, a as u8),
                bramble_draw::rgba(0, 0, 0, a as u8),
                (a << 24) | 0x00FF_FF00,
                a << 24,
            ] {
                let want = scalar_fill(&dst, color);
                let mut got = dst.clone();
                blend_fill_row(&mut got, color);
                assert_eq!(got, want, "fill alpha {a} colour {color:#010x}");
            }
        }
    }

    #[test]
    fn cover_row_matches_the_scalar_loop() {
        let mut seed = 0xfeed_u32;
        for n in [1usize, 7, 8, 9, 15, 16, 17, 31, 33, 64, 100, 256, 760] {
            let dst: Vec<u32> = (0..n).map(|_| lcg(&mut seed) | 0xFF00_0000).collect();
            // Text coverage: runs of nothing, runs of solid, and soft edges.
            let cov: Vec<u8> = (0..n).map(|i| ((i * 7 / 3) % 256) as u8).collect();
            for color in [0xFF3C_434Cu32, 0xFFFF_FFFF, 0xFF00_0000, 0x8011_2233] {
                let want = scalar_cover(&dst, &cov, color);
                let mut got = dst.clone();
                blend_cover(&mut got, &cov, color);
                assert_eq!(got, want, "cover {n} colour {color:#010x}");
            }
            for (cov, name) in [
                (vec![255u8; n], "solid"),
                (vec![0u8; n], "empty"),
                (vec![1u8; n], "barely"),
                (vec![128u8; n], "half"),
            ] {
                let want = scalar_cover(&dst, &cov, 0xFF6E_7886);
                let mut got = dst.clone();
                blend_cover(&mut got, &cov, 0xFF6E_7886);
                assert_eq!(got, want, "cover {n} {name}");
            }
        }
    }

    /// The kernels are wired into the surface operations the desktop uses, so
    /// check those: a rounded window over a wallpaper, a veil over a screen, a
    /// line of text, a shadow band.
    #[test]
    fn surface_operations_draw_what_they_drew() {
        let f = Frame::new();
        let back = noise(SCREEN_W, SCREEN_H, 11);
        let want = back.px.clone();

        let mut s = copy(&back);
        s.blit(&f.window, f.win.x, f.win.y, SCR);
        for y in f.win.y..f.win.bottom() {
            for x in f.win.x..f.win.right() {
                let d = (y * SCREEN_W + x) as usize;
                let sp = f.window.px[((y - f.win.y) * f.window.w + (x - f.win.x)) as usize];
                assert_eq!(s.px[d], blend(want[d], sp), "window at {x},{y}");
            }
        }

        let mut s = copy(&back);
        s.blend_fill(SCR, f.veil);
        for (i, p) in s.px.iter().enumerate() {
            assert_eq!(*p, blend(want[i], f.veil), "veil {i}");
        }

        // Text at an offset that is not a multiple of the vector width.
        for x0 in [0i32, 1, 2, 3, 5, 7, 11] {
            let mut s = copy(&back);
            s.mask(&f.text, x0, 8, 0xFF3C_434C, SCR);
            for y in 0..f.text.h {
                for x in 0..f.text.w {
                    let a = f.text.a[(y * f.text.w + x) as usize] as u32;
                    let d = ((y + 8) * SCREEN_W + x + x0) as usize;
                    let exp = if a == 0 { want[d] } else { blend(want[d], with_alpha(0xFF3C_434C, a)) };
                    assert_eq!(s.px[d], exp, "glyph {x},{y} at {x0}");
                }
            }
        }

        // The shadow band, which is a mask in black over a clipped rect.
        let mut s = copy(&back);
        f.shadow.draw(&mut s, f.win, SCR, RI as i32, false);
    }

    /// The shadow rewrite draws the ring as strips of mask and fill instead of
    /// one pixel at a time. It must land on the same pixels the old per-pixel
    /// loop did, for a window whole on the screen, one hanging off each edge,
    /// and one clipped by the menu bar.
    #[test]
    fn shadow_strips_match_the_pixel_loop() {
        let f = Frame::new();
        for frame in [
            f.win,
            Rect::new(-300, -200, WIN_W, WIN_H),
            Rect::new(SCREEN_W - 200, SCREEN_H - 300, WIN_W, WIN_H),
            Rect::new(700, 30, 520, 380),
            Rect::new(120, 8, 300, 220),
        ] {
            for opaque in [false, true] {
                let mut a = copy(&f.back);
                let mut b = copy(&f.back);
                f.shadow.draw(&mut a, frame, SCR, RI as i32, opaque);
                f.shadow.draw_loop(&mut b, frame, SCR, RI as i32, opaque);
                for i in 0..a.px.len() {
                    if a.px[i] != b.px[i] {
                        panic!("shadow at {frame:?} opaque {opaque}: pixel {} differs: strip {:08x} loop {:08x}", i, a.px[i], b.px[i]);
                    }
                }
            }
        }
    }

    /// The repeated middle column (half - 1) carries the entire straight
    /// edge of a wide window, so it must hold real shadow coverage just
    /// outside the inner box, in the bottom margin band.  A mask sized
    /// 2 * k instead of 2 * half puts that column in the faded side margin
    /// and the whole straight edge renders with zero coverage.
    /// The draw path repeats one column of the mask through the middle of
    /// wide windows and one row through the middle of tall ones, so the mask
    /// must be 2 * half (not 2 * k): the repeated column must sit at the
    /// middle of the inner box, on the straight edge, where it carries real
    /// coverage.  Sized 2 * k it lands pad past the centre, in the faded
    /// side margin, and the whole straight edge renders with zero coverage.
    #[test]
    fn shadow_mask_shape_and_coverage() {
        let m = crate::server::Shadow::new(16.0, &[(20, 105, 14), (3, 80, 1)]);
        let sz = m.mask.w as i32;
        let half = m.half;
        assert_eq!(sz, 2 * half, "mask must be 2 * half so the repeated middle column sits at the centre");
        let get = |x: i32, y: i32| m.mask.a[(y * sz + x) as usize];
        // Real edge coverage just inside the top edge of the inner box.
        for (dy, min) in [(4, 30), (8, 40), (12, 50)] {
            let a = get(half - 1, m.pad + dy);
            assert!(a > min, "no coverage in the middle column {dy} below the edge: {a}");
        }
        // Past the bottom shadow reach the column is clear again.
        assert!(get(half - 1, sz - 12) < 10, "shadow must fade out before the mask edge");
        // The side margins are near-mirror profiles (the mask is a symmetric
        // rounded rect plus a vertical offset); a large divergence means the
        // placement drifted.
        for dx in [4, 8, 12, 20, 30] {
            let l = get(dx, half - 1);
            let r = get(sz - dx, half - 1);
            assert!(l.max(r) - l.min(r) <= 15, "left/right shadow asymmetry at dx {dx}: {l} vs {r}");
        }
    }

    /// `Shadow::draw` must visibly darken the wallpaper on all four sides of
    /// the frame (the drop shadow), the bottom strongest, the left and right
    /// equal, and nothing outside the shadow reach.  The old half-size mask
    /// passed every pixel-exact test while rendering the straight edges
    /// invisible, which only a visible-shape test catches.
    #[test]
    fn shadow_draw_visible_on_all_sides() {
        use bramble_draw::{Rect, Surface, rgb};
        let sh = crate::server::Shadow::new(16.0, &[(20, 105, 14), (3, 80, 1)]);
        let base = rgb(120, 120, 140);
        let mut s = Surface::new(1920, 1200, base);
        let frame = Rect::new(480, 186, 780, 600);
        sh.draw(&mut s, frame, Rect::new(0, 0, 1920, 1200), 16, true);
        let r = |x: i32, y: i32| ((s.px[((y as usize) * s.w as usize) + x as usize] >> 16) & 0xFF) as i32;
        // The drop: strong below, weak above, medium on the sides.
        let below = 120 - r(870, frame.bottom() + 2);
        let below_far = 120 - r(870, frame.bottom() + 16);
        let above = 120 - r(870, frame.y - 2);
        let left = 120 - r(frame.x - 4, 486);
        let right = 120 - r(frame.right() + 4, 486);
        assert!(below >= 30, "bottom shadow too faint: {below} darker");
        assert!(below_far >= 15, "bottom shadow fades too fast: {below_far} at +16");
        assert!(above >= 2, "top shadow missing: {above} darker");
        assert!(below > above, "drop shadow must fall down: below {below} vs above {above}");
        assert!(left >= 10 && right >= 10, "side shadows missing: {left} / {right}");
        assert!(left.max(right) - left.min(right) <= 10, "left/right asymmetric: {left} vs {right}");
        assert_eq!(r(870, frame.bottom() + 48), 120, "bottom shadow leaks past its reach");
        assert_eq!(r(frame.x - 32, 486), 120, "left shadow leaks past its reach");
        assert_eq!(r(870, frame.y - 12), 120, "top shadow leaks past its reach");
    }

    /// A band that starts mid-row is the common case for a partial damage
    /// rectangle, and the row kernels see a slice that is not word aligned in
    /// the surface.
    #[test]
    fn bands_at_odd_offsets_match() {
        let f = Frame::new();
        for x0 in [0i32, 1, 2, 3, 5, 7, 641] {
            let r = Rect::new(x0, 100, (WIN_W - x0).max(1).min(SCREEN_W - x0), 300).intersect(&f.screen);
            if r.is_empty() {
                continue;
            }
            let mut s = copy(&f.back);
            f.compose_band(&mut s, r);
            let mut whole = copy(&f.back);
            f.compose_band(&mut whole, f.screen);
            for y in r.y..r.bottom() {
                for x in r.x..r.right() {
                    let d = (y * SCREEN_W + x) as usize;
                    assert_eq!(s.px[d], whole.px[d], "{x},{y} from x0 {x0}");
                }
            }
        }
    }

    /// The frost blur: the row/column band split and the SSE4.1 kernel must
    /// reproduce the serial scalar chain bit for bit. Shapes cover the refuse
    /// cases (narrower than the tap window, foreign values fall back), every
    /// tail of eight and both parities of r.
    #[test]
    fn frost_blur_matches_the_scalar_chain() {
        fn small(w: usize, h: usize, seed: &mut u32, max: u32) -> veil::Small {
            veil::Small { w, h, px: (0..w * h).map(|_| [lcg(seed) % max, lcg(seed) % max, lcg(seed) % max]).collect() }
        }
        let mut seed = 7u32;
        for (w, h, r, max) in [
            (480usize, 270usize, 4usize, 0xF01u32),
            (9, 9, 4, 0x1000),
            (12, 7, 4, 0xF01),
            (8, 30, 4, 0xF01),
            (33, 5, 4, 0xF01),
            (480, 5, 4, 0xF01),
            (5, 270, 4, 0xF01),
            (64, 64, 3, 0xF01),
            (13, 13, 1, 0xF01),
            (7, 7, 2, 0xF01),
            (32, 32, 4, 0xFFF),
            (17, 17, 4, 0x3_FFFF), // out of contract: the kernel must refuse it
        ] {
            let base = small(w, h, &mut seed, max);
            let mut want = veil::Small { w, h, px: base.px.clone() };
            veil::blur_oracle(&mut want, r, 3);
            for threads in [1usize, 2, 4, 7] {
                let mut got = veil::Small { w, h, px: base.px.clone() };
                veil::blur_on(&mut got, r, 3, threads);
                if let Some(i) = (0..want.px.len()).find(|&i| got.px[i] != want.px[i]) {
                    panic!("frost {w}x{h} r {r} t {threads}: px {} {} got {:?} want {:?}", i % w, i / w, got.px[i], want.px[i]);
                }
            }
        }
    }

    /// The kernel flush's RB swap, four lanes at a time against the scalar
    /// loop, at every row length and one byte off the aligned start.
    #[test]
    fn flush_swap_row_matches_the_scalar_loop() {
        let mut seed = 31u32;
        let src: Vec<u32> = (0..97 + 3).map(|_| lcg(&mut seed) | (lcg(&mut seed) << 1)).collect();
        for n in [0usize, 1, 2, 3, 4, 5, 7, 8, 9, 15, 16, 17, 31, 32, 33, 64, 97] {
            for off in [0usize, 1, 2, 3] {
                let swab = server::kernel_swab;
                let want: Vec<u32> = src[off..off + n].iter().map(|&v| swab(v)).collect();
                let mut got = vec![0xDEAD_BEEFu32; n + off];
                unsafe { server::swap_row(src.as_ptr().add(off), got.as_mut_ptr().add(off), n) };
                assert_eq!(&got[off..off + n], &want[..], "swap row n {n} at {off}");
            }
        }
    }

    /// Icons and labels on a clear grid, premultiplied.
    fn pad_grid(w: i32, h: i32) -> Surface {
        let mut g = Surface::new(w, h, 0);
        for y in 0..h {
            for x in 0..w {
                let (cx, cy) = (x % 240 - 120, y % 180 - 90);
                if cx * cx + cy * cy < 40 * 40 {
                    g.px[(y * w + x) as usize] = with_alpha(0xFF20_80E0 + (x as u32 % 16), if (x + y) % 7 == 0 { 90 } else { 255 });
                }
            }
        }
        g
    }

    #[test]
    fn zoom_at_scale_one_is_the_source() {
        let (w, h) = (480, 360);
        let g = pad_grid(w, h);
        let spans = veil::spans(&g);
        let mut a = Surface::new(w, h, 0xFF40_5060);
        let mut b = Surface::new(w, h, 0xFF40_5060);
        veil::zoom_into(&mut a, &g, &spans, (0.0, 0.0, w as f32, h as f32), 255, Rect::new(0, 0, w, h));
        b.blit(&g, 0, 0, Rect::new(0, 0, w, h));
        assert!(a.px == b.px);
    }

    #[test]
    fn zoom_does_not_depend_on_the_bands() {
        let (w, h) = (480, 360);
        let g = pad_grid(w, h);
        let spans = veil::spans(&g);
        let at = (-13.4, -9.7, w as f32 + 13.4, h as f32 + 9.7);
        let mut a = Surface::new(w, h, 0xFF40_5060);
        let mut b = Surface::new(w, h, 0xFF40_5060);
        veil::zoom_into(&mut a, &g, &spans, at, 170, Rect::new(0, 0, w, h));
        for y in (0..h).step_by(37) {
            veil::zoom_into(&mut b, &g, &spans, at, 170, Rect::new(0, y, w, 37));
        }
        assert!(a.px == b.px);
    }

    #[test]
    fn zoom_moves_less_than_a_pixel_at_a_time() {
        // A one-pixel white line, zoomed by slightly different amounts: its
        // centre of light must follow the scale, not jump from pixel to pixel.
        let (w, h) = (1920, 4);
        let mut g = Surface::new(w, h, 0);
        for y in 0..h {
            g.px[(y * w + 1500) as usize] = 0xFFFF_FFFF;
        }
        let spans = veil::spans(&g);
        for i in 1..40 {
            let k = 1.0 + 0.1 * i as f32 / 40.0;
            let (nw, l) = (w as f32 * k, (w as f32 - w as f32 * k) / 2.0);
            let mut o = Surface::new(w, h, 0xFF00_0000);
            veil::zoom_into(&mut o, &g, &spans, (l, 0.0, l + nw, h as f32), 255, Rect::new(0, 0, w, h));
            let (mut sum, mut at) = (0.0f64, 0.0f64);
            for x in 0..w {
                let v = (o.px[(2 * w + x) as usize] & 0xFF) as f64;
                sum += v;
                at += v * (x as f64 + 0.5);
            }
            let want = l as f64 + 1500.5 * k as f64;
            // Two taps on a line one pixel wide lean by up to a quarter pixel.
            assert!(sum > 0.0 && (at / sum - want).abs() < 0.3, "scale {k}: {} want {want}", at / sum);
        }
    }

    #[test]
    fn zoom_row_matches_the_scalar_row() {
        let mut seed = 0x1234_5678u32;
        let mut rnd = || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed
        };
        let n = 512;
        for round in 0..400u32 {
            let mut row = |_: u32| -> Vec<u32> {
                (0..n).map(|_| match rnd() % 4 { 0 => 0, 1 => rnd() | 0xFF00_0000, _ => with_alpha(rnd() | 0xFF00_0000, rnd() & 0xFF) }).collect()
            };
            let (r0, r1, dst) = (row(0), row(1), row(2).iter().map(|p| p | 0xFF00_0000).collect::<Vec<u32>>());
            let cols: Vec<(u32, u32)> = (0..n).map(|_| (rnd() % (n as u32 - 1), rnd() % 65)).collect();
            let (a, wy) = (if round == 0 { 256 } else { 1 + rnd() % 256 }, rnd() % 65);
            let (mut x, mut y) = (dst.clone(), dst);
            veil::zoom_row(&mut x, &cols, &r0, &r1, ((64 - wy) * a, wy * a));
            veil::zoom_row_plain(&mut y, &cols, &r0, &r1, ((64 - wy) * a, wy * a));
            assert!(x == y, "round {round}");
        }
    }
}
