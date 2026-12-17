use alloc::vec::Vec;

use bramble_draw::{Rect, Surface, blend, with_alpha};

/// A buffer shared over the compose threads, as launchpad.rs uses for grow.
#[derive(Clone, Copy)]
struct SPtr<T>(*mut T);
unsafe impl<T> Send for SPtr<T> {}
unsafe impl<T> Sync for SPtr<T> {}

impl<T> SPtr<T> {
    #[inline]
    fn get(self) -> *mut T {
        self.0
    }
}

pub const SHRINK: usize = 4;
pub const RADIUS: usize = 4;
pub const PASSES: usize = 3;
pub const DARK: u32 = 140;
pub const OPEN_US: f32 = 280_000.0;
pub const CLOSE_US: f32 = 220_000.0;

const BAYER: [u32; 16] = [0, 8, 2, 10, 12, 4, 14, 6, 3, 11, 1, 9, 15, 7, 13, 5];

pub struct Small {
    pub w: usize,
    pub h: usize,
    pub px: Vec<[u32; 3]>,
}

pub fn shrink(src: &Surface) -> Small {
    let (sw, sh) = (src.w.max(1) as usize, src.h.max(1) as usize);
    let (w, h) = (sw.div_ceil(SHRINK), sh.div_ceil(SHRINK));
    let mut px = alloc::vec![[0u32; 3]; w * h];
    for (y, row) in px.chunks_mut(w).enumerate() {
        let (y0, y1) = (y * SHRINK, ((y + 1) * SHRINK).min(sh));
        for (x, out) in row.iter_mut().enumerate() {
            let (x0, x1) = (x * SHRINK, ((x + 1) * SHRINK).min(sw));
            let mut acc = [0u32; 3];
            for yy in y0..y1 {
                for &c in &src.px[yy * sw + x0..yy * sw + x1] {
                    acc[0] += (c >> 16) & 0xFF;
                    acc[1] += (c >> 8) & 0xFF;
                    acc[2] += c & 0xFF;
                }
            }
            let n = ((y1 - y0) * (x1 - x0)).max(1) as u32;
            *out = [(acc[0] << 4) / n, (acc[1] << 4) / n, (acc[2] << 4) / n];
        }
    }
    Small { w, h, px }
}

// The scalar frost chain. box_line is the oracle the vector kernel is held
// against; the band split changes the order lines are visited, never a value.
fn box_line(px: &mut [[u32; 3]], start: usize, stride: usize, n: usize, r: usize, tmp: &mut [[u32; 3]]) {
    let at = |i: isize| start + (i.clamp(0, n as isize - 1) as usize) * stride;
    let div = (2 * r + 1) as u32;
    let mut sum = [0u32; 3];
    for i in -(r as isize)..=(r as isize) {
        let p = px[at(i)];
        for c in 0..3 {
            sum[c] += p[c];
        }
    }
    for (i, t) in tmp.iter_mut().enumerate().take(n) {
        *t = [sum[0] / div, sum[1] / div, sum[2] / div];
        let (add, sub) = (px[at(i as isize + r as isize + 1)], px[at(i as isize - r as isize)]);
        for c in 0..3 {
            sum[c] = sum[c] + add[c] - sub[c];
        }
    }
    for (i, t) in tmp.iter().enumerate().take(n) {
        px[start + i * stride] = *t;
    }
}

/// The serial scalar chain, one core, the reference every split and the
/// vector kernel must reproduce bit for bit. The host tests use it.
#[cfg(test)]
pub(crate) fn blur_oracle(s: &mut Small, r: usize, passes: usize) {
    if s.w == 0 || s.h == 0 || r == 0 {
        return;
    }
    let mut tmp = alloc::vec![[0u32; 3]; s.w.max(s.h)];
    for _ in 0..passes {
        for y in 0..s.h {
            box_line(&mut s.px, y * s.w, 1, s.w, r, &mut tmp);
        }
        for x in 0..s.w {
            box_line(&mut s.px, x, s.w, s.h, r, &mut tmp);
        }
    }
}

