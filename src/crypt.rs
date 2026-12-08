use crate::sha512::Sha512;

const ALPHABET: &[u8; 64] = b"./0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
const ORDER: [(usize, usize, usize); 21] = [
    (0, 21, 42),
    (22, 43, 1),
    (44, 2, 23),
    (3, 24, 45),
    (25, 46, 4),
    (47, 5, 26),
    (6, 27, 48),
    (28, 49, 7),
    (50, 8, 29),
    (9, 30, 51),
    (31, 52, 10),
    (53, 11, 32),
    (12, 33, 54),
    (34, 55, 13),
    (56, 14, 35),
    (15, 36, 57),
    (37, 58, 16),
    (59, 17, 38),
    (18, 39, 60),
    (40, 61, 19),
    (62, 20, 41),
];
const DEFAULT_ROUNDS: u64 = 5000;
pub const MAX_PASSWORD: usize = 256;
const MAX_SALT: usize = 16;

pub struct Hash {
    bytes: [u8; 128],
    len: usize,
}

impl Hash {
    fn push(&mut self, s: &[u8]) {
        self.bytes[self.len..self.len + s.len()].copy_from_slice(s);
        self.len += s.len();
    }

    fn push_number(&mut self, mut n: u64) {
        let mut digits = [0u8; 20];
        let mut i = digits.len();
        loop {
            i -= 1;
            digits[i] = b'0' + (n % 10) as u8;
            n /= 10;
            if n == 0 {
                break;
            }
        }
        self.push(&digits[i..]);
    }

    fn push_base64(&mut self, mut w: u32, chars: usize) {
        for _ in 0..chars {
            self.push(&[ALPHABET[(w & 63) as usize]]);
            w >>= 6;
        }
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes[..self.len]
    }
}

fn sha(parts: &[&[u8]]) -> [u8; 64] {
    let mut h = Sha512::new();
    for p in parts {
        h.update(p);
    }
    h.finish()
}

pub fn crypt(password: &[u8], setting: &str) -> Option<Hash> {
    let rest = setting.strip_prefix("$6$")?;
    let (rounds, custom, rest) = match rest.strip_prefix("rounds=") {
        Some(r) => {
            let (value, rest) = r.split_once('$')?;
            let n: u64 = value.parse().ok()?;
            (n.clamp(1000, 999_999_999), true, rest)
        }
        None => (DEFAULT_ROUNDS, false, rest),
    };
    let salt = rest.split('$').next()?.as_bytes();
    let salt = &salt[..salt.len().min(MAX_SALT)];
    let p = password;
    if p.len() > MAX_PASSWORD {
        return None;
    }

    let b = sha(&[p, salt, p]);
    let mut h = Sha512::new();
    h.update(p);
    h.update(salt);
    let mut n = p.len();
    while n > 64 {
        h.update(&b);
        n -= 64;
    }
    h.update(&b[..n]);
    let mut n = p.len();
    while n > 0 {
        h.update(if n & 1 != 0 { &b } else { p });
        n >>= 1;
    }
    let mut c = h.finish();

    let mut h = Sha512::new();
    for _ in 0..p.len() {
        h.update(p);
    }
    let dp = h.finish();
    let mut p2 = [0u8; MAX_PASSWORD];
    for (i, byte) in p2.iter_mut().enumerate().take(p.len()) {
        *byte = dp[i % 64];
    }
    let p2 = &p2[..p.len()];

    let mut h = Sha512::new();
    for _ in 0..16 + c[0] as usize {
        h.update(salt);
    }
    let ds = h.finish();
    let s2 = &ds[..salt.len()];

    for i in 0..rounds {
        let mut h = Sha512::new();
        h.update(if i & 1 != 0 { p2 } else { &c });
        if i % 3 != 0 {
            h.update(s2);
        }
        if i % 7 != 0 {
            h.update(p2);
        }
        h.update(if i & 1 != 0 { &c } else { p2 });
        c = h.finish();
    }

    let mut out = Hash { bytes: [0; 128], len: 0 };
    out.push(b"$6$");
    if custom {
        out.push(b"rounds=");
        out.push_number(rounds);
        out.push(b"$");
    }
    out.push(salt);
    out.push(b"$");
    for (x, y, z) in ORDER {
        out.push_base64((c[x] as u32) << 16 | (c[y] as u32) << 8 | c[z] as u32, 4);
    }
    out.push_base64(c[63] as u32, 2);
    Some(out)
}

pub fn verify(password: &[u8], hash: &str) -> bool {
    let Some(computed) = crypt(password, hash) else { return false };
    let (a, b) = (computed.as_bytes(), hash.as_bytes());
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}
