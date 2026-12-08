use alloc::vec::Vec;

use crate::image::{self, Image, Shrink, buffer, premul};
use crate::image::inflate;

const ADAM7: [(usize, usize, usize, usize); 7] = [(0, 0, 8, 8), (4, 0, 8, 8), (0, 4, 4, 8), (2, 0, 4, 4), (0, 2, 2, 4), (1, 0, 2, 2), (0, 1, 1, 2)];

fn be32(d: &[u8], o: usize) -> u32 {
    d.get(o..o + 4).map_or(0, |b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
}

struct Header {
    w: u32,
    h: u32,
    depth: u8,
    ct: u8,
    interlace: bool,
}

fn header(d: &[u8]) -> Option<Header> {
    if !d.starts_with(b"\x89PNG\r\n\x1a\n") || be32(d, 8) != 13 || d.get(12..16) != Some(b"IHDR") {
        return None;
    }
    let b = d.get(16..29)?;
    let (depth, ct) = (b[8], b[9]);
    let ok = match ct {
        0 => matches!(depth, 1 | 2 | 4 | 8 | 16),
        3 => matches!(depth, 1 | 2 | 4 | 8),
        2 | 4 | 6 => matches!(depth, 8 | 16),
        _ => false,
    };
    if !ok || b[10] != 0 || b[11] != 0 || b[12] > 1 {
        return None;
    }
    Some(Header { w: be32(d, 16), h: be32(d, 20), depth, ct, interlace: b[12] == 1 })
}

pub fn probe(d: &[u8]) -> Option<(u32, u32)> {
    header(d).map(|h| (h.w, h.h))
}

fn crc(d: &[u8]) -> u32 {
    let mut c = !0u32;
    for &b in d {
        c ^= b as u32;
        for _ in 0..8 {
            c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
        }
    }
    !c
}

struct Conv {
    ct: u8,
    depth: u8,
    pal: Vec<u32>,
    key: Option<[u16; 3]>,
}

impl Conv {
    fn row(&self, raw: &[u8], out: &mut [u32]) {
        let key = self.key.unwrap_or([u16::MAX; 3]);
        let hit = |r: u16, g: u16, b: u16| self.key.is_some() && r == key[0] && g == key[1] && b == key[2];
        match (self.ct, self.depth) {
            (0 | 3, 8) => {
                for (o, &i) in out.iter_mut().zip(raw) {
                    *o = self.pal.get(i as usize).copied().unwrap_or(0xFF00_0000);
                }
            }
            (0 | 3, d @ (1 | 2 | 4)) => {
                let per = (8 / d) as usize;
                let mask = (1u8 << d) - 1;
                for (os, &b) in out.chunks_mut(per).zip(raw) {
                    for (j, o) in os.iter_mut().enumerate() {
                        let i = (b >> (8 - d as usize * (j + 1))) & mask;
                        *o = self.pal.get(i as usize).copied().unwrap_or(0xFF00_0000);
                    }
                }
            }
            (0, _) => {
                for (o, s) in out.iter_mut().zip(raw.as_chunks::<2>().0) {
                    let v = u16::from_be_bytes([s[0], s[1]]);
                    *o = if hit(v, v, v) { 0 } else { 0xFF00_0000 | (s[0] as u32 * 0x0001_0101) };
                }
            }
            (2, 8) if self.key.is_none() => {
                for (o, s) in out.iter_mut().zip(raw.as_chunks::<3>().0) {
                    *o = 0xFF00_0000 | (s[0] as u32) << 16 | (s[1] as u32) << 8 | s[2] as u32;
                }
            }
            (2, 8) => {
                for (o, s) in out.iter_mut().zip(raw.as_chunks::<3>().0) {
                    let (r, g, b) = (s[0], s[1], s[2]);
                    *o = if hit(r as u16, g as u16, b as u16) { 0 } else { 0xFF00_0000 | (r as u32) << 16 | (g as u32) << 8 | b as u32 };
                }
            }
            (2, _) => {
                for (o, s) in out.iter_mut().zip(raw.as_chunks::<6>().0) {
                    let c = |i: usize| u16::from_be_bytes([s[i], s[i + 1]]);
                    *o = if hit(c(0), c(2), c(4)) { 0 } else { 0xFF00_0000 | (s[0] as u32) << 16 | (s[2] as u32) << 8 | s[4] as u32 };
                }
            }
            (4, 8) => {
                for (o, s) in out.iter_mut().zip(raw.as_chunks::<2>().0) {
                    *o = premul(s[0], s[0], s[0], s[1]);
                }
            }
            (4, _) => {
                for (o, s) in out.iter_mut().zip(raw.as_chunks::<4>().0) {
                    *o = premul(s[0], s[0], s[0], s[2]);
                }
            }
            (6, 8) => {
                for (o, s) in out.iter_mut().zip(raw.as_chunks::<4>().0) {
                    *o = premul(s[0], s[1], s[2], s[3]);
                }
            }
            _ => {
                for (o, s) in out.iter_mut().zip(raw.as_chunks::<8>().0) {
                    *o = premul(s[0], s[2], s[4], s[6]);
                }
            }
        }
    }
}

fn paeth(a: u8, b: u8, c: u8) -> u8 {
    let (x, y, z) = (a as i16, b as i16, c as i16);
    let (pa, pb, pc) = ((y - z).abs(), (x - z).abs(), (x + y - 2 * z).abs());
    if pa <= pb && pa <= pc {
        a
    } else if pb <= pc {
        b
    } else {
        c
    }
}

fn lanes<const B: usize>(f: u8, cur: &mut [u8], prev: &[u8]) {
    let (mut a, mut c) = ([0u8; B], [0u8; B]);
    let rows = cur.as_chunks_mut::<B>().0.iter_mut().zip(prev.as_chunks::<B>().0);
    match f {
        1 => {
            for (x, _) in rows {
                for j in 0..B {
                    x[j] = x[j].wrapping_add(a[j]);
                    a[j] = x[j];
                }
            }
        }
        3 => {
            for (x, p) in rows {
                for j in 0..B {
                    x[j] = x[j].wrapping_add(((a[j] as u16 + p[j] as u16) >> 1) as u8);
                    a[j] = x[j];
                }
            }
        }
        _ => {
            for (x, p) in rows {
                for j in 0..B {
                    x[j] = x[j].wrapping_add(paeth(a[j], p[j], c[j]));
                    a[j] = x[j];
                    c[j] = p[j];
                }
            }
        }
    }
}

fn unfilter(f: u8, cur: &mut [u8], prev: &[u8], bpp: usize) -> Result<(), &'static str> {
    let n = cur.len().min(prev.len());
    let (cur, prev) = (&mut cur[..n], &prev[..n]);
    match f {
        0 => {}
        2 => {
            for (c, &p) in cur.iter_mut().zip(prev) {
                *c = c.wrapping_add(p);
            }
        }
        1 | 3 | 4 => match bpp {
            1 => lanes::<1>(f, cur, prev),
            2 => lanes::<2>(f, cur, prev),
            3 => lanes::<3>(f, cur, prev),
            4 => lanes::<4>(f, cur, prev),
            6 => lanes::<6>(f, cur, prev),
            _ => lanes::<8>(f, cur, prev),
        },
        _ => return Err("bad png filter"),
    }
    Ok(())
}

