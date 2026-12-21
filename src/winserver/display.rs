use alloc::rc::Rc;
use alloc::vec::Vec;

use super::check::{self, Buffer, Placed};
use crate::framebuffer::Framebuffer;
use crate::gfx::Rect;
use super::vnc;
use super::ENODEV;
use crate::syscall::{EFAULT, EINVAL, ENOMEM, EPERM};
use crate::task::{Object, Task};
use crate::{cursor, gpu};

const PROT_RW: u64 = 3;
const MAP_SHARED: u64 = 1;
const RECT_BYTES: usize = 16;
const RECTS_MAX: usize = 256;

struct Owned {
    info: Buffer,
    object: Rc<Object>,
}

#[derive(Default)]
pub struct Display {
    owned: Vec<Owned>,
    shown: Vec<Rc<Object>>,
    retired: Vec<(u64, Rc<Object>)>,
    next: u32,
    backing: Option<u32>,
    planes: Vec<Rect>,
    #[cfg(feature = "gpu-sim")]
    checks: u32,
    #[cfg(feature = "gpu-sim")]
    reports: u32,
}

struct Blit {
    src: usize,
    stride: usize,
    dst: usize,
    pitch: usize,
    swap: bool,
}

impl Blit {
    fn rows(&self, r: Rect) {
        for y in r.y..r.bottom() {
            let src = (self.src + y as usize * self.stride + r.x as usize * 4) as *const u32;
            let dst = (self.dst + y as usize * self.pitch + r.x as usize * 4) as *mut u32;
            if self.swap {
                swap_row(src, dst, r.w as usize);
            } else {
                unsafe { core::ptr::copy_nonoverlapping(src, dst, r.w as usize) };
            }
        }
    }
}

// The RB swap of one row. Where the hardware lets the scanout read our byte
// order the swap never runs; where it does not, four pixels go through one
// pshufb instead of four multiply-shift chains.
#[cfg(all(target_arch = "x86_64", target_feature = "sse4.1"))]
fn swap_row(src: *const u32, dst: *mut u32, n: usize) {
    use core::arch::x86_64::*;
    unsafe {
        let map = _mm_setr_epi8(2, 1, 0, -128, 6, 5, 4, -128, 10, 9, 8, -128, 14, 13, 12, -128);
        let mut i = 0;
        while i + 4 <= n {
            let v = _mm_shuffle_epi8(_mm_loadu_si128(src.add(i) as *const __m128i), map);
            (dst.add(i).write_volatile(_mm_cvtsi128_si32(v) as u32));
            (dst.add(i + 1).write_volatile(_mm_extract_epi32(v, 1) as u32));
            (dst.add(i + 2).write_volatile(_mm_extract_epi32(v, 2) as u32));
            (dst.add(i + 3).write_volatile(_mm_extract_epi32(v, 3) as u32));
            i += 4;
        }
        while i < n {
            let p = src.add(i).read();
            dst.add(i).write_volatile((p & 0x0000_FF00) | (p >> 16 & 0xFF) | (p & 0xFF) << 16);
            i += 1;
        }
    }
}

#[cfg(not(all(target_arch = "x86_64", target_feature = "sse4.1")))]
fn swap_row(src: *const u32, dst: *mut u32, n: usize) {
    for i in 0..n {
        let p = unsafe { src.add(i).read() };
        unsafe { dst.add(i).write_volatile((p & 0x0000_FF00) | (p >> 16 & 0xFF) | (p & 0xFF) << 16) };
    }
}

/// One band of the shadow surface into the framebuffer. `copy_rects` already
/// splits damage over the online cores; this gives the same split to the
/// whole-screen path, and it stays serial while the cores are not up yet.
pub fn blit(src: usize, stride: usize, fb: &Framebuffer, r: Rect) {
    let blit = Blit { src, stride, dst: fb.base, pitch: fb.pitch as usize, swap: fb.swap_rb };
    let jobs = bands(&[r], crate::smp::online());
    crate::smp::parallel(jobs.len(), &|i| blit.rows(jobs[i]));
}

