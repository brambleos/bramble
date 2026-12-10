pub struct Info {
    pub family: String,
    pub style: String,
    pub weight: u16,
    pub chars: Vec<u32>,
}

fn u16_at(d: &[u8], o: usize) -> u16 {
    d.get(o..o + 2).map_or(0, |b| u16::from_be_bytes([b[0], b[1]]))
}

fn u32_at(d: &[u8], o: usize) -> u32 {
    d.get(o..o + 4).map_or(0, |b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
}

const LIMIT: usize = 200_000;

pub fn inspect(d: &[u8]) -> Option<Info> {
    let tables = u16_at(d, 4) as usize;
    let find = |tag: &[u8; 4]| (0..tables).map(|i| 12 + 16 * i).find(|&r| d.get(r..r + 4) == Some(tag)).map(|r| u32_at(d, r + 8) as usize);
    let head = find(b"head")?;
    find(b"hhea")?;
    find(b"hmtx")?;
    let maxp = find(b"maxp")?;
    let loca = find(b"loca")?;
    find(b"glyf")?;
    let cmap = find(b"cmap")?;
    let long = u16_at(d, head + 50) != 0;
    let glyphs = u16_at(d, maxp + 4) as u32;
    let drawn = |g: u32| {
        if g == 0 || g >= glyphs {
            return false;
        }
        let g = g as usize;
        let (a, b) = if long { (u32_at(d, loca + 4 * g), u32_at(d, loca + 4 * g + 4)) } else { (u16_at(d, loca + 2 * g) as u32 * 2, u16_at(d, loca + 2 * g + 2) as u32 * 2) };
        b > a
    };
    let mut best = None;
    for i in 0..u16_at(d, cmap + 2) as usize {
        let rec = cmap + 4 + 8 * i;
        let (platform, encoding) = (u16_at(d, rec), u16_at(d, rec + 2));
        let off = cmap + u32_at(d, rec + 4) as usize;
        let format = u16_at(d, off);
        let rank = match (platform, encoding, format) {
            (3, 10, 12) | (0, 4, 12) => 3,
            (3, 1, 4) | (0, 3, 4) => 2,
            (0, _, 4) => 1,
            _ => 0,
        };
        if rank > 0 && best.is_none_or(|(r, _, _)| rank > r) {
            best = Some((rank, off, format));
        }
    }
    let (_, t, format) = best?;
    let mut chars = Vec::new();
    if format == 12 {
        for k in 0..u32_at(d, t + 12) as usize {
            let g = t + 16 + 12 * k;
            let (start, end, first) = (u32_at(d, g), u32_at(d, g + 4).min(0x10FFFF), u32_at(d, g + 8));
            for c in start..=end {
                if chars.len() >= LIMIT {
                    break;
                }
                if drawn(first + (c - start)) {
                    chars.push(c);
                }
            }
        }
    } else {
        let segs = u16_at(d, t + 6) as usize / 2;
        let ends = t + 14;
        let starts = ends + segs * 2 + 2;
        let deltas = starts + segs * 2;
        let ranges = deltas + segs * 2;
        for i in 0..segs {
            let (start, end) = (u16_at(d, starts + 2 * i) as u32, u16_at(d, ends + 2 * i) as u32);
            let delta = u16_at(d, deltas + 2 * i);
            let range = u16_at(d, ranges + 2 * i) as usize;
            for c in start..=end {
                if c == 0xFFFF {
                    continue;
                }
                let g = if range == 0 {
                    (c as u16).wrapping_add(delta)
                } else {
                    let g = u16_at(d, ranges + 2 * i + range + 2 * (c - start) as usize);
                    if g == 0 { 0 } else { g.wrapping_add(delta) }
                };
                if drawn(g as u32) {
                    chars.push(c);
                }
            }
        }
    }
    chars.sort_unstable();
    chars.dedup();
    let name = find(b"name");
    let text = |id: u16| name.and_then(|n| name_text(d, n, id));
    let weight = find(b"OS/2").map_or(400, |o| u16_at(d, o + 4));
    let family = text(16).or_else(|| text(1)).unwrap_or_default();
    let family = family.strip_suffix(" Variable").unwrap_or(&family).trim().to_string();
    let mut style = text(17).or_else(|| text(2)).unwrap_or_else(|| String::from("Regular"));
    if style == "Regular" && !(350..=450).contains(&weight) {
        style = weight_name(weight).to_string();
    }
    Some(Info { family, style, weight, chars })
}

fn weight_name(w: u16) -> &'static str {
    match w {
        0..=149 => "Thin",
        150..=249 => "ExtraLight",
        250..=349 => "Light",
        350..=449 => "Regular",
        450..=549 => "Medium",
        550..=649 => "SemiBold",
        650..=749 => "Bold",
        750..=849 => "ExtraBold",
        _ => "Black",
    }
}

fn name_text(d: &[u8], n: usize, id: u16) -> Option<String> {
    let count = u16_at(d, n + 2) as usize;
    let strings = n + u16_at(d, n + 4) as usize;
    let mut best: Option<(u8, String)> = None;
    for i in 0..count {
        let r = n + 6 + 12 * i;
        let (platform, encoding, lang, nid, len, off) = (u16_at(d, r), u16_at(d, r + 2), u16_at(d, r + 4), u16_at(d, r + 6), u16_at(d, r + 8) as usize, u16_at(d, r + 10) as usize);
        if nid != id {
            continue;
        }
        let Some(bytes) = d.get(strings + off..strings + off + len) else { continue };
        let (rank, text) = match platform {
            0 | 3 => {
                let units = bytes.chunks(2).map(|c| u16::from_be_bytes([c[0], c.get(1).copied().unwrap_or(0)]));
                (if platform == 3 && lang == 0x409 { 3 } else { 2 }, char::decode_utf16(units).map(|r| r.unwrap_or('\u{FFFD}')).collect::<String>())
            }
            1 if encoding == 0 => (1, bytes.iter().map(|&b| if b < 0x80 { b as char } else { '?' }).collect()),
            _ => continue,
        };
        if !text.trim().is_empty() && best.as_ref().is_none_or(|(r, _)| rank > *r) {
            best = Some((rank, text.trim().to_string()));
        }
    }
    best.map(|(_, t)| t)
}
