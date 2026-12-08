use alloc::vec::Vec;

use super::image::{self, Image, Shrink, buffer};

fn le16(d: &[u8], o: usize) -> usize {
    d.get(o..o + 2).map_or(0, |b| u16::from_le_bytes([b[0], b[1]]) as usize)
}

pub fn probe(d: &[u8]) -> Option<(u32, u32)> {
    if d.len() < 13 {
        return None;
    }
    Some((le16(d, 6) as u32, le16(d, 8) as u32))
}

fn skip(d: &[u8], mut pos: usize) -> Option<usize> {
    loop {
        let n = *d.get(pos)? as usize;
        pos += 1 + n;
        if n == 0 {
            return Some(pos);
        }
    }
}

fn palette(d: &[u8], pos: usize, n: usize, pal: &mut [u32]) -> Option<usize> {
    let body = d.get(pos..pos + 3 * n)?;
    for (p, c) in pal.iter_mut().zip(body.as_chunks::<3>().0) {
        *p = 0xFF00_0000 | (c[0] as u32) << 16 | (c[1] as u32) << 8 | c[2] as u32;
    }
    Some(pos + 3 * n)
}

struct Codes<'a> {
    d: &'a [u8],
    pos: usize,
    left: usize,
    buf: u32,
    n: u32,
}

impl Codes<'_> {
    fn byte(&mut self) -> Option<u8> {
        while self.left == 0 {
            let n = *self.d.get(self.pos)? as usize;
            self.pos += 1;
            if n == 0 {
                return None;
            }
            self.left = n;
        }
        let b = *self.d.get(self.pos)?;
        self.pos += 1;
        self.left -= 1;
        Some(b)
    }

    fn code(&mut self, size: u32) -> Option<usize> {
        while self.n < size {
            self.buf |= (self.byte()? as u32) << self.n;
            self.n += 8;
        }
        let c = self.buf & ((1 << size) - 1);
        self.buf >>= size;
        self.n -= size;
        Some(c as usize)
    }
}

struct Frame {
    left: usize,
    top: usize,
    fw: usize,
    fh: usize,
    interlace: bool,
    x: usize,
    i: usize,
    row: Vec<u32>,
}

impl Frame {
    fn y(&self) -> usize {
        let (h, i) = (self.fh, self.i);
        let p = [h.div_ceil(8), (h + 3) / 8, (h + 1) / 4];
        if !self.interlace {
            i
        } else if i < p[0] {
            i * 8
        } else if i < p[0] + p[1] {
            (i - p[0]) * 8 + 4
        } else if i < p[0] + p[1] + p[2] {
            (i - p[0] - p[1]) * 4 + 2
        } else {
            (i - p[0] - p[1] - p[2]) * 2 + 1
        }
    }

    fn flush(&mut self, s: &mut Shrink, w: usize) {
        let y = self.top + self.y();
        if self.interlace {
            for (x, &p) in self.row.iter().enumerate() {
                s.put(x, y, p);
            }
        } else {
            s.line(y)[..w].copy_from_slice(&self.row[..w]);
            s.commit(y);
        }
        let end = (self.left + self.fw).min(w);
        if self.left < end {
            self.row[self.left..end].fill(0);
        }
        self.x = 0;
        self.i += 1;
    }
}

