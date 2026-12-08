use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::ops::Range;

use crate::sha512;

const MAGIC: &[u8; 8] = b"BRAMBLE\0";
const VERSION: u16 = 1;
const HEADER: usize = 96;
const RESERVED: Range<usize> = 80..HEADER;
const HASH: usize = 64;
const SEGMENT: usize = 32;
const RELOC: usize = 8;
const PAGE: u64 = 4096;
const IMAGE_MAX: u64 = 64 << 20;
const STACK_MIN: u64 = 16 << 10;
const STACK_MAX: u64 = 8 << 20;
pub const MANIFEST_MAX: u64 = 128 << 10;
const PHNUM_MAX: u16 = 64;
const PHENT: u64 = 56;
const SEGMENTS_MAX: u64 = 16;
const RELOCS_MAX: u64 = 1_000_000;
pub const READ: u32 = 1;
pub const WRITE: u32 = 2;
pub const EXECUTE: u32 = 4;
const PERMISSIONS: [&str; 4] = ["home", "drives", "network", "window"];
const KEYS: [&str; 7] = ["name", "version", "permissions", "title", "opens", "instances", "icon"];

pub struct Segment {
    pub file: Range<usize>,
    pub at: u64,
    pub size: u64,
    pub flags: u32,
}

impl Segment {
    pub fn pages(&self) -> Range<u64> {
        self.at..(self.at + self.size).next_multiple_of(PAGE)
    }
}

pub const PERM_HOME: u32 = 1;
pub const PERM_DRIVES: u32 = 2;
pub const PERM_NETWORK: u32 = 4;
pub const PERM_WINDOW: u32 = 8;

pub struct App<'a> {
    pub entry: u64,
    pub image_size: u64,
    pub stack_size: u64,
    pub phdr: u64,
    pub phnum: u16,
    pub permissions: u32,
    pub segments: Vec<Segment>,
    relocs: &'a [u8],
}

impl App<'_> {
    pub fn relocs(&self) -> impl Iterator<Item = u64> + '_ {
        self.relocs.as_chunks::<RELOC>().0.iter().map(|r| u64::from_le_bytes(*r))
    }
}

fn u16_at(d: &[u8], at: usize) -> u16 {
    u16::from_le_bytes(d[at..at + 2].try_into().unwrap())
}

fn u32_at(d: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(d[at..at + 4].try_into().unwrap())
}

fn u64_at(d: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(d[at..at + 8].try_into().unwrap())
}

fn damaged(why: &str) -> String {
    format!("damaged ({why})")
}

fn region(body: usize, at: u64, count: u64, size: u64, what: &str) -> Result<Range<usize>, String> {
    let end = count.checked_mul(size).and_then(|len| at.checked_add(len));
    match end {
        Some(end) if at >= HEADER as u64 && end <= body as u64 => Ok(at as usize..end as usize),
        _ => Err(damaged(&format!("the {what} is outside the file"))),
    }
}

pub fn parse(file: &[u8]) -> Result<App<'_>, String> {
    let body = check_header(file)?;
    let image_size = u64_at(file, 32);
    if image_size == 0 || image_size > IMAGE_MAX || !image_size.is_multiple_of(PAGE) {
        return Err(damaged(&format!("image size {image_size:#x} is not a page multiple up to 64 MiB")));
    }
    let stack_size = u32_at(file, 40) as u64;
    if !(STACK_MIN..=STACK_MAX).contains(&stack_size) || !stack_size.is_multiple_of(PAGE) {
        return Err(damaged(&format!("stack size {stack_size:#x} is not a page multiple from 16 KiB to 8 MiB")));
    }
    let manifest_len = u32_at(file, 48) as u64;
    if manifest_len > MANIFEST_MAX {
        return Err(damaged("the manifest is over 128 KiB"));
    }
    let manifest_at = region(body, u32_at(file, 44) as u64, manifest_len, 1, "manifest")?;
    manifest(&file[manifest_at.clone()])?;
    let count = u32_at(file, 56) as u64;
    if count == 0 || count > SEGMENTS_MAX {
        return Err(damaged(&format!("{count} segments, expected 1 to {SEGMENTS_MAX}")));
    }
    let table = region(body, u32_at(file, 52) as u64, count, SEGMENT as u64, "segment table")?;
    let relocs_len = u32_at(file, 64) as u64;
    if relocs_len > RELOCS_MAX {
        return Err(damaged(&format!("{relocs_len} relocations, the most is {RELOCS_MAX}")));
    }
    let relocs = region(body, u32_at(file, 60) as u64, relocs_len, RELOC as u64, "relocation table")?;
    let phnum = u32_at(file, 68);
    if phnum == 0 || phnum > PHNUM_MAX as u32 {
        return Err(damaged(&format!("{phnum} program headers, expected 1 to {PHNUM_MAX}")));
    }
    let phnum = phnum as u16;
    let phdr = u64_at(file, 72);
    if phdr >= image_size || phdr.checked_add(phnum as u64 * PHENT).is_none_or(|end| end > image_size) {
        return Err(damaged(&format!("program header {phdr:#x} is outside the image")));
    }
    let segments = segments(&file[table], body, image_size)?;
    let app = App {
        entry: u64_at(file, 24),
        image_size,
        stack_size,
        phdr,
        phnum,
        permissions: permission_bits(&file[manifest_at])?,
        segments,
        relocs: &file[relocs],
    };
    check_entry(&app)?;
    check_relocs(&app)?;
    Ok(app)
}

