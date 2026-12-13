use alloc::vec::Vec;

pub fn md4(data: &[u8]) -> [u8; 16] {
    let mut h = [0x67452301u32, 0xefcdab89, 0x98badcfe, 0x10325476];
    let f = |x: u32, y: u32, z: u32| (x & y) | (!x & z);
    let g = |x: u32, y: u32, z: u32| (x & y) | (x & z) | (y & z);
    let hh = |x: u32, y: u32, z: u32| x ^ y ^ z;
    let mut block = |chunk: &[u8; 64]| {
        let mut x = [0u32; 16];
        for (i, w) in x.iter_mut().enumerate() {
            *w = u32::from_le_bytes([chunk[i * 4], chunk[i * 4 + 1], chunk[i * 4 + 2], chunk[i * 4 + 3]]);
        }
        let (mut a, mut b, mut c, mut d) = (h[0], h[1], h[2], h[3]);
        for &i in &[0usize, 4, 8, 12] {
            a = a.wrapping_add(f(b, c, d)).wrapping_add(x[i]).rotate_left(3);
            d = d.wrapping_add(f(a, b, c)).wrapping_add(x[i + 1]).rotate_left(7);
            c = c.wrapping_add(f(d, a, b)).wrapping_add(x[i + 2]).rotate_left(11);
            b = b.wrapping_add(f(c, d, a)).wrapping_add(x[i + 3]).rotate_left(19);
        }
        for &i in &[0usize, 1, 2, 3] {
            a = a.wrapping_add(g(b, c, d)).wrapping_add(x[i]).wrapping_add(0x5a827999).rotate_left(3);
            d = d.wrapping_add(g(a, b, c)).wrapping_add(x[i + 4]).wrapping_add(0x5a827999).rotate_left(5);
            c = c.wrapping_add(g(d, a, b)).wrapping_add(x[i + 8]).wrapping_add(0x5a827999).rotate_left(9);
            b = b.wrapping_add(g(c, d, a)).wrapping_add(x[i + 12]).wrapping_add(0x5a827999).rotate_left(13);
        }
        for &i in &[0usize, 2, 1, 3] {
            a = a.wrapping_add(hh(b, c, d)).wrapping_add(x[i]).wrapping_add(0x6ed9eba1).rotate_left(3);
            d = d.wrapping_add(hh(a, b, c)).wrapping_add(x[i + 8]).wrapping_add(0x6ed9eba1).rotate_left(9);
            c = c.wrapping_add(hh(d, a, b)).wrapping_add(x[i + 4]).wrapping_add(0x6ed9eba1).rotate_left(11);
            b = b.wrapping_add(hh(c, d, a)).wrapping_add(x[i + 12]).wrapping_add(0x6ed9eba1).rotate_left(15);
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
    };
    let (blocks, rest) = data.as_chunks::<64>();
    blocks.iter().for_each(&mut block);
    let mut tail = [0u8; 128];
    tail[..rest.len()].copy_from_slice(rest);
    tail[rest.len()] = 0x80;
    let n = if rest.len() < 56 { 64 } else { 128 };
    tail[n - 8..n].copy_from_slice(&((data.len() as u64) * 8).to_le_bytes());
    tail[..n].as_chunks::<64>().0.iter().for_each(&mut block);
    let mut out = [0u8; 16];
    for (i, w) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&w.to_le_bytes());
    }
    out
}

const MD5_K: [u32; 64] = [
    0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee, 0xf57c0faf, 0x4787c62a, 0xa8304613, 0xfd469501, 0x698098d8, 0x8b44f7af, 0xffff5bb1, 0x895cd7be, 0x6b901122,
    0xfd987193, 0xa679438e, 0x49b40821, 0xf61e2562, 0xc040b340, 0x265e5a51, 0xe9b6c7aa, 0xd62f105d, 0x02441453, 0xd8a1e681, 0xe7d3fbc8, 0x21e1cde6, 0xc33707d6,
    0xf4d50d87, 0x455a14ed, 0xa9e3e905, 0xfcefa3f8, 0x676f02d9, 0x8d2a4c8a, 0xfffa3942, 0x8771f681, 0x6d9d6122, 0xfde5380c, 0xa4beea44, 0x4bdecfa9, 0xf6bb4b60,
    0xbebfbc70, 0x289b7ec6, 0xeaa127fa, 0xd4ef3085, 0x04881d05, 0xd9d4d039, 0xe6db99e5, 0x1fa27cf8, 0xc4ac5665, 0xf4292244, 0x432aff97, 0xab9423a7, 0xfc93a039,
    0x655b59c3, 0x8f0ccc92, 0xffeff47d, 0x85845dd1, 0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1, 0xf7537e82, 0xbd3af235, 0x2ad7d2bb, 0xeb86d391,
];

