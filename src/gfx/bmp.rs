use super::image::{self, Image, Shrink, buffer, premul};

fn le16(d: &[u8], o: usize) -> u32 {
    d.get(o..o + 2).map_or(0, |b| u16::from_le_bytes([b[0], b[1]]) as u32)
}

fn le32(d: &[u8], o: usize) -> u32 {
    d.get(o..o + 4).map_or(0, |b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

struct Header {
    w: u32,
    h: u32,
    up: bool,
    bpp: u32,
    comp: u32,
    off: usize,
    masks: [u32; 4],
    pal: usize,
    pal_n: usize,
    pal_sz: usize,
}

fn header(d: &[u8]) -> Option<Header> {
    if !d.starts_with(b"BM") {
        return None;
    }
    let hs = le32(d, 14) as usize;
    let (w, h, bpp, comp) = match hs {
        12 => (le16(d, 18) as i32, le16(d, 20) as i32, le16(d, 24), 0),
        40..=1024 => (le32(d, 18) as i32, le32(d, 22) as i32, le16(d, 28), le32(d, 30)),
        _ => return None,
    };
    if w <= 0 || h == 0 || d.len() < 14 + hs {
        return None;
    }
    let mut pal = 14 + hs;
    let masks = match (comp, bpp) {
        (3 | 6, _) => {
            let at = if hs >= 52 { 54 } else { 14 + hs };
            if hs < 52 {
                pal += if comp == 6 { 16 } else { 12 };
            }
            let a = if comp == 6 || hs >= 56 { le32(d, at + 12) } else { 0 };
            [le32(d, at), le32(d, at + 4), le32(d, at + 8), a]
        }
        (_, 16) => [0x7C00, 0x03E0, 0x001F, 0],
        _ => [0x00FF_0000, 0x0000_FF00, 0x0000_00FF, 0],
    };
    let used = if hs >= 40 { le32(d, 46) as usize } else { 0 };
    let pal_n = if bpp <= 8 { if used > 0 && used < 1 << bpp { used } else { 1 << bpp } } else { 0 };
    Some(Header {
        w: w as u32,
        h: h.unsigned_abs(),
        up: h > 0,
        bpp,
        comp,
        off: le32(d, 10) as usize,
        masks,
        pal,
        pal_n,
        pal_sz: if hs == 12 { 3 } else { 4 },
    })
}

pub fn probe(d: &[u8]) -> Option<(u32, u32)> {
    header(d).map(|h| (h.w, h.h))
}

struct Field {
    shift: u32,
    bits: u32,
}

impl Field {
    fn new(m: u32) -> Field {
        if m == 0 {
            return Field { shift: 0, bits: 0 };
        }
        let shift = m.trailing_zeros();
        Field { shift, bits: (m >> shift).trailing_ones() }
    }

    fn get(&self, v: u32, empty: u8) -> u8 {
        if self.bits == 0 {
            return empty;
        }
        let x = (v >> self.shift) & ((1u64 << self.bits) - 1) as u32;
        if self.bits >= 8 {
            (x >> (self.bits - 8)) as u8
        } else {
            let max = (1u32 << self.bits) - 1;
            ((x * 255 + max / 2) / max) as u8
        }
    }
}

pub fn decode(d: &[u8], want_w: u32, want_h: u32) -> Result<Image, &'static str> {
    let hd = header(d).ok_or("bad bmp header")?;
    image::check(hd.w, hd.h)?;
    match (hd.bpp, hd.comp) {
        (1 | 4 | 8, 0) | (16, 0 | 3) | (24, 0) | (32, 0 | 3 | 6) => {}
        (_, 1 | 2 | 4 | 5) => return Err("compressed bmp not supported"),
        _ => return Err("unsupported bmp"),
    }
    let (w, h) = (hd.w as usize, hd.h as usize);
    let bytes = (w * hd.bpp as usize).div_ceil(8);
    let stride = bytes.div_ceil(4) * 4;
    let need = hd.off.checked_add(stride * (h - 1) + bytes).ok_or("truncated bmp")?;
    if need > d.len() {
        return Err("truncated bmp");
    }
    let mut pal = buffer(256, 0xFF00_0000u32)?;
    for (i, p) in pal.iter_mut().take(hd.pal_n).enumerate() {
        let o = hd.pal + i * hd.pal_sz;
        if let Some(c) = d.get(o..o + 3) {
            *p = 0xFF00_0000 | (c[2] as u32) << 16 | (c[1] as u32) << 8 | c[0] as u32;
        }
    }
    let f = hd.masks.map(Field::new);
    let plain = hd.masks[..3] == [0x00FF_0000, 0x0000_FF00, 0x0000_00FF];
    let k = image::shift(hd.w, hd.h, want_w, want_h);
    let mut s = Shrink::new(hd.w, hd.h, k, false)?;
    for row in 0..h {
        let y = if hd.up { h - 1 - row } else { row };
        let o = hd.off + row * stride;
        let src = d.get(o..o + bytes).ok_or("truncated bmp")?;
        let out = s.line(y);
        match hd.bpp {
            1 | 4 => {
                let b = hd.bpp as usize;
                let per = 8 / b;
                let mask = (1u8 << b) - 1;
                for (os, &v) in out.chunks_mut(per).zip(src) {
                    for (j, o) in os.iter_mut().enumerate() {
                        *o = pal[((v >> (8 - b * (j + 1))) & mask) as usize];
                    }
                }
            }
            8 => {
                for (o, &i) in out.iter_mut().zip(src) {
                    *o = pal[i as usize];
                }
            }
            24 => {
                for (o, c) in out.iter_mut().zip(src.as_chunks::<3>().0) {
                    *o = 0xFF00_0000 | (c[2] as u32) << 16 | (c[1] as u32) << 8 | c[0] as u32;
                }
            }
            32 if plain && f[3].bits == 0 => {
                for (o, c) in out.iter_mut().zip(src.as_chunks::<4>().0) {
                    *o = 0xFF00_0000 | (c[2] as u32) << 16 | (c[1] as u32) << 8 | c[0] as u32;
                }
            }
            _ => {
                let n = hd.bpp as usize / 8;
                for (o, c) in out.iter_mut().zip(src.chunks_exact(n)) {
                    let v = if n == 2 { c[0] as u32 | (c[1] as u32) << 8 } else { u32::from_le_bytes([c[0], c[1], c[2], c[3]]) };
                    *o = premul(f[0].get(v, 0), f[1].get(v, 0), f[2].get(v, 0), f[3].get(v, 255));
                }
            }
        }
        s.commit(y);
    }
    Ok(s.finish())
}