fn bands(rects: &[Rect], cores: usize) -> Vec<Rect> {
    const PIECE: i32 = 24_000;
    if cores <= 1 {
        return rects.to_vec();
    }
    let mut out = Vec::new();
    for r in rects {
        let pieces = ((r.w * r.h) / PIECE).clamp(1, cores as i32 * 3).min(r.h.max(1));
        let mut y = r.y;
        for k in 0..pieces {
            let end = r.y + r.h * (k + 1) / pieces;
            if end > y {
                out.push(Rect::new(r.x, y, r.w, end - y));
            }
            y = end;
        }
    }
    out
}

impl Display {
    pub fn buffers(&self) -> Vec<Buffer> {
        self.owned.iter().map(|o| o.info).collect()
    }

    pub fn create(&mut self, task: &mut Task, w: u64, h: u64, id_at: u64) -> i64 {
        if w > check::SIDE_MAX as u64 || h > check::SIDE_MAX as u64 {
            return EINVAL;
        }
        let id = self.next.wrapping_add(1).max(1);
        let Some(info0) = check::buffer(id, 0, w as u32, h as u32, 0) else { return EINVAL };
        let size = info0.bytes() as u64;
        if size.next_multiple_of(4096) > task.room() {
            return ENOMEM;
        }
        let Some(object) = Object::contiguous(size) else { return ENOMEM };
        let info = check::buffer(id, 0, w as u32, h as u32, object.key()).unwrap();
        let Some(base) = object.base() else { return ENOMEM };
        let Ok(at) = task.map_object(0, size, PROT_RW, MAP_SHARED, (object.clone(), 0, true)) else { return ENOMEM };
        task.lock(at, size.next_multiple_of(4096), true, true);
        if !task.write(id_at, &id.to_le_bytes()) {
            let _ = task.munmap(at, size);
            return EFAULT;
        }
        self.next = id;
        self.owned.push(Owned { info: Buffer { base: base as usize, ..info }, object });
        at as i64
    }

    pub fn free(&mut self, id: u32) -> i64 {
        let Some(i) = self.owned.iter().position(|o| o.info.id == id) else { return EINVAL };
        let o = self.owned.swap_remove(i);
        if self.backing == Some(id) {
            self.backing = None;
            cursor::set_backing(None);
        }
        self.retired.push((gpu::made() + 1, o.object));
        self.prune();
        0
    }

    fn prune(&mut self) {
        match gpu::live() {
            Ok(live) => self.retired.retain(|(after, _)| *after > live),
            Err(_) => self.retired.clear(),
        }
    }

    pub fn live(&mut self) -> i64 {
        self.prune();
        gpu::live().map_or(ENODEV, |n| n as i64)
    }