struct Rows {
    w: usize,
    h: usize,
    bits: usize,
    bpp: usize,
    interlace: bool,
    pass: usize,
    pw: usize,
    ph: usize,
    y: usize,
    fill: usize,
    cur: Vec<u8>,
    prev: Vec<u8>,
    line: Vec<u32>,
    conv: Conv,
    shrink: Shrink,
    done: bool,
}

impl Rows {
    fn stride(&self) -> usize {
        1 + (self.pw * self.bits).div_ceil(8)
    }

    fn start_pass(&mut self) {
        while self.pass < 7 {
            let (x0, y0, dx, dy) = if self.interlace { ADAM7[self.pass] } else { (0, 0, 1, 1) };
            self.pw = (self.w + dx - 1 - x0.min(self.w)) / dx;
            self.ph = (self.h + dy - 1 - y0.min(self.h)) / dy;
            if self.w <= x0 || self.h <= y0 {
                self.pw = 0;
                self.ph = 0;
            }
            self.y = 0;
            self.fill = 0;
            self.prev.fill(0);
            if self.pw > 0 && self.ph > 0 {
                return;
            }
            if !self.interlace {
                break;
            }
            self.pass += 1;
        }
        self.done = true;
    }

    fn feed(&mut self, mut c: &[u8]) -> Result<bool, &'static str> {
        while !c.is_empty() && !self.done {
            let stride = self.stride();
            let take = (stride - self.fill).min(c.len());
            self.cur[self.fill..self.fill + take].copy_from_slice(&c[..take]);
            self.fill += take;
            c = &c[take..];
            if self.fill == stride {
                self.row(stride)?;
            }
        }
        Ok(!self.done)
    }

    fn row(&mut self, stride: usize) -> Result<(), &'static str> {
        unfilter(self.cur[0], &mut self.cur[1..stride], &self.prev[1..stride], self.bpp)?;
        let raw = &self.cur[1..stride];
        if self.interlace {
            let (x0, y0, dx, dy) = ADAM7[self.pass];
            let line = &mut self.line[..self.pw];
            self.conv.row(raw, line);
            let y = y0 + self.y * dy;
            for (i, &p) in line.iter().enumerate() {
                self.shrink.put(x0 + i * dx, y, p);
            }
        } else {
            let y = self.y;
            self.conv.row(raw, self.shrink.line(y));
            self.shrink.commit(y);
        }
        core::mem::swap(&mut self.cur, &mut self.prev);
        self.fill = 0;
        self.y += 1;
        if self.y == self.ph {
            if self.interlace {
                self.pass += 1;
                self.start_pass();
            } else {
                self.done = true;
            }
        }
        Ok(())
    }
}