pub fn manifest_value(file: &[u8], key: &str) -> Option<String> {
    if file.len() < HEADER {
        return None;
    }
    let at = u32_at(file, 44) as usize;
    let len = u32_at(file, 48) as usize;
    let text = core::str::from_utf8(file.get(at..at.checked_add(len)?)?).ok()?;
    text.lines().filter_map(|l| l.split_once('=')).find(|(k, _)| k.trim() == key).map(|(_, v)| String::from(v.trim()))
}

fn unbase64(text: &str) -> Option<Vec<u8>> {
    let text = text.as_bytes();
    if !text.len().is_multiple_of(4) {
        return None;
    }
    let mut out = Vec::new();
    out.try_reserve_exact(text.len() / 4 * 3).ok()?;
    let value = |c: u8| match c {
        b'A'..=b'Z' => Some(c - b'A'),
        b'a'..=b'z' => Some(c - b'a' + 26),
        b'0'..=b'9' => Some(c - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    };
    let quads = text.as_chunks::<4>().0;
    for (i, q) in quads.iter().enumerate() {
        let pad = q.iter().rev().take_while(|&&c| c == b'=').count();
        if pad > 2 || (pad > 0 && i + 1 != quads.len()) {
            return None;
        }
        let mut v = 0u32;
        for &c in &q[..4 - pad] {
            v = v << 6 | value(c)? as u32;
        }
        v <<= 6 * pad as u32;
        out.extend_from_slice(&v.to_be_bytes()[1..4 - pad]);
    }
    Some(out)
}

pub fn icon_png(file: &[u8]) -> Option<Vec<u8>> {
    manifest_value(file, "icon").and_then(|v| unbase64(&v))
}

pub fn display_name(file: &[u8], path: &str) -> String {
    if let Some(t) = manifest_value(file, "title").filter(|t| !t.is_empty()) {
        return t;
    }
    let base = path.rsplit('/').next().unwrap_or(path).trim_end_matches(".app");
    let mut c = base.chars();
    match c.next() {
        Some(f) => f.to_uppercase().chain(c).collect(),
        None => String::from("App"),
    }
}

fn check_header(file: &[u8]) -> Result<usize, String> {
    if file.len() < MAGIC.len() || &file[..MAGIC.len()] != MAGIC {
        return Err("not a Bramble app".into());
    }
    if file.len() < HEADER + HASH {
        return Err(damaged(&format!("truncated: only {} bytes", file.len())));
    }
    let version = u16_at(file, 8);
    if version != VERSION {
        return Err(format!("format version {version} is not supported (this Bramble runs version {VERSION})"));
    }
    let flags = u16_at(file, 10);
    if flags != 0 {
        return Err(format!("unknown flags {flags:#x}"));
    }
    if u32_at(file, 12) as usize != HEADER || file[RESERVED].iter().any(|&b| b != 0) {
        return Err(damaged("bad header"));
    }
    let size = u64_at(file, 16);
    if size > file.len() as u64 {
        return Err(damaged(&format!("truncated: {} of {size} bytes", file.len())));
    }
    if size < file.len() as u64 {
        return Err(damaged(&format!("{} bytes, the header says {size}", file.len())));
    }
    let body = file.len() - HASH;
    if sha512::digest(&file[..body]) != file[body..] {
        return Err(damaged("hash does not match"));
    }
    Ok(body)
}

fn manifest(text: &[u8]) -> Result<(), String> {
    let text = core::str::from_utf8(text).map_err(|_| damaged("the manifest is not UTF-8"))?;
    let mut seen = [false; KEYS.len()];
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
        let Some((key, value)) = line.split_once('=').map(|(k, v)| (k.trim(), v.trim())) else {
            return Err(damaged(&format!("manifest line '{line}' is not key = value")));
        };
        let Some(slot) = KEYS.iter().position(|&k| k == key) else {
            return Err(damaged(&format!("unknown manifest key '{key}'")));
        };
        if core::mem::replace(&mut seen[slot], true) {
            return Err(damaged(&format!("manifest key '{key}' appears twice")));
        }
        if key == "permissions" {
            permissions(value)?;
        } else if key == "opens" && !value.split(',').all(|e| !e.is_empty() && e.len() <= 10 && e.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())) {
            return Err(damaged("manifest key 'opens' must list file extensions"));
        } else if key == "icon" && unbase64(value).is_none_or(|png| !png.starts_with(b"\x89PNG\r\n\x1a\n")) {
            return Err(damaged("manifest key 'icon' must hold a base64 PNG"));
        } else if key == "instances" && value != "one" && value != "many" {
            return Err(damaged("manifest key 'instances' must be one or many"));
        } else if value.is_empty() {
            return Err(damaged(&format!("manifest key '{key}' is empty")));
        }
    }
    if !seen[0] || !seen[1] {
        return Err(damaged("the manifest needs a name and a version"));
    }
    Ok(())
}