const MD5_S: [u32; 16] = [7, 12, 17, 22, 5, 9, 14, 20, 4, 11, 16, 23, 6, 10, 15, 21];

#[derive(Clone)]
pub struct Md5 {
    h: [u32; 4],
    buf: [u8; 64],
    used: usize,
    len: u64,
}

impl Md5 {
    pub fn new() -> Self {
        Self { h: [0x67452301, 0xefcdab89, 0x98badcfe, 0x10325476], buf: [0; 64], used: 0, len: 0 }
    }

    fn block(h: &mut [u32; 4], chunk: &[u8; 64]) {
        let mut m = [0u32; 16];
        for (i, w) in m.iter_mut().enumerate() {
            *w = u32::from_le_bytes([chunk[i * 4], chunk[i * 4 + 1], chunk[i * 4 + 2], chunk[i * 4 + 3]]);
        }
        let (mut a, mut b, mut c, mut d) = (h[0], h[1], h[2], h[3]);
        for i in 0..64 {
            let (f, g) = match i / 16 {
                0 => ((b & c) | (!b & d), i),
                1 => ((d & b) | (!d & c), (5 * i + 1) % 16),
                2 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | !d), (7 * i) % 16),
            };
            let sum = a.wrapping_add(f).wrapping_add(MD5_K[i]).wrapping_add(m[g]);
            a = d;
            d = c;
            c = b;
            b = b.wrapping_add(sum.rotate_left(MD5_S[(i / 16) * 4 + i % 4]));
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
    }

    pub fn update(&mut self, mut data: &[u8]) {
        self.len += data.len() as u64;
        if self.used > 0 {
            let take = (64 - self.used).min(data.len());
            self.buf[self.used..self.used + take].copy_from_slice(&data[..take]);
            self.used += take;
            data = &data[take..];
            if self.used < 64 {
                return;
            }
            let b = self.buf;
            Self::block(&mut self.h, &b);
            self.used = 0;
        }
        let (blocks, rest) = data.as_chunks::<64>();
        for b in blocks {
            Self::block(&mut self.h, b);
        }
        self.buf[..rest.len()].copy_from_slice(rest);
        self.used = rest.len();
    }

    pub fn finish(mut self) -> [u8; 16] {
        let bits = self.len * 8;
        self.update(&[0x80]);
        while self.used != 56 {
            self.update(&[0]);
        }
        self.update(&bits.to_le_bytes());
        let mut out = [0u8; 16];
        for (i, w) in self.h.iter().enumerate() {
            out[i * 4..i * 4 + 4].copy_from_slice(&w.to_le_bytes());
        }
        out
    }
}

const SHA256_K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74,
    0x80deb1fe, 0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d,
    0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e,
    0x92722c85, 0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5,
    0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3, 0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

#[derive(Clone)]
pub struct Sha256 {
    h: [u32; 8],
    buf: [u8; 64],
    used: usize,
    len: u64,
}

impl Sha256 {
    pub fn new() -> Self {
        Self { h: [0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19], buf: [0; 64], used: 0, len: 0 }
    }