    pub fn flush(&mut self, task: &Task, id: u32, rects_at: u64, n: u64) -> i64 {
        let Some(fb) = gpu::framebuffer() else { return ENODEV };
        let Some(o) = self.owned.iter().find(|o| o.info.id == id) else { return EPERM };
        let b = o.info;
        if b.w < fb.width || b.h < fb.height || n as usize > RECTS_MAX {
            return EINVAL;
        }
        let Some(raw) = task.read(rects_at, n * RECT_BYTES as u64) else { return EFAULT };
        let word = |c: &[u8], i: usize| i32::from_le_bytes([c[i], c[i + 1], c[i + 2], c[i + 3]]);
        let rects: Vec<(i32, i32, i32, i32)> = raw
            .as_chunks::<RECT_BYTES>()
            .0
            .iter()
            .filter_map(|c| check::flush_rect(&b, (fb.width, fb.height), (word(c, 0), word(c, 4), word(c, 8), word(c, 12))))
            .collect();
        if self.backing != Some(id) {
            self.backing = Some(id);
            cursor::set_backing(Some((b.base, b.stride)));
            if !gpu::active() {
                self.retired.clear();
            }
        }
        let target = gpu::base().unwrap_or(fb.base);
        // Timed before the copy, for the Intel display trial's report, which sets its
        // own cost against the cost of this same copy.  One `rdtsc` pair; the frame it
        // times is already doing thousands of them worth of work.
        #[cfg(feature = "wyse")]
        let began = crate::timer::now();
        copy_rects(&b, &fb, target, &rects);
        // The trial, when one is running, is told the boxes this frame changed: they
        // are what its second picture has missed.  One load for everyone else.
        #[cfg(feature = "wyse")]
        if crate::igd::kern::watching(target) {
            // The trial copies the same boxes again, out of the same cached client
            // buffers the compositor just read from — not out of the framebuffer, which
            // is write-combining and costs a memory operation for every load — and the
            // time this copy took goes in the report next to the trial's own.
            crate::igd::kern::frame(target, b.base, b.stride, &rects, crate::timer::ticks_to_us(crate::timer::now().wrapping_sub(began)));
        }
        #[cfg(feature = "gpu-sim")]
        if gpu::active() {
            let list: Vec<Rect> = rects.iter().map(|r| Rect::new(r.0, r.1, r.2, r.3)).collect();
            gpu::scanout(&list);
        }
        // Screen Sharing reads the same picture out of the same buffers: the
        // damage is this list and the backing is the whole composited screen.
        vnc::frame_cpu(&b, &rects, fb.width, fb.height);
        rects.len() as i64
    }

    pub fn show(&mut self, task: &Task, at: u64, n: u64) -> i64 {
        if !gpu::active() {
            return ENODEV;
        }
        if n as usize > gpu::MAX_PLANES {
            return EINVAL;
        }
        let Some(raw) = task.read(at, n * check::ENTRY as u64) else { return EFAULT };
        let owned = self.buffers();
        let placed = match check::plan(&owned, &raw, n as usize, gpu::MAX_PLANES - 1) {
            Ok(p) => p,
            Err(why) => {
                crate::println!("windowserver: refused a plane list: {why:?}");
                return EPERM;
            }
        };
        for p in placed.iter().filter(|p| p.fresh) {
            gpu::clean(p.addr, p.len);
        }
        let planes: Vec<gpu::Plane> = placed.iter().map(plane).collect();
        let seq = match gpu::show(&planes) {
            Ok(seq) => seq,
            Err(why) => {
                crate::println!("windowserver: the display engine refused the planes: {why}");
                return EINVAL;
            }
        };
        // Screen Sharing blends the same planes itself.
        if let Some(fb) = gpu::framebuffer() {
            vnc::frame_gpu(&placed, &owned, fb.width, fb.height);
        }
        let keep: Vec<Rc<Object>> = placed.iter().filter_map(|p| self.owned.iter().find(|o| o.info.id == p.buffer)).map(|o| o.object.clone()).collect();
        let old = core::mem::replace(&mut self.shown, keep);
        self.retired.extend(old.into_iter().map(|o| (seq, o)));
        self.prune();
        let now: Vec<Rect> = placed.iter().map(|p| Rect::new(p.x, p.y, p.w, p.h)).collect();
        #[cfg(feature = "gpu-sim")]
        {
            let mut all = core::mem::take(&mut self.planes);
            all.extend(now.iter().copied());
            gpu::scanout(&all);
        }
        self.planes = now;
        seq as i64
    }

    /// The buffer's object, for a screen-sharing daemon that maps it to read.
    pub fn buffer_object(&self, id: u32) -> Option<(Buffer, Rc<Object>)> {
        self.owned.iter().find(|o| o.info.id == id).map(|o| (o.info.clone(), o.object.clone()))
    }

