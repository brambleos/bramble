use crate::clock;
use crate::plist::Value;

const MAGIC: &[u8; 8] = b"bplist00";
const TRAILER: usize = 32;
const DEPTH_MAX: usize = 512;
const VISITS_MAX: usize = 1 << 20;
const EPOCH_2001: i64 = 978_307_200;
const UID_KEY: &str = "CF$UID";

struct Reader<'a> {
    data: &'a [u8],
    offsets: Vec<usize>,
    ref_size: usize,
    path: Vec<usize>,
    visits: usize,
}

fn be(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0u64, |acc, &b| acc << 8 | b as u64)
}

pub fn parse(data: &[u8]) -> Result<Value, String> {
    if data.len() < MAGIC.len() + TRAILER || &data[..6] != b"bplist" {
        return Err(String::from("not a binary property list"));
    }
    if &data[..MAGIC.len()] != MAGIC {
        return Err(format!("binary property list version {} is not supported", String::from_utf8_lossy(&data[6..8])));
    }
    let t = &data[data.len() - TRAILER..];
    let offset_size = t[6] as usize;
    let ref_size = t[7] as usize;
    let count = be(&t[8..16]);
    let top = be(&t[16..24]);
    let table = be(&t[24..32]);
    if !(1..=8).contains(&offset_size) || !(1..=8).contains(&ref_size) {
        return Err(String::from("damaged trailer: bad integer sizes"));
    }
    let body_end = (data.len() - TRAILER) as u64;
    if count == 0 || top >= count || table < MAGIC.len() as u64 || table > body_end || count > (body_end - table) / offset_size as u64 {
        return Err(String::from("damaged trailer: the offset table does not fit"));
    }
    let mut offsets = Vec::with_capacity(count as usize);
    for k in 0..count as usize {
        let at = table as usize + k * offset_size;
        let off = be(&data[at..at + offset_size]);
        if off < MAGIC.len() as u64 || off >= table {
            return Err(format!("damaged offset table: object {k} is outside the objects"));
        }
        offsets.push(off as usize);
    }
    let mut r = Reader { data: &data[..table as usize], offsets, ref_size, path: Vec::new(), visits: 0 };
    r.object(top as usize)
}

