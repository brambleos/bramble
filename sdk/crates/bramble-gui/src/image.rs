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