pub fn blur(s: &mut Small, r: usize, passes: usize) {
    blur_on(s, r, passes, crate::pool::online())
}

/// The box chain over `threads` pool cores: the x pass banded by rows, the y
/// pass banded by columns. Lines are independent, so the split cannot move a
/// value; on x86 with SSE4.1 the vector kernel replaces the scalar chain when
/// it can prove it will produce it bit for bit.
pub fn blur_on(s: &mut Small, r: usize, passes: usize, threads: usize) {
    if s.w == 0 || s.h == 0 || r == 0 {
        return;
    }
    let threads = threads.clamp(1, crate::pool::online());
    #[cfg(all(target_arch = "x86_64", target_feature = "sse4.1"))]
    if frost::blur(s, r, passes, threads) {
        return;
    }
    let bands = threads.min(s.w.max(s.h));
    let m = s.w.max(s.h);
    let bufs: Vec<Vec<[u32; 3]>> = (0..bands).map(|_| alloc::vec![[0u32; 3]; m]).collect();
    let tmps: Vec<SPtr<[u32; 3]>> = bufs.iter().map(|t| SPtr(t.as_ptr() as *mut [u32; 3])).collect();
    let (px, (w, h)) = (SPtr(s.px.as_mut_ptr()), (s.w, s.h));
    for _ in 0..passes {
        crate::pool::parallel(bands, &|i| {
            let rows = h.div_ceil(bands);
            let (y0, y1) = ((i * rows).min(h), h.min((i + 1) * rows));
            let (tmp, block) = (unsafe { core::slice::from_raw_parts_mut(tmps[i].get(), m) }, unsafe { core::slice::from_raw_parts_mut(px.get().add(y0 * w), (y1 - y0) * w) });
            for row in block.chunks_mut(w) {
                box_line(row, 0, 1, w, r, tmp);
            }
        });
        crate::pool::parallel(bands, &|i| {
            let cols = w.div_ceil(bands).max(1);
            let (tmp, all) = (unsafe { core::slice::from_raw_parts_mut(tmps[i].get(), m) }, unsafe { core::slice::from_raw_parts_mut(px.get(), w * h) });
            for x in (i * cols).min(w)..w.min((i + 1) * cols) {
                box_line(all, x, w, h, r, tmp);
            }
        });
    }
}

#[cfg(all(target_arch = "x86_64", target_feature = "sse4.1"))]
mod frost {
    // The frost box chain as three u16 channel planes, eight pixels wide.
    // Bit-identical to box_line: channels at most 0xFFF (what shrink emits,
    // checked below) make a tap sum of at most 9 of them fit u16 without
    // carry, so the taps add in any order; the divide is a mulhi magic with
    // a one-step correction, exact on the whole range; edge clamps run the
    // scalar oracle verbatim. Anything it cannot prove (r > 4, foreign
    // values, a box narrower than the window) it refuses and blur_on falls
    // back to the scalar chain.
    use super::{Small, SPtr};
    use alloc::vec::Vec;
    use core::arch::x86_64::*;

    // floor(x/(2r+1)) = mulhi(x, MAGIC) corrected by at most one: the magic
    // rounds up, so q is f or f+1, and q*(2r+1) > x says which.
    const MAGIC: [i16; 5] = [0, 21846, 13108, 9363, 7282];

    // The two plane buffers, kept from one frosted frame to the next: the
    // animation runs this sixty times a second, and faulting in 3 MB of
    // fresh zeroed pages each time would be most of its cost. The window
    // server frosts on one thread; the lock only orders the hand-off.
    type Scratch = (usize, Vec<u16>, Vec<u16>);
    static SCRATCH: std::sync::Mutex<Option<Scratch>> = std::sync::Mutex::new(None);

