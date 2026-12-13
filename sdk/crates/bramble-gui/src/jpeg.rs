use alloc::boxed::Box;
use alloc::vec::Vec;

use crate::image::{self, Image, buffer, table};

const ZZ: [u8; 64] = [
    0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41, 34, 27, 20, 13, 6, 7, 14, 21, 28, 35, 42, 49, 56, 57, 50, 43, 36, 29,
    22, 15, 23, 30, 37, 44, 51, 58, 59, 52, 45, 38, 31, 39, 46, 53, 60, 61, 54, 47, 55, 62, 63,
];
const MAX_SCANS: usize = 128;
const LIM: i32 = 2047;

fn be16(d: &[u8], o: usize) -> usize {
    d.get(o..o + 2).map_or(0, |b| u16::from_be_bytes([b[0], b[1]]) as usize)
}

fn extend(v: i32, s: u32) -> i32 {
    if s == 0 {
        0
    } else if v < 1 << (s - 1) {
        v - (1 << s) + 1
    } else {
        v
    }
}

fn clamp16(v: i32) -> i16 {
    v.clamp(-32768, 32767) as i16
}

fn pix(v: i32) -> u8 {
    v.clamp(0, 255) as u8
}

struct Huff {
    look: Box<[u16; 512]>,
    ac: Box<[i32; 512]>,
    max: [i32; 17],
    ptr: [i32; 17],
    vals: [u8; 256],
}

impl Huff {
    fn new(counts: &[u8], vals: &[u8]) -> Result<Huff, &'static str> {
        let mut h = Huff { look: table(0)?, ac: table(0)?, max: [-1; 17], ptr: [0; 17], vals: [0; 256] };
        let n: usize = counts.iter().map(|&c| c as usize).sum();
        if n > 256 || n > vals.len() {
            return Err("bad huffman table");
        }
        h.vals[..n].copy_from_slice(&vals[..n]);
        let (mut code, mut k) = (0u32, 0usize);
        for l in 1..=16 {
            let c = counts[l - 1] as usize;
            h.ptr[l] = k as i32 - code as i32;
            for _ in 0..c {
                if l <= 9 {
                    let e = (l as u16) << 8 | h.vals[k] as u16;
                    for s in h.look.iter_mut().skip((code as usize) << (9 - l)).take(1 << (9 - l)) {
                        *s = e;
                    }
                }
                code += 1;
                k += 1;
            }
            h.max[l] = if c > 0 { code as i32 - 1 } else { -1 };
            if code > 1 << l {
                return Err("bad huffman table");
            }
            code <<= 1;
        }
        for (p, a) in h.ac.iter_mut().enumerate() {
            let e = h.look[p];
            let (l, r, s) = ((e >> 8) as u32, (e >> 4 & 15) as i32, (e & 15) as u32);
            if e != 0 && s != 0 && l + s <= 9 {
                let v = extend((p as i32 >> (9 - l - s)) & ((1 << s) - 1), s);
                *a = v << 8 | r << 4 | (l + s) as i32;
            }
        }
        Ok(h)
    }
}

struct Reader<'a> {
    d: &'a [u8],
    pos: usize,
    buf: u64,
    n: u32,
    over: u32,
    hit: bool,
    bad: bool,
}

impl<'a> Reader<'a> {
    fn new(d: &'a [u8], pos: usize) -> Self {
        Reader { d, pos, buf: 0, n: 0, over: 0, hit: false, bad: false }
    }

    fn refill(&mut self) {
        if !self.hit
            && self.n <= 56
            && let Some(b) = self.d.get(self.pos..self.pos + 8)
        {
            let v = u64::from_be_bytes(<[u8; 8]>::try_from(b).unwrap_or_default());
            if (!v).wrapping_sub(0x0101_0101_0101_0101) & v & 0x8080_8080_8080_8080 == 0 {
                self.buf |= v >> self.n;
                let k = (64 - self.n) >> 3;
                self.pos += k as usize;
                self.n += k << 3;
                return;
            }
        }
        while self.n <= 56 {
            let mut b = 0;
            if !self.hit {
                match self.d.get(self.pos) {
                    Some(&0xFF) if self.d.get(self.pos + 1) == Some(&0) => {
                        b = 0xFF;
                        self.pos += 2;
                    }
                    Some(&0xFF) | None => self.hit = true,
                    Some(&x) => {
                        b = x;
                        self.pos += 1;
                    }
                }
            }
            if self.hit {
                self.over += 1;
            }
            self.buf |= (b as u64) << (56 - self.n);
            self.n += 8;
        }
    }

    #[inline(always)]
    fn skip(&mut self, l: u32) {
        self.buf <<= l;
        self.n -= l;
    }

    #[inline(always)]
    fn decode(&mut self, h: &Huff) -> u8 {
        if self.n < 16 {
            self.refill();
        }
        let e = h.look[(self.buf >> 55) as usize];
        if e != 0 {
            self.skip((e >> 8) as u32);
            return e as u8;
        }
        for l in 10..=16 {
            let c = (self.buf >> (64 - l)) as i32;
            if c <= h.max[l] {
                self.skip(l as u32);
                return h.vals[(h.ptr[l] + c) as usize & 255];
            }
        }
        self.bad = true;
        0
    }

    #[inline(always)]
    fn bits(&mut self, s: u32) -> i32 {
        if s == 0 {
            return 0;
        }
        if self.n < s {
            self.refill();
        }
        let v = (self.buf >> (64 - s)) as i32;
        self.skip(s);
        v
    }

    fn dead(&self) -> bool {
        self.bad || self.n < 8 * self.over
    }