impl Reader<'_> {
    fn bytes(&self, at: usize, n: usize) -> Result<&[u8], String> {
        at.checked_add(n).and_then(|end| self.data.get(at..end)).ok_or_else(|| format!("damaged object at byte {at}: it runs past the end"))
    }

    fn length(&self, at: usize, low: u8) -> Result<(usize, usize), String> {
        if low != 0xF {
            return Ok((low as usize, at + 1));
        }
        let marker = self.bytes(at + 1, 1)?[0];
        if marker >> 4 != 0x1 {
            return Err(format!("damaged object at byte {at}: bad length"));
        }
        let n = 1usize << (marker & 0xF);
        if n > 8 {
            return Err(format!("damaged object at byte {at}: bad length"));
        }
        let len = be(self.bytes(at + 2, n)?);
        let len = usize::try_from(len).ok().filter(|&l| l <= self.data.len()).ok_or_else(|| format!("damaged object at byte {at}: length {len} is too long"))?;
        Ok((len, at + 2 + n))
    }

    fn refs(&self, at: usize, n: usize) -> Result<Vec<usize>, String> {
        let raw = self.bytes(at, n.checked_mul(self.ref_size).ok_or("damaged container")?)?;
        raw.chunks(self.ref_size).map(|c| usize::try_from(be(c)).ok().filter(|&i| i < self.offsets.len()).ok_or_else(|| format!("damaged container at byte {at}: a reference is out of range"))).collect()
    }

    fn object(&mut self, index: usize) -> Result<Value, String> {
        if self.path.contains(&index) {
            return Err(String::from("damaged: an object contains itself"));
        }
        if self.path.len() >= DEPTH_MAX {
            return Err(format!("nested more than {DEPTH_MAX} deep"));
        }
        self.visits += 1;
        if self.visits > VISITS_MAX {
            return Err(format!("more than {VISITS_MAX} values"));
        }
        self.path.push(index);
        let v = self.decode(self.offsets[index]);
        self.path.pop();
        v
    }

    fn decode(&mut self, at: usize) -> Result<Value, String> {
        let marker = self.bytes(at, 1)?[0];
        let (high, low) = (marker >> 4, marker & 0xF);
        match (high, low) {
            (0x0, 0x8) => Ok(Value::Bool(false)),
            (0x0, 0x9) => Ok(Value::Bool(true)),
            (0x0, _) => Err(format!("object at byte {at}: null and fill values are not supported")),
            (0x1, 0..=3) => {
                let n = 1usize << low;
                Ok(Value::Integer(be(self.bytes(at + 1, n)?) as i64))
            }
            (0x1, 4) => {
                let raw = self.bytes(at + 1, 16)?;
                let (hi, lo) = (be(&raw[..8]), be(&raw[8..]));
                match hi {
                    0 if lo <= i64::MAX as u64 => Ok(Value::Integer(lo as i64)),
                    u64::MAX if lo > i64::MAX as u64 => Ok(Value::Integer(lo as i64)),
                    _ => Err(format!("object at byte {at}: the integer does not fit in 64 bits")),
                }
            }
            (0x2, 2) => Ok(Value::Real(f32::from_bits(be(self.bytes(at + 1, 4)?) as u32) as f64)),
            (0x2, 3) => Ok(Value::Real(f64::from_bits(be(self.bytes(at + 1, 8)?)))),
            (0x3, 3) => Ok(Value::Date(date_text(f64::from_bits(be(self.bytes(at + 1, 8)?))))),
            (0x4, _) => {
                let (n, from) = self.length(at, low)?;
                Ok(Value::Data(self.bytes(from, n)?.to_vec()))
            }
            (0x5, _) => {
                let (n, from) = self.length(at, low)?;
                let raw = self.bytes(from, n)?;
                if !raw.is_ascii() {
                    return Err(format!("object at byte {at}: an ASCII string holds other bytes"));
                }
                Ok(Value::String(String::from_utf8_lossy(raw).into_owned()))
            }
            (0x6, _) => {
                let (n, from) = self.length(at, low)?;
                let raw = self.bytes(from, n.checked_mul(2).ok_or("damaged string")?)?;
                let units: Vec<u16> = raw.chunks(2).map(|c| u16::from_be_bytes([c[0], c[1]])).collect();
                String::from_utf16(&units).map(Value::String).map_err(|_| format!("object at byte {at}: bad UTF-16 text"))
            }
            (0x8, _) => {
                let n = low as usize + 1;
                if n > 8 {
                    return Err(format!("object at byte {at}: the UID is too long"));
                }
                Ok(Value::Dict(vec![(String::from(UID_KEY), Value::Integer(be(self.bytes(at + 1, n)?) as i64))]))
            }
            (0xA, _) | (0xC, _) => {
                let (n, from) = self.length(at, low)?;
                let refs = self.refs(from, n)?;
                let mut items = Vec::with_capacity(refs.len());
                for r in refs {
                    items.push(self.object(r)?);
                }
                Ok(Value::Array(items))
            }
            (0xD, _) => {
                let (n, from) = self.length(at, low)?;
                let keys = self.refs(from, n)?;
                let values = self.refs(from + n * self.ref_size, n)?;
                let mut items: Vec<(String, Value)> = Vec::with_capacity(n);
                for (k, v) in keys.into_iter().zip(values) {
                    let Value::String(key) = self.object(k)? else { return Err(format!("dictionary at byte {at}: a key is not a string")) };
                    let value = self.object(v)?;
                    items.retain(|(old, _)| old != &key);
                    items.push((key, value));
                }
                Ok(Value::Dict(items))
            }
            _ => Err(format!("object at byte {at}: unknown type {marker:#04x}")),
        }
    }
}

pub fn date_text(seconds: f64) -> String {
    let t = (seconds.floor() as i64).saturating_add(EPOCH_2001);
    let c = clock::civil(t);
    format!("{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z", c.year, c.month, c.day, c.hour, c.minute, c.second)
}

pub fn date_seconds(text: &str) -> Option<f64> {
    let t = text.trim();
    let b = t.as_bytes();
    if b.len() != 20 || b[4] != b'-' || b[7] != b'-' || b[10] != b'T' || b[13] != b':' || b[16] != b':' || b[19] != b'Z' {
        return None;
    }
    let num = |r: core::ops::Range<usize>| t.get(r)?.parse::<i64>().ok();
    let (y, mo, d, h, mi, s) = (num(0..4)?, num(5..7)?, num(8..10)?, num(11..13)?, num(14..16)?, num(17..19)?);
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) || h > 23 || mi > 59 || s > 60 {
        return None;
    }
    let unix = clock::days_from_civil(y, mo as u32, d as u32) * 86400 + h * 3600 + mi * 60 + s;
    Some((unix - EPOCH_2001) as f64)
}