    pub fn blur(s: &mut Small, r: usize, passes: usize, threads: usize) -> bool {
        if r == 0 || r > 4 || s.w < 2 * r + 1 || s.h < 2 * r + 1 {
            return false;
        }
        let (w, h) = (s.w, s.h);
        let n = 3 * w * h;
        let mut slot = SCRATCH.lock().unwrap_or_else(|e| e.into_inner());
        let (cap, a, b) = slot.get_or_insert((0, Vec::new(), Vec::new()));
        if *cap < n {
            *cap = n;
            *a = vec![0u16; n];
            *b = vec![0u16; n];
        }
        a.resize(n, 0);
        b.resize(n, 0);
        let (pa, pb) = (SPtr(a.as_mut_ptr()), SPtr(b.as_mut_ptr()));
        // The contract check rides along with the transpose: the or of every
        // channel over 0xFFF means foreign values, and the oracle stays.
        let or_all = core::sync::atomic::AtomicU32::new(0);
        to_planes(s, pa, threads, &or_all);
        let mut ok = true;
        if or_all.load(core::sync::atomic::Ordering::Relaxed) > 0xFFF {
            ok = false; // foreign values: the caller runs the oracle instead
        } else {
            let bands = threads.min(h).max(1);
            for _ in 0..passes {
                unsafe {
                    pass(pb, pa, w, h, r, false, bands);
                    pass(pa, pb, w, h, r, true, bands);
                }
            }
            from_planes(pa, s, threads);
        }
        ok
    }

    #[inline]
    unsafe fn div_q(x: __m128i, m: __m128i, dv: __m128i) -> __m128i {
        unsafe {
            let q = _mm_mulhi_epu16(x, m);
            let over = _mm_cmpgt_epi16(_mm_sub_epi16(_mm_mullo_epi16(q, dv), x), _mm_setzero_si128());
            _mm_sub_epi16(q, _mm_and_si128(over, _mm_set1_epi16(1)))
        }
    }

    // One box pass: bands of output rows, taps along x (vert false) or y
    // (vert true). Source and destination planes are distinct, so bands may
    // read across each other's rows freely. The r-wide edge columns run the
    // scalar oracle; the rest is eight pixels an add.
    unsafe fn pass(dst: SPtr<u16>, src: SPtr<u16>, w: usize, h: usize, r: usize, vert: bool, bands: usize) {
        let (n, d) = (w * h, (2 * r + 1) as u32);
        let (m, dv) = unsafe { (_mm_set1_epi16(MAGIC[r]), _mm_set1_epi16(2 * r as i16 + 1)) };
        crate::pool::parallel(bands, &|bi| unsafe {
            let rows = h.div_ceil(bands);
            let (y0, y1) = (bi * rows, h.min((bi + 1) * rows));
            let mut cl = [0usize; 9];
            for y in y0..y1 {
                // The x pass stays on the row it boxes; only the y pass clamps.
                for (t, slot) in cl[..=2 * r].iter_mut().enumerate() {
                    *slot = if vert { (y as isize + t as isize - r as isize).clamp(0, h as isize - 1) as usize } else { y };
                }
                for c in 0..3 {
                    let (sp, dp) = (src.get().add(c * n), dst.get().add(c * n + y * w));
                    let (x0, x1) = (if vert { 0 } else { r }, if vert { w } else { w - r });
                    let mut x = 0usize;
                    while x < x0.min(x1) {
                        *dp.add(x) = line_sum(sp, w, &cl, x, r, vert, d);
                        x += 1;
                    }
                    let head = x1 - (x1 - x0) % 8;
                    while x < head {
                        let mut s = _mm_setzero_si128();
                        for (t, &row) in cl[..=2 * r].iter().enumerate() {
                            let at = (row * w + x).wrapping_add_signed(if vert { 0 } else { t as isize - r as isize });
                            s = _mm_add_epi16(s, _mm_loadu_si128(sp.add(at) as *const __m128i));
                        }
                        _mm_storeu_si128(dp.add(x) as *mut __m128i, div_q(s, m, dv));
                        x += 8;
                    }
                    while x < x1.max(x0) {
                        *dp.add(x) = line_sum(sp, w, &cl, x, r, vert, d);
                        x += 1;
                    }
                    for x in x1.max(x0)..w {
                        *dp.add(x) = line_sum(sp, w, &cl, x, r, vert, d);
                    }
                }
            }
        });
    }

