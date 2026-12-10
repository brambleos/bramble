use super::aes::{self, Block, cmac, e, xor};

pub type Key = Block;

pub fn f4(u: &[u8; 32], v: &[u8; 32], x: &Key, z: u8) -> Key {
    let mut m = [0u8; 65];
    m[..32].copy_from_slice(u);
    m[32..64].copy_from_slice(v);
    m[64] = z;
    cmac(x, &m)
}

const SALT: Key = [0x6C, 0x88, 0x83, 0x91, 0xAA, 0xF5, 0xA5, 0x38, 0x60, 0x37, 0x0B, 0xDB, 0x5A, 0x60, 0x83, 0xBE];

pub fn f5(w: &[u8; 32], n1: &Key, n2: &Key, a1: &[u8; 7], a2: &[u8; 7]) -> (Key, Key) {
    let t = cmac(&SALT, w);
    let mut m = [0u8; 53];
    m[1..5].copy_from_slice(b"btle");
    m[5..21].copy_from_slice(n1);
    m[21..37].copy_from_slice(n2);
    m[37..44].copy_from_slice(a1);
    m[44..51].copy_from_slice(a2);
    m[51..53].copy_from_slice(&[0x01, 0x00]);
    let mac = cmac(&t, &m);
    m[0] = 1;
    (mac, cmac(&t, &m))
}

pub fn f6(w: &Key, n1: &Key, n2: &Key, r: &Key, io: &[u8; 3], a1: &[u8; 7], a2: &[u8; 7]) -> Key {
    let mut m = [0u8; 65];
    m[..16].copy_from_slice(n1);
    m[16..32].copy_from_slice(n2);
    m[32..48].copy_from_slice(r);
    m[48..51].copy_from_slice(io);
    m[51..58].copy_from_slice(a1);
    m[58..65].copy_from_slice(a2);
    cmac(w, &m)
}

pub fn g2(u: &[u8; 32], v: &[u8; 32], x: &Key, y: &Key) -> u32 {
    let mut m = [0u8; 80];
    m[..32].copy_from_slice(u);
    m[32..64].copy_from_slice(v);
    m[64..80].copy_from_slice(y);
    let c = cmac(x, &m);
    u32::from_be_bytes([c[12], c[13], c[14], c[15]])
}

pub fn c1(k: &Key, r: &Key, preq: &[u8; 7], pres: &[u8; 7], ia: &[u8; 7], ra: &[u8; 7]) -> Key {
    let mut p1 = [0u8; 16];
    for i in 0..7 {
        p1[i] = pres[6 - i];
        p1[7 + i] = preq[6 - i];
    }
    p1[14] = ra[0];
    p1[15] = ia[0];
    let mut p2 = [0u8; 16];
    p2[4..10].copy_from_slice(&ia[1..]);
    p2[10..16].copy_from_slice(&ra[1..]);
    e(k, &xor(&e(k, &xor(r, &p1)), &p2))
}

pub fn s1(k: &Key, r1: &Key, r2: &Key) -> Key {
    let mut r = [0u8; 16];
    r[..8].copy_from_slice(&r1[8..]);
    r[8..].copy_from_slice(&r2[8..]);
    e(k, &r)
}

pub fn ah(irk: &Key, prand: &[u8; 3]) -> [u8; 3] {
    let mut r = [0u8; 16];
    r[13..].copy_from_slice(prand);
    let out = e(irk, &r);
    [out[13], out[14], out[15]]
}

pub fn resolves(irk: &Key, addr: &[u8; 6]) -> bool {
    addr[0] >> 6 == 0b01 && ah(irk, &[addr[0], addr[1], addr[2]]) == [addr[3], addr[4], addr[5]]
}

pub struct Drbg {
    key: Key,
    counter: u64,
}

impl Drbg {
    pub fn new(seed: &[u8]) -> Self {
        let mut d = Drbg { key: [0; 16], counter: 0 };
        d.mix(seed);
        d
    }

    pub fn mix(&mut self, entropy: &[u8]) {
        let mut m = alloc::vec::Vec::with_capacity(16 + entropy.len());
        m.extend_from_slice(&self.key);
        m.extend_from_slice(entropy);
        self.key = cmac(&self.key, &m);
    }

    pub fn fill(&mut self, out: &mut [u8]) {
        let aes = aes::Aes::new(&self.key);
        for chunk in out.chunks_mut(16) {
            self.counter += 1;
            let mut b = [0u8; 16];
            b[..8].copy_from_slice(&self.counter.to_be_bytes());
            let r = aes.encrypt(&b);
            chunk.copy_from_slice(&r[..chunk.len()]);
        }
        self.counter += 1;
        let mut b = [0xFFu8; 16];
        b[..8].copy_from_slice(&self.counter.to_be_bytes());
        self.key = aes.encrypt(&b);
    }

    pub fn block(&mut self) -> Key {
        let mut b = [0u8; 16];
        self.fill(&mut b);
        b
    }

    pub fn below(&mut self, n: u32) -> u32 {
        let mut b = [0u8; 8];
        self.fill(&mut b);
        (u64::from_le_bytes(b) % n as u64) as u32
    }
}
