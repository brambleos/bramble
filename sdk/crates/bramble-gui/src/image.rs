use alloc::boxed::Box;
use alloc::vec::Vec;

#[path = "bmp.rs"]
mod bmp;
#[path = "gif.rs"]
mod gif;
#[path = "inflate.rs"]
mod inflate;
#[path = "jpeg.rs"]
mod jpeg;
#[path = "png.rs"]
mod png;

pub const MAX_SIDE: u32 = 16384;
pub const MAX_PIXELS: u64 = 100_000_000;

pub struct Image {
    pub w: u32,
    pub h: u32,
    pub px: Vec<u32>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Format {
    Png,
    Jpeg,
    Bmp,
    Gif,
}

impl Format {
    pub fn name(self) -> &'static str {
        match self {
            Format::Png => "PNG",
            Format::Jpeg => "JPEG",
            Format::Bmp => "BMP",
            Format::Gif => "GIF",
        }
    }
}

fn sniff(d: &[u8]) -> Option<Format> {
    if d.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some(Format::Png)
    } else if d.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some(Format::Jpeg)
    } else if d.starts_with(b"BM") {
        Some(Format::Bmp)
    } else if d.starts_with(b"GIF87a") || d.starts_with(b"GIF89a") {
        Some(Format::Gif)
    } else {
        None
    }
}

pub fn preview(data: &[u8], want_w: u32, want_h: u32) -> Option<Image> {
    let (small, orient) = jpeg::exif_preview(data)?;
    let (w, h) = jpeg::probe(small)?;
    if w.max(h) < want_w.max(want_h) {
        return None;
    }
    let img = jpeg::decode(small, 0, 0).ok()?;
    Some(jpeg::reorient(img, orient))
}

pub fn probe(data: &[u8]) -> Option<(Format, u32, u32)> {
    let f = sniff(data)?;
    let (w, h) = match f {
        Format::Png => png::probe(data),
        Format::Jpeg => jpeg::probe(data),
        Format::Bmp => bmp::probe(data),
        Format::Gif => gif::probe(data),
    }?;
    (w > 0 && h > 0).then_some((f, w, h))
}

pub fn decode(data: &[u8], want_w: u32, want_h: u32) -> Result<Image, &'static str> {
    match sniff(data).ok_or("unknown image format")? {
        Format::Png => png::decode(data, want_w, want_h),
        Format::Jpeg => jpeg::decode(data, want_w, want_h),
        Format::Bmp => bmp::decode(data, want_w, want_h),
        Format::Gif => gif::decode(data, want_w, want_h),
    }
}

pub use gif::{Player, Step, animate};

pub(crate) fn check(w: u32, h: u32) -> Result<(), &'static str> {
    if w == 0 || h == 0 {
        return Err("empty image");
    }
    if w > MAX_SIDE || h > MAX_SIDE || w as u64 * h as u64 > MAX_PIXELS {
        return Err("image too large");
    }
    Ok(())
}

pub(crate) fn shift(w: u32, h: u32, want_w: u32, want_h: u32) -> u32 {
    if want_w == 0 && want_h == 0 {
        return 0;
    }
    (1..=3).rev().find(|&k| w.div_ceil(1 << k) >= want_w && h.div_ceil(1 << k) >= want_h).unwrap_or(0)
}

pub(crate) fn buffer<T: Copy>(n: usize, v: T) -> Result<Vec<T>, &'static str> {
    let mut b = Vec::new();
    b.try_reserve_exact(n).map_err(|_| "out of memory")?;
    b.resize(n, v);
    Ok(b)
}

pub(crate) fn table<T: Copy, const N: usize>(v: T) -> Result<Box<[T; N]>, &'static str> {
    buffer(N, v)?.into_boxed_slice().try_into().map_err(|_| "out of memory")
}

pub(crate) fn premul(r: u8, g: u8, b: u8, a: u8) -> u32 {
    match a {
        255 => 0xFF00_0000 | (r as u32) << 16 | (g as u32) << 8 | b as u32,
        0 => 0,
        _ => rgba(r, g, b, a),
    }
}

fn div255(v: u32) -> u32 {
    let t = v + 128;
    (t + (t >> 8)) >> 8
}

pub fn rgba(r: u8, g: u8, b: u8, a: u8) -> u32 {
    let m = |c: u8| div255(c as u32 * a as u32);
    (a as u32) << 24 | m(r) << 16 | m(g) << 8 | m(b)
}

fn avg(rb: u32, ag: u32, n: u32) -> u32 {
    let h = n / 2;
    let f = |s: u32| (s + h) / n;
    f(ag >> 16) << 24 | f(rb >> 16) << 16 | f(ag & 0xFFFF) << 8 | f(rb & 0xFFFF)
}