    // The oracle on one clamped pixel: same sum, same divide, no carry
    // because the taps are u16 added in a u32.
    #[inline]
    unsafe fn line_sum(sp: *const u16, w: usize, cl: &[usize; 9], x: usize, r: usize, vert: bool, d: u32) -> u16 {
        let mut sum = 0u32;
        for (t, &row) in cl[..2 * r + 1].iter().enumerate() {
            let xx = if vert { x } else { (x as isize + t as isize - r as isize).clamp(0, w as isize - 1) as usize };
            sum += unsafe { *sp.add(row * w + xx) } as u32;
        }
        (sum / d) as u16
    }

    fn split(n: usize, threads: usize, bi: usize) -> (usize, usize) {
        let part = n / threads.max(1);
        (bi * part, if bi + 1 == threads.max(1) { n } else { (bi + 1) * part })
    }

    fn to_planes(s: &Small, dst: SPtr<u16>, threads: usize, or_all: &core::sync::atomic::AtomicU32) {
        let n = s.w * s.h;
        let src = SPtr(s.px.as_ptr() as *mut u32);
        crate::pool::parallel(threads, &|bi| unsafe {
            let (i0, i1) = split(n, threads, bi);
            let mut or = 0u32;
            for i in i0..i1 {
                let v = src.get().add(i * 3);
                or |= *v | *v.add(1) | *v.add(2);
                *dst.get().add(i) = *v as u16;
                *dst.get().add(n + i) = *v.add(1) as u16;
                *dst.get().add(2 * n + i) = *v.add(2) as u16;
            }
            or_all.fetch_or(or, core::sync::atomic::Ordering::Relaxed);
        });
    }

    fn from_planes(src: SPtr<u16>, s: &mut Small, threads: usize) {
        let n = s.w * s.h;
        let dst = SPtr(s.px.as_mut_ptr() as *mut u32);
        crate::pool::parallel(threads, &|bi| unsafe {
            let (i0, i1) = split(n, threads, bi);
            for i in i0..i1 {
                let v = dst.get().add(i * 3);
                *v = *src.get().add(i) as u32;
                *v.add(1) = *src.get().add(n + i) as u32;
                *v.add(2) = *src.get().add(2 * n + i) as u32;
            }
        });
    }
}
pub fn grow_rows(s: &Small, w: i32, h: i32, dark: u32, out: &mut [u32], y0: i32, y1: i32) {
    if s.w == 0 || s.h == 0 || w <= 0 {
        return;
    }
    let fx = ((s.w as u64 - 1) << 16) / (w as u64 - 1).max(1);
    let fy = ((s.h as u64 - 1) << 16) / (h as u64 - 1).max(1);
    let mut row = alloc::vec![[0u32; 3]; s.w];
    for y in y0..y1 {
        let syf = y as u64 * fy;
        let sy = ((syf >> 16) as usize).min(s.h - 1);
        let sy2 = (sy + 1).min(s.h - 1);
        let ty = ((syf >> 8) & 0xFF) as u32;
        for (x, r) in row.iter_mut().enumerate() {
            let (a, b) = (s.px[sy * s.w + x], s.px[sy2 * s.w + x]);
            for c in 0..3 {
                r[c] = (a[c] * (256 - ty) + b[c] * ty) >> 8;
            }
        }
        let line = &mut out[((y - y0) * w) as usize..((y - y0 + 1) * w) as usize];
        let bay = &BAYER[(y as usize & 3) * 4..(y as usize & 3) * 4 + 4];
        for (x, p) in line.iter_mut().enumerate() {
            let sxf = x as u64 * fx;
            let sx = ((sxf >> 16) as usize).min(s.w - 1);
            let sx2 = (sx + 1).min(s.w - 1);
            let tx = ((sxf >> 8) & 0xFF) as u32;
            let (a, b) = (row[sx], row[sx2]);
            let d = bay[x & 3];
            let ch = |c: usize| ((((a[c] * (256 - tx) + b[c] * tx) >> 8) * dark + (d << 8)) >> 12).min(255);
            *p = 0xFF00_0000 | ch(0) << 16 | ch(1) << 8 | ch(2);
        }
    }
}

