use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use super::fat::{le16, le32, le64, utf16};
use crate::block;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum PartKind {
    Fat,
    Exfat,
    Ntfs,
    Ext,
    Linux,
    Efi,
    Other,
}

#[derive(Clone, PartialEq, Debug)]
pub struct Partition {
    pub index: u32,
    pub start: u64,
    pub blocks: u64,
    pub kind: PartKind,
    pub name: Option<String>,
    /// The partition's own GUID as a GPT stores it; zero without a GPT.
    pub guid: [u8; 16],
}

const MAX_LOGICAL: usize = 128;
const MAX_ARRAY: u64 = 1 << 20;

const fn guid(s: &[u8; 36]) -> [u8; 16] {
    const fn hex(c: u8) -> u8 {
        match c {
            b'0'..=b'9' => c - b'0',
            b'a'..=b'f' => c - b'a' + 10,
            _ => c - b'A' + 10,
        }
    }
    let mut raw = [0u8; 16];
    let mut i = 0;
    let mut j = 0;
    while i < 36 {
        if s[i] == b'-' {
            i += 1;
            continue;
        }
        raw[j] = hex(s[i]) << 4 | hex(s[i + 1]);
        i += 2;
        j += 1;
    }
    [raw[3], raw[2], raw[1], raw[0], raw[5], raw[4], raw[7], raw[6], raw[8], raw[9], raw[10], raw[11], raw[12], raw[13], raw[14], raw[15]]
}

pub const EFI: [u8; 16] = guid(b"C12A7328-F81F-11D2-BA4B-00A0C93EC93B");
pub const BASIC: [u8; 16] = guid(b"EBD0A0A2-B9E5-4433-87C0-68B6B72699C7");
const LINUX: [[u8; 16]; 4] = [
    guid(b"0FC63DAF-8483-4772-8E79-3D69D8477DE4"),
    guid(b"B921B045-1DF0-41C3-AF44-4C6F280D3FAE"),
    guid(b"4F68BCE3-E8CD-4DB1-96E7-FBCAF984B709"),
    guid(b"933AC7E1-2EB4-4F13-B844-0E14E2AEF915"),
];

const fn crc_table() -> [u32; 256] {
    let mut t = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let mut c = i as u32;
        let mut k = 0;
        while k < 8 {
            c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
            k += 1;
        }
        t[i] = c;
        i += 1;
    }
    t
}

static CRC: [u32; 256] = crc_table();

pub fn crc32(b: &[u8]) -> u32 {
    !b.iter().fold(!0u32, |c, &x| CRC[((c ^ x as u32) & 0xFF) as usize] ^ (c >> 8))
}

fn volume(b: &[u8]) -> Option<PartKind> {
    if super::exfat::probe(b) {
        Some(PartKind::Exfat)
    } else if &b[3..11] == b"NTFS    " {
        Some(PartKind::Ntfs)
    } else if super::fat::probe(b) {
        Some(PartKind::Fat)
    } else {
        None
    }
}

fn sniff(dev: &block::Handle, start: u64, or: PartKind) -> PartKind {
    let mut b = vec![0u8; dev.info.block_size];
    match dev.read(start, &mut b) {
        Ok(()) => volume(&b).unwrap_or_else(|| if super::ext4::sniff(dev, start) { PartKind::Ext } else { or }),
        Err(_) => or,
    }
}

fn mbr_kind(dev: &block::Handle, t: u8, start: u64) -> PartKind {
    match t {
        0x01 | 0x04 | 0x06 | 0x0B | 0x0C | 0x0E | 0x11 | 0x14 | 0x16 | 0x1B | 0x1C | 0x1E => sniff(dev, start, PartKind::Fat),
        0x07 | 0x17 => sniff(dev, start, PartKind::Ntfs),
        0x83 => sniff(dev, start, PartKind::Linux),
        0xEF => PartKind::Efi,
        _ => PartKind::Other,
    }
}

fn entry(b: &[u8], i: usize) -> (u8, u8, u64, u64) {
    let o = 446 + i * 16;
    (b[o], b[o + 4], le32(b, o + 8) as u64, le32(b, o + 12) as u64)
}

fn extended(t: u8) -> bool {
    matches!(t, 0x05 | 0x0F | 0x85)
}

fn clip(start: u64, count: u64, lo: u64, hi: u64) -> Option<u64> {
    if count == 0 || start < lo || start >= hi {
        return None;
    }
    Some(count.min(hi - start))
}