enum Obj<'a> {
    Leaf(&'a Value),
    Key(&'a str),
    Uid(u64),
    Array(Vec<usize>),
    Dict(Vec<usize>, Vec<usize>),
}

fn uid(v: &Value) -> Option<u64> {
    match v {
        Value::Dict(items) if items.len() == 1 && items[0].0 == UID_KEY => items[0].1.as_int().and_then(|n| u64::try_from(n).ok()),
        _ => None,
    }
}

fn flatten<'a>(v: &'a Value, objs: &mut Vec<Obj<'a>>) -> usize {
    let at = objs.len();
    if let Some(n) = uid(v) {
        objs.push(Obj::Uid(n));
        return at;
    }
    match v {
        Value::Array(items) => {
            objs.push(Obj::Array(Vec::new()));
            let refs = items.iter().map(|i| flatten(i, objs)).collect();
            objs[at] = Obj::Array(refs);
        }
        Value::Dict(items) => {
            objs.push(Obj::Dict(Vec::new(), Vec::new()));
            let keys = items
                .iter()
                .map(|(k, _)| {
                    objs.push(Obj::Key(k));
                    objs.len() - 1
                })
                .collect();
            let values = items.iter().map(|(_, v)| flatten(v, objs)).collect();
            objs[at] = Obj::Dict(keys, values);
        }
        other => objs.push(Obj::Leaf(other)),
    }
    at
}

fn size_for(max: u64) -> usize {
    match max {
        0..=0xFF => 1,
        0x100..=0xFFFF => 2,
        0x1_0000..=0xFFFF_FFFF => 4,
        _ => 8,
    }
}

fn put(out: &mut Vec<u8>, v: u64, n: usize) {
    out.extend_from_slice(&v.to_be_bytes()[8 - n..]);
}

fn int(out: &mut Vec<u8>, n: i64) {
    if n < 0 {
        out.push(0x13);
        put(out, n as u64, 8);
        return;
    }
    let size = size_for(n as u64);
    out.push(0x10 | size.trailing_zeros() as u8);
    put(out, n as u64, size);
}

fn head(out: &mut Vec<u8>, kind: u8, len: usize) {
    if len < 15 {
        out.push(kind << 4 | len as u8);
    } else {
        out.push(kind << 4 | 0xF);
        int(out, len as i64);
    }
}

fn text(out: &mut Vec<u8>, s: &str) {
    if s.is_ascii() {
        head(out, 0x5, s.len());
        out.extend_from_slice(s.as_bytes());
    } else {
        let units: Vec<u16> = s.encode_utf16().collect();
        head(out, 0x6, units.len());
        for u in units {
            out.extend_from_slice(&u.to_be_bytes());
        }
    }
}

pub fn write(value: &Value) -> Result<Vec<u8>, String> {
    let mut objs = Vec::new();
    flatten(value, &mut objs);
    let ref_size = size_for(objs.len() as u64);
    let mut out = MAGIC.to_vec();
    let mut offsets = Vec::with_capacity(objs.len());
    for o in &objs {
        offsets.push(out.len() as u64);
        match o {
            Obj::Key(s) => text(&mut out, s),
            Obj::Uid(n) => {
                let size = size_for(*n);
                out.push(0x80 | (size - 1) as u8);
                put(&mut out, *n, size);
            }
            Obj::Array(refs) => {
                head(&mut out, 0xA, refs.len());
                for &r in refs {
                    put(&mut out, r as u64, ref_size);
                }
            }
            Obj::Dict(keys, values) => {
                head(&mut out, 0xD, keys.len());
                for &r in keys.iter().chain(values) {
                    put(&mut out, r as u64, ref_size);
                }
            }
            Obj::Leaf(v) => match v {
                Value::String(s) => text(&mut out, s),
                Value::Integer(n) => int(&mut out, *n),
                Value::Real(r) => {
                    out.push(0x23);
                    put(&mut out, r.to_bits(), 8);
                }
                Value::Bool(b) => out.push(if *b { 0x09 } else { 0x08 }),
                Value::Date(d) => {
                    let s = date_seconds(d).ok_or_else(|| format!("the date '{d}' is not in the form 2026-12-09T10:00:00Z"))?;
                    out.push(0x33);
                    put(&mut out, s.to_bits(), 8);
                }
                Value::Data(bytes) => {
                    head(&mut out, 0x4, bytes.len());
                    out.extend_from_slice(bytes);
                }
                Value::Array(_) | Value::Dict(_) => unreachable!(),
            },
        }
    }
    let table = out.len() as u64;
    let offset_size = size_for(table);
    for o in offsets {
        put(&mut out, o, offset_size);
    }
    out.extend_from_slice(&[0, 0, 0, 0, 0, 0, offset_size as u8, ref_size as u8]);
    put(&mut out, objs.len() as u64, 8);
    put(&mut out, 0, 8);
    put(&mut out, table, 8);
    Ok(out)
}
