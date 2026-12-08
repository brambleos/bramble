use alloc::boxed::Box;
use alloc::vec::Vec;

use super::image::{buffer, table};

const LBASE: [u16; 29] = [3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131, 163, 195, 227, 258];
const LEXT: [u8; 29] = [0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0];
const DBASE: [u16; 30] = [
    1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537, 2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
];
const DEXT: [u8; 30] = [0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13, 13];
const ORDER: [usize; 19] = [16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15];

const FAST: u32 = 10;
const WIN: usize = 1 << 15;
const CAP: usize = 1 << 17;

struct Huff {
    fast: Box<[u16; 1 << FAST]>,
    count: [u16; 16],
    first: [u32; 16],
    start: [u32; 16],
    sym: Box<[u16; 288]>,
}

impl Huff {
    fn new() -> Result<Huff, &'static str> {
        Ok(Huff { fast: table(0)?, count: [0; 16], first: [0; 16], start: [0; 16], sym: table(0)? })
    }

    fn build(&mut self, lens: &[u8]) -> Result<(), &'static str> {
        self.count = [0; 16];
        for &l in lens {
            self.count[(l & 15) as usize] += 1;
        }
        self.count[0] = 0;
        let mut left = 1i32;
        for &c in &self.count[1..] {
            left = (left << 1) - c as i32;
            if left < 0 {
                return Err("bad huffman code");
            }
        }
        let mut offs = [0u16; 16];
        let mut next = [0u32; 16];
        for l in 1..15 {
            offs[l + 1] = offs[l] + self.count[l];
        }
        for l in 1..16 {
            next[l] = (next[l - 1] + self.count[l - 1] as u32) << 1;
            self.first[l] = next[l];
            self.start[l] = offs[l] as u32;
        }
        self.fast.fill(0);
        for (s, &l) in lens.iter().enumerate() {
            let l = (l & 15) as usize;
            if l == 0 {
                continue;
            }
            if let Some(slot) = self.sym.get_mut(offs[l] as usize) {
                *slot = s as u16;
            }
            offs[l] += 1;
            let code = next[l];
            next[l] += 1;
            if l as u32 <= FAST {
                let rev = (code.reverse_bits() >> (32 - l)) as usize;
                let e = s as u16 | (l as u16) << 9;
                for f in self.fast.iter_mut().skip(rev).step_by(1 << l) {
                    *f = e;
                }
            }
        }
        Ok(())
    }
}

struct Bits<'a> {
    d: &'a [u8],
    pos: usize,
    end: usize,
    png: bool,
    buf: u64,
    n: u32,
    over: u32,
}

impl Bits<'_> {
    fn next_chunk(&mut self) -> bool {
        if !self.png {
            return false;
        }
        let p = self.end + 4;
        if self.d.get(p + 4..p + 8) != Some(b"IDAT") {
            return false;
        }
        let len = self.d.get(p..p + 4).map_or(0, |b| u32::from_be_bytes([b[0], b[1], b[2], b[3]])) as usize;
        self.pos = p + 8;
        self.end = self.pos.saturating_add(len).min(self.d.len());
        true
    }

    fn byte(&mut self) -> Option<u8> {
        loop {
            if self.pos < self.end {
                let b = self.d.get(self.pos).copied();
                self.pos += 1;
                return b;
            }
            if !self.next_chunk() {
                return None;
            }
        }
    }

    #[inline(always)]
    fn refill(&mut self) {
        if self.n > 56 {
            return;
        }
        if self.pos + 8 <= self.end
            && let Some(b) = self.d.get(self.pos..self.pos + 8)
        {
            let v = u64::from_le_bytes(<[u8; 8]>::try_from(b).unwrap_or_default());
            self.buf |= v << self.n;
            let k = (63 - self.n) >> 3;
            self.pos += k as usize;
            self.n += k << 3;
            return;
        }
        while self.n <= 56 {
            let b = match self.byte() {
                Some(b) => b,
                None => {
                    self.over += 1;
                    0
                }
            };
            self.buf |= (b as u64) << self.n;
            self.n += 8;
        }
    }

    #[inline(always)]
    fn take(&mut self, k: u32) -> u32 {
        let v = (self.buf & ((1u64 << k) - 1)) as u32;
        self.buf >>= k;
        self.n -= k;
        v
    }

    fn bits(&mut self, k: u32) -> u32 {
        self.refill();
        self.take(k)
    }

    fn short(&self) -> bool {
        self.n < 8 * self.over
    }

    #[inline(always)]
    fn decode(&mut self, h: &Huff) -> Result<u16, &'static str> {
        let e = h.fast[(self.buf & ((1 << FAST) - 1)) as usize];
        if e != 0 {
            self.take((e >> 9) as u32);
            return Ok(e & 511);
        }
        let r = (self.buf as u32).reverse_bits();
        for l in FAST as usize + 1..16 {
            let code = r >> (32 - l);
            let k = code.wrapping_sub(h.first[l]);
            if k < h.count[l] as u32 {
                self.take(l as u32);
                return h.sym.get((h.start[l] + k) as usize).copied().ok_or("bad code");
            }
        }
        Err("bad huffman data")
    }
}