pub fn decode(d: &[u8], want_w: u32, want_h: u32) -> Result<Image, &'static str> {
    let (w32, h32) = probe(d).ok_or("bad gif header")?;
    image::check(w32, h32)?;
    let (w, h) = (w32 as usize, h32 as usize);
    let mut pal = buffer(256, 0xFF00_0000u32)?;
    let flags = d[10];
    let mut pos = 13;
    if flags & 0x80 != 0 {
        pos = palette(d, pos, 2 << (flags & 7), &mut pal).ok_or("truncated gif")?;
    }
    let mut trans = None;
    loop {
        match d.get(pos) {
            Some(0x21) => {
                if d.get(pos + 1) == Some(&0xF9) && d.get(pos + 2) == Some(&4) {
                    let f = d.get(pos + 3).copied().unwrap_or(0);
                    trans = (f & 1 != 0).then(|| d.get(pos + 6).copied().unwrap_or(0));
                }
                pos = skip(d, pos + 2).ok_or("truncated gif")?;
            }
            Some(0x2C) => break,
            _ => return Err("gif has no image"),
        }
    }
    let packed = *d.get(pos + 9).ok_or("truncated gif")?;
    let mut f = Frame {
        left: le16(d, pos + 1),
        top: le16(d, pos + 3),
        fw: le16(d, pos + 5),
        fh: le16(d, pos + 7),
        interlace: packed & 0x40 != 0,
        x: 0,
        i: 0,
        row: buffer(w, 0)?,
    };
    pos += 10;
    if packed & 0x80 != 0 {
        pos = palette(d, pos, 2 << (packed & 7), &mut pal).ok_or("truncated gif")?;
    }
    if let Some(t) = trans {
        pal[t as usize] = 0;
    }
    let min = *d.get(pos).ok_or("truncated gif")? as u32;
    if !(2..=8).contains(&min) {
        return Err("bad gif data");
    }
    let k = image::shift(w32, h32, want_w, want_h);
    let mut s = Shrink::new(w32, h32, k, f.interlace)?;
    let first = f.top.min(h);
    if !f.interlace {
        for y in 0..first {
            s.line(y).fill(0);
            s.commit(y);
        }
    }
    let mut prefix = buffer(4096, 0u16)?;
    let mut suffix = buffer(4096, 0u8)?;
    let mut lead = buffer(4096, 0u8)?;
    let mut len = buffer(4096, 0u16)?;
    let mut stack = buffer(4097, 0u8)?;
    let clear = 1usize << min;
    for i in 0..clear {
        suffix[i] = i as u8;
        lead[i] = i as u8;
        len[i] = 1;
    }
    let mut c = Codes { d, pos: pos + 1, left: 0, buf: 0, n: 0 };
    let (mut size, mut next, mut prev) = (min + 1, clear + 2, None::<usize>);
    let rows = if f.interlace { f.fh } else { f.fh.min(h.saturating_sub(f.top)) };
    while f.i < rows {
        let Some(code) = c.code(size) else { break };
        if code == clear {
            size = min + 1;
            next = clear + 2;
            prev = None;
            continue;
        }
        if code == clear + 1 {
            break;
        }
        let cur = match prev {
            Some(p) if code == next && next < 4096 => {
                prefix[next] = p as u16;
                suffix[next] = lead[p];
                lead[next] = lead[p];
                len[next] = len[p] + 1;
                next += 1;
                code
            }
            Some(p) if code < next => {
                if next < 4096 {
                    prefix[next] = p as u16;
                    suffix[next] = lead[code];
                    lead[next] = lead[p];
                    len[next] = len[p] + 1;
                    next += 1;
                }
                code
            }
            None if code < clear => code,
            _ => break,
        };
        if next == 1 << size && size < 12 {
            size += 1;
        }
        prev = Some(cur);
        let n = (len[cur] as usize).min(4096);
        let mut at = cur;
        for slot in stack[..n].iter_mut().rev() {
            *slot = suffix[at];
            at = prefix[at] as usize;
        }
        for &i in &stack[..n] {
            let x = f.left + f.x;
            if x < w {
                f.row[x] = pal[i as usize];
            }
            f.x += 1;
            if f.x == f.fw {
                f.flush(&mut s, w);
                if f.i >= rows {
                    break;
                }
            }
        }
    }
    if f.x > 0 && f.i < rows {
        f.flush(&mut s, w);
    }
    if !f.interlace {
        let done = first + f.i.min(rows);
        for y in done..h {
            s.line(y).fill(0);
            s.commit(y);
        }
    }
    Ok(s.finish())
}
