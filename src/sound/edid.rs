use alloc::string::String;
use alloc::vec::Vec;

pub const RATES: [u32; 7] = [32_000, 44_100, 48_000, 88_200, 96_000, 176_400, 192_000];

#[derive(Debug, Clone, PartialEq)]
pub struct Lpcm {
    pub channels: u8,
    pub rates: Vec<u32>,
    pub bits: Vec<u8>,
}

#[derive(Debug, Default, PartialEq)]
pub struct Audio {
    pub name: String,
    pub basic: bool,
    pub lpcm: Vec<Lpcm>,
    pub other: Vec<u8>,
}

pub fn valid(block: &[u8]) -> bool {
    block.len() == 128 && block.iter().fold(0u8, |a, &b| a.wrapping_add(b)) == 0
}

pub fn extensions(base: &[u8]) -> usize {
    if base.len() < 128 { 0 } else { base[126] as usize }
}

pub fn parse(blocks: &[&[u8]]) -> Option<Audio> {
    let base = blocks.first()?;
    if base.len() < 128 || base[0..8] != [0, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0] {
        return None;
    }
    let mut a = Audio::default();
    for d in 0..4 {
        let at = 54 + 18 * d;
        let desc = &base[at..at + 18];
        if desc[0] == 0 && desc[1] == 0 && desc[3] == 0xFC {
            let text: String = desc[5..18].iter().take_while(|&&c| c != 0x0A).map(|&c| if (0x20..0x7F).contains(&c) { c as char } else { ' ' }).collect();
            a.name = String::from(text.trim());
        }
    }
    for ext in &blocks[1..] {
        if ext.len() < 128 || ext[0] != 0x02 {
            continue;
        }
        a.basic |= ext[1] >= 2 && ext[3] & 0x40 != 0;
        let end = (ext[2] as usize).clamp(4, 127);
        let mut at = 4;
        while at < end {
            let tag = ext[at] >> 5;
            let len = (ext[at] & 0x1F) as usize;
            let body = &ext[(at + 1).min(end)..(at + 1 + len).min(end)];
            if tag == 1 {
                for sad in body.as_chunks::<3>().0 {
                    let format = (sad[0] >> 3) & 0xF;
                    if format == 1 {
                        let rates = RATES.iter().enumerate().filter(|(i, _)| sad[1] >> i & 1 != 0).map(|(_, &r)| r).collect();
                        let bits = [16u8, 20, 24].iter().enumerate().filter(|(i, _)| sad[2] >> i & 1 != 0).map(|(_, &b)| b).collect();
                        a.lpcm.push(Lpcm { channels: (sad[0] & 7) + 1, rates, bits });
                    } else if format != 0 {
                        a.other.push(format);
                    }
                }
            }
            at += 1 + len;
        }
    }
    Some(a)
}

pub fn has_audio(a: &Audio) -> bool {
    a.basic || a.lpcm.iter().any(|l| l.channels >= 2)
}

pub fn format_name(code: u8) -> &'static str {
    match code {
        1 => "LPCM",
        2 => "AC-3",
        3 => "MPEG-1",
        4 => "MP3",
        5 => "MPEG-2",
        6 => "AAC",
        7 => "DTS",
        8 => "ATRAC",
        9 => "One Bit Audio",
        10 => "E-AC-3",
        11 => "DTS-HD",
        12 => "MLP",
        13 => "DST",
        14 => "WMA Pro",
        _ => "other",
    }
}