    fn block(h: &mut [u32; 8], chunk: &[u8; 64]) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([chunk[i * 4], chunk[i * 4 + 1], chunk[i * 4 + 2], chunk[i * 4 + 3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
        }
        let mut v = *h;
        for i in 0..64 {
            let s1 = v[4].rotate_right(6) ^ v[4].rotate_right(11) ^ v[4].rotate_right(25);
            let ch = (v[4] & v[5]) ^ (!v[4] & v[6]);
            let t1 = v[7].wrapping_add(s1).wrapping_add(ch).wrapping_add(SHA256_K[i]).wrapping_add(w[i]);
            let s0 = v[0].rotate_right(2) ^ v[0].rotate_right(13) ^ v[0].rotate_right(22);
            let maj = (v[0] & v[1]) ^ (v[0] & v[2]) ^ (v[1] & v[2]);
            let t2 = s0.wrapping_add(maj);
            v = [t1.wrapping_add(t2), v[0], v[1], v[2], v[3].wrapping_add(t1), v[4], v[5], v[6]];
        }
        for (a, b) in h.iter_mut().zip(v) {
            *a = a.wrapping_add(b);
        }
    }

    pub fn update(&mut self, mut data: &[u8]) {
        self.len += data.len() as u64;
        if self.used > 0 {
            let take = (64 - self.used).min(data.len());
            self.buf[self.used..self.used + take].copy_from_slice(&data[..take]);
            self.used += take;
            data = &data[take..];
            if self.used < 64 {
                return;
            }
            let b = self.buf;
            Self::block(&mut self.h, &b);
            self.used = 0;
        }
        let (blocks, rest) = data.as_chunks::<64>();
        for b in blocks {
            Self::block(&mut self.h, b);
        }
        self.buf[..rest.len()].copy_from_slice(rest);
        self.used = rest.len();
    }

    pub fn finish(mut self) -> [u8; 32] {
        let bits = self.len * 8;
        self.update(&[0x80]);
        while self.used != 56 {
            self.update(&[0]);
        }
        self.update(&bits.to_be_bytes());
        let mut out = [0u8; 32];
        for (i, w) in self.h.iter().enumerate() {
            out[i * 4..i * 4 + 4].copy_from_slice(&w.to_be_bytes());
        }
        out
    }
}

pub fn sha256(data: &[u8]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(data);
    h.finish()
}

pub fn md5(data: &[u8]) -> [u8; 16] {
    let mut h = Md5::new();
    h.update(data);
    h.finish()
}

fn pads(key: &[u8], short: &mut [u8; 64]) {
    short.fill(0);
    short[..key.len()].copy_from_slice(key);
}

pub fn hmac_md5(key: &[u8], parts: &[&[u8]]) -> [u8; 16] {
    let mut k = [0u8; 64];
    if key.len() > 64 {
        pads(&md5(key), &mut k);
    } else {
        pads(key, &mut k);
    }
    let mut inner = Md5::new();
    inner.update(&k.map(|b| b ^ 0x36));
    for p in parts {
        inner.update(p);
    }
    let mut outer = Md5::new();
    outer.update(&k.map(|b| b ^ 0x5c));
    outer.update(&inner.finish());
    outer.finish()
}

pub fn hmac_sha256(key: &[u8], parts: &[&[u8]]) -> [u8; 32] {
    let mut k = [0u8; 64];
    if key.len() > 64 {
        pads(&sha256(key), &mut k);
    } else {
        pads(key, &mut k);
    }
    let mut inner = Sha256::new();
    inner.update(&k.map(|b| b ^ 0x36));
    for p in parts {
        inner.update(p);
    }
    let mut outer = Sha256::new();
    outer.update(&k.map(|b| b ^ 0x5c));
    outer.update(&inner.finish());
    outer.finish()
}

pub fn kdf(key: &[u8], label: &[u8], context: &[u8]) -> [u8; 16] {
    let full = hmac_sha256(key, &[&1u32.to_be_bytes(), label, &[0], context, &128u32.to_be_bytes()]);
    let mut out = [0u8; 16];
    out.copy_from_slice(&full[..16]);
    out
}

pub fn rc4(key: &[u8], data: &mut [u8]) {
    let mut s = [0u8; 256];
    for (i, b) in s.iter_mut().enumerate() {
        *b = i as u8;
    }
    let mut j = 0u8;
    for i in 0..256 {
        j = j.wrapping_add(s[i]).wrapping_add(key[i % key.len()]);
        s.swap(i, j as usize);
    }
    let (mut i, mut j) = (0u8, 0u8);
    for b in data.iter_mut() {
        i = i.wrapping_add(1);
        j = j.wrapping_add(s[i as usize]);
        s.swap(i as usize, j as usize);
        *b ^= s[s[i as usize].wrapping_add(s[j as usize]) as usize];
    }
}

pub fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

const fn sbox() -> [u8; 256] {
    let mut s = [0u8; 256];
    let (mut p, mut q) = (1u8, 1u8);
    loop {
        p = p ^ (p << 1) ^ if p & 0x80 != 0 { 0x1b } else { 0 };
        q ^= q << 1;
        q ^= q << 2;
        q ^= q << 4;
        if q & 0x80 != 0 {
            q ^= 0x09;
        }
        s[p as usize] = q ^ q.rotate_left(1) ^ q.rotate_left(2) ^ q.rotate_left(3) ^ q.rotate_left(4) ^ 0x63;
        if p == 1 {
            break;
        }
    }
    s[0] = 0x63;
    s
}

const SBOX: [u8; 256] = sbox();

const fn xtime(x: u8) -> u8 {
    (x << 1) ^ if x & 0x80 != 0 { 0x1b } else { 0 }
}

const fn ttable() -> [u32; 256] {
    let mut t = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let s = SBOX[i];
        let s2 = xtime(s);
        let s3 = s2 ^ s;
        t[i] = (s2 as u32) << 24 | (s as u32) << 16 | (s as u32) << 8 | s3 as u32;
        i += 1;
    }
    t
}