    fn restart(&mut self) {
        self.buf = 0;
        self.n = 0;
        self.over = 0;
        self.hit = false;
        let mut p = self.pos;
        while p + 1 < self.d.len() {
            if self.d[p] == 0xFF {
                let m = self.d[p + 1];
                if (0xD0..=0xD7).contains(&m) {
                    self.pos = p + 2;
                    self.bad = false;
                    return;
                }
                if m != 0 && m != 0xFF {
                    break;
                }
            }
            p += 1;
        }
        self.pos = p;
        self.hit = true;
    }

    fn block(&mut self, blk: &mut [i32; 64], dc: &Huff, ac: &Huff, pred: &mut i32, q: &[u16; 64]) -> usize {
        let t = self.decode(dc) as u32;
        if t > 15 {
            self.bad = true;
        }
        let diff = extend(self.bits(t.min(15)), t.min(15));
        *pred = (*pred + diff).clamp(-32767, 32767);
        blk[0] = (*pred * q[0] as i32).clamp(-LIM, LIM);
        let mut k = 1;
        let mut last = 0;
        while k < 64 {
            if self.n < 16 {
                self.refill();
            }
            let e = ac.ac[(self.buf >> 55) as usize];
            let (r, s, v) = if e != 0 {
                self.skip((e & 15) as u32);
                ((e >> 4 & 15) as usize, 1, e >> 8)
            } else {
                let rs = self.decode(ac);
                let (r, s) = ((rs >> 4) as usize, (rs & 15) as u32);
                if s == 0 {
                    if r != 15 {
                        break;
                    }
                    k += 16;
                    continue;
                }
                (r, s, extend(self.bits(s), s))
            };
            k += r;
            if k > 63 || s == 0 {
                self.bad = true;
                break;
            }
            blk[ZZ[k] as usize] = (v * q[k] as i32).clamp(-LIM, LIM);
            last = k;
            k += 1;
        }
        last
    }
}

fn col8(s: [i32; 8], bias: i32, sh: u32) -> [i32; 8] {
    let p1 = (s[2] + s[6]) * 2217;
    let t2 = p1 - s[6] * 7568;
    let t3 = p1 + s[2] * 3135;
    let t0 = ((s[0] + s[4]) << 12) + bias;
    let t1 = ((s[0] - s[4]) << 12) + bias;
    let (x0, x3, x1, x2) = (t0 + t3, t0 - t3, t1 + t2, t1 - t2);
    let (o0, o1, o2, o3) = (s[7], s[5], s[3], s[1]);
    let (p3, p4, p1, p2) = (o0 + o2, o1 + o3, o0 + o3, o1 + o2);
    let p5 = (p3 + p4) * 4816;
    let p1 = p5 - p1 * 3686;
    let p2 = p5 - p2 * 10498;
    let p3 = -p3 * 8035;
    let p4 = -p4 * 1598;
    let t3 = o3 * 6149 + p1 + p4;
    let t2 = o2 * 12586 + p2 + p3;
    let t1 = o1 * 8410 + p2 + p4;
    let t0 = o0 * 1223 + p1 + p3;
    [(x0 + t3) >> sh, (x1 + t2) >> sh, (x2 + t1) >> sh, (x3 + t0) >> sh, (x3 - t0) >> sh, (x2 - t1) >> sh, (x1 - t2) >> sh, (x0 - t3) >> sh]
}

fn idct8(c: &[i32; 64], out: &mut [u8], stride: usize) {
    let mut ws = [0i32; 64];
    for x in 0..8 {
        let s = [c[x], c[8 + x], c[16 + x], c[24 + x], c[32 + x], c[40 + x], c[48 + x], c[56 + x]];
        let v = if s[1] | s[2] | s[3] | s[4] | s[5] | s[6] | s[7] == 0 { [s[0] << 2; 8] } else { col8(s, 512, 10) };
        for (r, &v) in v.iter().enumerate() {
            ws[r * 8 + x] = v;
        }
    }
    for (row, w) in out.chunks_mut(stride).zip(ws.as_chunks::<8>().0) {
        let s = [w[0], w[1], w[2], w[3], w[4], w[5], w[6], w[7]];
        for (o, &v) in row.iter_mut().zip(&col8(s, 65536 + (128 << 17), 17)) {
            *o = pix(v);
        }
    }
}

fn box4(s: [i32; 8], bias: i32, sh: u32) -> [i32; 8] {
    let a = (s[0] << 12) + bias;
    let b = s[2] * 3784 - s[6] * 1567;
    let o0 = s[1] * 5249 + s[3] * 1843 - s[5] * 1232 - s[7] * 1044;
    let o1 = s[1] * 2174 - s[3] * 4450 + s[5] * 2973 - s[7] * 432;
    let (e0, e1) = (a + b, a - b);
    [(e0 + o0) >> sh, (e1 + o1) >> sh, (e1 - o1) >> sh, (e0 - o0) >> sh, 0, 0, 0, 0]
}

fn box2(s: [i32; 8], bias: i32, sh: u32) -> [i32; 8] {
    let e = (s[0] << 12) + bias;
    let o = s[1] * 3712 - s[3] * 1303 + s[5] * 871 - s[7] * 738;
    [(e + o) >> sh, (e - o) >> sh, 0, 0, 0, 0, 0, 0]
}

fn box1(s: [i32; 8], bias: i32, sh: u32) -> [i32; 8] {
    [((s[0] << 12) + bias) >> sh, 0, 0, 0, 0, 0, 0, 0]
}

fn pass(n: usize) -> fn([i32; 8], i32, u32) -> [i32; 8] {
    match n {
        8 => col8,
        4 => box4,
        2 => box2,
        _ => box1,
    }
}

