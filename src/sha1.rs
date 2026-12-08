const H: [u32; 5] = [0x6745_2301, 0xEFCD_AB89, 0x98BA_DCFE, 0x1032_5476, 0xC3D2_E1F0];

fn compress(state: &mut [u32; 5], block: &[u8]) {
    let mut w = [0u32; 80];
    for (i, c) in block.as_chunks::<4>().0.iter().take(16).enumerate() {
        w[i] = u32::from_be_bytes(*c);
    }
    for i in 16..80 {
        w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
    }
    let [mut a, mut b, mut c, mut d, mut e] = *state;
    for (i, &wi) in w.iter().enumerate() {
        let (f, k) = match i / 20 {
            0 => ((b & c) | (!b & d), 0x5A82_7999),
            1 => (b ^ c ^ d, 0x6ED9_EBA1),
            2 => ((b & c) | (b & d) | (c & d), 0x8F1B_BCDC),
            _ => (b ^ c ^ d, 0xCA62_C1D6),
        };
        let t = a.rotate_left(5).wrapping_add(f).wrapping_add(e).wrapping_add(k).wrapping_add(wi);
        e = d;
        d = c;
        c = b.rotate_left(30);
        b = a;
        a = t;
    }
    for (s, v) in state.iter_mut().zip([a, b, c, d, e]) {
        *s = s.wrapping_add(v);
    }
}

fn finish(mut state: [u32; 5], before: usize, data: &[u8]) -> [u8; 20] {
    let (blocks, rest) = data.as_chunks::<64>();
    for b in blocks {
        compress(&mut state, b);
    }
    let mut tail = [0u8; 128];
    tail[..rest.len()].copy_from_slice(rest);
    tail[rest.len()] = 0x80;
    let n = if rest.len() < 56 { 64 } else { 128 };
    tail[n - 8..n].copy_from_slice(&(((before + data.len()) as u64) * 8).to_be_bytes());
    for b in tail[..n].as_chunks::<64>().0 {
        compress(&mut state, b);
    }
    let mut out = [0u8; 20];
    for (o, s) in out.as_chunks_mut::<4>().0.iter_mut().zip(state) {
        *o = s.to_be_bytes();
    }
    out
}

pub fn digest(data: &[u8]) -> [u8; 20] {
    finish(H, 0, data)
}

struct Hmac {
    inner: [u32; 5],
    outer: [u32; 5],
}

impl Hmac {
    fn new(key: &[u8]) -> Self {
        let mut k = [0u8; 64];
        if key.len() > 64 {
            k[..20].copy_from_slice(&digest(key));
        } else {
            k[..key.len()].copy_from_slice(key);
        }
        let (mut inner, mut outer) = (H, H);
        compress(&mut inner, &k.map(|b| b ^ 0x36));
        compress(&mut outer, &k.map(|b| b ^ 0x5C));
        Hmac { inner, outer }
    }

    fn mac(&self, data: &[u8]) -> [u8; 20] {
        finish(self.outer, 64, &finish(self.inner, 64, data))
    }
}

pub fn wpa_pmk(passphrase: &[u8], ssid: &[u8]) -> [u8; 32] {
    let h = Hmac::new(passphrase);
    let mut out = [0u8; 40];
    for (i, chunk) in out.as_chunks_mut::<20>().0.iter_mut().enumerate() {
        let mut salt = alloc::vec::Vec::with_capacity(ssid.len() + 4);
        salt.extend_from_slice(ssid);
        salt.extend_from_slice(&(i as u32 + 1).to_be_bytes());
        let mut u = h.mac(&salt);
        let mut t = u;
        for _ in 1..4096 {
            u = h.mac(&u);
            for (a, b) in t.iter_mut().zip(u) {
                *a ^= b;
            }
        }
        chunk.copy_from_slice(&t);
    }
    let mut pmk = [0u8; 32];
    pmk.copy_from_slice(&out[..32]);
    pmk
}