struct Out<F> {
    w: Vec<u8>,
    p: usize,
    start: usize,
    sink: F,
    stop: bool,
}

impl<F: FnMut(&[u8]) -> Result<bool, &'static str>> Out<F> {
    fn flush(&mut self) -> Result<(), &'static str> {
        if self.p > self.start && !(self.sink)(&self.w[self.start..self.p])? {
            self.stop = true;
        }
        if self.p > WIN {
            self.w.copy_within(self.p - WIN..self.p, 0);
            self.p = WIN;
        }
        self.start = self.p;
        Ok(())
    }
}

pub fn zlib<F>(d: &[u8], start: usize, end: usize, png: bool, sink: F) -> Result<(), &'static str>
where
    F: FnMut(&[u8]) -> Result<bool, &'static str>,
{
    let end = end.min(d.len());
    let mut s = Bits { d, pos: start.min(end), end, png, buf: 0, n: 0, over: 0 };
    let cmf = s.bits(8);
    let flg = s.bits(8);
    if cmf & 15 != 8 || cmf >> 4 > 7 || !(cmf << 8 | flg).is_multiple_of(31) || flg & 0x20 != 0 {
        return Err("bad zlib header");
    }
    let mut o = Out { w: buffer(CAP + 16, 0u8)?, p: 0, start: 0, sink, stop: false };
    let mut lit = Huff::new()?;
    let mut dist = Huff::new()?;
    let mut lens = [0u8; 320];
    loop {
        let last = s.bits(1);
        match s.bits(2) {
            0 => {
                stored(&mut s, &mut o)?;
                if o.stop {
                    return Ok(());
                }
            }
            1 => {
                lens[..144].fill(8);
                lens[144..256].fill(9);
                lens[256..280].fill(7);
                lens[280..288].fill(8);
                lit.build(&lens[..288])?;
                dist.build(&[5; 30])?;
                if !block(&mut s, &mut o, &lit, &dist)? {
                    return Ok(());
                }
            }
            2 => {
                dynamic(&mut s, &mut lit, &mut dist, &mut lens)?;
                if !block(&mut s, &mut o, &lit, &dist)? {
                    return Ok(());
                }
            }
            _ => return Err("bad deflate block"),
        }
        if s.short() {
            return Err("truncated deflate data");
        }
        if last == 1 {
            break;
        }
    }
    o.flush()
}