fn used(n: usize, i: usize) -> bool {
    match n {
        8 => true,
        4 => i != 4,
        2 => i == 0 || i % 2 == 1,
        _ => i == 0,
    }
}

fn idct(c: &[i32; 64], out: &mut [u8], stride: usize, sx: usize, sy: usize) {
    let (fv, fh) = (pass(sy), pass(sx));
    let mut ws = [[0i32; 8]; 8];
    for x in (0..8).filter(|&x| used(sx, x)) {
        let s = [c[x], c[8 + x], c[16 + x], c[24 + x], c[32 + x], c[40 + x], c[48 + x], c[56 + x]];
        let v = if s[1] | s[2] | s[3] | s[4] | s[5] | s[6] | s[7] == 0 { [s[0] << 2; 8] } else { fv(s, 512, 10) };
        for (w, &v) in ws.iter_mut().zip(&v).take(sy) {
            w[x] = v;
        }
    }
    for (row, w) in out.chunks_mut(stride).zip(&ws).take(sy) {
        for (o, &v) in row.iter_mut().zip(&fh(*w, 65536 + (128 << 17), 17)).take(sx) {
            *o = pix(v);
        }
    }
}

fn put(sx: usize, sy: usize, c: &[i32; 64], dc: bool, out: &mut [u8], stride: usize) {
    if dc {
        let v = pix(((c[0] + 4) >> 3) + 128);
        for row in out.chunks_mut(stride).take(sy) {
            for o in row.iter_mut().take(sx) {
                *o = v;
            }
        }
    } else if sx == 8 && sy == 8 {
        idct8(c, out, stride);
    } else {
        idct(c, out, stride, sx, sy);
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Color {
    Gray,
    Ycc,
    Rgb,
    Cmyk,
    Ycck,
}

fn ycc(y: u8, cb: u8, cr: u8) -> (i32, i32, i32) {
    let y = ((y as i32) << 16) + 32768;
    let (cb, cr) = (cb as i32 - 128, cr as i32 - 128);
    ((y + 91881 * cr) >> 16, (y - 22554 * cb - 46802 * cr) >> 16, (y + 116130 * cb) >> 16)
}

fn rgb(r: i32, g: i32, b: i32) -> u32 {
    0xFF00_0000 | (pix(r) as u32) << 16 | (pix(g) as u32) << 8 | pix(b) as u32
}

fn ink(a: i32, k: u8) -> i32 {
    super::div255(pix(a) as u32 * k as u32) as i32
}

fn color(c: Color, s: &[&[u8]; 4], out: &mut [u32]) {
    let (a, b, d, e) = (s[0], s[1], s[2], s[3]);
    match c {
        Color::Gray => {
            for (o, &y) in out.iter_mut().zip(a) {
                *o = 0xFF00_0000 | (y as u32 * 0x0001_0101);
            }
        }
        Color::Rgb => {
            for (((o, &r), &g), &b) in out.iter_mut().zip(a).zip(b).zip(d) {
                *o = 0xFF00_0000 | (r as u32) << 16 | (g as u32) << 8 | b as u32;
            }
        }
        Color::Ycc => {
            for (((o, &y), &cb), &cr) in out.iter_mut().zip(a).zip(b).zip(d) {
                let (r, g, b) = ycc(y, cb, cr);
                *o = rgb(r, g, b);
            }
        }
        Color::Cmyk => {
            for ((((o, &c), &m), &y), &k) in out.iter_mut().zip(a).zip(b).zip(d).zip(e) {
                *o = rgb(ink(c as i32, k), ink(m as i32, k), ink(y as i32, k));
            }
        }
        Color::Ycck => {
            for ((((o, &y), &cb), &cr), &k) in out.iter_mut().zip(a).zip(b).zip(d).zip(e) {
                let (r, g, b) = ycc(y, cb, cr);
                *o = rgb(ink(255 - r, k), ink(255 - g, k), ink(255 - b, k));
            }
        }
    }
}

fn store(out: &mut [u32], line: &[u32], y: usize, w: usize, h: usize, orient: u8) {
    let row = |r: usize| r * w..(r + 1) * w;
    match orient {
        2..=4 => {
            let r = if orient == 2 { y } else { h - 1 - y };
            if let Some(dst) = out.get_mut(row(r)) {
                if orient == 4 {
                    dst.copy_from_slice(line);
                } else {
                    for (o, &p) in dst.iter_mut().zip(line.iter().rev()) {
                        *o = p;
                    }
                }
            }
        }
        5..=8 => {
            let col = if orient == 5 || orient == 8 { y } else { h - 1 - y };
            let dst = out.iter_mut().skip(col).step_by(h);
            if orient <= 6 {
                for (o, &p) in dst.zip(line) {
                    *o = p;
                }
            } else {
                for (o, &p) in dst.zip(line.iter().rev()) {
                    *o = p;
                }
            }
        }
        _ => {
            if let Some(dst) = out.get_mut(row(y)) {
                dst.copy_from_slice(line);
            }
        }
    }
}

struct Comp {
    id: u8,
    h: usize,
    v: usize,
    tq: usize,
    td: usize,
    ta: usize,
    sx: usize,
    sy: usize,
    uh: usize,
    uv: usize,
    bw: usize,
    bx: usize,
    by: usize,
    pw: usize,
    mh: usize,
    cw: usize,
    ch: usize,
    pred: i32,
    nb: usize,
    plane: Vec<u8>,
    coefs: Vec<i16>,
    masks: Vec<u64>,
    slot: [u8; 64],
}

impl Comp {
    fn row(&self, y: usize) -> &[u8] {
        let o = ((y / self.mh) % 3 * self.mh + y % self.mh) * self.pw;
        self.plane.get(o..o + self.pw).unwrap_or(&[])
    }

    fn block(&mut self, my: usize, v: usize, bx: usize) -> &mut [u8] {
        let o = ((my % 3) * self.mh + v * self.sy) * self.pw + bx * self.sx;
        self.plane.get_mut(o..).unwrap_or(&mut [])
    }

    fn upsample(&self, y: usize, sum: &mut [u16], out: &mut [u8]) {
        let last = self.ch.max(1) - 1;
        let cy = (y / self.uv).min(last);
        let a = self.row(cy);
        if self.uv == 2 {
            let ny = if y.is_multiple_of(2) { cy.saturating_sub(1) } else { (cy + 1).min(last) };
            for ((s, &x), &z) in sum.iter_mut().zip(a).zip(self.row(ny)) {
                *s = 3 * x as u16 + z as u16;
            }
        } else {
            for (s, &x) in sum.iter_mut().zip(a) {
                *s = 4 * x as u16;
            }
        }
        let n = self.cw.clamp(1, sum.len());
        let sum = &sum[..n];
        match self.uh {
            1 => {
                for (o, &s) in out.iter_mut().zip(sum) {
                    *o = ((s + 2) >> 2) as u8;
                }
            }
            2 => {
                let mut prev = sum[0];
                for (j, (o, &s)) in out.as_chunks_mut::<2>().0.iter_mut().zip(sum).enumerate() {
                    let next = sum.get(j + 1).copied().unwrap_or(s);
                    o[0] = ((3 * s + prev + 8) >> 4) as u8;
                    o[1] = ((3 * s + next + 7) >> 4) as u8;
                    prev = s;
                }
            }
            u => {
                for (o, &s) in out.chunks_exact_mut(u).zip(sum) {
                    o.fill(((s + 2) >> 2) as u8);
                }
            }
        }
    }
}

struct Scan {
    comps: [usize; 4],
    ns: usize,
    ss: usize,
    se: usize,
    ah: u32,
    al: u32,
}

struct Tables {
    q: [[u16; 64]; 4],
    huff: Vec<Option<Huff>>,
    ri: usize,
    orient: u8,
    adobe: Option<u8>,
}

impl Tables {
    fn dht(&mut self, mut s: &[u8]) -> Result<(), &'static str> {
        while !s.is_empty() {
            let tc = s[0];
            let counts = s.get(1..17).ok_or("bad huffman table")?;
            let n: usize = counts.iter().map(|&c| c as usize).sum();
            let vals = s.get(17..17 + n).ok_or("bad huffman table")?;
            let i = (tc >> 4) as usize * 4 + (tc & 15) as usize;
            if tc >> 4 > 1 || tc & 15 > 3 {
                return Err("bad huffman table");
            }
            self.huff[i] = Some(Huff::new(counts, vals)?);
            s = &s[17 + n..];
        }
        Ok(())
    }

    fn dqt(&mut self, mut s: &[u8]) -> Result<(), &'static str> {
        while !s.is_empty() {
            let (p, t) = ((s[0] >> 4) as usize, (s[0] & 15) as usize);
            let n = 64 * (p + 1);
            let body = s.get(1..1 + n).ok_or("bad quant table")?;
            if t > 3 || p > 1 {
                return Err("bad quant table");
            }
            for (i, q) in self.q[t].iter_mut().enumerate() {
                *q = if p == 0 { body[i] as u16 } else { u16::from_be_bytes([body[2 * i], body[2 * i + 1]]) };
            }
            s = &s[1 + n..];
        }
        Ok(())
    }

    fn huff(&self, i: usize) -> Option<&Huff> {
        self.huff.get(i).and_then(|h| h.as_ref())
    }
}