#[inline(always)]
fn mix(a: u32, b: u32, t: u32) -> u32 {
    let u = 256 - t;
    let rb = (((a & 0x00FF_00FF) * u + (b & 0x00FF_00FF) * t) >> 8) & 0x00FF_00FF;
    let g = (((a & 0x0000_FF00) * u + (b & 0x0000_FF00) * t) >> 8) & 0x0000_FF00;
    0xFF00_0000 | rb | g
}

pub fn mix_into(back: &mut Surface, a: &Surface, b: &Surface, t: u32, r: Rect) {
    let r = r.intersect(&back.bounds()).intersect(&a.bounds()).intersect(&b.bounds());
    if r.is_empty() {
        return;
    }
    let t = t.min(256);
    for y in r.y..r.bottom() {
        let d = (y * back.w + r.x) as usize;
        let sa = (y * a.w + r.x) as usize;
        let sb = (y * b.w + r.x) as usize;
        let n = r.w as usize;
        for ((o, &pa), &pb) in back.px[d..d + n].iter_mut().zip(&a.px[sa..sa + n]).zip(&b.px[sb..sb + n]) {
            *o = mix(pa, pb, t);
        }
    }
}

pub fn mix_line(back: &mut Surface, line: &[u32], t: u32, x: i32, y: i32) {
    let t = t.min(256);
    let d = (y * back.w + x) as usize;
    for (o, &p) in back.px[d..d + line.len()].iter_mut().zip(line) {
        *o = mix(*o, p, t);
    }
}

pub fn mix_over(back: &mut Surface, b: &Surface, t: u32, r: Rect) {
    let r = r.intersect(&back.bounds()).intersect(&b.bounds());
    if r.is_empty() {
        return;
    }
    let t = t.min(256);
    for y in r.y..r.bottom() {
        let d = (y * back.w + r.x) as usize;
        let sb = (y * b.w + r.x) as usize;
        let n = r.w as usize;
        for (o, &pb) in back.px[d..d + n].iter_mut().zip(&b.px[sb..sb + n]) {
            *o = mix(*o, pb, t);
        }
    }
}

pub fn spans(s: &Surface) -> Vec<(i32, i32)> {
    s.px.chunks_exact(s.w.max(1) as usize)
        .map(|row| match row.iter().position(|&p| p >> 24 != 0) {
            Some(a) => (a as i32, row.iter().rposition(|&p| p >> 24 != 0).map_or(a as i32, |b| b as i32) + 1),
            None => (0, 0),
        })
        .collect()
}

/// Where a pixel centre falls in the source, 16.16 fixed: the first of its two
/// samples and the weight of the second, of 64. Held at the edges by leaning
/// wholly on one sample, so the second is always inside (`n` is at least 2).
#[inline(always)]
fn tap(at: i64, n: i32) -> (u32, u32) {
    let last = n as i64 - 1;
    let i = at >> 16;
    if i < 0 {
        (0, 0)
    } else if i >= last {
        (last as u32 - 1, 64)
    } else {
        (i as u32, ((at >> 10) & 0x3F) as u32)
    }
}

/// One row of [`zoom_into`]: each output pixel from two samples of each of two
/// source rows. `down` is the weights of the rows times the opacity, 16384 in
/// all at full strength. The reference for the vector row below.
#[cfg_attr(all(target_arch = "x86_64", target_feature = "sse4.1"), allow(dead_code))]
pub fn zoom_row_plain(out: &mut [u32], cols: &[(u32, u32)], r0: &[u32], r1: &[u32], down: (u32, u32)) {
    for (o, &(sx, wx)) in out.iter_mut().zip(cols) {
        let sx = sx as usize;
        let (a, b, c, d) = (r0[sx], r0[sx + 1], r1[sx], r1[sx + 1]);
        if (a | b | c | d) >> 24 == 0 {
            continue;
        }
        let mut p = 0u32;
        for sh in [0, 8, 16, 24] {
            let ch = |v: u32| (v >> sh) & 0xFF;
            let up = ch(a) * (64 - wx) + ch(b) * wx;
            let lo = ch(c) * (64 - wx) + ch(d) * wx;
            p |= ((up * down.0 + lo * down.1) >> 20) << sh;
        }
        *o = blend(*o, p);
    }
}