const T0: [u32; 256] = ttable();

#[derive(Clone)]
pub struct Aes {
    rk: [u32; 44],
}

impl Aes {
    pub fn new(key: &[u8; 16]) -> Self {
        let mut rk = [0u32; 44];
        for i in 0..4 {
            rk[i] = u32::from_be_bytes([key[i * 4], key[i * 4 + 1], key[i * 4 + 2], key[i * 4 + 3]]);
        }
        let mut rcon = 1u8;
        for i in 4..44 {
            let mut t = rk[i - 1];
            if i % 4 == 0 {
                t = t.rotate_left(8);
                t = (SBOX[(t >> 24) as usize] as u32) << 24 | (SBOX[(t >> 16 & 0xff) as usize] as u32) << 16 | (SBOX[(t >> 8 & 0xff) as usize] as u32) << 8 | SBOX[(t & 0xff) as usize] as u32;
                t ^= (rcon as u32) << 24;
                rcon = xtime(rcon);
            }
            rk[i] = rk[i - 4] ^ t;
        }
        Self { rk }
    }

    pub fn encrypt(&self, block: &mut [u8; 16]) {
        let w = |i: usize| u32::from_be_bytes([block[i * 4], block[i * 4 + 1], block[i * 4 + 2], block[i * 4 + 3]]);
        let mut s = [w(0) ^ self.rk[0], w(1) ^ self.rk[1], w(2) ^ self.rk[2], w(3) ^ self.rk[3]];
        let t = |x: u32, r: u32| T0[x as usize].rotate_right(r);
        for round in 1..10 {
            let k = &self.rk[round * 4..round * 4 + 4];
            let mut n = [0u32; 4];
            for c in 0..4 {
                n[c] = t(s[c] >> 24, 0) ^ t(s[(c + 1) % 4] >> 16 & 0xff, 8) ^ t(s[(c + 2) % 4] >> 8 & 0xff, 16) ^ t(s[(c + 3) % 4] & 0xff, 24) ^ k[c];
            }
            s = n;
        }
        let sb = |x: u32| SBOX[x as usize] as u32;
        for c in 0..4 {
            let v = sb(s[c] >> 24) << 24 | sb(s[(c + 1) % 4] >> 16 & 0xff) << 16 | sb(s[(c + 2) % 4] >> 8 & 0xff) << 8 | sb(s[(c + 3) % 4] & 0xff);
            block[c * 4..c * 4 + 4].copy_from_slice(&(v ^ self.rk[40 + c]).to_be_bytes());
        }
    }

    fn block(&self, mut b: [u8; 16]) -> [u8; 16] {
        self.encrypt(&mut b);
        b
    }
}

fn xor16(a: &mut [u8; 16], b: &[u8]) {
    for (x, y) in a.iter_mut().zip(b) {
        *x ^= y;
    }
}