pub fn decode(d: &[u8], want_w: u32, want_h: u32) -> Result<Image, &'static str> {
    let hd = header(d).ok_or("bad png header")?;
    if d.get(12..29).map(crc) != Some(be32(d, 29)) {
        return Err("bad png crc");
    }
    image::check(hd.w, hd.h)?;
    let mut pal = buffer(256, 0xFF00_0000u32)?;
    let mut alpha: Option<&[u8]> = None;
    let mut key = None;
    let mut pos = 33;
    let (start, end) = loop {
        let len = be32(d, pos) as usize;
        let ty = d.get(pos + 4..pos + 8).ok_or("truncated png")?;
        let start = pos + 8;
        let end = start.saturating_add(len);
        if ty == b"IDAT" {
            break (start, end.min(d.len()));
        }
        let body = d.get(start..end).ok_or("truncated png")?;
        match ty {
            b"PLTE" => {
                for (p, c) in pal.iter_mut().zip(body.as_chunks::<3>().0) {
                    *p = 0xFF00_0000 | (c[0] as u32) << 16 | (c[1] as u32) << 8 | c[2] as u32;
                }
            }
            b"tRNS" => match hd.ct {
                3 => alpha = Some(body),
                0 if body.len() >= 2 => {
                    let g = u16::from_be_bytes([body[0], body[1]]);
                    key = Some([g, g, g]);
                }
                2 if body.len() >= 6 => {
                    let c = |i: usize| u16::from_be_bytes([body[i], body[i + 1]]);
                    key = Some([c(0), c(2), c(4)]);
                }
                _ => {}
            },
            b"IEND" => return Err("png has no image data"),
            _ => {}
        }
        pos = end + 4;
    };
    if hd.ct == 3 {
        if let Some(a) = alpha {
            for (p, &a) in pal.iter_mut().zip(a) {
                *p = premul((*p >> 16) as u8, (*p >> 8) as u8, *p as u8, a);
            }
        }
    } else if hd.ct == 0 && hd.depth <= 8 {
        let n = 1usize << hd.depth;
        let scale = 255 / (n as u32 - 1);
        for (i, p) in pal.iter_mut().take(n).enumerate() {
            *p = if key == Some([i as u16; 3]) { 0 } else { 0xFF00_0000 | (i as u32 * scale * 0x0001_0101) };
        }
    }
    let channels = match hd.ct {
        2 => 3,
        4 => 2,
        6 => 4,
        _ => 1,
    };
    let bits = channels * hd.depth as usize;
    let (w, h) = (hd.w as usize, hd.h as usize);
    let rowbytes = 1 + (w * bits).div_ceil(8);
    let mut packed = 0usize;
    let mut at = start - 8;
    while d.get(at + 4..at + 8) == Some(b"IDAT") {
        let len = be32(d, at) as usize;
        packed += len;
        at = at.saturating_add(len + 12);
    }
    if rowbytes as u64 * h as u64 > 1032 * packed as u64 + 4096 {
        return Err("truncated png");
    }
    let k = image::shift(hd.w, hd.h, want_w, want_h);
    let mut rows = Rows {
        w,
        h,
        bits,
        bpp: bits.div_ceil(8),
        interlace: hd.interlace,
        pass: 0,
        pw: 0,
        ph: 0,
        y: 0,
        fill: 0,
        cur: buffer(rowbytes, 0)?,
        prev: buffer(rowbytes, 0)?,
        line: if hd.interlace { buffer(w, 0)? } else { Vec::new() },
        conv: Conv { ct: hd.ct, depth: hd.depth, pal, key: if hd.ct == 2 || hd.depth == 16 { key } else { None } },
        shrink: Shrink::new(hd.w, hd.h, k, hd.interlace)?,
        done: false,
    };
    rows.start_pass();
    inflate::zlib(d, start, end, true, |c| rows.feed(c))?;
    if !rows.done {
        return Err("truncated png");
    }
    Ok(rows.shrink.finish())
}
