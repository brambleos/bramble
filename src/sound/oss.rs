use alloc::vec::Vec;

pub const AFMT_QUERY: u32 = 0;
pub const AFMT_MU_LAW: u32 = 0x1;
pub const AFMT_A_LAW: u32 = 0x2;
pub const AFMT_U8: u32 = 0x8;
pub const AFMT_S16_LE: u32 = 0x10;
pub const AFMT_S16_BE: u32 = 0x20;
pub const AFMT_S8: u32 = 0x40;
pub const AFMT_U16_LE: u32 = 0x80;
pub const AFMT_U16_BE: u32 = 0x100;
pub const AFMT_S32_LE: u32 = 0x1000;
pub const AFMT_S32_BE: u32 = 0x2000;
pub const FORMATS: u32 = AFMT_MU_LAW | AFMT_A_LAW | AFMT_U8 | AFMT_S16_LE | AFMT_S16_BE | AFMT_S8 | AFMT_U16_LE | AFMT_U16_BE | AFMT_S32_LE | AFMT_S32_BE;

pub const DEFAULT_FORMAT: u32 = AFMT_U8;
pub const DEFAULT_RATE: u32 = 8000;
pub const MIN_RATE: u32 = 4000;
pub const MAX_RATE: u32 = 192_000;
pub const VERSION: u32 = 0x04_0000;

pub fn width(format: u32) -> usize {
    match format {
        AFMT_MU_LAW | AFMT_A_LAW | AFMT_U8 | AFMT_S8 => 1,
        AFMT_S32_LE | AFMT_S32_BE => 4,
        _ => 2,
    }
}

pub fn choose(format: u32) -> u32 {
    if format.is_power_of_two() && FORMATS & format != 0 { format } else { AFMT_S16_LE }
}

pub fn rate(rate: u32) -> u32 {
    rate.clamp(MIN_RATE, MAX_RATE)
}

fn mu_law(b: u8) -> i16 {
    let u = !b;
    let t = ((((u & 0x0f) as i32) << 3) + 0x84) << ((u >> 4) & 7);
    (if u & 0x80 != 0 { 0x84 - t } else { t - 0x84 }) as i16
}

fn a_law(b: u8) -> i16 {
    let a = b ^ 0x55;
    let seg = (a >> 4) & 7;
    let mut t = ((a & 0x0f) as i32) << 4;
    t = match seg {
        0 => t + 8,
        1 => t + 0x108,
        _ => (t + 0x108) << (seg - 1),
    };
    (if a & 0x80 != 0 { t } else { -t }) as i16
}

pub fn sample(format: u32, b: &[u8]) -> i16 {
    match format {
        AFMT_U8 => ((b[0] as i16) - 128) << 8,
        AFMT_S8 => (b[0] as i8 as i16) << 8,
        AFMT_MU_LAW => mu_law(b[0]),
        AFMT_A_LAW => a_law(b[0]),
        AFMT_S16_BE => i16::from_be_bytes([b[0], b[1]]),
        AFMT_U16_LE => (u16::from_le_bytes([b[0], b[1]]) ^ 0x8000) as i16,
        AFMT_U16_BE => (u16::from_be_bytes([b[0], b[1]]) ^ 0x8000) as i16,
        AFMT_S32_LE => (i32::from_le_bytes([b[0], b[1], b[2], b[3]]) >> 16) as i16,
        AFMT_S32_BE => (i32::from_be_bytes([b[0], b[1], b[2], b[3]]) >> 16) as i16,
        _ => i16::from_le_bytes([b[0], b[1]]),
    }
}

pub fn decode(format: u32, bytes: &[u8], out: &mut Vec<i16>) {
    let w = width(format);
    out.reserve(bytes.len() / w);
    out.extend(bytes.chunks_exact(w).map(|c| sample(format, c)));
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Geometry {
    pub fragment: usize,
    pub frames: usize,
}

impl Geometry {
    pub fn bytes(&self, frame: usize) -> usize {
        self.frames * frame
    }

    pub fn fragments(&self, frame: usize) -> usize {
        (self.bytes(frame) / self.fragment).max(1)
    }
}

fn pow2_at_most(n: usize) -> usize {
    if n <= 1 { 1 } else { 1 << (usize::BITS - 1 - n.leading_zeros()) }
}

/// The buffer for a request. A program may take its request as granted: ALSA's
/// OSS plug-in counts the position round the buffer it asked for, so a larger
/// one sends its arithmetic wrong at the first wrap. Only what could not play
/// without gaps is raised: the mixer takes a block every 8 ms, so 20 ms.
pub fn geometry(rate: u32, frame: usize, request: u32) -> Geometry {
    let frame = frame.max(1);
    let low = (rate as usize / 50).max(256);
    let high = rate as usize * 2;
    let default = (rate as usize / 2).max(4096);
    let (size, count) = (request & 0xffff, request >> 16);
    let frames = if request == 0 || count >= 0x7fff {
        default
    } else {
        let size = 1usize << size.clamp(4, 17);
        (size * count.max(2) as usize / frame).clamp(low, high)
    };
    let total = frames * frame;
    let fragment = if request == 0 { pow2_at_most(total / 16).max(128) } else { 1usize << size.clamp(4, 17) };
    Geometry { fragment: fragment.min(pow2_at_most(total / 2)), frames }
}

pub fn levels(word: u32) -> (u32, u32) {
    ((word & 0xff).min(100), ((word >> 8) & 0xff).min(100))
}

pub fn word(left: u32, right: u32) -> u32 {
    left.min(100) | right.min(100) << 8
}

pub fn percent(volume: f32) -> u32 {
    (volume.clamp(0.0, 1.0) * 100.0 + 0.5) as u32
}

pub fn gain(level: u32) -> f32 {
    let v = level.min(100) as f32 / 100.0;
    v * v
}