fn permission_bits(text: &[u8]) -> Result<u32, String> {
    let text = core::str::from_utf8(text).map_err(|_| damaged("the manifest is not UTF-8"))?;
    let mut bits = 0;
    for line in text.lines().map(str::trim) {
        if let Some((key, value)) = line.split_once('=')
            && key.trim() == "permissions"
        {
            for name in value.split(',').map(str::trim).filter(|p| !p.is_empty()) {
                bits |= match name {
                    "home" => PERM_HOME,
                    "drives" => PERM_DRIVES,
                    "network" => PERM_NETWORK,
                    "window" => PERM_WINDOW,
                    _ => 0,
                };
            }
        }
    }
    Ok(bits)
}

fn permissions(list: &str) -> Result<(), String> {
    match list.split(',').map(str::trim).find(|p| !p.is_empty() && !PERMISSIONS.contains(p)) {
        Some(p) => Err(damaged(&format!("unknown permission '{p}'"))),
        None => Ok(()),
    }
}

fn segments(table: &[u8], body: usize, image_size: u64) -> Result<Vec<Segment>, String> {
    let mut out: Vec<Segment> = Vec::with_capacity(table.len() / SEGMENT);
    for (i, row) in table.as_chunks::<SEGMENT>().0.iter().enumerate() {
        let s = segment(row, i, body, image_size)?;
        if let Some(j) = out.iter().position(|o| o.pages().start < s.pages().end && s.pages().start < o.pages().end) {
            return Err(damaged(&format!("segments {j} and {i} overlap")));
        }
        out.push(s);
    }
    Ok(out)
}

fn segment(row: &[u8], i: usize, body: usize, image_size: u64) -> Result<Segment, String> {
    let (offset, file_size, flags) = (u64_at(row, 0), u32_at(row, 8) as u64, u32_at(row, 12));
    let (at, size) = (u64_at(row, 16), u64_at(row, 24));
    if flags == 0 || flags & !(READ | WRITE | EXECUTE) != 0 {
        return Err(damaged(&format!("segment {i} has flags {flags:#x}")));
    }
    if flags & WRITE != 0 && flags & EXECUTE != 0 {
        return Err(format!("refused (segment {i} is writable and executable)"));
    }
    if !at.is_multiple_of(PAGE) || size == 0 || size < file_size || at.checked_add(size).is_none_or(|end| end > image_size) {
        return Err(damaged(&format!("segment {i} does not fit in the image")));
    }
    let file = region(body, offset, file_size, 1, &format!("data of segment {i}"))?;
    Ok(Segment { file, at, size, flags })
}

fn executable(app: &App, at: u64) -> Option<bool> {
    app.segments.iter().find(|s| s.at <= at && at < s.at + s.size).map(|s| s.flags & EXECUTE != 0)
}

fn check_entry(app: &App) -> Result<(), String> {
    if app.entry.is_multiple_of(4) && executable(app, app.entry) == Some(true) {
        Ok(())
    } else {
        Err(damaged(&format!("entry point {:#x} is not in an execute segment", app.entry)))
    }
}

fn check_relocs(app: &App) -> Result<(), String> {
    for (i, at) in app.relocs().enumerate() {
        if !at.is_multiple_of(RELOC as u64) || at.checked_add(RELOC as u64).is_none_or(|end| end > app.image_size) {
            return Err(damaged(&format!("relocation {i} at {at:#x} is outside the image")));
        }
        match executable(app, at) {
            Some(false) => {}
            Some(true) => return Err(format!("refused (relocation {i} at {at:#x} is in an execute segment)")),
            None => return Err(damaged(&format!("relocation {i} at {at:#x} is outside every segment"))),
        }
    }
    Ok(())
}