fn avg_shift(rb: u32, ag: u32, s: u32) -> u32 {
    let h = (1 << s) >> 1;
    let rb = ((rb + (h << 16 | h)) >> s) & 0x00FF_00FF;
    let ag = ((ag + (h << 16 | h)) >> s) & 0x00FF_00FF;
    ag << 8 | rb
}

fn average(acc: &[u32], out: &mut [u32], w: usize, bh: usize, k: u32) {
    let n = 1usize << k;
    let full = bh == n;
    for (i, (o, a)) in out.iter_mut().zip(acc.as_chunks::<2>().0).enumerate() {
        let bw = n.min(w - (i << k));
        *o = if full && bw == n { avg_shift(a[0], a[1], 2 * k) } else { avg(a[0], a[1], (bw * bh) as u32) };
    }
}

pub(crate) struct Shrink {
    w: usize,
    h: usize,
    k: u32,
    ow: usize,
    oh: usize,
    out: Vec<u32>,
    acc: Vec<u32>,
    tmp: Vec<u32>,
    full: bool,
    block: usize,
    rows: usize,
}

impl Shrink {
    pub fn new(w: u32, h: u32, k: u32, full: bool) -> Result<Shrink, &'static str> {
        let (w, h) = (w as usize, h as usize);
        let (ow, oh) = (w.div_ceil(1 << k), h.div_ceil(1 << k));
        let (out, acc) = match (k, full) {
            (0, _) => (buffer(w * h, 0)?, Vec::new()),
            (_, true) => (Vec::new(), buffer(2 * ow * oh, 0)?),
            _ => (buffer(ow * oh, 0)?, buffer(2 * ow, 0)?),
        };
        let tmp = if full { Vec::new() } else { buffer(w, 0)? };
        Ok(Shrink { w, h, k, ow, oh, out, acc, tmp, full, block: usize::MAX, rows: 0 })
    }

    pub fn line(&mut self, y: usize) -> &mut [u32] {
        if self.k == 0 && !self.full && y < self.h {
            let w = self.w;
            if let Some(row) = self.out.get_mut(y * w..(y + 1) * w) {
                return row;
            }
        }
        &mut self.tmp
    }

    pub fn commit(&mut self, y: usize) {
        if self.k == 0 || self.full || y >= self.h {
            return;
        }
        let by = y >> self.k;
        if by != self.block {
            self.block = by;
            self.rows = 0;
            self.acc.fill(0);
        }
        let n = 1 << self.k;
        for (a, c) in self.acc.as_chunks_mut::<2>().0.iter_mut().zip(self.tmp.chunks(n)) {
            let (mut rb, mut ag) = (a[0], a[1]);
            for &p in c {
                rb = rb.wrapping_add(p & 0x00FF_00FF);
                ag = ag.wrapping_add((p >> 8) & 0x00FF_00FF);
            }
            a[0] = rb;
            a[1] = ag;
        }
        self.rows += 1;
        let bh = n.min(self.h - (by << self.k));
        if self.rows == bh {
            let ow = self.ow;
            if let Some(row) = self.out.get_mut(by * ow..(by + 1) * ow) {
                average(&self.acc, row, self.w, bh, self.k);
            }
        }
    }

    pub fn put(&mut self, x: usize, y: usize, p: u32) {
        if x >= self.w || y >= self.h {
            return;
        }
        if self.k == 0 {
            if let Some(o) = self.out.get_mut(y * self.w + x) {
                *o = p;
            }
            return;
        }
        let i = 2 * ((y >> self.k) * self.ow + (x >> self.k));
        if let Some(a) = self.acc.get_mut(i..i + 2) {
            a[0] = a[0].wrapping_add(p & 0x00FF_00FF);
            a[1] = a[1].wrapping_add((p >> 8) & 0x00FF_00FF);
        }
    }

    pub fn finish(mut self) -> Image {
        if self.k > 0 && self.full {
            let n = 1usize << self.k;
            let mut i = 0;
            for by in 0..self.oh {
                let bh = n.min(self.h - (by << self.k));
                for bx in 0..self.ow {
                    let bw = n.min(self.w - (bx << self.k));
                    let (rb, ag) = (self.acc[2 * i], self.acc[2 * i + 1]);
                    self.acc[i] = avg(rb, ag, (bw * bh) as u32);
                    i += 1;
                }
            }
            self.acc.truncate(i);
            self.acc.shrink_to_fit();
            self.out = core::mem::take(&mut self.acc);
        }
        Image { w: self.ow as u32, h: self.oh as u32, px: self.out }
    }
}

const ONE: u32 = 1 << 14;

struct Axis {
    first: Vec<u32>,
    off: Vec<u32>,
    wt: Vec<u16>,
    taps: usize,
}

