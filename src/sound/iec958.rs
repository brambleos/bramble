pub const BLOCK: usize = 192;
pub const PREAMBLE_B: u32 = 0b0001;
pub const PREAMBLE_M: u32 = 0b0010;
pub const PREAMBLE_W: u32 = 0b0100;
const VALIDITY: u32 = 1 << 28;
const STATUS: u32 = 1 << 30;
const PARITY: u32 = 1 << 31;

pub fn rate_code(rate: u32) -> Option<u8> {
    Some(match rate {
        22_050 => 0b0100,
        24_000 => 0b0110,
        32_000 => 0b0011,
        44_100 => 0b0000,
        48_000 => 0b0010,
        88_200 => 0b1000,
        96_000 => 0b1010,
        176_400 => 0b1100,
        192_000 => 0b1110,
        _ => return None,
    })
}

pub fn channel_status(rate: u32, bits: u8, channel: u8) -> [u8; 24] {
    let mut cs = [0u8; 24];
    cs[0] = 1 << 2;
    cs[1] = 0;
    cs[2] = (channel & 0xF) << 4;
    cs[3] = rate_code(rate).unwrap_or(0b0001);
    cs[4] = match bits {
        16 => 0b0010,
        20 => 0b1010,
        24 => 0b1011,
        _ => 0,
    };
    cs
}

pub fn status_bit(cs: &[u8; 24], frame: usize) -> bool {
    let f = frame % BLOCK;
    cs[f / 8] >> (f % 8) & 1 != 0
}

pub fn subframe(sample: i32, bits: u8, preamble: u32, status: bool, valid: bool) -> u32 {
    let bits = bits.clamp(16, 24) as u32;
    let field = (sample as u32) & ((1u32 << bits) - 1);
    let mut w = preamble & 0xF;
    w |= field << (28 - bits);
    if !valid {
        w |= VALIDITY;
    }
    if status {
        w |= STATUS;
    }
    if (w >> 4).count_ones() % 2 == 1 {
        w |= PARITY;
    }
    w
}

pub fn audio_of(word: u32, bits: u8) -> i32 {
    let bits = bits.clamp(16, 24) as u32;
    let field = (word >> (28 - bits)) & ((1u32 << bits) - 1);
    ((field << (32 - bits)) as i32) >> (32 - bits)
}

pub fn parity_ok(word: u32) -> bool {
    (word >> 4).count_ones().is_multiple_of(2)
}

pub struct Framer {
    frame: usize,
    left: [u8; 24],
    right: [u8; 24],
    bits: u8,
}

impl Framer {
    pub fn new(rate: u32, bits: u8) -> Self {
        Self { frame: 0, left: channel_status(rate, bits, 1), right: channel_status(rate, bits, 2), bits }
    }

    pub fn frame(&mut self, l: i16, r: i16) -> [u32; 2] {
        let f = self.frame;
        self.frame = (f + 1) % BLOCK;
        let shift = self.bits.clamp(16, 24) - 16;
        let a = subframe((l as i32) << shift, self.bits, if f == 0 { PREAMBLE_B } else { PREAMBLE_M }, status_bit(&self.left, f), true);
        let b = subframe((r as i32) << shift, self.bits, PREAMBLE_W, status_bit(&self.right, f), true);
        [a, b]
    }

    pub fn fill(&mut self, pcm: &[i16], out: &mut [u32]) -> usize {
        let n = (pcm.len() / 2).min(out.len() / 2);
        for i in 0..n {
            let [a, b] = self.frame(pcm[2 * i], pcm[2 * i + 1]);
            out[2 * i] = a;
            out[2 * i + 1] = b;
        }
        n
    }
}

pub fn acr_n(rate: u32) -> u32 {
    let (base, n) = match rate {
        r if r % 44_100 == 0 => (44_100, 6272),
        r if r % 48_000 == 0 => (48_000, 6144),
        r if r % 32_000 == 0 => (32_000, 4096),
        r => return 128 * r / 1000,
    };
    n * (rate / base)
}

pub fn acr_cts(tmds_hz: u64, rate: u32) -> u32 {
    let n = acr_n(rate) as u64;
    ((tmds_hz * n) / (128 * rate as u64)) as u32
}

pub fn infoframe(channels: u8) -> [u8; 14] {
    let mut f = [0u8; 14];
    f[0] = 0x84;
    f[1] = 0x01;
    f[2] = 10;
    f[4] = channels.saturating_sub(1) & 7;
    let sum: u32 = f.iter().map(|&b| b as u32).sum();
    f[3] = (256 - (sum & 0xFF)) as u8;
    f
}