struct Frame {
    prog: bool,
    comps: Vec<Comp>,
    vmax: usize,
    mcux: usize,
    mcuy: usize,
    bs: usize,
    ow: usize,
    oh: usize,
    orient: u8,
    color: Color,
    out: Vec<u32>,
    line: Vec<u32>,
    sum: Vec<u16>,
    tmp: Vec<Vec<u8>>,
    eobrun: u32,
}

impl Frame {
    fn new(t: &Tables, s: &[u8], prog: bool, want_w: u32, want_h: u32) -> Result<Frame, &'static str> {
        if s.len() < 6 {
            return Err("bad jpeg frame");
        }
        if s[0] != 8 {
            return Err("unsupported jpeg precision");
        }
        let (h, w, nf) = (be16(s, 1), be16(s, 3), s[5] as usize);
        if !matches!(nf, 1 | 3 | 4) || s.len() < 6 + 3 * nf {
            return Err("bad jpeg frame");
        }
        image::check(w as u32, h as u32)?;
        let mut cs = Vec::new();
        for i in 0..nf {
            let (id, hv, tq) = (s[6 + 3 * i], s[7 + 3 * i], s[8 + 3 * i] as usize);
            let (ch, cv) = if nf == 1 { (1, 1) } else { ((hv >> 4) as usize, (hv & 15) as usize) };
            if !(1..=4).contains(&ch) || !(1..=4).contains(&cv) || tq > 3 {
                return Err("bad jpeg frame");
            }
            cs.push((id, ch, cv, tq));
        }
        let hmax = cs.iter().map(|c| c.1).max().unwrap_or(1);
        let vmax = cs.iter().map(|c| c.2).max().unwrap_or(1);
        let ok = |m: usize, x: usize| m.is_multiple_of(x) && matches!(m / x, 1 | 2 | 4);
        if !cs.iter().all(|c| ok(hmax, c.1) && ok(vmax, c.2)) {
            return Err("unsupported jpeg sampling");
        }
        let (mcux, mcuy) = (w.div_ceil(8 * hmax), h.div_ceil(8 * vmax));
        let (vw, vh) = if t.orient >= 5 { (h, w) } else { (w, h) };
        let k = image::shift(vw as u32, vh as u32, want_w, want_h);
        let bs = 8 >> k;
        let mut comps = Vec::new();
        let (mut sum, mut tmp) = (0, Vec::new());
        for &(id, ch, cv, tq) in &cs {
            let (fh, fv) = (hmax / ch, vmax / cv);
            let (sx, sy) = ((bs * fh).min(8), (bs * fv).min(8));
            let (fw, fhh) = ((w * ch).div_ceil(hmax), (h * cv).div_ceil(vmax));
            let pw = mcux * ch * sx;
            let mut slot = [255u8; 64];
            let mut nb = 0;
            for z in 0..64 {
                if used(sy, z / 8) && used(sx, z % 8) {
                    if let Some(k) = ZZ.iter().position(|&n| n as usize == z) {
                        slot[k] = nb;
                    }
                    nb += 1;
                }
            }
            let c = Comp {
                id,
                h: ch,
                v: cv,
                tq,
                td: 0,
                ta: 0,
                sx,
                sy,
                uh: hmax * bs / (ch * sx),
                uv: vmax * bs / (cv * sy),
                bw: mcux * ch,
                bx: fw.div_ceil(8),
                by: fhh.div_ceil(8),
                pw,
                mh: cv * sy,
                cw: (fw * sx).div_ceil(8),
                ch: (fhh * sy).div_ceil(8),
                pred: 0,
                nb: nb as usize,
                plane: buffer(3 * cv * sy * pw, 128)?,
                coefs: Vec::new(),
                masks: Vec::new(),
                slot,
            };
            sum = sum.max(pw);
            tmp.push(if c.uh == 1 && c.uv == 1 { Vec::new() } else { buffer(pw * c.uh, 0)? });
            comps.push(c);
        }
        let (ow, oh) = ((w * bs).div_ceil(8), (h * bs).div_ceil(8));
        Ok(Frame {
            prog,
            comps,
            vmax,
            mcux,
            mcuy,
            bs,
            ow,
            oh,
            orient: t.orient,
            color: Color::Gray,
            out: buffer(ow * oh, 0xFF00_0000)?,
            line: buffer(ow, 0)?,
            sum: buffer(sum, 0)?,
            tmp,
            eobrun: 0,
        })
    }

    fn pick_color(&mut self, t: &Tables) {
        let ids: Vec<u8> = self.comps.iter().map(|c| c.id).collect();
        self.color = match ids.len() {
            1 => Color::Gray,
            3 if t.adobe == Some(0) || (t.adobe.is_none() && ids == b"RGB") => Color::Rgb,
            3 => Color::Ycc,
            _ if t.adobe == Some(2) => Color::Ycck,
            _ => Color::Cmyk,
        };
    }

    fn scan_header(&mut self, s: &[u8]) -> Result<Scan, &'static str> {
        let ns = *s.first().ok_or("bad jpeg scan")? as usize;
        if !(1..=4).contains(&ns) || s.len() < 4 + 2 * ns {
            return Err("bad jpeg scan");
        }
        let mut sc = Scan { comps: [0; 4], ns, ss: s[1 + 2 * ns] as usize, se: s[2 + 2 * ns] as usize, ah: (s[3 + 2 * ns] >> 4) as u32, al: (s[3 + 2 * ns] & 15) as u32 };
        for i in 0..ns {
            let (id, t) = (s[1 + 2 * i], s[2 + 2 * i]);
            let ci = self.comps.iter().position(|c| c.id == id).ok_or("bad jpeg scan")?;
            if t >> 4 > 3 || t & 15 > 3 {
                return Err("bad jpeg scan");
            }
            self.comps[ci].td = (t >> 4) as usize;
            self.comps[ci].ta = (t & 15) as usize + 4;
            sc.comps[i] = ci;
        }
        Ok(sc)
    }

    fn emit(&mut self, r: usize) {
        let rows = self.vmax * self.bs;
        let y0 = r * rows;
        for y in y0..(y0 + rows).min(self.oh) {
            for (c, t) in self.comps.iter().zip(self.tmp.iter_mut()) {
                if c.uh != 1 || c.uv != 1 {
                    c.upsample(y, &mut self.sum, t);
                }
            }
            let mut src: [&[u8]; 4] = [&[]; 4];
            for ((s, c), t) in src.iter_mut().zip(&self.comps).zip(&self.tmp) {
                *s = if c.uh == 1 && c.uv == 1 { c.row(y) } else { t };
            }
            let line = &mut self.line[..self.ow];
            color(self.color, &src, line);
            store(&mut self.out, line, y, self.ow, self.oh, self.orient);
        }
    }

    fn stream(&mut self, t: &Tables, sc: &Scan, d: &[u8], pos: usize) {
        let mut r = Reader::new(d, pos);
        let mut blk = [0i32; 64];
        let mut m = 0usize;
        for my in 0..self.mcuy {
            for mx in 0..self.mcux {
                if t.ri > 0 && m > 0 && m.is_multiple_of(t.ri) {
                    r.restart();
                    for c in &mut self.comps {
                        c.pred = 0;
                    }
                }
                m += 1;
                let dead = r.dead();
                for &ci in &sc.comps[..sc.ns] {
                    let c = &mut self.comps[ci];
                    let hs = (t.huff(c.td), t.huff(c.ta));
                    for v in 0..c.v {
                        for h in 0..c.h {
                            let last = match hs {
                                (Some(dc), Some(ac)) if !dead => r.block(&mut blk, dc, ac, &mut c.pred, &t.q[c.tq]),
                                _ => 0,
                            };
                            let (sx, sy, pw) = (c.sx, c.sy, c.pw);
                            put(sx, sy, &blk, last == 0, c.block(my, v, mx * c.h + h), pw);
                            if last < 16 {
                                for &z in &ZZ[..=last] {
                                    blk[z as usize] = 0;
                                }
                            } else {
                                blk.fill(0);
                            }
                        }
                    }
                }
            }
            if my > 0 {
                self.emit(my - 1);
            }
        }
        self.emit(self.mcuy - 1);
    }

    fn scan(&mut self, t: &Tables, sc: &Scan, d: &[u8], pos: usize) -> Result<usize, &'static str> {
        let (ss, se, ah, al) = (sc.ss, sc.se, sc.ah, sc.al);
        let ok = if self.prog {
            ss <= se && se <= 63 && (ss == 0) == (se == 0) && (ss == 0 || sc.ns == 1) && ah <= 13 && al <= 13
        } else {
            true
        };
        let mut r = Reader::new(d, pos);
        if !ok {
            r.restart();
            return Ok(r.pos);
        }
        for c in &mut self.comps {
            if c.masks.is_empty() {
                let n = c.bw * self.mcuy * c.v;
                c.coefs = buffer(n * c.nb, 0)?;
                c.masks = buffer(n, 0)?;
            }
            c.pred = 0;
        }
        self.eobrun = 0;
        let kind = match (self.prog, ss, ah) {
            (false, _, _) => 0,
            (_, 0, 0) => 1,
            (_, 0, _) => 2,
            (_, _, 0) => 3,
            _ => 4,
        };
        for &ci in &sc.comps[..sc.ns] {
            let c = &self.comps[ci];
            let need_dc = kind <= 1 && t.huff(c.td).is_none();
            let need_ac = (kind == 0 || kind >= 3) && t.huff(c.ta).is_none();
            if need_dc || need_ac {
                return Err("missing huffman table");
            }
        }
        let single = sc.ns == 1;
        let (nx, ny) = if single { (self.comps[sc.comps[0]].bx, self.comps[sc.comps[0]].by) } else { (self.mcux, self.mcuy) };
        let total = nx * ny;
        let ri = t.ri;
        let mut m = 0;
        while m < total {
            if ri > 0 && m > 0 && m.is_multiple_of(ri) {
                r.restart();
                self.eobrun = 0;
                for c in &mut self.comps {
                    c.pred = 0;
                }
            }
            if r.dead() {
                if ri == 0 {
                    break;
                }
                m = (m / ri + 1) * ri;
                continue;
            }
            if kind == 3 && self.eobrun > 0 {
                let lim = m.checked_div(ri).map_or(total, |q| ((q + 1) * ri).min(total));
                let n = (self.eobrun as usize).min(lim - m);
                self.eobrun -= n as u32;
                m += n;
                continue;
            }
            let (mx, my) = (m % nx, m / nx);
            for &ci in &sc.comps[..sc.ns] {
                let (bh, bw) = if single { (1, 1) } else { (self.comps[ci].v, self.comps[ci].h) };
                for v in 0..bh {
                    for h in 0..bw {
                        let c = &mut self.comps[ci];
                        let idx = (my * bh + v) * c.bw + mx * bw + h;
                        let nb = c.nb;
                        let (Some(mask), Some(co)) = (c.masks.get_mut(idx), c.coefs.get_mut(idx * nb..(idx + 1) * nb)) else {
                            continue;
                        };
                        let (dc, ac) = (t.huff(c.td), t.huff(c.ta));
                        match (kind, dc, ac) {
                            (0, Some(dc), Some(ac)) => seq(&mut r, dc, ac, &mut c.pred, mask, co, &c.slot),
                            (1, Some(dc), _) => {
                                let t = r.decode(dc) as u32;
                                let diff = extend(r.bits(t.min(15)), t.min(15));
                                c.pred = (c.pred + diff).clamp(-32767, 32767);
                                co[0] = clamp16(c.pred << al);
                            }
                            (2, _, _) => {
                                if r.bits(1) != 0 {
                                    co[0] = clamp16(co[0] as i32 | 1 << al);
                                }
                            }
                            (3, _, Some(ac)) => ac_first(&mut r, ac, ss, se, al, &mut self.eobrun, mask, co, &c.slot),
                            (4, _, Some(ac)) => ac_refine(&mut r, ac, ss, se, al, &mut self.eobrun, mask, co, &c.slot),
                            _ => {}
                        }
                    }
                }
            }
            m += 1;
        }
        r.restart();
        Ok(r.pos)
    }

    fn finish_coefs(&mut self, t: &Tables) {
        let mut blk = [0i32; 64];
        for my in 0..self.mcuy {
            for c in &mut self.comps {
                let nb = c.nb;
                let mut qs = [0i32; 64];
                let mut nat = [0u8; 64];
                for (k, &s) in c.slot.iter().enumerate() {
                    if s != 255 {
                        qs[s as usize] = t.q[c.tq][k] as i32;
                        nat[s as usize] = ZZ[k];
                    }
                }
                for v in 0..c.v {
                    for bx in 0..c.bw {
                        let idx = (my * c.v + v) * c.bw + bx;
                        let (mask, n) = match (c.masks.get(idx), c.coefs.get(idx * nb..(idx + 1) * nb)) {
                            (Some(&m), Some(co)) => {
                                for ((&x, &q), &z) in co.iter().zip(&qs).zip(&nat) {
                                    blk[z as usize] = (x as i32 * q).clamp(-LIM, LIM);
                                }
                                (m, co.len())
                            }
                            _ => (0, 0),
                        };
                        let (sx, sy, pw) = (c.sx, c.sy, c.pw);
                        put(sx, sy, &blk, mask & !1 == 0, c.block(my, v, bx), pw);
                        for &z in &nat[..n] {
                            blk[z as usize] = 0;
                        }
                    }
                }
            }
            if my > 0 {
                self.emit(my - 1);
            }
        }
        self.emit(self.mcuy - 1);
    }

    fn finish(self) -> Image {
        let (w, h) = if self.orient >= 5 { (self.oh, self.ow) } else { (self.ow, self.oh) };
        Image { w: w as u32, h: h as u32, px: self.out }
    }
}

