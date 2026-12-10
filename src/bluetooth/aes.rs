const fn sbox() -> [u8; 256] {
    let mut s = [0u8; 256];
    let mut p: u8 = 1;
    let mut q: u8 = 1;
    loop {
        p = p ^ (p << 1) ^ if p & 0x80 != 0 { 0x1b } else { 0 };
        q ^= q << 1;
        q ^= q << 2;
        q ^= q << 4;
        if q & 0x80 != 0 {
            q ^= 0x09;
        }
        let x = q ^ q.rotate_left(1) ^ q.rotate_left(2) ^ q.rotate_left(3) ^ q.rotate_left(4);
        s[p as usize] = x ^ 0x63;
        if p == 1 {
            break;
        }
    }
    s[0] = 0x63;
    s
}

const SBOX: [u8; 256] = sbox();
const RCON: [u8; 10] = [0x01, 0x02, 0x04, 0x08, 0x10, 0x20, 0x40, 0x80, 0x1b, 0x36];

pub type Block = [u8; 16];

pub struct Aes {
    keys: [Block; 11],
}

fn xtime(x: u8) -> u8 {
    (x << 1) ^ if x & 0x80 != 0 { 0x1b } else { 0 }
}

pub fn xor(a: &Block, b: &Block) -> Block {
    core::array::from_fn(|i| a[i] ^ b[i])
}

impl Aes {
    pub fn new(key: &Block) -> Self {
        let mut w = [[0u8; 4]; 44];
        for (i, word) in w.iter_mut().take(4).enumerate() {
            word.copy_from_slice(&key[4 * i..4 * i + 4]);
        }
        for i in 4..44 {
            let mut t = w[i - 1];
            if i % 4 == 0 {
                t = [SBOX[t[1] as usize] ^ RCON[i / 4 - 1], SBOX[t[2] as usize], SBOX[t[3] as usize], SBOX[t[0] as usize]];
            }
            w[i] = core::array::from_fn(|j| w[i - 4][j] ^ t[j]);
        }
        let keys = core::array::from_fn(|r| core::array::from_fn(|j| w[4 * r + j / 4][j % 4]));
        Aes { keys }
    }

    pub fn encrypt(&self, block: &Block) -> Block {
        let mut s = xor(block, &self.keys[0]);
        for (round, key) in self.keys.iter().enumerate().skip(1) {
            for b in s.iter_mut() {
                *b = SBOX[*b as usize];
            }
            s = [s[0], s[5], s[10], s[15], s[4], s[9], s[14], s[3], s[8], s[13], s[2], s[7], s[12], s[1], s[6], s[11]];
            if round < 10 {
                for c in s.as_chunks_mut::<4>().0 {
                    let a = *c;
                    let t = a[0] ^ a[1] ^ a[2] ^ a[3];
                    for i in 0..4 {
                        c[i] = a[i] ^ t ^ xtime(a[i] ^ a[(i + 1) % 4]);
                    }
                }
            }
            s = xor(&s, key);
        }
        s
    }
}

pub fn e(key: &Block, data: &Block) -> Block {
    Aes::new(key).encrypt(data)
}

fn double(b: &Block) -> Block {
    let mut out = [0u8; 16];
    for i in 0..16 {
        out[i] = b[i] << 1 | b.get(i + 1).map_or(0, |n| n >> 7);
    }
    if b[0] & 0x80 != 0 {
        out[15] ^= 0x87;
    }
    out
}

pub fn cmac(key: &Block, msg: &[u8]) -> Block {
    let aes = Aes::new(key);
    let k1 = double(&aes.encrypt(&[0; 16]));
    let k2 = double(&k1);
    let blocks = msg.len().div_ceil(16).max(1);
    let mut x = [0u8; 16];
    for i in 0..blocks {
        let chunk = &msg[16 * i..msg.len().min(16 * i + 16)];
        let mut m = [0u8; 16];
        m[..chunk.len()].copy_from_slice(chunk);
        if i == blocks - 1 {
            if chunk.len() == 16 {
                m = xor(&m, &k1);
            } else {
                m[chunk.len()] = 0x80;
                m = xor(&m, &k2);
            }
        }
        x = aes.encrypt(&xor(&x, &m));
    }
    x
}