/// The same row, four channels at a time, bit for bit.
#[cfg(all(target_arch = "x86_64", target_feature = "sse4.1"))]
pub fn zoom_row(out: &mut [u32], cols: &[(u32, u32)], r0: &[u32], r1: &[u32], down: (u32, u32)) {
    use core::arch::x86_64::*;
    let n = r0.len().min(r1.len());
    // Safety: SSE4.1 is in the build target, and every load is of the two
    // samples `sx` and `sx + 1`, checked against the shorter row.
    unsafe {
        let pairs = _mm_setr_epi8(0, 4, 1, 5, 2, 6, 3, 7, 8, 12, 9, 13, 10, 14, 11, 15);
        let down = _mm_set1_epi32((down.0 | down.1 << 16) as i32);
        let alphas = _mm_set1_epi32(0xFF00_0000u32 as i32);
        let (zero, full, half) = (_mm_setzero_si128(), _mm_set1_epi16(255), _mm_set1_epi16(128));
        for (o, &(sx, wx)) in out.iter_mut().zip(cols) {
            let sx = sx as usize;
            assert!(sx + 1 < n);
            let up = _mm_loadl_epi64(r0.as_ptr().add(sx).cast());
            let lo = _mm_loadl_epi64(r1.as_ptr().add(sx).cast());
            let four = _mm_unpacklo_epi64(up, lo);
            if _mm_testz_si128(four, alphas) != 0 {
                continue;
            }
            // Along the rows: upper row in the low half, lower row in the high.
            let across = _mm_set1_epi16((64 - wx | wx << 8) as i16);
            let rows = _mm_maddubs_epi16(_mm_shuffle_epi8(four, pairs), across);
            // Between the rows, opacity included.
            let sum = _mm_madd_epi16(_mm_unpacklo_epi16(rows, _mm_srli_si128::<8>(rows)), down);
            let p = _mm_packs_epi32(_mm_srli_epi32::<20>(sum), zero);
            // blend(): p + dst * (255 - alpha) / 255, with its rounding.
            let keep = _mm_sub_epi16(full, _mm_shufflelo_epi16::<0xFF>(p));
            let dst = _mm_unpacklo_epi8(_mm_cvtsi32_si128(*o as i32), zero);
            let m = _mm_add_epi16(_mm_mullo_epi16(dst, keep), half);
            let m = _mm_srli_epi16::<8>(_mm_add_epi16(m, _mm_srli_epi16::<8>(m)));
            *o = _mm_cvtsi128_si32(_mm_packus_epi16(_mm_add_epi16(p, m), zero)) as u32;
        }
    }
}

#[cfg(not(all(target_arch = "x86_64", target_feature = "sse4.1")))]
pub use zoom_row_plain as zoom_row;