fn seq(r: &mut Reader, dc: &Huff, ac: &Huff, pred: &mut i32, mask: &mut u64, co: &mut [i16], slot: &[u8; 64]) {
    let t = r.decode(dc) as u32;
    let diff = extend(r.bits(t.min(15)), t.min(15));
    *pred = (*pred + diff).clamp(-32767, 32767);
    if let Some(c) = co.first_mut() {
        *c = *pred as i16;
    }
    let mut k = 1;
    while k < 64 {
        let rs = r.decode(ac);
        let (run, s) = ((rs >> 4) as usize, (rs & 15) as u32);
        if s == 0 {
            if run != 15 {
                break;
            }
            k += 16;
            continue;
        }
        k += run;
        if k > 63 {
            r.bad = true;
            break;
        }
        let v = extend(r.bits(s), s);
        *mask |= 1 << k;
        if let Some(c) = co.get_mut(slot[k] as usize) {
            *c = v as i16;
        }
        k += 1;
    }
}

#[allow(clippy::too_many_arguments)]
fn ac_first(r: &mut Reader, h: &Huff, ss: usize, se: usize, al: u32, eobrun: &mut u32, mask: &mut u64, co: &mut [i16], slot: &[u8; 64]) {
    if *eobrun > 0 {
        *eobrun -= 1;
        return;
    }
    let mut k = ss;
    while k <= se {
        let rs = r.decode(h);
        let (run, s) = ((rs >> 4) as u32, (rs & 15) as u32);
        if s == 0 {
            if run < 15 {
                *eobrun = (1 << run) - 1 + r.bits(run) as u32;
                break;
            }
            k += 16;
            continue;
        }
        k += run as usize;
        if k > se {
            r.bad = true;
            break;
        }
        let v = extend(r.bits(s), s);
        *mask |= 1 << k;
        if let Some(c) = co.get_mut(slot[k & 63] as usize) {
            *c = clamp16(v << al);
        }
        k += 1;
    }
}