impl Axis {
    fn new(src: u32, dst: u32) -> Option<Axis> {
        let mut a = Axis { first: buffer(dst as usize, 0).ok()?, off: buffer(dst as usize + 1, 0).ok()?, wt: Vec::new(), taps: 1 };
        let per = if src > dst { (src / dst + 2) as usize } else { 2 };
        a.wt.try_reserve_exact(per * dst as usize).ok()?;
        let (s, d) = (src as u64, dst as u64);
        for i in 0..dst as usize {
            let start = a.wt.len();
            if src > dst {
                let lo = i as u64 * s;
                let hi = lo + s;
                let (j0, j1) = (lo / d, hi.div_ceil(d));
                let mut sum = 0;
                let mut best = start;
                for j in j0..j1 {
                    let span = hi.min((j + 1) * d) - lo.max(j * d);
                    let w = (span * ONE as u64 / s) as u16;
                    if a.wt.len() > start && w > a.wt[best] {
                        best = a.wt.len();
                    }
                    sum += w as u32;
                    a.wt.push(w);
                }
                if let Some(w) = a.wt.get_mut(best) {
                    *w += (ONE - sum.min(ONE)) as u16;
                }
                a.first[i] = j0 as u32;
            } else if src == dst {
                a.first[i] = i as u32;
                a.wt.push(ONE as u16);
            } else {
                let num = (2 * i as i64 + 1) * s as i64 - d as i64;
                let den = 2 * d as i64;
                let (mut j, mut f) = if num <= 0 { (0, 0) } else { (num / den, ((num % den) * ONE as i64 / den) as u32) };
                if j >= s as i64 - 1 {
                    j = s as i64 - 1;
                    f = 0;
                }
                a.first[i] = j as u32;
                a.wt.push((ONE - f) as u16);
                if f > 0 {
                    a.wt.push(f as u16);
                }
            }
            a.taps = a.taps.max(a.wt.len() - start);
            a.off[i + 1] = a.wt.len() as u32;
        }
        Some(a)
    }

    fn taps(&self, i: usize) -> (usize, &[u16]) {
        let (a, b) = (self.off[i] as usize, self.off[i + 1] as usize);
        (self.first[i] as usize, self.wt.get(a..b).unwrap_or(&[]))
    }
}

fn hpass(ax: &Axis, src: &[u32], out: &mut [u32]) {
    for (i, o) in out.iter_mut().enumerate() {
        let (f, wt) = ax.taps(i);
        let (mut a, mut r, mut g, mut b) = (ONE / 2, ONE / 2, ONE / 2, ONE / 2);
        for (&w, &p) in wt.iter().zip(src.get(f..).unwrap_or(&[])) {
            let w = w as u32;
            a += (p >> 24) * w;
            r += (p >> 16 & 255) * w;
            g += (p >> 8 & 255) * w;
            b += (p & 255) * w;
        }
        *o = (a >> 14) << 24 | (r >> 14) << 16 | (g >> 14) << 8 | b >> 14;
    }
}

fn blank(w: u32, h: u32) -> Image {
    match buffer(w as usize * h as usize, 0) {
        Ok(px) => Image { w, h, px },
        Err(_) => Image { w: 0, h: 0, px: Vec::new() },
    }
}

fn limit(w: u32, h: u32) -> (u32, u32) {
    let w = w.clamp(1, MAX_SIDE);
    let h = h.clamp(1, MAX_SIDE).min((MAX_PIXELS / w as u64) as u32);
    (w, h)
}

pub trait Spread {
    fn spread(&self, rows: usize, row_len: usize, out: &mut [u32], job: &(dyn Fn(usize, &mut [u32]) -> bool + Sync)) -> bool;
}

pub struct OneCore;

impl Spread for OneCore {
    fn spread(&self, _: usize, _: usize, out: &mut [u32], job: &(dyn Fn(usize, &mut [u32]) -> bool + Sync)) -> bool {
        job(0, out)
    }
}

#[allow(clippy::too_many_arguments)]
fn resample(img: &Image, cx: u32, cy: u32, cw: u32, ch: u32, w: u32, h: u32, on: &dyn Spread) -> Image {
    let (w, h) = limit(w, h);
    let (sw, sh) = (img.w as usize, img.h as usize);
    if sw == 0 || sh == 0 || img.px.len() < sw * sh || cw == 0 || ch == 0 || cx as u64 + cw as u64 > img.w as u64 || cy as u64 + ch as u64 > img.h as u64 {
        return blank(w, h);
    }
    let (Some(ax), Some(ay)) = (Axis::new(cw, w), Axis::new(ch, h)) else {
        return blank(w, h);
    };
    let (wu, hu) = (w as usize, h as usize);
    let Ok(mut out) = buffer(wu * hu, 0u32) else {
        return blank(w, h);
    };
    let job = Rows { img, ax: &ax, ay: &ay, cx: cx as usize, cy: cy as usize, cw: cw as usize, same: cw == w, wu };
    if !on.spread(hu, wu, &mut out, &|y0, band| job.run(y0, band)) {
        return blank(w, h);
    }
    Image { w, h, px: out }
}

