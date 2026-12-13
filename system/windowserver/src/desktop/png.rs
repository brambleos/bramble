const LEN_BASE: [u16; 29] = [3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131, 163, 195, 227, 258];
const LEN_EXTRA: [u8; 29] = [0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0];
const DIST_BASE: [u16; 30] = [1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537, 2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577];
const DIST_EXTRA: [u8; 30] = [0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13, 13];
const WINDOW: usize = 32768;
const HASH_BITS: u32 = 15;

struct Bits {
    out: Vec<u8>,
    acc: u64,
    n: u32,
}

impl Bits {
    fn put(&mut self, v: u32, n: u32) {
        self.acc |= (v as u64) << self.n;
        self.n += n;
        while self.n >= 8 {
            self.out.push(self.acc as u8);
            self.acc >>= 8;
            self.n -= 8;
        }
    }

    fn code(&mut self, c: u32, len: u32) {
        self.put(c.reverse_bits() >> (32 - len), len);
    }

    fn literal(&mut self, v: u32) {
        match v {
            0..=143 => self.code(0x30 + v, 8),
            144..=255 => self.code(0x190 + v - 144, 9),
            256..=279 => self.code(v - 256, 7),
            _ => self.code(0xC0 + v - 280, 8),
        }
    }

    fn finish(mut self) -> Vec<u8> {
        if self.n > 0 {
            self.out.push(self.acc as u8);
        }
        self.out
    }
}

fn deflate(data: &[u8]) -> Vec<u8> {
    let mut b = Bits { out: Vec::with_capacity(data.len() / 4 + 64), acc: 0, n: 0 };
    b.put(1, 1);
    b.put(1, 2);
    let mut head = vec![usize::MAX; 1 << HASH_BITS];
    let hash = |i: usize| ((data[i] as u32) << 16 | (data[i + 1] as u32) << 8 | data[i + 2] as u32).wrapping_mul(0x9E37_79B1) >> (32 - HASH_BITS);
    let n = data.len();
    let mut i = 0;
    while i < n {
        let mut best = 0;
        let mut dist = 0;
        if i + 3 <= n {
            let h = hash(i) as usize;
            let cand = head[h];
            head[h] = i;
            if cand != usize::MAX && i - cand <= WINDOW && i > cand {
                let max = (n - i).min(258);
                let mut l = 0;
                while l < max && data[cand + l] == data[i + l] {
                    l += 1;
                }
                if l >= 3 {
                    best = l;
                    dist = i - cand;
                }
            }
        }
        if best == 0 {
            b.literal(data[i] as u32);
            i += 1;
            continue;
        }
        let lc = LEN_BASE.iter().rposition(|&v| v as usize <= best).unwrap_or(0);
        b.literal(257 + lc as u32);
        b.put((best - LEN_BASE[lc] as usize) as u32, LEN_EXTRA[lc] as u32);
        let dc = DIST_BASE.iter().rposition(|&v| v as usize <= dist).unwrap_or(0);
        b.code(dc as u32, 5);
        b.put((dist - DIST_BASE[dc] as usize) as u32, DIST_EXTRA[dc] as u32);
        let end = i + best;
        i += 1;
        while i < end {
            if i + 3 <= n {
                head[hash(i) as usize] = i;
            }
            i += 1;
        }
    }
    b.literal(256);
    b.finish()
}

fn adler(data: &[u8]) -> u32 {
    let (mut a, mut b) = (1u32, 0u32);
    for chunk in data.chunks(5552) {
        for &x in chunk {
            a += x as u32;
            b += a;
        }
        a %= 65521;
        b %= 65521;
    }
    b << 16 | a
}

fn crc(parts: &[&[u8]]) -> u32 {
    let mut c = 0xFFFF_FFFFu32;
    for p in parts {
        for &x in *p {
            c ^= x as u32;
            for _ in 0..8 {
                c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
            }
        }
    }
    !c
}

fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    out.extend_from_slice(&crc(&[kind, data]).to_be_bytes());
}

pub fn encode(w: u32, h: u32, px: &[u32], alpha: bool) -> Vec<u8> {
    let bpp = if alpha { 4 } else { 3 };
    let stride = w as usize * bpp;
    let mut raw = Vec::with_capacity((stride + 1) * h as usize);
    let mut row = vec![0u8; stride];
    for y in 0..h as usize {
        for (x, &p) in px[y * w as usize..(y + 1) * w as usize].iter().enumerate() {
            let a = p >> 24;
            let un = |c: u32| if !alpha || a == 255 || a == 0 { c } else { (c * 255 / a).min(255) };
            let o = x * bpp;
            row[o] = un((p >> 16) & 0xFF) as u8;
            row[o + 1] = un((p >> 8) & 0xFF) as u8;
            row[o + 2] = un(p & 0xFF) as u8;
            if alpha {
                row[o + 3] = a as u8;
            }
        }
        raw.push(1);
        for i in 0..stride {
            let left = if i >= bpp { row[i - bpp] } else { 0 };
            raw.push(row[i].wrapping_sub(left));
        }
    }
    let mut z = vec![0x78, 0x01];
    z.extend_from_slice(&deflate(&raw));
    z.extend_from_slice(&adler(&raw).to_be_bytes());
    let mut out = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&w.to_be_bytes());
    ihdr.extend_from_slice(&h.to_be_bytes());
    ihdr.extend_from_slice(&[8, if alpha { 6 } else { 2 }, 0, 0, 0]);
    chunk(&mut out, b"IHDR", &ihdr);
    chunk(&mut out, b"IDAT", &z);
    chunk(&mut out, b"IEND", &[]);
    out
}