#[allow(clippy::too_many_arguments)]
fn ac_refine(r: &mut Reader, h: &Huff, ss: usize, se: usize, al: u32, eobrun: &mut u32, mask: &mut u64, co: &mut [i16], slot: &[u8; 64]) {
    let p1 = 1i32 << al;
    let fix = |r: &mut Reader, k: usize, co: &mut [i16]| {
        if r.bits(1) != 0
            && let Some(c) = co.get_mut(slot[k & 63] as usize)
        {
            let v = *c as i32;
            if v & p1 == 0 {
                *c = clamp16(if v >= 0 { v + p1 } else { v - p1 });
            }
        }
    };
    let mut k = ss;
    if *eobrun == 0 {
        while k <= se {
            let rs = r.decode(h);
            let (mut run, s) = ((rs >> 4) as u32, (rs & 15) as u32);
            let mut v = 0;
            if s != 0 {
                v = if r.bits(1) != 0 { p1 } else { -p1 };
            } else if run != 15 {
                *eobrun = (1 << run) + r.bits(run) as u32;
                break;
            }
            while k <= se {
                if *mask & 1 << k != 0 {
                    fix(r, k, co);
                } else {
                    if run == 0 {
                        break;
                    }
                    run -= 1;
                }
                k += 1;
            }
            if v != 0 && k <= se {
                *mask |= 1 << k;
                if let Some(c) = co.get_mut(slot[k & 63] as usize) {
                    *c = v as i16;
                }
            }
            k += 1;
        }
    }
    if *eobrun > 0 {
        while k <= se {
            if *mask & 1 << k != 0 {
                fix(r, k, co);
            }
            k += 1;
        }
        *eobrun -= 1;
    }
}