fn stored<F>(s: &mut Bits, o: &mut Out<F>) -> Result<(), &'static str>
where
    F: FnMut(&[u8]) -> Result<bool, &'static str>,
{
    s.take(s.n & 7);
    let len = s.bits(16);
    let nlen = s.bits(16);
    if len != !nlen & 0xFFFF {
        return Err("bad stored block");
    }
    let mut left = len as usize;
    while left > 0 && s.n >= 8 {
        if o.p >= CAP {
            o.flush()?;
        }
        o.w[o.p] = s.take(8) as u8;
        o.p += 1;
        left -= 1;
    }
    if s.short() {
        return Err("truncated deflate data");
    }
    if left > 0 {
        s.buf = 0;
    }
    while left > 0 {
        if s.pos >= s.end && !s.next_chunk() {
            return Err("truncated deflate data");
        }
        if o.p >= CAP {
            o.flush()?;
            if o.stop {
                return Ok(());
            }
        }
        let k = left.min(s.end - s.pos).min(CAP - o.p);
        let src = s.d.get(s.pos..s.pos + k).ok_or("truncated deflate data")?;
        o.w[o.p..o.p + k].copy_from_slice(src);
        o.p += k;
        s.pos += k;
        left -= k;
    }
    Ok(())
}

fn dynamic(s: &mut Bits, lit: &mut Huff, dist: &mut Huff, lens: &mut [u8; 320]) -> Result<(), &'static str> {
    let nlit = s.bits(5) as usize + 257;
    let ndist = s.bits(5) as usize + 1;
    let ncl = s.bits(4) as usize + 4;
    if nlit > 286 || ndist > 30 {
        return Err("bad deflate lengths");
    }
    let mut cl = [0u8; 19];
    for &i in &ORDER[..ncl] {
        cl[i] = s.bits(3) as u8;
    }
    lit.build(&cl)?;
    let total = nlit + ndist;
    let mut i = 0;
    while i < total {
        s.refill();
        let sym = s.decode(lit)?;
        let (v, rep) = match sym {
            0..=15 => (sym as u8, 1),
            16 => {
                if i == 0 {
                    return Err("bad deflate lengths");
                }
                (lens[i - 1], 3 + s.take(2) as usize)
            }
            17 => (0, 3 + s.take(3) as usize),
            18 => (0, 11 + s.take(7) as usize),
            _ => return Err("bad deflate lengths"),
        };
        if i + rep > total {
            return Err("bad deflate lengths");
        }
        lens[i..i + rep].fill(v);
        i += rep;
        if s.short() {
            return Err("truncated deflate data");
        }
    }
    if lens[256] == 0 {
        return Err("bad deflate lengths");
    }
    lit.build(&lens[..nlit])?;
    dist.build(&lens[nlit..total])
}

fn block<F>(s: &mut Bits, o: &mut Out<F>, lit: &Huff, dist: &Huff) -> Result<bool, &'static str>
where
    F: FnMut(&[u8]) -> Result<bool, &'static str>,
{
    loop {
        if o.p > CAP - 258 {
            o.flush()?;
            if o.stop {
                return Ok(false);
            }
        }
        if s.short() {
            return Err("truncated deflate data");
        }
        s.refill();
        let sym = s.decode(lit)? as usize;
        if sym < 256 {
            o.w[o.p] = sym as u8;
            o.p += 1;
            continue;
        }
        if sym == 256 {
            return Ok(true);
        }
        let i = sym - 257;
        if i >= 29 {
            return Err("bad deflate length");
        }
        let len = LBASE[i] as usize + s.take(LEXT[i] as u32) as usize;
        let ds = s.decode(dist)? as usize;
        if ds >= 30 {
            return Err("bad deflate distance");
        }
        let dd = DBASE[ds] as usize + s.take(DEXT[ds] as u32) as usize;
        if dd > o.p {
            return Err("bad deflate distance");
        }
        let (p, from) = (o.p, o.p - dd);
        if dd >= 8 {
            let mut i = 0;
            while i < len {
                let c: [u8; 8] = o.w[from + i..from + i + 8].try_into().unwrap_or_default();
                o.w[p + i..p + i + 8].copy_from_slice(&c);
                i += 8;
            }
        } else if dd == 1 {
            let b = o.w[from];
            o.w[p..p + len].fill(b);
        } else {
            for i in 0..len {
                o.w[p + i] = o.w[from + i];
            }
        }
        o.p += len;
    }
}
