use alloc::vec::Vec;

#[derive(Debug, PartialEq)]
pub enum Error {
    NotWave,
    NoFormat,
    NoData,
    Unsupported(u16, u16),
    Rate(u32),
}

impl Error {
    pub fn text(&self) -> alloc::string::String {
        match self {
            Error::NotWave => "not a WAV file".into(),
            Error::NoFormat => "the WAV file has no format chunk".into(),
            Error::NoData => "the WAV file has no sound data".into(),
            Error::Unsupported(tag, bits) => alloc::format!("WAV format {tag:#06x} with {bits}-bit samples is not supported (PCM 8, 16, 24 or 32 bits, or 32-bit float)"),
            Error::Rate(r) => alloc::format!("a sample rate of {r} Hz is not supported (4000 to 192000)"),
        }
    }
}

#[derive(Debug)]
pub struct Wave {
    pub rate: u32,
    pub channels: u8,
    pub source_channels: u16,
    pub bits: u16,
    pub float: bool,
    pub samples: Vec<i16>,
}

impl Wave {
    pub fn frames(&self) -> usize {
        self.samples.len() / self.channels.max(1) as usize
    }

    pub fn seconds(&self) -> f64 {
        self.frames() as f64 / self.rate.max(1) as f64
    }
}

fn u16_at(b: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([b[at], b[at + 1]])
}

fn u32_at(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

fn sample(b: &[u8], bits: u16, float: bool) -> i16 {
    match (bits, float) {
        (8, _) => ((b[0] as i16) - 128) << 8,
        (16, _) => i16::from_le_bytes([b[0], b[1]]),
        (24, _) => i16::from_le_bytes([b[1], b[2]]),
        (32, false) => i16::from_le_bytes([b[2], b[3]]),
        (32, true) => {
            let f = f32::from_le_bytes([b[0], b[1], b[2], b[3]]);
            let v = f * 32768.0;
            if v.is_nan() {
                0
            } else if v >= 32767.0 {
                32767
            } else if v <= -32768.0 {
                -32768
            } else {
                v as i16
            }
        }
        _ => 0,
    }
}

pub fn parse(data: &[u8]) -> Result<Wave, Error> {
    if data.len() < 12 || &data[0..4] != b"RIFF" || &data[8..12] != b"WAVE" {
        return Err(Error::NotWave);
    }
    let mut at = 12;
    let mut format: Option<(u16, u16, u32, u16, u16)> = None;
    let mut body: Option<&[u8]> = None;
    while at + 8 <= data.len() {
        let id = &data[at..at + 4];
        let size = u32_at(data, at + 4) as usize;
        let start = at + 8;
        let end = start.saturating_add(size).min(data.len());
        let chunk = &data[start..end];
        match id {
            b"fmt " if chunk.len() >= 16 => {
                let mut tag = u16_at(chunk, 0);
                let channels = u16_at(chunk, 2);
                let rate = u32_at(chunk, 4);
                let align = u16_at(chunk, 12);
                let bits = u16_at(chunk, 14);
                if tag == 0xFFFE && chunk.len() >= 26 {
                    tag = u16_at(chunk, 24);
                }
                format = Some((tag, channels, rate, align, bits));
            }
            b"data" => {
                body = Some(chunk);
                if format.is_some() {
                    break;
                }
            }
            _ => {}
        }
        at = start.saturating_add(size).saturating_add(size & 1);
    }
    let (tag, channels, rate, align, bits) = format.ok_or(Error::NoFormat)?;
    let body = body.ok_or(Error::NoData)?;
    let float = tag == 3;
    if !(tag == 1 || float) || channels == 0 || !matches!((bits, float), (8 | 16 | 24 | 32, false) | (32, true)) {
        return Err(Error::Unsupported(tag, bits));
    }
    if !(4000..=192_000).contains(&rate) {
        return Err(Error::Rate(rate));
    }
    let width = (bits / 8) as usize;
    let align = (align as usize).max(width * channels as usize);
    let keep = channels.min(2) as usize;
    let mut samples = Vec::with_capacity(body.len() / align * keep);
    for frame in body.chunks_exact(align) {
        for c in 0..keep {
            samples.push(sample(&frame[c * width..], bits, float));
        }
    }
    Ok(Wave { rate, channels: keep as u8, source_channels: channels, bits, float, samples })
}