    pub fn orphan(&mut self) {
        let after = gpu::made() + 1;
        let old: Vec<(u64, Rc<Object>)> = self.owned.drain(..).map(|o| (after, o.object)).collect();
        self.retired.extend(old);
    }

    pub fn release(&mut self) {
        if gpu::active() {
            let _ = gpu::show(&[]);
            let _ = gpu::wait();
            #[cfg(feature = "gpu-sim")]
            gpu::scanout(&self.planes);
        }
        self.planes.clear();
        self.shown.clear();
        self.retired.clear();
        self.owned.clear();
        self.backing = None;
        cursor::set_backing(None);
    }

    #[cfg(feature = "gpu-sim")]
    pub fn sim_check(&mut self, id: u32) -> i64 {
        let Some(fb) = gpu::framebuffer() else { return ENODEV };
        let Some(o) = self.owned.iter().find(|o| o.info.id == id) else { return EPERM };
        let b = o.info;
        if !gpu::active() || b.w < fb.width || b.h < fb.height {
            return EINVAL;
        }
        let (w, h) = (fb.width as i32, fb.height as i32);
        gpu::scanout(&[Rect::new(0, 0, w, h)]);
        let mut want: Vec<u32> = Vec::with_capacity((w * h) as usize);
        for y in 0..h {
            let row = (b.base + y as usize * b.stride) as *const u32;
            want.extend((0..w).map(|x| unsafe { row.add(x as usize).read() }));
        }
        cursor::draw_over(&mut want, w, h);
        let mut bad = 0u64;
        let mut first = None;
        let mut area = Rect::default();
        for y in 0..h {
            let row = (fb.base + y as usize * fb.pitch as usize) as *const u32;
            for x in 0..w {
                let got = unsafe { row.add(x as usize).read_volatile() };
                let got = if fb.swap_rb { (got & 0xFF00_FF00) | ((got >> 16) & 0xFF) | ((got & 0xFF) << 16) } else { got };
                let want = want[(y * w + x) as usize];
                if (0..3).any(|c| ((got >> (8 * c)) & 0xFF).abs_diff((want >> (8 * c)) & 0xFF) > 4) {
                    bad += 1;
                    first.get_or_insert((x, y, got & 0xFF_FFFF, want & 0xFF_FFFF));
                    area = if area.is_empty() { Rect::new(x, y, 1, 1) } else { area.union(&Rect::new(x, y, 1, 1)) };
                }
            }
        }
        self.checks += 1;
        if let Some((x, y, got, want)) = first {
            if self.reports < 20 {
                self.reports += 1;
                crate::println!("gpu: sim mismatch at {x},{y}: planes #{got:06X}, CPU #{want:06X} ({bad} pixels in {},{} {}x{}; {} planes)", area.x, area.y, area.w, area.h, self.planes.len());
            }
            return 1;
        }
        if self.checks == 1 || self.checks.is_power_of_two() {
            crate::println!("gpu: sim check {} matched the CPU compositor with {} planes", self.checks, self.planes.len() + usize::from(cursor::shown()));
        }
        0
    }
}

fn plane(p: &Placed) -> gpu::Plane {
    gpu::Plane { addr: p.addr, stride: p.stride, x: p.x, y: p.y, w: p.w, h: p.h, opaque: p.opaque, alpha: p.alpha }
}

fn copy_rects(b: &Buffer, fb: &Framebuffer, target: usize, rects: &[(i32, i32, i32, i32)]) {
    if rects.is_empty() {
        return;
    }
    let blit = Blit { src: b.base, stride: b.stride, dst: target, pitch: fb.pitch as usize, swap: fb.swap_rb };
    let list: Vec<Rect> = rects.iter().map(|r| Rect::new(r.0, r.1, r.2, r.3)).collect();
    let jobs = bands(&list, crate::smp::online());
    cursor::begin();
    crate::smp::parallel(jobs.len(), &|i| blit.rows(jobs[i]));
    cursor::end();
}

unsafe impl Sync for Blit {}