pub fn scan(dev: &block::Handle) -> Vec<Partition> {
    let mut out = Vec::new();
    let (bs, n) = (dev.info.block_size, dev.info.blocks);
    if bs < 512 || n == 0 {
        return out;
    }
    let mut b0 = vec![0u8; bs];
    if dev.read(0, &mut b0).is_err() {
        return out;
    }
    let ents: Vec<(u8, u8, u64, u64)> = (0..4).map(|i| entry(&b0, i)).collect();
    let table = le16(&b0, 510) == 0xAA55
        && ents.iter().all(|e| e.0 == 0 || e.0 == 0x80)
        && ents.iter().any(|e| e.1 != 0 && e.2 != 0 && e.3 != 0 && e.2 < n);
    if !table {
        if let Some(kind) = volume(&b0) {
            out.push(Partition { index: 0, start: 0, blocks: n, kind, name: None, guid: [0; 16] });
            return out;
        }
        if let Some(v) = gpt(dev) {
            return v;
        }
        if super::ext4::sniff(dev, 0) {
            out.push(Partition { index: 0, start: 0, blocks: n, kind: PartKind::Ext, name: None, guid: [0; 16] });
        }
        return out;
    }
    if ents.iter().any(|e| e.1 == 0xEE)
        && let Some(v) = gpt(dev)
    {
        return v;
    }
    for (i, &(_, t, start, count)) in ents.iter().enumerate() {
        if t == 0 || t == 0xEE {
            continue;
        }
        let Some(blocks) = clip(start, count, 1, n) else { continue };
        if extended(t) {
            logical(dev, start, start + blocks, &mut out);
        } else {
            out.push(Partition { index: i as u32 + 1, start, blocks, kind: mbr_kind(dev, t, start), name: None, guid: [0; 16] });
        }
    }
    out
}

fn logical(dev: &block::Handle, lo: u64, hi: u64, out: &mut Vec<Partition>) {
    let mut b = vec![0u8; dev.info.block_size];
    let mut ebr = lo;
    let mut seen = Vec::new();
    let mut index = 5;
    for _ in 0..MAX_LOGICAL {
        if ebr < lo || ebr >= hi || seen.contains(&ebr) || dev.read(ebr, &mut b).is_err() || le16(&b, 510) != 0xAA55 {
            return;
        }
        seen.push(ebr);
        let (_, t, rel, count) = entry(&b, 0);
        if t != 0
            && !extended(t)
            && let Some(start) = ebr.checked_add(rel)
            && let Some(blocks) = clip(start, count, ebr + 1, hi)
        {
            out.push(Partition { index, start, blocks, kind: mbr_kind(dev, t, start), name: None, guid: [0; 16] });
            index += 1;
        }
        let (_, t, rel, _) = entry(&b, 1);
        if !extended(t) || rel == 0 {
            return;
        }
        ebr = lo.saturating_add(rel);
    }
}

struct Header {
    entries: u64,
    num: u64,
    size: u64,
    crc: u32,
}

fn header(dev: &block::Handle, lba: u64) -> Option<Header> {
    let (bs, n) = (dev.info.block_size, dev.info.blocks);
    let mut b = vec![0u8; bs];
    dev.read(lba, &mut b).ok()?;
    let hs = le32(&b, 12) as usize;
    if &b[..8] != b"EFI PART" || !(92..=bs).contains(&hs) || le64(&b, 24) != lba {
        return None;
    }
    let stored = le32(&b, 16);
    b[16..20].fill(0);
    if crc32(&b[..hs]) != stored {
        return None;
    }
    let (first, last) = (le64(&b, 40), le64(&b, 48));
    let h = Header { entries: le64(&b, 72), num: le32(&b, 80) as u64, size: le32(&b, 84) as u64, crc: le32(&b, 88) };
    let bytes = h.num.checked_mul(h.size)?;
    let blocks = bytes.div_ceil(bs as u64);
    if first > last || last >= n || h.size < 128 || !h.size.is_power_of_two() || bytes > MAX_ARRAY || h.entries.checked_add(blocks)? > n {
        return None;
    }
    Some(h)
}

fn array(dev: &block::Handle, h: &Header) -> Option<Vec<Partition>> {
    let (bs, n) = (dev.info.block_size as u64, dev.info.blocks);
    let bytes = (h.num * h.size) as usize;
    let mut a = vec![0u8; (bytes as u64).div_ceil(bs).max(1) as usize * bs as usize];
    dev.read(h.entries, &mut a).ok()?;
    if crc32(&a[..bytes]) != h.crc {
        return None;
    }
    let mut out = Vec::new();
    for (i, e) in a[..bytes].chunks_exact(h.size as usize).enumerate() {
        let t: [u8; 16] = e[..16].try_into().ok()?;
        if t == [0; 16] {
            continue;
        }
        let (first, last) = (le64(e, 32), le64(e, 40));
        if first == 0 || first > last || last >= n {
            continue;
        }
        let kind = if t == EFI {
            PartKind::Efi
        } else if t == BASIC {
            sniff(dev, first, PartKind::Other)
        } else if LINUX.contains(&t) {
            sniff(dev, first, PartKind::Linux)
        } else {
            PartKind::Other
        };
        let units: Vec<u16> = (0..36).map(|k| le16(e, 56 + k * 2)).collect();
        let name = utf16(&units);
        let guid: [u8; 16] = e[16..32].try_into().ok()?;
        out.push(Partition { index: i as u32 + 1, start: first, blocks: last - first + 1, kind, name: (!name.is_empty()).then_some(name), guid });
    }
    Some(out)
}

fn gpt(dev: &block::Handle) -> Option<Vec<Partition>> {
    let n = dev.info.blocks;
    if n < 3 {
        return None;
    }
    let primary = header(dev, 1);
    if let Some(v) = primary.as_ref().and_then(|h| array(dev, h)) {
        return Some(v);
    }
    header(dev, n - 1).and_then(|h| array(dev, &h))
}