/// `src` scaled into the rectangle, blended between its pixels. Nearest-pixel
/// sampling made the Launchpad's icons and labels crawl a whole pixel at a
/// time as they settled. Where nothing is drawn (most of the grid) the cost is
/// one test per pixel; at scale 1 the weights are zero and the source comes
/// out exact, so the last frame meets the still one.
pub fn zoom_into(back: &mut Surface, src: &Surface, spans: &[(i32, i32)], (l, t, rr, b): (f32, f32, f32, f32), alpha: u32, clip: Rect) {
    let (w, h) = (rr - l, b - t);
    if w < 1.0 || h < 1.0 || src.w < 2 || src.h < 2 || alpha == 0 {
        return;
    }
    let clip = clip.intersect(&back.bounds());
    let (y0, y1) = (clip.y.max(t as i32), clip.bottom().min((b + 0.999) as i32));
    let (x0, x1) = (clip.x.max(l as i32), clip.right().min((rr + 0.999) as i32));
    if x0 >= x1 || y0 >= y1 {
        return;
    }
    let one = 65536.0f64;
    let kx = src.w as f64 / w as f64;
    let step = (kx * one) as i64;
    let first = (((x0 as f64 + 0.5 - l as f64) * kx - 0.5) * one) as i64;
    let cols: Vec<(u32, u32)> = (0..(x1 - x0) as i64).map(|i| tap(first + i * step, src.w)).collect();
    let ky = src.h as f64 / h as f64;
    // Of 256, so that full strength leaves a pixel as it is.
    let a = alpha.min(255);
    let a = a + (a >> 7);
    let sw = src.w as usize;
    for y in y0..y1 {
        let (sy, wy) = tap((((y as f64 + 0.5 - t as f64) * ky - 0.5) * one) as i64, src.h);
        let sy = sy as usize;
        let span = |r: usize| spans.get(r).copied().unwrap_or((0, src.w));
        let (p, q) = (span(sy), span(sy + 1));
        let (s0, s1) = match (p.0 < p.1, q.0 < q.1) {
            (true, true) => (p.0.min(q.0), p.1.max(q.1)),
            (true, false) => p,
            (false, true) => q,
            (false, false) => continue,
        };
        let from = ((l as f64 + s0 as f64 / kx) as i32 - 2).clamp(x0, x1);
        let to = ((l as f64 + s1 as f64 / kx) as i32 + 3).clamp(x0, x1);
        let d = (y * back.w) as usize;
        zoom_row(
            &mut back.px[d + from as usize..d + to as usize],
            &cols[(from - x0) as usize..(to - x0) as usize],
            &src.px[sy * sw..(sy + 1) * sw],
            &src.px[(sy + 1) * sw..(sy + 2) * sw],
            ((64 - wy) * a, wy * a),
        );
    }
}

pub fn scaled_into(back: &mut Surface, src: &Surface, (l, t, rr, b): (f32, f32, f32, f32), alpha: u32, clip: Rect) {
    let (w, h) = (rr - l, b - t);
    if w < 1.0 || h < 1.0 || src.w <= 0 || src.h <= 0 || alpha == 0 {
        return;
    }
    let clip = clip.intersect(&back.bounds());
    let (y0, y1) = (clip.y.max(t as i32), clip.bottom().min((b + 0.999) as i32));
    let (x0, x1) = (clip.x.max(l as i32), clip.right().min((rr + 0.999) as i32));
    if x0 >= x1 || y0 >= y1 {
        return;
    }
    let (sxs, sys) = (src.w as f32 / w, src.h as f32 / h);
    let a = alpha.min(255);
    for y in y0..y1 {
        let sy = (((y as f32 + 0.5 - t) * sys) as i32).clamp(0, src.h - 1);
        let srow = (sy * src.w) as usize;
        let drow = (y * back.w) as usize;
        for x in x0..x1 {
            let sx = (((x as f32 + 0.5 - l) * sxs) as i32).clamp(0, src.w - 1);
            let p = src.px[srow + sx as usize];
            if p >> 24 == 0 {
                continue;
            }
            let i = drow + x as usize;
            back.px[i] = blend(back.px[i], if a == 255 { p } else { with_alpha(p, a) });
        }
    }
}

pub fn ease(p: f32) -> f32 {
    let q = 1.0 - p.clamp(0.0, 1.0);
    1.0 - q * q * q
}

pub fn lerp_rect(a: Rect, b: Rect, t: f32) -> (f32, f32, f32, f32) {
    let f = |x: i32, y: i32| x as f32 + (y - x) as f32 * t;
    (f(a.x, b.x), f(a.y, b.y), f(a.right(), b.right()), f(a.bottom(), b.bottom()))
}