fn marker(d: &[u8], mut pos: usize) -> Option<(u8, usize)> {
    loop {
        while *d.get(pos)? != 0xFF {
            pos += 1;
        }
        while *d.get(pos)? == 0xFF {
            pos += 1;
        }
        let m = d[pos];
        pos += 1;
        if m != 0 {
            return Some((m, pos));
        }
    }
}

fn is_sof(m: u8) -> bool {
    (0xC0..=0xCF).contains(&m) && !matches!(m, 0xC4 | 0xC8 | 0xCC)
}

fn exif(s: &[u8]) -> Option<u8> {
    let t = s.strip_prefix(b"Exif\0\0")?;
    let le = match t.get(0..2)? {
        b"II" => true,
        b"MM" => false,
        _ => return None,
    };
    let u16at = |o: usize| t.get(o..o + 2).map(|b| if le { u16::from_le_bytes([b[0], b[1]]) } else { u16::from_be_bytes([b[0], b[1]]) });
    let u32at = |o: usize| t.get(o..o + 4).map(|b| if le { u32::from_le_bytes([b[0], b[1], b[2], b[3]]) } else { u32::from_be_bytes([b[0], b[1], b[2], b[3]]) });
    let ifd = u32at(4)? as usize;
    let n = u16at(ifd)? as usize;
    for i in 0..n.min(256) {
        let e = ifd + 2 + 12 * i;
        if u16at(e)? == 0x0112 {
            let v = u16at(e + 8)?;
            return (1..=8).contains(&v).then_some(v as u8);
        }
    }
    None
}