fn dbl(b: [u8; 16]) -> [u8; 16] {
    let v = u128::from_be_bytes(b);
    ((v << 1) ^ if v >> 127 != 0 { 0x87 } else { 0 }).to_be_bytes()
}

pub struct Cmac {
    aes: Aes,
    k1: [u8; 16],
    k2: [u8; 16],
}

impl Cmac {
    pub fn new(key: &[u8; 16]) -> Self {
        let aes = Aes::new(key);
        let k1 = dbl(aes.block([0; 16]));
        let k2 = dbl(k1);
        Self { aes, k1, k2 }
    }

    pub fn mac(&self, parts: &[&[u8]]) -> [u8; 16] {
        let mut x = [0u8; 16];
        let mut cur = [0u8; 16];
        let mut used = 0;
        for p in parts {
            let mut p: &[u8] = p;
            while !p.is_empty() {
                if used == 16 {
                    xor16(&mut x, &cur);
                    self.aes.encrypt(&mut x);
                    used = 0;
                }
                if used == 0 && p.len() > 16 {
                    let whole = (p.len() - 1) / 16 * 16;
                    for block in p[..whole].as_chunks::<16>().0 {
                        xor16(&mut x, block);
                        self.aes.encrypt(&mut x);
                    }
                    p = &p[whole..];
                    continue;
                }
                let take = (16 - used).min(p.len());
                cur[used..used + take].copy_from_slice(&p[..take]);
                used += take;
                p = &p[take..];
            }
        }
        if used == 16 {
            xor16(&mut cur, &self.k1);
        } else {
            cur[used] = 0x80;
            cur[used + 1..].fill(0);
            xor16(&mut cur, &self.k2);
        }
        xor16(&mut x, &cur);
        self.aes.encrypt(&mut x);
        x
    }
}

pub struct Ccm {
    aes: Aes,
}

impl Ccm {
    pub fn new(key: &[u8; 16]) -> Self {
        Self { aes: Aes::new(key) }
    }

    fn ctr_block(nonce: &[u8], i: u32) -> [u8; 16] {
        let q = 15 - nonce.len();
        let mut b = [0u8; 16];
        b[0] = (q - 1) as u8;
        b[1..1 + nonce.len()].copy_from_slice(nonce);
        let ib = (i as u64).to_be_bytes();
        b[16 - q..].copy_from_slice(&ib[8 - q..]);
        b
    }

    fn tag(&self, nonce: &[u8], aad: &[u8], data: &[u8], tlen: usize) -> [u8; 16] {
        let q = 15 - nonce.len();
        let mut b0 = [0u8; 16];
        b0[0] = (if aad.is_empty() { 0 } else { 64 }) | (((tlen - 2) / 2) as u8) << 3 | (q - 1) as u8;
        b0[1..1 + nonce.len()].copy_from_slice(nonce);
        let lb = (data.len() as u64).to_be_bytes();
        b0[16 - q..].copy_from_slice(&lb[8 - q..]);
        let mut y = self.aes.block(b0);
        let feed = |chunk: &[u8], y: &mut [u8; 16]| {
            for c in chunk.chunks(16) {
                xor16(y, c);
                self.aes.encrypt(y);
            }
        };
        if !aad.is_empty() {
            let mut head: Vec<u8> = Vec::with_capacity(aad.len() + 6);
            if aad.len() < 0xff00 {
                head.extend_from_slice(&(aad.len() as u16).to_be_bytes());
            } else {
                head.extend_from_slice(&[0xff, 0xfe]);
                head.extend_from_slice(&(aad.len() as u32).to_be_bytes());
            }
            head.extend_from_slice(aad);
            feed(&head, &mut y);
        }
        feed(data, &mut y);
        y
    }

    fn ctr(&self, nonce: &[u8], data: &mut [u8]) {
        for (i, c) in data.chunks_mut(16).enumerate() {
            let s = self.aes.block(Self::ctr_block(nonce, i as u32 + 1));
            for (x, k) in c.iter_mut().zip(s) {
                *x ^= k;
            }
        }
    }

    pub fn seal(&self, nonce: &[u8], aad: &[u8], data: &mut [u8], tlen: usize) -> [u8; 16] {
        let mut t = self.tag(nonce, aad, data, tlen);
        self.ctr(nonce, data);
        let s0 = self.aes.block(Self::ctr_block(nonce, 0));
        xor16(&mut t, &s0);
        t
    }