pub fn resize(img: &Image, w: u32, h: u32) -> Image {
    resample(img, 0, 0, img.w, img.h, w, h, &OneCore)
}

pub fn resize_fill(img: &Image, w: u32, h: u32) -> Image {
    resize_fill_on(img, w, h, &OneCore)
}

pub fn resize_fit(img: &Image, w: u32, h: u32) -> Image {
    resize_fit_on(img, w, h, &OneCore)
}

pub fn resize_fill_on(img: &Image, w: u32, h: u32, on: &dyn Spread) -> Image {
    let (w, h) = limit(w, h);
    let (sw, sh, dw, dh) = (img.w as u64, img.h as u64, w as u64, h as u64);
    if sw == 0 || sh == 0 {
        return blank(w, h);
    }
    let (cw, ch) = if sw * dh > sh * dw {
        (((sh * dw + dh / 2) / dh).clamp(1, sw), sh)
    } else {
        (sw, ((sw * dh + dw / 2) / dw).clamp(1, sh))
    };
    resample(img, ((sw - cw) / 2) as u32, ((sh - ch) / 2) as u32, cw as u32, ch as u32, w, h, on)
}

pub fn resize_fit_on(img: &Image, w: u32, h: u32, on: &dyn Spread) -> Image {
    let (w, h) = limit(w, h);
    let (sw, sh, dw, dh) = (img.w as u64, img.h as u64, w as u64, h as u64);
    if sw == 0 || sh == 0 {
        return blank(w, h);
    }
    if sw <= dw && sh <= dh {
        return resample(img, 0, 0, img.w, img.h, img.w, img.h, on);
    }
    let (ow, oh) = if sw * dh > sh * dw {
        (dw, ((sh * dw + sw / 2) / sw).clamp(1, dh))
    } else {
        (((sw * dh + sh / 2) / sh).clamp(1, dw), dh)
    };
    resample(img, 0, 0, img.w, img.h, ow as u32, oh as u32, on)
}

struct Rows<'a> {
    img: &'a Image,
    ax: &'a Axis,
    ay: &'a Axis,
    cx: usize,
    cy: usize,
    cw: usize,
    same: bool,
    wu: usize,
}

impl Rows<'_> {
    fn run(&self, y0: usize, out: &mut [u32]) -> bool {
        let (ay, wu, sw) = (self.ay, self.wu, self.img.w as usize);
        let (Ok(mut ring), Ok(mut acc)) = (buffer(wu * ay.taps, 0u32), buffer(4 * wu, 0u32)) else {
            return false;
        };
        let mut held = Vec::new();
        if held.try_reserve_exact(ay.taps).is_err() {
            return false;
        }
        held.resize(ay.taps, usize::MAX);
        for (r, orow) in out.chunks_exact_mut(wu).enumerate() {
            let (f, wt) = ay.taps(y0 + r);
            for j in f..f + wt.len() {
                let slot = j % ay.taps;
                if held[slot] != j {
                    let s = (self.cy + j) * sw + self.cx;
                    let src = &self.img.px[s..s + self.cw];
                    let dst = &mut ring[slot * wu..(slot + 1) * wu];
                    if self.same {
                        dst.copy_from_slice(src);
                    } else {
                        hpass(self.ax, src, dst);
                    }
                    held[slot] = j;
                }
            }
            if wt.len() == 1 {
                let slot = f % ay.taps;
                orow.copy_from_slice(&ring[slot * wu..(slot + 1) * wu]);
                continue;
            }
            acc.fill(ONE / 2);
            for (t, &wv) in wt.iter().enumerate() {
                let slot = (f + t) % ay.taps;
                let wv = wv as u32;
                for (a, &p) in acc.as_chunks_mut::<4>().0.iter_mut().zip(&ring[slot * wu..(slot + 1) * wu]) {
                    a[0] += (p >> 24) * wv;
                    a[1] += (p >> 16 & 255) * wv;
                    a[2] += (p >> 8 & 255) * wv;
                    a[3] += (p & 255) * wv;
                }
            }
            for (o, a) in orow.iter_mut().zip(acc.as_chunks::<4>().0) {
                *o = (a[0] >> 14) << 24 | (a[1] >> 14) << 16 | (a[2] >> 14) << 8 | a[3] >> 14;
            }
        }
        true
    }
}