pub fn exif_preview(d: &[u8]) -> Option<(&[u8], u8)> {
    if d.get(0..2)? != [0xFF, 0xD8] {
        return None;
    }
    let mut p = 2;
    while p + 4 <= d.len() {
        if d[p] != 0xFF {
            return None;
        }
        let m = d[p + 1];
        if m == 0xFF {
            p += 1;
            continue;
        }
        if m == 0xDA || m == 0xD9 {
            return None;
        }
        let len = u16::from_be_bytes([d[p + 2], d[p + 3]]) as usize;
        if len < 2 {
            return None;
        }
        let seg = d.get(p + 4..p + 2 + len)?;
        if m == 0xE1 && seg.starts_with(b"Exif\0\0") {
            return Some((tiff_preview(&seg[6..])?, exif(seg).unwrap_or(1)));
        }
        p += 2 + len;
    }
    None
}

pub fn reorient(img: Image, orient: u8) -> Image {
    if !(2..=8).contains(&orient) {
        return img;
    }
    let (w, h) = (img.w as usize, img.h as usize);
    let mut out = alloc::vec![0u32; w * h];
    for y in 0..h {
        store(&mut out, &img.px[y * w..(y + 1) * w], y, w, h, orient);
    }
    let (ow, oh) = if orient >= 5 { (img.h, img.w) } else { (img.w, img.h) };
    Image { w: ow, h: oh, px: out }
}

fn tiff_preview(t: &[u8]) -> Option<&[u8]> {
    let le = match t.get(0..2)? {
        b"II" => true,
        b"MM" => false,
        _ => return None,
    };
    let half = |o: usize| t.get(o..o + 2).map(|b| if le { u16::from_le_bytes([b[0], b[1]]) } else { u16::from_be_bytes([b[0], b[1]]) });
    let word = |o: usize| {
        t.get(o..o + 4).map(|b| {
            let a = [b[0], b[1], b[2], b[3]];
            if le { u32::from_le_bytes(a) } else { u32::from_be_bytes(a) }
        })
    };
    let first = word(4)? as usize;
    let second = word(first + 2 + 12 * half(first)? as usize)? as usize;
    if second == 0 {
        return None;
    }
    let (mut at, mut len) = (None, None);
    for i in 0..half(second)? as usize {
        let e = second + 2 + 12 * i;
        match half(e)? {
            0x0201 => at = word(e + 8),
            0x0202 => len = word(e + 8),
            _ => {}
        }
    }
    let at = at? as usize;
    let jpeg = t.get(at..at.checked_add(len? as usize)?)?;
    jpeg.starts_with(&[0xFF, 0xD8]).then_some(jpeg)
}

pub fn probe(d: &[u8]) -> Option<(u32, u32)> {
    let mut pos = 2;
    let mut orient = 1;
    loop {
        let (m, at) = marker(d, pos)?;
        pos = at;
        match m {
            0xD8 | 0x01 | 0xD0..=0xD7 => continue,
            0xD9 | 0xDA => return None,
            _ => {}
        }
        let len = be16(d, at);
        let seg = d.get(at + 2..at + len.max(2))?;
        if m == 0xE1
            && let Some(o) = exif(seg)
        {
            orient = o;
        }
        if is_sof(m) {
            let (h, w) = (be16(seg, 1) as u32, be16(seg, 3) as u32);
            return Some(if orient >= 5 { (h, w) } else { (w, h) });
        }
        pos = at + len;
    }
}

pub fn decode(d: &[u8], want_w: u32, want_h: u32) -> Result<Image, &'static str> {
    let mut t = Tables { q: [[1; 64]; 4], huff: (0..8).map(|_| None).collect(), ri: 0, orient: 1, adobe: None };
    let mut f: Option<Frame> = None;
    let mut pos = 2;
    let mut scans = 0;
    while let Some((m, at)) = marker(d, pos) {
        pos = at;
        match m {
            0xD9 => break,
            0xD8 | 0x01 | 0xD0..=0xD7 => continue,
            _ => {}
        }
        let len = be16(d, at);
        if len < 2 {
            return Err("bad jpeg marker");
        }
        let Some(seg) = d.get(at + 2..at + len) else { break };
        pos = at + len;
        match m {
            0xC4 => t.dht(seg)?,
            0xDB => t.dqt(seg)?,
            0xDD => t.ri = be16(seg, 0),
            0xE1 if f.is_none() => {
                if let Some(o) = exif(seg) {
                    t.orient = o;
                }
            }
            0xEE if seg.starts_with(b"Adobe") && seg.len() >= 12 => t.adobe = Some(seg[11]),
            0xC0..=0xC2 if f.is_none() => f = Some(Frame::new(&t, seg, m == 0xC2, want_w, want_h)?),
            0xDA => {
                let fr = f.as_mut().ok_or("jpeg scan before frame")?;
                scans += 1;
                if scans > MAX_SCANS {
                    break;
                }
                let sc = fr.scan_header(seg)?;
                if scans == 1 {
                    fr.pick_color(&t);
                    if !fr.prog && sc.ns == fr.comps.len() {
                        fr.stream(&t, &sc, d, pos);
                        return f.map(Frame::finish).ok_or("bad jpeg");
                    }
                }
                pos = fr.scan(&t, &sc, d, pos)?;
            }
            m if is_sof(m) => return Err("unsupported jpeg type"),
            _ => {}
        }
    }
    let mut fr = f.ok_or("jpeg has no frame")?;
    if scans == 0 {
        return Err("jpeg has no image data");
    }
    fr.finish_coefs(&t);
    Ok(fr.finish())
}