    pub fn open(&self, nonce: &[u8], aad: &[u8], data: &mut [u8], tag: &[u8]) -> bool {
        self.ctr(nonce, data);
        let mut t = self.tag(nonce, aad, data, tag.len());
        let s0 = self.aes.block(Self::ctr_block(nonce, 0));
        xor16(&mut t, &s0);
        if same(&t[..tag.len()], tag) {
            true
        } else {
            data.fill(0);
            false
        }
    }
}

const R: u128 = 0xe1 << 120;

const LAST4: [u128; 16] = {
    let mut t = [0u128; 16];
    let mut r = 0;
    while r < 16 {
        let mut v = 0u128;
        if r & 8 != 0 {
            v ^= R;
        }
        if r & 4 != 0 {
            v ^= R >> 1;
        }
        if r & 2 != 0 {
            v ^= R >> 2;
        }
        if r & 1 != 0 {
            v ^= R >> 3;
        }
        t[r] = v;
        r += 1;
    }
    t
};

pub struct Gcm {
    aes: Aes,
    table: [u128; 16],
}

impl Gcm {
    pub fn new(key: &[u8; 16]) -> Self {
        let aes = Aes::new(key);
        let h = u128::from_be_bytes(aes.block([0; 16]));
        let mulx = |v: u128| (v >> 1) ^ if v & 1 != 0 { R } else { 0 };
        let mut table = [0u128; 16];
        table[8] = h;
        table[4] = mulx(h);
        table[2] = mulx(table[4]);
        table[1] = mulx(table[2]);
        for n in 0..16usize {
            let mut v = 0;
            for bit in [8usize, 4, 2, 1] {
                if n & bit != 0 {
                    v ^= table[bit];
                }
            }
            table[n] = v;
        }
        Self { aes, table }
    }

    fn mul(&self, x: u128) -> u128 {
        let mut z = 0u128;
        for k in (0..32).rev() {
            let n = ((x >> (124 - 4 * k)) & 0xf) as usize;
            let r = (z & 0xf) as usize;
            z = (z >> 4) ^ LAST4[r];
            z ^= self.table[n];
        }
        z
    }

    fn ghash(&self, aad: &[u8], data: &[u8]) -> u128 {
        let mut y = 0u128;
        for part in [aad, data] {
            for c in part.chunks(16) {
                let mut b = [0u8; 16];
                b[..c.len()].copy_from_slice(c);
                y = self.mul(y ^ u128::from_be_bytes(b));
            }
        }
        let lens = ((aad.len() as u128 * 8) << 64) | (data.len() as u128 * 8);
        self.mul(y ^ lens)
    }

    fn ctr(&self, j0: u128, data: &mut [u8]) {
        let mut ctr = j0;
        for c in data.chunks_mut(16) {
            ctr = (ctr & !0xffff_ffff) | ((ctr as u32).wrapping_add(1) as u128);
            let s = self.aes.block(ctr.to_be_bytes());
            for (x, k) in c.iter_mut().zip(s) {
                *x ^= k;
            }
        }
    }

    fn j0(nonce: &[u8]) -> u128 {
        let mut b = [0u8; 16];
        b[..12].copy_from_slice(&nonce[..12]);
        b[15] = 1;
        u128::from_be_bytes(b)
    }

    pub fn seal(&self, nonce: &[u8], aad: &[u8], data: &mut [u8]) -> [u8; 16] {
        let j0 = Self::j0(nonce);
        self.ctr(j0, data);
        let s = self.ghash(aad, data);
        (u128::from_be_bytes(self.aes.block(j0.to_be_bytes())) ^ s).to_be_bytes()
    }

    pub fn open(&self, nonce: &[u8], aad: &[u8], data: &mut [u8], tag: &[u8]) -> bool {
        let j0 = Self::j0(nonce);
        let s = self.ghash(aad, data);
        let t = (u128::from_be_bytes(self.aes.block(j0.to_be_bytes())) ^ s).to_be_bytes();
        if !same(&t[..tag.len()], tag) {
            return false;
        }
        self.ctr(j0, data);
        true
    }
}
