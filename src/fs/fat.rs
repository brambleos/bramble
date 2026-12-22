use alloc::boxed::Box;
use alloc::collections::{BTreeMap, BTreeSet};
use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use super::check::{MAX_CLUSTERS, STEP, Scan, clock_us, join};
use super::{Error, FileSystem, Ino, Meta, Stage};
use crate::{block, clock, timer};

pub(super) const MAX_IO: usize = 128 << 10;
pub(super) const DIRECT: usize = 32 << 10;
pub(super) const CACHE_BYTES: usize = 4 << 20;
/// Pieces of data on their way to the disk at one time. Whoever has to read or sync waits for
/// them, so there are no more than keep the disk busy.
const SENT_MOST: usize = 3;
const ANSWER_US: u64 = 20_000_000;
const LATE_US: u64 = 1_000_000;
pub(super) const MAX_DIRS: usize = 64;
const MAX_DIR: u32 = 2 << 20;
const MAX_SIZE: u64 = 0xFFFF_FFFF;
const ROOT: Ino = 1;
const NO_DIR: u32 = u32::MAX;
const RO: u8 = 0x01;
const VOL: u8 = 0x08;
const DIR: u8 = 0x10;
const ARCH: u8 = 0x20;
const LFN: u8 = 0x0F;
const GONE: u8 = 0xE5;

const CP437: &str = "ÇüéâäàåçêëèïîìÄÅÉæÆôöòûùÿÖÜ¢£¥₧ƒáíóúñÑªº¿⌐¬½¼¡«»░▒▓│┤╡╢╖╕╣║╗╝╜╛┐└┴┬├─┼╞╟╚╔╩╦╠═╬╧╨╤╥╙╘╒╓╫╪┘┌█▄▌▐▀αßΓπΣσµτΦΘΩδ∞φε∩≡±≥≤⌠⌡÷≈°∙·√ⁿ²■\u{a0}";

pub(super) fn le16(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([b[o], b[o + 1]])
}

pub(super) fn le32(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}

pub(super) fn le64(b: &[u8], o: usize) -> u64 {
    le32(b, o) as u64 | (le32(b, o + 4) as u64) << 32
}

pub(super) fn io(e: block::Error) -> Error {
    match e {
        block::Error::Gone => Error::Gone,
        block::Error::ReadOnly => Error::ReadOnly,
        block::Error::Busy => Error::Busy,
        _ => Error::Io,
    }
}

pub(super) struct Disk {
    dev: block::Handle,
    bs: u64,
    base: u64,
    pub(super) len: u64,
    tmp: Vec<u8>,
    ra: Vec<u8>,
    ra_off: u64,
    seq: u64,
    /// Writes the disk has been given and has not answered: the request, and its bytes from
    /// and to.
    sent: Vec<(u64, u64, u64)>,
    /// One of them has failed since the last sync.
    lost: bool,
}

impl Disk {
    pub(super) fn base(&self) -> u64 {
        self.base
    }

    pub(super) fn bs(&self) -> u64 {
        self.bs
    }

    pub(super) fn new(dev: block::Handle, start: u64, blocks: u64) -> Result<Self, Error> {
        let bs = dev.info.block_size as u64;
        if !(512..=4096).contains(&bs) || !bs.is_power_of_two() {
            return Err(Error::Unsupported);
        }
        if blocks == 0 || start.checked_add(blocks).is_none_or(|end| end > dev.info.blocks) {
            return Err(Error::Io);
        }
        let base = start.checked_mul(bs).ok_or(Error::Io)?;
        let len = blocks.checked_mul(bs).ok_or(Error::Io)?;
        Ok(Self { dev, bs, base, len, tmp: vec![0; bs as usize], ra: Vec::new(), ra_off: 0, seq: u64::MAX, sent: Vec::new(), lost: false })
    }

    fn span(&self, off: u64, n: usize) -> Result<u64, Error> {
        match off.checked_add(n as u64) {
            Some(end) if end <= self.len => Ok(self.base + off),
            _ => Err(Error::Io),
        }
    }

    /// How many pieces `send` takes now; None for a disk without a queue.
    fn room(&mut self) -> Option<usize> {
        if self.dev.info.read_only || !self.dev.queues() {
            return None;
        }
        self.reap();
        Some(self.dev.room().min(SENT_MOST.saturating_sub(self.sent.len())))
    }

    /// Gives a piece to the disk without waiting for it; false when it was not taken. What is
    /// left of the last sector of a file that ends in this piece becomes zeros.
    fn send(&mut self, off: u64, buf: &[u8], ends: bool) -> bool {
        let n = buf.len().next_multiple_of(self.bs as usize);
        let Ok(abs) = self.span(off, n) else { return false };
        if !abs.is_multiple_of(self.bs) || (n != buf.len() && !ends) || self.room().unwrap_or(0) == 0 {
            return false;
        }
        let to = abs + n as u64;
        // A disk may do what it has in its hands in any order.
        if self.sent.iter().any(|s| abs < s.2 && s.1 < to) {
            self.wait();
        }
        let Some(mut q) = block::Buffer::new(n) else { return false };
        let b = q.bytes_mut();
        b[..buf.len()].copy_from_slice(buf);
        b[buf.len()..n].fill(0);
        let Ok(id) = self.dev.write_async(&[(abs / self.bs, n as u64 / self.bs)], q) else { return false };
        self.sent.push((id, abs, to));
        self.fresh(off, buf);
        true
    }

    fn reap(&mut self) {
        let lost = &mut self.lost;
        self.sent.retain(|s| match block::finished(s.0) {
            None => true,
            Some(f) => {
                *lost |= matches!(f, block::Finished::Failed);
                false
            }
        });
    }

    /// Stands still until the disk has answered everything it was given: a few pieces at most.
    fn wait(&mut self) {
        self.reap();
        let began = timer::now();
        while !self.sent.is_empty() {
            block::poll();
            self.reap();
            if timer::now().saturating_sub(began) > timer::us_to_ticks(ANSWER_US) {
                self.abandon();
                self.lost = true;
            }
        }
    }

    fn abandon(&mut self) {
        for s in self.sent.drain(..) {
            block::abandon(s.0);
        }
    }

    /// When the last answer is expected; None when nothing is on its way.
    fn due(&mut self) -> Option<u64> {
        self.reap();
        self.sent.iter().map(|s| block::eta(s.0)).max()
    }

    pub(super) fn read(&mut self, off: u64, buf: &mut [u8]) -> Result<(), Error> {
        self.wait();
        let mut abs = self.span(off, buf.len())?;
        let bs = self.bs as usize;
        let mut done = 0;
        while done < buf.len() {
            let rem = buf.len() - done;
            let skip = (abs % self.bs) as usize;
            let n = if skip == 0 && rem >= bs {
                let n = (rem - rem % bs).min(MAX_IO);
                self.dev.read(abs / self.bs, &mut buf[done..done + n]).map_err(io)?;
                n
            } else {
                let n = (bs - skip).min(rem);
                self.dev.read(abs / self.bs, &mut self.tmp).map_err(io)?;
                buf[done..done + n].copy_from_slice(&self.tmp[skip..skip + n]);
                n
            };
            done += n;
            abs += n as u64;
        }
        Ok(())
    }

    pub(super) fn read_ahead(&mut self, off: u64, buf: &mut [u8], limit: u64) -> Result<(), Error> {
        let end = off + buf.len() as u64;
        let hit = off >= self.ra_off && end <= self.ra_off + self.ra.len() as u64;
        let seq = off == self.seq;
        self.seq = end;
        if !hit {
            let a = off - off % self.bs;
            let want = if seq { a + MAX_IO as u64 } else { end };
            let b = want.min(limit).max(end).div_ceil(self.bs) * self.bs;
            let b = b.min(self.len).max(end);
            let mut ra = core::mem::take(&mut self.ra);
            ra.resize((b - a) as usize, 0);
            let r = self.read(a, &mut ra);
            self.ra = ra;
            self.ra_off = a;
            if let Err(e) = r {
                self.ra.clear();
                return Err(e);
            }
        }
        let i = (off - self.ra_off) as usize;
        buf.copy_from_slice(&self.ra[i..i + buf.len()]);
        Ok(())
    }

    pub(super) fn write(&mut self, off: u64, buf: &[u8]) -> Result<(), Error> {
        self.wait();
        let r = self.write_raw(off, buf);
        if r.is_err() {
            self.ra.clear();
        } else {
            self.fresh(off, buf);
        }
        r
    }

    /// Keeps what was read ahead as new as the disk.
    fn fresh(&mut self, off: u64, buf: &[u8]) {
        if !self.ra.is_empty() {
            let a = off.max(self.ra_off);
            let b = (off + buf.len() as u64).min(self.ra_off + self.ra.len() as u64);
            if a < b {
                self.ra[(a - self.ra_off) as usize..(b - self.ra_off) as usize].copy_from_slice(&buf[(a - off) as usize..(b - off) as usize]);
            }
        }
    }

    fn write_raw(&mut self, off: u64, buf: &[u8]) -> Result<(), Error> {
        let mut abs = self.span(off, buf.len())?;
        let bs = self.bs as usize;
        let mut done = 0;
        while done < buf.len() {
            let rem = buf.len() - done;
            let skip = (abs % self.bs) as usize;
            let n = if skip == 0 && rem >= bs {
                let n = (rem - rem % bs).min(MAX_IO);
                self.dev.write(abs / self.bs, &buf[done..done + n]).map_err(io)?;
                n
            } else {
                let n = (bs - skip).min(rem);
                self.dev.read(abs / self.bs, &mut self.tmp).map_err(io)?;
                self.tmp[skip..skip + n].copy_from_slice(&buf[done..done + n]);
                self.dev.write(abs / self.bs, &self.tmp).map_err(io)?;
                n
            };
            done += n;
            abs += n as u64;
        }
        Ok(())
    }

    pub(super) fn flush(&mut self) -> Result<(), Error> {
        self.wait();
        self.dev.flush().map_err(io)
    }

    /// Whether the disk still has writes in its hands.
    fn pending(&mut self) -> bool {
        self.reap();
        !self.sent.is_empty()
    }

    /// A flush that is asked for on one pass and looked for on later ones. A disk that cannot
    /// queue one, or refused it, gets the plain flush, which knows what each refusal means.
    fn flush_step(&mut self, asked: &mut Option<u64>) -> Result<bool, Error> {
        let Some(id) = *asked else {
            if self.pending() {
                return Ok(false);
            }
            return match self.dev.flush_async() {
                block::Flush::Queued(id) => {
                    *asked = Some(id);
                    Ok(false)
                }
                block::Flush::Busy if !self.dev.gone() => Ok(false),
                _ => self.flush().map(|()| true),
            };
        };
        let Some(answer) = self.dev.flush_done(id) else { return Ok(false) };
        *asked = None;
        if answer.is_err() {
            self.flush()?;
        }
        Ok(true)
    }
}

impl Drop for Disk {
    fn drop(&mut self) {
        self.abandon();
    }
}

/// What becomes of the new part of a file that grows.
#[derive(Clone, Copy, PartialEq)]
enum Fill<'a> {
    Bytes(&'a [u8]),
    Zeros,
    /// Left as it is on the disk: the caller writes it, or it is never read.
    Nothing,
}

pub(super) fn fold(c: char) -> char {
    let u = c as u32;
    let f = match u {
        0x41..=0x5A | 0xC0..=0xD6 | 0xD8..=0xDE => u + 0x20,
        0xB5 => 0x3BC,
        0x100..=0x12F | 0x132..=0x137 | 0x14A..=0x177 if u & 1 == 0 => u + 1,
        0x139..=0x148 | 0x179..=0x17E if u & 1 == 1 => u + 1,
        0x178 => 0xFF,
        0x17F => 0x73,
        _ => u,
    };
    char::from_u32(f).unwrap_or(c)
}

pub(super) fn fold_str(s: &str) -> String {
    s.chars().map(fold).collect()
}

pub(super) fn utf16(units: &[u16]) -> String {
    let n = units.iter().position(|&u| u == 0).unwrap_or(units.len());
    char::decode_utf16(units[..n].iter().copied()).map(|r| r.unwrap_or('\u{FFFD}')).collect()
}

pub(super) fn sane(name: &str) -> bool {
    !name.is_empty() && name != "." && name != ".." && !name.contains(['/', '\0'])
}

fn days(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let m = m as i64;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d as i64 - 1;
    era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468
}

pub(super) fn dos_to_unix(date: u16, time: u16) -> u64 {
    if date == 0 {
        return 0;
    }
    let y = 1980 + (date >> 9) as i64;
    let m = ((date >> 5) & 15).clamp(1, 12) as u32;
    let d = (date & 31).max(1) as u32;
    let secs = (time >> 11).min(23) as u64 * 3600 + ((time >> 5) & 63).min(59) as u64 * 60 + ((time & 31) * 2).min(59) as u64;
    days(y, m, d).max(0) as u64 * 86_400 + secs
}

pub(super) fn unix_to_dos(t: u64) -> (u16, u16, u8) {
    let t = t.clamp(315_532_800, 4_354_819_199);
    let z = (t / 86_400) as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    let s = t % 86_400;
    let date = (((year - 1980) as u16) << 9) | ((month as u16) << 5) | day as u16;
    let time = ((s / 3600) as u16) << 11 | (((s / 60) % 60) as u16) << 5 | ((s % 60) / 2) as u16;
    (date, time, ((s % 2) * 100) as u8)
}

pub fn probe(b: &[u8]) -> bool {
    if b.len() < 512 || !matches!(b[0], 0xEB | 0xE9) {
        return false;
    }
    let sec = le16(b, 11);
    let spc = b[13];
    matches!(sec, 512 | 1024 | 2048 | 4096)
        && spc != 0
        && spc.is_power_of_two()
        && le16(b, 14) != 0
        && (1..=4).contains(&b[16])
        && (b[21] == 0xF0 || b[21] >= 0xF8)
        && (le16(b, 22) != 0 || le32(b, 36) != 0)
        && (le16(b, 19) != 0 || le32(b, 32) != 0)
}

pub fn mount(dev: block::Handle, start: u64, blocks: u64, read_only: bool) -> Result<Box<dyn FileSystem>, Error> {
    Ok(Box::new(Fat::open(dev, start, blocks, read_only)?))
}

#[derive(Clone, Copy, PartialEq)]
enum Bits {
    F12,
    F16,
    F32,
}

struct Chunk {
    buf: Vec<u8>,
    dirty: u128,
    tick: u64,
}

#[derive(Clone, Copy)]
struct Run {
    idx: u32,
    at: u32,
    len: u32,
}

struct Node {
    parent: Ino,
    dir: u32,
    off: u32,
    slots: u32,
    first: u32,
    size: u32,
    attr: u8,
    mtime: u64,
    chain: Option<(Vec<Run>, bool)>,
}

struct Ent {
    name: String,
    fold: String,
    short: [u8; 11],
    off: u32,
    slots: u32,
    attr: u8,
    first: u32,
    size: u32,
    mtime: u64,
}

struct Dir {
    clus: Vec<u32>,
    len: u32,
    ents: Vec<Ent>,
    shorts: BTreeSet<[u8; 11]>,
    end: u32,
    holes: u32,
    tick: u64,
}

pub struct Fat {
    disk: Disk,
    bits: Bits,
    ro: bool,
    sec: u32,
    cs: u32,
    fat_off: u64,
    fat_need: u64,
    copies: Vec<u64>,
    chunk: u64,
    root_off: u64,
    root_bytes: u64,
    root_len: u32,
    rchunk: u64,
    root_key: u32,
    data_off: u64,
    count: u32,
    eoc: u32,
    info: Option<(u64, Vec<u8>)>,
    free: Option<u32>,
    hint: u32,
    info_dirty: bool,
    unclean: bool,
    marked: bool,
    /// How often the dirty mark was written, and how often the tables and folders were.
    flags: u64,
    outs: u64,
    broken: bool,
    cache: BTreeMap<u64, Chunk>,
    bytes: usize,
    tick: u64,
    nodes: BTreeMap<Ino, Node>,
    locs: BTreeMap<(u32, u32), Ino>,
    dirs: BTreeMap<u32, Dir>,
    owner: BTreeMap<u32, Ino>,
    cross: BTreeSet<u32>,
    next: Ino,
    label: String,
    zero: Vec<u8>,
    check: Option<Box<Fsck>>,
    last_check: Option<String>,
    problem: Option<String>,
    est: Option<u32>,
    /// Since when the tables and entries of files that grew wait in `cache` (microseconds).
    late: Option<u64>,
}

enum Phase {
    Walk,
    Fix,
    Sweep(u32),
    Mirror(u64),
    Count(u32),
    Finish,
}

struct Chain {
    c: u32,
    n: u32,
    need: u32,
    dir: bool,
    at: Option<(u32, u32)>,
    first: u32,
    last: u32,
    next: u32,
    parent: u32,
    path: String,
}

struct Cut {
    key: u32,
    off: u32,
    first: u32,
    keep: u32,
    last: u32,
    next: u32,
}

struct Fsck {
    s: Scan,
    phase: Phase,
    chain: Option<Chain>,
    cuts: Vec<Cut>,
    lfn: BTreeSet<u32>,
    lpend: bool,
    lwant: u8,
    lsum: u8,
    free: u32,
    adj: u32,
}

fn total(runs: &[Run]) -> u32 {
    runs.last().map_or(0, |r| r.idx + r.len)
}

fn locate(runs: &[Run], idx: u32) -> Option<(u32, u32)> {
    let i = runs.partition_point(|r| r.idx + r.len <= idx);
    let r = runs.get(i)?;
    if idx < r.idx {
        return None;
    }
    Some((r.at + (idx - r.idx), r.len - (idx - r.idx)))
}

fn push_run(runs: &mut Vec<Run>, c: u32) {
    let idx = total(runs);
    match runs.last_mut() {
        Some(r) if r.at + r.len == c => r.len += 1,
        _ => runs.push(Run { idx, at: c, len: 1 }),
    }
}

fn cut_runs(runs: &mut Vec<Run>, keep: u32) {
    while let Some(r) = runs.last_mut() {
        if r.idx >= keep {
            runs.pop();
        } else {
            r.len = r.len.min(keep - r.idx);
            break;
        }
    }
}

fn clusters(runs: &[Run], from: u32) -> Vec<u32> {
    let mut v = Vec::new();
    for r in runs {
        for i in 0..r.len {
            if r.idx + i >= from {
                v.push(r.at + i);
            }
        }
    }
    v
}

fn checksum(s: &[u8]) -> u8 {
    s.iter().fold(0u8, |a, &c| ((a & 1) << 7).wrapping_add(a >> 1).wrapping_add(c))
}

fn short_ok(c: u8) -> bool {
    c.is_ascii_alphanumeric() || b"!#$%&'()-@^_`{}~".contains(&c)
}

fn fits(name: &str) -> Option<([u8; 11], u8)> {
    if !name.is_ascii() || name.len() > 12 {
        return None;
    }
    let (base, ext) = match name.rfind('.') {
        Some(i) => (&name[..i], &name[i + 1..]),
        None => (name, ""),
    };
    if base.is_empty() || base.len() > 8 || ext.len() > 3 || (ext.is_empty() && name.ends_with('.')) {
        return None;
    }
    let mut out = [b' '; 11];
    let mut flags = 0;
    for (part, at, flag) in [(base, 0, 0x08), (ext, 8, 0x10)] {
        let lower = part.bytes().any(|c| c.is_ascii_lowercase());
        let upper = part.bytes().any(|c| c.is_ascii_uppercase());
        if lower && upper {
            return None;
        }
        if lower {
            flags |= flag;
        }
        for (i, c) in part.bytes().enumerate() {
            if !short_ok(c) {
                return None;
            }
            out[at + i] = c.to_ascii_uppercase();
        }
    }
    Some((out, flags))
}

fn as_short(name: &str) -> Option<[u8; 11]> {
    fits(&name.to_ascii_uppercase()).map(|(s, _)| s)
}

fn basis(name: &str) -> (Vec<u8>, Vec<u8>) {
    let s = name.trim_start_matches('.');
    let (b, e) = match s.rfind('.') {
        Some(i) => (&s[..i], &s[i + 1..]),
        None => (s, ""),
    };
    let conv = |c: char| match c {
        ' ' | '.' => None,
        c if c.is_ascii() && short_ok(c as u8) => Some((c as u8).to_ascii_uppercase()),
        _ => Some(b'_'),
    };
    let mut base: Vec<u8> = b.chars().filter_map(conv).take(8).collect();
    let ext: Vec<u8> = e.chars().filter_map(conv).take(3).collect();
    if base.is_empty() {
        base.push(b'_');
    }
    (base, ext)
}

fn short_part(s: &mut String, bytes: &[u8], lower: bool, base: bool) {
    let n = bytes.iter().rposition(|&c| c != b' ').map_or(0, |i| i + 1);
    for (i, &c) in bytes[..n].iter().enumerate() {
        let c = if i == 0 && c == 0x05 && base { 0xE5 } else { c };
        if c >= 0x80 {
            s.push(CP437.chars().nth(c as usize - 0x80).unwrap_or('_'));
        } else if lower {
            s.push(c.to_ascii_lowercase() as char);
        } else {
            s.push(c as char);
        }
    }
}

fn short_text(e: &[u8]) -> String {
    let mut s = String::new();
    short_part(&mut s, &e[..8], e[12] & 0x08 != 0, true);
    if e[8..11].iter().any(|&c| c != b' ') {
        s.push('.');
        short_part(&mut s, &e[8..11], e[12] & 0x10 != 0, false);
    }
    s
}

fn label_text(b: &[u8]) -> String {
    let n = b.iter().rposition(|&c| c != b' ' && c != 0).map_or(0, |i| i + 1);
    b[..n].iter().map(|&c| if c >= 0x80 { CP437.chars().nth(c as usize - 0x80).unwrap_or('_') } else if c < 0x20 { '_' } else { c as char }).collect()
}

fn valid(name: &str) -> Result<Vec<u16>, Error> {
    if name.is_empty() || name == "." || name == ".." || name.ends_with(['.', ' ']) {
        return Err(Error::InvalidName);
    }
    if name.chars().any(|c| (c as u32) < 0x20 || c == '\u{7f}' || "\"*/:<>?\\|".contains(c)) {
        return Err(Error::InvalidName);
    }
    let units: Vec<u16> = name.encode_utf16().collect();
    if units.len() > 255 {
        return Err(Error::InvalidName);
    }
    Ok(units)
}

fn lfn_entries(units: &[u16], sum: u8) -> Vec<[u8; 32]> {
    let n = units.len().div_ceil(13);
    let mut out = Vec::with_capacity(n);
    for k in (1..=n).rev() {
        let mut e = [0u8; 32];
        e[0] = k as u8 | if k == n { 0x40 } else { 0 };
        e[11] = LFN;
        e[13] = sum;
        for j in 0..13 {
            let i = (k - 1) * 13 + j;
            let u = match i.cmp(&units.len()) {
                core::cmp::Ordering::Less => units[i],
                core::cmp::Ordering::Equal => 0,
                core::cmp::Ordering::Greater => 0xFFFF,
            };
            let at = match j {
                0..=4 => 1 + j * 2,
                5..=10 => 14 + (j - 5) * 2,
                _ => 28 + (j - 11) * 2,
            };
            e[at..at + 2].copy_from_slice(&u.to_le_bytes());
        }
        out.push(e);
    }
    out
}

fn lfn_units(e: &[u8], out: &mut [u16]) {
    for (j, slot) in out.iter_mut().enumerate().take(13) {
        let at = match j {
            0..=4 => 1 + j * 2,
            5..=10 => 14 + (j - 5) * 2,
            _ => 28 + (j - 11) * 2,
        };
        *slot = le16(e, at);
    }
}

fn digits(mut n: u32, out: &mut Vec<u8>) {
    let start = out.len();
    loop {
        out.insert(start, b'0' + (n % 10) as u8);
        n /= 10;
        if n == 0 {
            break;
        }
    }
}

fn write_runs(disk: &mut Disk, buf: &[u8], mask: u128, sec: usize, dest: u64) -> Result<(), Error> {
    let n = buf.len() / sec;
    let mut s = 0;
    while s < n {
        if mask & (1u128 << s) == 0 {
            s += 1;
            continue;
        }
        let a = s;
        while s < n && mask & (1u128 << s) != 0 {
            s += 1;
        }
        disk.write(dest + (a * sec) as u64, &buf[a * sec..s * sec])?;
    }
    Ok(())
}

impl Fat {
    fn open(dev: block::Handle, start: u64, blocks: u64, read_only: bool) -> Result<Self, Error> {
        let ro = read_only || dev.info.read_only;
        let mut disk = Disk::new(dev, start, blocks)?;
        let mut b = vec![0u8; 512];
        disk.read(0, &mut b)?;
        if !probe(&b) {
            return Err(Error::Unsupported);
        }
        let sec = le16(&b, 11) as u64;
        let spc = b[13] as u64;
        let rsvd = le16(&b, 14) as u64;
        let nfats = b[16] as u64;
        let rootent = le16(&b, 17) as u64;
        let f32 = le16(&b, 22) == 0;
        let fatsz = if f32 { le32(&b, 36) as u64 } else { le16(&b, 22) as u64 };
        let tot = if le16(&b, 19) != 0 { le16(&b, 19) as u64 } else { le32(&b, 32) as u64 };
        if fatsz == 0 || f32 == (rootent != 0) {
            return Err(Error::Io);
        }
        let root_secs = (rootent * 32).div_ceil(sec);
        let data_sec = rsvd + nfats * fatsz + root_secs;
        let tot = tot.min(disk.len / sec);
        if data_sec >= tot {
            return Err(Error::Io);
        }
        let bits = match (tot - data_sec) / spc {
            _ if f32 => Bits::F32,
            n if n < 4085 => Bits::F12,
            _ => Bits::F16,
        };
        let (cap, max, eoc) = match bits {
            Bits::F12 => (fatsz * sec * 2 / 3, 4084, 0xFF8),
            Bits::F16 => (fatsz * sec / 2, 65524, 0xFFF8),
            Bits::F32 => (fatsz * sec / 4, 0x0FFF_FFF5, 0x0FFF_FFF8),
        };
        let count = ((tot - data_sec) / spc).min(cap.saturating_sub(2)).min(max) as u32;
        if count == 0 {
            return Err(Error::Io);
        }
        let need = match bits {
            Bits::F12 => (count as u64 + 1) * 3 / 2 + 2,
            Bits::F16 => (count as u64 + 2) * 2,
            Bits::F32 => (count as u64 + 2) * 4,
        };
        let fat_need = need.div_ceil(sec) * sec;
        if fat_need > fatsz * sec {
            return Err(Error::Io);
        }
        let mut copies: Vec<u64> = (0..nfats).map(|i| (rsvd + i * fatsz) * sec).collect();
        let mut root_clus = 0;
        let mut info = None;
        let mut free_hint = None;
        if f32 {
            if le16(&b, 42) != 0 {
                return Err(Error::Unsupported);
            }
            let flags = le16(&b, 40);
            if flags & 0x80 != 0 {
                let active = (flags & 0x0F) as usize;
                let only = *copies.get(active).ok_or(Error::Io)?;
                copies = vec![only];
            }
            root_clus = le32(&b, 44);
            if root_clus < 2 || root_clus >= count + 2 {
                return Err(Error::Io);
            }
            let fsi = le16(&b, 48) as u64;
            if fsi >= 1 && fsi < rsvd {
                let mut s = vec![0u8; sec as usize];
                disk.read(fsi * sec, &mut s)?;
                if le32(&s, 0) == 0x4161_5252 && le32(&s, 484) == 0x6141_7272 && le32(&s, 508) == 0xAA55_0000 {
                    free_hint = Some((le32(&s, 488), le32(&s, 492)));
                    info = Some((fsi * sec, s));
                }
            }
        }
        let label = match bits {
            Bits::F32 if b[66] == 0x29 => label_text(&b[71..82]),
            Bits::F12 | Bits::F16 if b[38] == 0x29 => label_text(&b[43..54]),
            _ => String::new(),
        };
        let mut fs = Fat {
            disk,
            bits,
            ro,
            sec: sec as u32,
            cs: (sec * spc) as u32,
            fat_off: copies[0],
            fat_need,
            copies,
            chunk: if bits == Bits::F12 { fat_need } else { (32 << 10).max(sec) },
            root_off: (rsvd + nfats * fatsz) * sec,
            root_bytes: root_secs * sec,
            root_len: (rootent * 32) as u32,
            rchunk: 16 * sec,
            root_key: root_clus,
            data_off: data_sec * sec,
            count,
            eoc,
            info,
            free: None,
            hint: 2,
            info_dirty: false,
            unclean: false,
            marked: false,
            flags: 0,
            outs: 0,
            broken: false,
            cache: BTreeMap::new(),
            bytes: 0,
            tick: 0,
            nodes: BTreeMap::new(),
            locs: BTreeMap::new(),
            dirs: BTreeMap::new(),
            owner: BTreeMap::new(),
            cross: BTreeSet::new(),
            next: ROOT + 1,
            label: if label == "NO NAME" { String::new() } else { label },
            zero: Vec::new(),
            check: None,
            last_check: None,
            problem: None,
            est: None,
            late: None,
        };
        fs.unclean = match bits {
            Bits::F12 => false,
            Bits::F16 => fs.get(1)? & 0x8000 == 0,
            Bits::F32 => fs.get(1)? & 0x0800_0000 == 0,
        };
        if let Some((f, n)) = free_hint {
            if f <= count {
                fs.est = Some(f);
            }
            if !fs.unclean && f <= count {
                fs.free = Some(f);
            }
            if n >= 2 && n < count + 2 {
                fs.hint = n;
            }
        }
        let root = Node { parent: ROOT, dir: NO_DIR, off: 0, slots: 0, first: fs.root_key, size: 0, attr: DIR, mtime: 0, chain: None };
        fs.nodes.insert(ROOT, root);
        fs.owner.insert(fs.root_key, ROOT);
        fs.dir(fs.root_key)?;
        if fs.unclean && !fs.ro {
            if count > MAX_CLUSTERS {
                fs.problem = Some(String::from("not safely removed; too large to check"));
            } else {
                fs.start_check();
            }
        }
        Ok(fs)
    }

    fn at(&self, c: u32) -> u64 {
        self.data_off + (c as u64 - 2) * self.cs as u64
    }

    fn load(&mut self, key: u64, len: usize) -> Result<&mut Chunk, Error> {
        self.tick += 1;
        let tick = self.tick;
        if !self.cache.contains_key(&key) {
            let mut buf = vec![0u8; len];
            self.disk.read(key, &mut buf)?;
            self.bytes += len;
            self.cache.insert(key, Chunk { buf, dirty: 0, tick });
        }
        let c = self.cache.get_mut(&key).ok_or(Error::Io)?;
        c.tick = tick;
        Ok(c)
    }

    fn install(&mut self, key: u64, buf: Vec<u8>) {
        self.bytes += buf.len();
        if let Some(old) = self.cache.insert(key, Chunk { buf, dirty: 0, tick: self.tick }) {
            self.bytes -= old.buf.len();
        }
    }

    fn drop_chunk(&mut self, key: u64) {
        if let Some(old) = self.cache.remove(&key) {
            self.bytes -= old.buf.len();
        }
    }

    fn fat_pos(&self, c: u32) -> (u64, usize, usize) {
        let o = match self.bits {
            Bits::F12 => return (self.fat_off, c as usize * 3 / 2, self.fat_need as usize),
            Bits::F16 => c as u64 * 2,
            Bits::F32 => c as u64 * 4,
        };
        let k = o / self.chunk * self.chunk;
        (self.fat_off + k, (o - k) as usize, self.chunk.min(self.fat_need - k) as usize)
    }

    fn get(&mut self, c: u32) -> Result<u32, Error> {
        if c >= self.count + 2 {
            return Err(Error::Io);
        }
        let (key, o, len) = self.fat_pos(c);
        let bits = self.bits;
        let b = &self.load(key, len)?.buf;
        let w = if bits == Bits::F32 { 4 } else { 2 };
        if o + w > b.len() {
            return Err(Error::Io);
        }
        Ok(match bits {
            Bits::F12 if c & 1 == 1 => le16(b, o) as u32 >> 4,
            Bits::F12 => le16(b, o) as u32 & 0xFFF,
            Bits::F16 => le16(b, o) as u32,
            Bits::F32 => le32(b, o) & 0x0FFF_FFFF,
        })
    }

    fn set(&mut self, c: u32, v: u32) -> Result<(), Error> {
        if c >= self.count + 2 {
            return Err(Error::Io);
        }
        let (key, o, len) = self.fat_pos(c);
        let bits = self.bits;
        let sec = self.sec as usize;
        let ch = self.load(key, len)?;
        let w = if bits == Bits::F32 { 4 } else { 2 };
        if o + w > ch.buf.len() {
            return Err(Error::Io);
        }
        let b = &mut ch.buf;
        match bits {
            Bits::F12 => {
                let old = le16(b, o);
                let new = if c & 1 == 1 { (old & 0x000F) | ((v as u16 & 0xFFF) << 4) } else { (old & 0xF000) | (v as u16 & 0xFFF) };
                b[o..o + 2].copy_from_slice(&new.to_le_bytes());
            }
            Bits::F16 => b[o..o + 2].copy_from_slice(&(v as u16).to_le_bytes()),
            Bits::F32 => {
                let new = (le32(b, o) & 0xF000_0000) | (v & 0x0FFF_FFFF);
                b[o..o + 4].copy_from_slice(&new.to_le_bytes());
            }
        }
        ch.dirty |= 1u128 << (o / sec) | 1u128 << ((o + w - 1) / sec);
        Ok(())
    }

    fn end_mark(&self) -> u32 {
        match self.bits {
            Bits::F12 => 0xFFF,
            Bits::F16 => 0xFFFF,
            Bits::F32 => 0x0FFF_FFFF,
        }
    }

    fn walk(&mut self, first: u32, need: Option<u32>) -> Result<(Vec<Run>, bool), Error> {
        let mut runs = Vec::new();
        if first == 0 {
            return Ok((runs, true));
        }
        let mut c = first;
        let mut n = 0u32;
        loop {
            if c < 2 || c >= self.count + 2 || n >= self.count {
                return match need {
                    Some(k) if n >= k => Ok((runs, false)),
                    _ => Err(Error::Io),
                };
            }
            push_run(&mut runs, c);
            n += 1;
            let next = self.get(c)?;
            if next >= self.eoc {
                return Ok((runs, true));
            }
            c = next;
        }
    }

    fn dir(&mut self, key: u32) -> Result<(), Error> {
        self.tick += 1;
        if let Some(d) = self.dirs.get_mut(&key) {
            d.tick = self.tick;
            return Ok(());
        }
        let (clus, len) = if key == 0 {
            (Vec::new(), self.root_len)
        } else {
            let (runs, _) = self.walk(key, None)?;
            let mut clus = clusters(&runs, 0);
            clus.truncate((MAX_DIR / self.cs).max(1) as usize);
            let len = clus.len() as u32 * self.cs;
            (clus, len)
        };
        let d = Dir { clus, len, ents: Vec::new(), shorts: BTreeSet::new(), end: len, holes: 0, tick: self.tick };
        self.dirs.insert(key, d);
        let r = self.parse(key, len);
        match r {
            Ok((ents, shorts, end, holes)) => {
                if let Some(d) = self.dirs.get_mut(&key) {
                    d.ents = ents;
                    d.shorts = shorts;
                    d.end = end;
                    d.holes = holes;
                }
                Ok(())
            }
            Err(e) => {
                self.dirs.remove(&key);
                Err(e)
            }
        }
    }

    #[allow(clippy::type_complexity)]
    fn parse(&mut self, key: u32, len: u32) -> Result<(Vec<Ent>, BTreeSet<[u8; 11]>, u32, u32), Error> {
        let mut ents = Vec::new();
        let mut shorts = BTreeSet::new();
        let mut end = len;
        let mut holes = 0;
        let mut units: Vec<u16> = Vec::new();
        let mut want = 0u8;
        let mut sum = 0u8;
        let mut start = 0u32;
        let mut ready = false;
        let mut off = 0;
        while off < len {
            let e = self.entry(key, off)?;
            off += 32;
            if e[0] == 0 {
                end = off - 32;
                break;
            }
            if e[0] == GONE {
                holes += 1;
                want = 0;
                ready = false;
                continue;
            }
            if e[11] & 0x3F == LFN {
                let ord = e[0] & 0x3F;
                if e[0] & 0x40 != 0 && (1..=20).contains(&ord) {
                    want = ord;
                    sum = e[13];
                    start = off - 32;
                    units.clear();
                    units.resize(ord as usize * 13, 0xFFFF);
                }
                if want != 0 && ord == want && e[13] == sum && e[0] & 0x80 == 0 {
                    let i = (ord as usize - 1) * 13;
                    lfn_units(&e, &mut units[i..i + 13]);
                    want -= 1;
                    ready = want == 0;
                } else {
                    want = 0;
                    ready = false;
                }
                continue;
            }
            let long = ready && checksum(&e[..11]) == sum;
            want = 0;
            ready = false;
            let mut short = [0u8; 11];
            short.copy_from_slice(&e[..11]);
            if e[11] & VOL != 0 {
                if key == self.root_key && e[11] & DIR == 0 {
                    let t = label_text(&e[..11]);
                    if !t.is_empty() && t != "NO NAME" {
                        self.label = t;
                    }
                }
                shorts.insert(short);
                continue;
            }
            if &e[..11] == b".          " || &e[..11] == b"..         " {
                continue;
            }
            shorts.insert(short);
            let name = if long { utf16(&units) } else { String::new() };
            let (name, slots) = if long && !name.is_empty() { (name, (off - 32 - start) / 32 + 1) } else { (short_text(&e), 1) };
            if !sane(&name) {
                continue;
            }
            let hi = if self.bits == Bits::F32 { (le16(&e, 20) as u32) << 16 } else { 0 };
            ents.push(Ent {
                fold: fold_str(&name),
                name,
                short,
                off: off - 32,
                slots,
                attr: e[11],
                first: hi | le16(&e, 26) as u32,
                size: le32(&e, 28),
                mtime: dos_to_unix(le16(&e, 24), le16(&e, 22)),
            });
        }
        Ok((ents, shorts, end, holes))
    }

    fn spot(&self, key: u32, off: u32) -> Result<(u64, usize, usize), Error> {
        if key == 0 {
            if off >= self.root_len {
                return Err(Error::Io);
            }
            let k = off as u64 / self.rchunk * self.rchunk;
            let len = self.rchunk.min(self.root_bytes - k);
            return Ok((self.root_off + k, len as usize, (off as u64 - k) as usize));
        }
        let d = self.dirs.get(&key).ok_or(Error::Io)?;
        let c = *d.clus.get((off / self.cs) as usize).ok_or(Error::Io)?;
        Ok((self.at(c), self.cs as usize, (off % self.cs) as usize))
    }

    fn entry(&mut self, key: u32, off: u32) -> Result<[u8; 32], Error> {
        let (k, len, i) = self.spot(key, off)?;
        let ch = self.load(k, len)?;
        let mut e = [0u8; 32];
        e.copy_from_slice(ch.buf.get(i..i + 32).ok_or(Error::Io)?);
        Ok(e)
    }

    fn put(&mut self, key: u32, off: u32, e: &[u8; 32]) -> Result<(), Error> {
        let (k, len, i) = self.spot(key, off)?;
        let sec = self.sec as usize;
        let ch = self.load(k, len)?;
        ch.buf.get_mut(i..i + 32).ok_or(Error::Io)?.copy_from_slice(e);
        ch.dirty |= 1u128 << (i / sec);
        Ok(())
    }

    fn node(&self, ino: Ino) -> Result<&Node, Error> {
        self.nodes.get(&ino).ok_or(Error::NotFound)
    }

    fn node_mut(&mut self, ino: Ino) -> Result<&mut Node, Error> {
        self.nodes.get_mut(&ino).ok_or(Error::NotFound)
    }

    fn dir_key(&mut self, ino: Ino) -> Result<u32, Error> {
        let n = self.node(ino)?;
        if n.attr & DIR == 0 {
            return Err(Error::NotDirectory);
        }
        let key = n.first;
        if key != self.root_key && (key < 2 || key >= self.count + 2) {
            return Err(Error::Io);
        }
        self.dir(key)?;
        Ok(key)
    }

    fn find(&self, key: u32, name: &str) -> Option<usize> {
        let f = fold_str(name);
        let s = as_short(name);
        let d = self.dirs.get(&key)?;
        d.ents.iter().position(|e| e.fold == f || s == Some(e.short))
    }

    fn adopt(&mut self, parent: Ino, key: u32, i: usize) -> Result<Ino, Error> {
        let e = self.dirs.get(&key).and_then(|d| d.ents.get(i)).ok_or(Error::Io)?;
        if let Some(&ino) = self.locs.get(&(key, e.off)) {
            return Ok(ino);
        }
        let node = Node {
            parent,
            dir: key,
            off: e.off,
            slots: e.slots,
            first: e.first,
            size: e.size,
            attr: e.attr,
            mtime: e.mtime,
            chain: None,
        };
        let ino = self.next;
        self.next += 1;
        if node.first >= 2 && node.first < self.count + 2 && *self.owner.entry(node.first).or_insert(ino) != ino {
            self.cross.insert(node.first);
        }
        self.locs.insert((key, node.off), ino);
        self.nodes.insert(ino, node);
        Ok(ino)
    }

    fn writable(&self) -> Result<(), Error> {
        if self.ro {
            Err(Error::ReadOnly)
        } else if self.broken {
            Err(Error::Io)
        } else {
            Ok(())
        }
    }

    fn fail(&mut self) {
        self.broken = true;
        self.late = None;
        self.cache.retain(|_, c| c.dirty == 0);
        self.bytes = self.cache.values().map(|c| c.buf.len()).sum();
        self.dirs.clear();
        for n in self.nodes.values_mut() {
            n.chain = None;
        }
    }

    fn trim(&mut self) {
        if self.bytes > CACHE_BYTES {
            let mut v: Vec<(u64, u64)> = self.cache.iter().filter(|(_, c)| c.dirty == 0).map(|(&k, c)| (c.tick, k)).collect();
            v.sort_unstable();
            for (_, k) in v {
                if self.bytes <= CACHE_BYTES * 3 / 4 {
                    break;
                }
                self.drop_chunk(k);
            }
        }
        while self.dirs.len() > MAX_DIRS {
            match self.dirs.iter().min_by_key(|(_, d)| d.tick).map(|(&k, _)| k) {
                Some(k) => self.dirs.remove(&k),
                None => break,
            };
        }
    }

    fn sector_dirty(&self, c: u32) -> bool {
        let (key, o, _) = self.fat_pos(c);
        self.cache.get(&key).is_some_and(|ch| ch.dirty & (1u128 << (o / self.sec as usize)) != 0)
    }

    /// The tables and the entry of a file that grew: at once, or, on a disk that takes its data
    /// without a wait, within `LATE_US`. Every other change writes them out before its own.
    fn commit_late(&mut self, last: u32) -> Result<(), Error> {
        if self.check.is_some() || !self.disk.dev.queues() {
            return self.commit(last);
        }
        if self.late.is_none() {
            self.late = Some(clock_us());
        }
        Ok(())
    }

    fn catch_up(&mut self) -> Result<(), Error> {
        if self.late.is_some() { self.commit(0) } else { Ok(()) }
    }

    fn commit(&mut self, last: u32) -> Result<(), Error> {
        let fat_end = self.fat_off + self.fat_need;
        let mut fat = Vec::new();
        let mut dir = Vec::new();
        for (&k, c) in &self.cache {
            if c.dirty != 0 {
                if k >= self.fat_off && k < fat_end {
                    fat.push(k);
                } else {
                    dir.push(k);
                }
            }
        }
        self.late = None;
        if fat.is_empty() && dir.is_empty() {
            return Ok(());
        }
        let r = self.write_out(&fat, &dir, last);
        if r.is_err() {
            self.fail();
        }
        r
    }

    fn write_out(&mut self, fat: &[u64], dir: &[u64], last: u32) -> Result<(), Error> {
        if !fat.is_empty() {
            self.mark()?;
        }
        self.outs += 1;
        let sec = self.sec as usize;
        let (lk, lbit) = if last >= 2 {
            let (k, o, _) = self.fat_pos(last);
            (k, 1u128 << (o / sec))
        } else {
            (u64::MAX, 0)
        };
        for i in 0..self.copies.len() {
            let base = self.copies[i];
            for pass in 0..2 {
                for &k in fat {
                    let Some(ch) = self.cache.get(&k) else { continue };
                    let mask = match (pass, k == lk) {
                        (0, true) => ch.dirty & !lbit,
                        (0, false) => ch.dirty,
                        (_, true) => ch.dirty & lbit,
                        (_, false) => 0,
                    };
                    write_runs(&mut self.disk, &ch.buf, mask, sec, base + (k - self.fat_off))?;
                }
            }
        }
        for &k in fat {
            if let Some(ch) = self.cache.get_mut(&k) {
                ch.dirty = 0;
            }
        }
        for &k in dir {
            if let Some(ch) = self.cache.get_mut(&k) {
                write_runs(&mut self.disk, &ch.buf, ch.dirty, sec, k)?;
                ch.dirty = 0;
            }
        }
        Ok(())
    }

    fn mark(&mut self) -> Result<(), Error> {
        if self.bits == Bits::F12 || self.unclean || self.marked || self.ro {
            return Ok(());
        }
        let r = self.flag(false).and_then(|_| self.disk.flush());
        if r.is_err() {
            self.fail();
        }
        self.marked = true;
        r
    }

    fn flag(&mut self, clean: bool) -> Result<(), Error> {
        let bit = if self.bits == Bits::F16 { 0x8000 } else { 0x0800_0000 };
        self.flags += 1;
        let v = self.get(1)?;
        let early = self.sector_dirty(1);
        self.set(1, if clean { v | bit } else { v & !bit })?;
        if early {
            return Ok(());
        }
        let (key, _, _) = self.fat_pos(1);
        let sec = self.sec as usize;
        let Some(ch) = self.cache.get_mut(&key) else { return Err(Error::Io) };
        for &base in &self.copies {
            self.disk.write(base, &ch.buf[..sec])?;
        }
        ch.dirty &= !1;
        Ok(())
    }

    fn alloc(&mut self, n: u32, near: u32) -> Result<Vec<u32>, Error> {
        let mut got = Vec::new();
        if n == 0 || self.free == Some(0) {
            return Ok(got);
        }
        let hi = self.count + 2;
        let mut c = if near >= 2 && near + 1 < hi && self.get(near + 1)? == 0 {
            near + 1
        } else if (2..hi).contains(&self.hint) {
            self.hint
        } else {
            2
        };
        let mut seen = 0;
        while seen < self.count && (got.len() as u32) < n {
            if self.get(c)? == 0 {
                got.push(c);
            }
            c = if c + 1 >= hi { 2 } else { c + 1 };
            seen += 1;
        }
        if (got.len() as u32) < n {
            self.free = Some(got.len() as u32);
        }
        Ok(got)
    }

    fn claim(&mut self, got: &[u32]) -> Result<(), Error> {
        if let Some(ck) = self.check.as_mut() {
            for &c in got {
                ck.s.fresh.set(c);
                match ck.phase {
                    Phase::Count(at) if c < at => ck.adj += 1,
                    Phase::Finish => ck.adj += 1,
                    _ => {}
                }
            }
        }
        for w in got.windows(2) {
            self.set(w[0], w[1])?;
        }
        if let Some(&l) = got.last() {
            self.set(l, self.end_mark())?;
            self.hint = if l + 1 < self.count + 2 { l + 1 } else { 2 };
        }
        if let Some(f) = self.free.as_mut() {
            *f = f.saturating_sub(got.len() as u32);
        }
        self.info_dirty = true;
        Ok(())
    }

    fn release(&mut self, list: &[u32], at: (u32, u32)) -> Result<(), Error> {
        for &c in list {
            let k = self.at(c);
            self.drop_chunk(k);
        }
        if let Some(ck) = self.check.as_mut() {
            let walked = ck.s.walked(at.0, at.1 as u64);
            if let Err(why) = ck.s.hold(list, walked, "removed file") {
                self.give_up(why);
            }
            return Ok(());
        }
        if self.unclean {
            return Ok(());
        }
        for &c in list {
            self.set(c, 0)?;
        }
        if let Some(f) = self.free.as_mut() {
            *f = (*f + list.len() as u32).min(self.count);
        }
        self.info_dirty = true;
        Ok(())
    }

    fn data_write(&mut self, dev: u64, buf: &[u8]) -> Result<(), Error> {
        self.drop_chunks(dev, buf.len());
        self.disk.write(dev, buf)
    }

    /// A file's data, through the disk's queue when there is room in it.
    fn data_send(&mut self, dev: u64, buf: &[u8], ends: bool) -> Result<(), Error> {
        self.drop_chunks(dev, buf.len());
        if self.disk.send(dev, buf, ends) { Ok(()) } else { self.disk.write(dev, buf) }
    }

    fn drop_chunks(&mut self, dev: u64, len: usize) {
        let lo = dev.saturating_sub(self.cs as u64 - 1).max(self.data_off);
        let hi = dev + len as u64;
        if lo < hi {
            let stale: Vec<u64> = self.cache.range(lo..hi).map(|(&k, _)| k).collect();
            for k in stale {
                self.drop_chunk(k);
            }
        }
    }

    fn file(&self, ino: Ino) -> Result<&Node, Error> {
        let n = self.node(ino)?;
        if n.attr & DIR != 0 {
            return Err(Error::IsDirectory);
        }
        Ok(n)
    }

    fn shared(&self, ino: Ino) -> bool {
        self.nodes.get(&ino).is_some_and(|n| self.cross.contains(&n.first) || (n.first != 0 && self.owner.get(&n.first).is_some_and(|&o| o != ino)))
    }

    fn chain(&mut self, ino: Ino, strict: bool) -> Result<(), Error> {
        let n = self.file(ino)?;
        if strict && self.shared(ino) {
            return Err(Error::Io);
        }
        if let Some((_, clean)) = &n.chain {
            return if strict && !clean { Err(Error::Io) } else { Ok(()) };
        }
        let (first, size) = (n.first, n.size as u64);
        let need = size.div_ceil(self.cs as u64) as u32;
        if first == 0 && size > 0 {
            return Err(Error::Io);
        }
        let (runs, clean) = self.walk(first, Some(need))?;
        if total(&runs) < need || (strict && !clean) {
            return Err(Error::Io);
        }
        self.node_mut(ino)?.chain = Some((runs, clean));
        Ok(())
    }

    fn map(&self, ino: Ino, pos: u64) -> Result<(u64, u64), Error> {
        let cs = self.cs as u64;
        let runs = self.nodes.get(&ino).and_then(|n| n.chain.as_ref()).ok_or(Error::Io)?;
        let (c, left) = locate(&runs.0, (pos / cs) as u32).ok_or(Error::Io)?;
        Ok((self.at(c) + pos % cs, left as u64 * cs - pos % cs))
    }

    fn put_data(&mut self, ino: Ino, off: u64, data: Fill, len: u64) -> Result<(), Error> {
        if data == Fill::Nothing {
            return Ok(());
        }
        if data == Fill::Zeros && self.zero.is_empty() {
            self.zero = vec![0; MAX_IO];
        }
        let size = self.file(ino)?.size as u64;
        let mut done = 0u64;
        while done < len {
            let (dev, avail) = self.map(ino, off + done)?;
            let n = (len - done).min(avail).min(MAX_IO as u64) as usize;
            let ends = off + done + n as u64 >= size;
            match data {
                Fill::Bytes(d) => self.data_send(dev, &d[done as usize..done as usize + n], ends)?,
                _ => {
                    let z = core::mem::take(&mut self.zero);
                    let r = self.data_send(dev, &z[..n], ends);
                    self.zero = z;
                    r?
                }
            }
            done += n as u64;
        }
        Ok(())
    }

    fn update(&mut self, ino: Ino, f: impl FnOnce(&mut [u8; 32])) -> Result<(), Error> {
        let n = self.node(ino)?;
        let (key, off) = (n.dir, n.off);
        if key == NO_DIR {
            return Ok(());
        }
        self.dir(key)?;
        let mut e = self.entry(key, off)?;
        f(&mut e);
        self.put(key, off, &e)
    }

    fn grow(&mut self, ino: Ino, off: u64, data: Fill, len: u64) -> Result<u64, Error> {
        self.chain(ino, true)?;
        let first = self.file(ino)?.first;
        self.touch(first);
        self.chain(ino, true)?;
        let n = self.file(ino)?;
        let (size, first) = (n.size as u64, n.first);
        let runs: &[Run] = n.chain.as_ref().map_or(&[], |c| &c.0);
        let have = total(runs);
        let last = runs.last().map_or(0, |r| r.at + r.len - 1);
        let cs = self.cs as u64;
        let mut len = len;
        let mut end = off + len;
        let mut got = Vec::new();
        let need = size.max(end).div_ceil(cs) as u32;
        if need > have {
            got = self.alloc(need - have, last)?;
            if (got.len() as u32) < need - have {
                let cap = (have as u64 + got.len() as u64) * cs;
                if cap <= off || (!matches!(data, Fill::Bytes(_)) && cap < end) {
                    return Err(Error::NoSpace);
                }
                len = cap - off;
                end = cap;
            }
        }
        if !got.is_empty() {
            self.mark()?;
            let node = self.node_mut(ino)?;
            if let Some((r, _)) = node.chain.as_mut() {
                for &c in &got {
                    push_run(r, c);
                }
            }
        }
        let wrote = self.grow_data(ino, size, off, data, len);
        if let Err(e) = wrote {
            if let Ok(node) = self.node_mut(ino)
                && let Some((r, _)) = node.chain.as_mut()
            {
                cut_runs(r, have);
            }
            return Err(e);
        }
        let r = self.grow_meta(ino, &got, last, first, size.max(end));
        if r.is_err() {
            self.fail();
        }
        r.map(|_| len)
    }

    fn grow_data(&mut self, ino: Ino, size: u64, off: u64, data: Fill, len: u64) -> Result<(), Error> {
        if off > size {
            self.put_data(ino, size, Fill::Zeros, off - size)?;
        }
        self.put_data(ino, off, data, len)
    }

    fn grow_meta(&mut self, ino: Ino, got: &[u32], last: u32, first: u32, size: u64) -> Result<(), Error> {
        if !got.is_empty() {
            self.claim(got)?;
            if last != 0 {
                if !self.sector_dirty(last) {
                    self.commit_late(0)?;
                }
                self.set(last, got[0])?;
            }
            self.commit_late(last)?;
        }
        let first = if first == 0 { got.first().copied().unwrap_or(0) } else { first };
        let now = clock::now();
        let (d, t, _) = unix_to_dos(now);
        self.update(ino, |e| {
            e[11] |= ARCH;
            e[20..22].copy_from_slice(&((first >> 16) as u16).to_le_bytes());
            e[26..28].copy_from_slice(&(first as u16).to_le_bytes());
            e[28..32].copy_from_slice(&(size as u32).to_le_bytes());
            e[22..24].copy_from_slice(&t.to_le_bytes());
            e[24..26].copy_from_slice(&d.to_le_bytes());
            e[18..20].copy_from_slice(&d.to_le_bytes());
        })?;
        self.commit_late(0)?;
        if first != 0 && *self.owner.entry(first).or_insert(ino) != ino {
            self.cross.insert(first);
        }
        let node = self.node_mut(ino)?;
        node.first = first;
        node.size = size as u32;
        node.attr |= ARCH;
        node.mtime = dos_to_unix(d, t);
        Ok(())
    }

    fn shrink(&mut self, ino: Ino, size: u64) -> Result<(), Error> {
        self.chain(ino, true)?;
        let n = self.file(ino)?;
        let first = n.first;
        self.touch(first);
        let n = self.file(ino)?;
        let runs: &[Run] = n.chain.as_ref().map_or(&[], |c| &c.0);
        let keep = size.div_ceil(self.cs as u64) as u32;
        let first = if keep == 0 { 0 } else { n.first };
        let list = clusters(runs, keep);
        let tail = if keep > 0 { locate(runs, keep - 1).map(|(c, _)| c) } else { None };
        if !list.is_empty() {
            self.mark()?;
        }
        let r = self.shrink_meta(ino, size, first, tail, &list);
        if r.is_err() {
            self.fail();
            return r;
        }
        let node = self.node_mut(ino)?;
        if let Some((r, _)) = node.chain.as_mut() {
            cut_runs(r, keep);
        }
        Ok(())
    }

    fn shrink_meta(&mut self, ino: Ino, size: u64, first: u32, tail: Option<u32>, list: &[u32]) -> Result<(), Error> {
        let (d, t, _) = unix_to_dos(clock::now());
        self.update(ino, |e| {
            e[11] |= ARCH;
            e[20..22].copy_from_slice(&((first >> 16) as u16).to_le_bytes());
            e[26..28].copy_from_slice(&(first as u16).to_le_bytes());
            e[28..32].copy_from_slice(&(size as u32).to_le_bytes());
            e[22..24].copy_from_slice(&t.to_le_bytes());
            e[24..26].copy_from_slice(&d.to_le_bytes());
        })?;
        self.commit(0)?;
        let node = self.node_mut(ino)?;
        let old = node.first;
        node.first = first;
        node.size = size as u32;
        node.mtime = dos_to_unix(d, t);
        if first == 0 && self.owner.get(&old) == Some(&ino) {
            self.owner.remove(&old);
        }
        if !list.is_empty() {
            if let Some(c) = tail {
                self.set(c, self.end_mark())?;
                self.commit(0)?;
            }
            let at = (self.node(ino)?.dir, self.node(ino)?.off);
            self.release(list, at)?;
            self.commit(0)?;
        }
        Ok(())
    }

    fn short_name(&self, key: u32, name: &str, skip: Option<[u8; 11]>) -> Result<([u8; 11], u8, bool), Error> {
        let d = self.dirs.get(&key).ok_or(Error::Io)?;
        let taken = |s: &[u8; 11]| d.shorts.contains(s) && Some(*s) != skip;
        if let Some((s, f)) = fits(name)
            && !taken(&s)
        {
            return Ok((s, f, false));
        }
        let (base, ext) = basis(name);
        let mut h: u32 = 0x811C_9DC5;
        for u in name.encode_utf16() {
            h = (h ^ u as u32).wrapping_mul(0x0100_0193);
        }
        let hex = |v: u32| b"0123456789ABCDEF"[(v & 15) as usize];
        let hashed: Vec<u8> = base.iter().take(2).copied().chain((0..4).map(|i| hex(h >> (12 - i * 4)))).collect();
        for n in 1..=999_999u32 {
            let (stem, k) = match n {
                1..=4 => (&base, n),
                5..=13 => (&hashed, n - 4),
                _ => (&base, n - 9),
            };
            let mut tail = vec![b'~'];
            digits(k, &mut tail);
            let mut s = [b' '; 11];
            let keep = stem.len().min(8 - tail.len());
            s[..keep].copy_from_slice(&stem[..keep]);
            s[keep..keep + tail.len()].copy_from_slice(&tail);
            s[8..8 + ext.len()].copy_from_slice(&ext);
            if !taken(&s) {
                return Ok((s, 0, true));
            }
        }
        Err(Error::NoSpace)
    }

    fn slots(&mut self, key: u32, n: u32) -> Result<(u32, u32), Error> {
        let d = self.dirs.get(&key).ok_or(Error::Io)?;
        let (len, end, holes) = (d.len, d.end, d.holes);
        if holes >= n {
            let mut run = 0;
            let mut at = 0;
            let mut off = 0;
            while off < end {
                if self.entry(key, off)?[0] == GONE {
                    if run == 0 {
                        at = off;
                    }
                    run += 1;
                    if run == n {
                        return Ok((at, 0));
                    }
                } else {
                    run = 0;
                }
                off += 32;
            }
        }
        let need = end + n * 32;
        if need <= len {
            return Ok((end, 0));
        }
        if key == 0 {
            return Err(Error::NoSpace);
        }
        let grow = (need - len).div_ceil(self.cs);
        if len as u64 + grow as u64 * self.cs as u64 > MAX_DIR as u64 {
            return Err(Error::NoSpace);
        }
        Ok((end, grow))
    }

    fn extend_dir(&mut self, key: u32, got: &[u32]) -> Result<u32, Error> {
        for &c in got {
            let z = vec![0u8; self.cs as usize];
            let k = self.at(c);
            self.data_write(k, &z)?;
            self.install(k, z);
        }
        let d = self.dirs.get_mut(&key).ok_or(Error::Io)?;
        let last = *d.clus.last().ok_or(Error::Io)?;
        d.clus.extend_from_slice(got);
        d.len += got.len() as u32 * self.cs;
        self.claim(got)?;
        self.set(last, got[0])?;
        Ok(last)
    }

    fn place(&mut self, key: u32, at: u32, set: &[[u8; 32]]) -> Result<(), Error> {
        for (i, e) in set.iter().enumerate() {
            self.put(key, at + i as u32 * 32, e)?;
        }
        let n = set.len() as u32;
        let d = self.dirs.get(&key).ok_or(Error::Io)?;
        let (end, len) = (d.end, d.len);
        if at == end {
            let after = at + n * 32;
            if after < len && self.entry(key, after)?[0] != 0 {
                self.put(key, after, &[0u8; 32])?;
            }
            if let Some(d) = self.dirs.get_mut(&key) {
                d.end = after;
            }
        } else if let Some(d) = self.dirs.get_mut(&key) {
            d.holes = d.holes.saturating_sub(n);
        }
        Ok(())
    }

    fn erase(&mut self, key: u32, off: u32, slots: u32) -> Result<(), Error> {
        let start = off - (slots - 1) * 32;
        for i in 0..slots {
            let mut e = self.entry(key, start + i * 32)?;
            e[0] = GONE;
            self.put(key, start + i * 32, &e)?;
        }
        if let Some(d) = self.dirs.get_mut(&key) {
            d.holes += slots;
        }
        Ok(())
    }

    fn forget(&mut self, key: u32, off: u32) {
        if let Some(d) = self.dirs.get_mut(&key)
            && let Some(i) = d.ents.iter().position(|e| e.off == off)
        {
            let e = d.ents.remove(i);
            if !d.ents.iter().any(|o| o.short == e.short) {
                d.shorts.remove(&e.short);
            }
        }
    }

    fn create_at(&mut self, dir: Ino, name: &str, is_dir: bool) -> Result<Ino, Error> {
        self.writable()?;
        let key = self.dir_key(dir)?;
        let units = valid(name)?;
        if self.find(key, name).is_some() {
            return Err(Error::Exists);
        }
        let (short, nt, long) = self.short_name(key, name, None)?;
        let mut set = if long { lfn_entries(&units, checksum(&short)) } else { Vec::new() };
        let n = set.len() as u32 + 1;
        let (at, grow) = self.slots(key, n)?;
        let need = grow + is_dir as u32;
        let got = self.alloc(need, 0)?;
        if (got.len() as u32) < need {
            return Err(Error::NoSpace);
        }
        let (d, t, tenth) = unix_to_dos(clock::now());
        let first = if is_dir { got[grow as usize] } else { 0 };
        let mut e = [0u8; 32];
        e[..11].copy_from_slice(&short);
        e[11] = if is_dir { DIR } else { ARCH };
        e[12] = nt;
        e[13] = tenth;
        e[14..16].copy_from_slice(&t.to_le_bytes());
        e[16..18].copy_from_slice(&d.to_le_bytes());
        e[18..20].copy_from_slice(&d.to_le_bytes());
        e[20..22].copy_from_slice(&((first >> 16) as u16).to_le_bytes());
        e[22..24].copy_from_slice(&t.to_le_bytes());
        e[24..26].copy_from_slice(&d.to_le_bytes());
        e[26..28].copy_from_slice(&(first as u16).to_le_bytes());
        set.push(e);
        if need > 0 || n > 1 {
            self.mark()?;
        }
        let r = self.create_meta(key, dir, at, &set, &got[..grow as usize], first, &e);
        if r.is_err() {
            self.fail();
            r?;
        }
        let off = at + (n - 1) * 32;
        let ent = Ent {
            name: String::from(name),
            fold: fold_str(name),
            short,
            off,
            slots: n,
            attr: e[11],
            first,
            size: 0,
            mtime: dos_to_unix(d, t),
        };
        let dd = self.dirs.get_mut(&key).ok_or(Error::Io)?;
        dd.shorts.insert(short);
        dd.ents.push(ent);
        let i = dd.ents.len() - 1;
        self.adopt(dir, key, i)
    }

    #[allow(clippy::too_many_arguments)]
    fn create_meta(&mut self, key: u32, dir: Ino, at: u32, set: &[[u8; 32]], grow: &[u32], first: u32, e: &[u8; 32]) -> Result<(), Error> {
        let mut last = 0;
        if !grow.is_empty() {
            last = self.extend_dir(key, grow)?;
        }
        if first != 0 {
            let mut z = vec![0u8; self.cs as usize];
            z[..32].copy_from_slice(e);
            z[..11].copy_from_slice(b".          ");
            z[32..64].copy_from_slice(e);
            z[32..43].copy_from_slice(b"..         ");
            let up = if dir == ROOT { 0 } else { key };
            z[52..54].copy_from_slice(&((up >> 16) as u16).to_le_bytes());
            z[58..60].copy_from_slice(&(up as u16).to_le_bytes());
            z[12] = 0;
            z[44] = 0;
            let k = self.at(first);
            self.data_write(k, &z)?;
            self.install(k, z);
            self.claim(&[first])?;
        }
        self.commit(last)?;
        self.place(key, at, set)?;
        self.commit(0)
    }

    fn remove_at(&mut self, dir: Ino, name: &str) -> Result<(), Error> {
        self.writable()?;
        let key = self.dir_key(dir)?;
        let i = self.find(key, name).ok_or(Error::NotFound)?;
        let ino = self.adopt(dir, key, i)?;
        let n = self.node(ino)?;
        let (first, off, slots, attr) = (n.first, n.off, n.slots, n.attr);
        self.touch(first);
        let list = if attr & DIR != 0 {
            if self.shared(ino) {
                return Err(Error::Io);
            }
            self.dir(first)?;
            if self.dirs.get(&first).is_some_and(|d| !d.ents.is_empty()) {
                return Err(Error::NotEmpty);
            }
            clusters(&self.walk(first, None)?.0, 0)
        } else if self.shared(ino) {
            Vec::new()
        } else {
            self.chain(ino, true)?;
            clusters(&self.node(ino)?.chain.as_ref().ok_or(Error::Io)?.0, 0)
        };
        self.mark()?;
        let r = self.remove_meta(key, off, slots, &list);
        if r.is_err() {
            self.fail();
            return r;
        }
        self.forget(key, off);
        self.locs.remove(&(key, off));
        self.nodes.remove(&ino);
        if self.owner.get(&first) == Some(&ino) {
            self.owner.remove(&first);
        }
        if attr & DIR != 0 {
            self.dirs.remove(&first);
        }
        Ok(())
    }

    fn remove_meta(&mut self, key: u32, off: u32, slots: u32, list: &[u32]) -> Result<(), Error> {
        self.erase(key, off, slots)?;
        self.commit(0)?;
        if !list.is_empty() {
            self.release(list, (key, off))?;
            self.commit(0)?;
        }
        Ok(())
    }

    fn rename_at(&mut self, dir: Ino, name: &str, to_dir: Ino, to_name: &str) -> Result<(), Error> {
        self.writable()?;
        let key = self.dir_key(dir)?;
        let to = self.dir_key(to_dir)?;
        self.dir(key)?;
        let i = self.find(key, name).ok_or(Error::NotFound)?;
        let ino = self.adopt(dir, key, i)?;
        let units = valid(to_name)?;
        if let Some(j) = self.find(to, to_name)
            && self.adopt(to_dir, to, j)? != ino
        {
            return Err(Error::Exists);
        }
        let n = self.node(ino)?;
        let (first, off, slots, attr) = (n.first, n.off, n.slots, n.attr);
        if key == to && self.dirs.get(&key).and_then(|d| d.ents.get(i)).is_some_and(|e| e.name == to_name) {
            return Ok(());
        }
        if attr & DIR != 0 && to_dir != dir {
            let mut p = to_dir;
            for _ in 0..=self.nodes.len() {
                if p == ino {
                    return Err(Error::InvalidName);
                }
                if p == ROOT {
                    break;
                }
                p = self.node(p)?.parent;
            }
            if self.shared(ino) {
                return Err(Error::Io);
            }
            self.dir(first)?;
        }
        let old = self.entry(key, off)?;
        let mut old_short = [0u8; 11];
        old_short.copy_from_slice(&old[..11]);
        let (short, nt, long) = self.short_name(to, to_name, if key == to { Some(old_short) } else { None })?;
        let mut set = if long { lfn_entries(&units, checksum(&short)) } else { Vec::new() };
        let mut e = old;
        e[..11].copy_from_slice(&short);
        e[12] = nt;
        set.push(e);
        let k = set.len() as u32;
        let (at, grow) = self.slots(to, k)?;
        let got = self.alloc(grow, 0)?;
        if (got.len() as u32) < grow {
            return Err(Error::NoSpace);
        }
        self.mark()?;
        let r = self.rename_meta(to, at, &set, &got, (key, off, slots), if attr & DIR != 0 && to != key { first } else { 0 });
        if r.is_err() {
            self.fail();
            return r;
        }
        let new_off = at + (k - 1) * 32;
        self.forget(key, off);
        self.locs.remove(&(key, off));
        self.locs.insert((to, new_off), ino);
        let ent = Ent {
            name: String::from(to_name),
            fold: fold_str(to_name),
            short,
            off: new_off,
            slots: k,
            attr,
            first,
            size: le32(&e, 28),
            mtime: dos_to_unix(le16(&e, 24), le16(&e, 22)),
        };
        if let Some(d) = self.dirs.get_mut(&to) {
            d.shorts.insert(short);
            d.ents.push(ent);
        }
        let node = self.node_mut(ino)?;
        node.parent = to_dir;
        node.dir = to;
        node.off = new_off;
        node.slots = k;
        self.restart();
        Ok(())
    }

    fn rename_meta(&mut self, to: u32, at: u32, set: &[[u8; 32]], got: &[u32], old: (u32, u32, u32), moved: u32) -> Result<(), Error> {
        let mut last = 0;
        if !got.is_empty() {
            last = self.extend_dir(to, got)?;
            self.commit(last)?;
        }
        self.place(to, at, set)?;
        self.commit(last)?;
        if moved != 0 {
            let mut dd = self.entry(moved, 32)?;
            if &dd[..11] == b"..         " && dd[11] & DIR != 0 {
                let up = if to == self.root_key { 0 } else { to };
                dd[20..22].copy_from_slice(&((up >> 16) as u16).to_le_bytes());
                dd[26..28].copy_from_slice(&(up as u16).to_le_bytes());
                self.put(moved, 32, &dd)?;
                self.commit(0)?;
            }
        }
        self.erase(old.0, old.1, old.2)?;
        self.commit(0)
    }

    fn replace_at(&mut self, dir: Ino, name: &str, from: &str) -> Result<(), Error> {
        self.writable()?;
        let key = self.dir_key(dir)?;
        let i = self.find(key, from).ok_or(Error::NotFound)?;
        let src = self.adopt(dir, key, i)?;
        let j = self.find(key, name).ok_or(Error::NotFound)?;
        let dst = self.adopt(dir, key, j)?;
        if src == dst {
            return Err(Error::InvalidName);
        }
        self.chain(src, true)?;
        self.chain(dst, true)?;
        let s = self.file(src)?;
        let (sfirst, ssize, soff, sslots) = (s.first, s.size, s.off, s.slots);
        let d = self.file(dst)?;
        let (dfirst, doff) = (d.first, d.off);
        let old = clusters(&d.chain.as_ref().ok_or(Error::Io)?.0, 0);
        self.touch(sfirst);
        self.touch(dfirst);
        let se = self.entry(key, soff)?;
        let mut e = self.entry(key, doff)?;
        e[20..22].copy_from_slice(&se[20..22]);
        e[22..26].copy_from_slice(&se[22..26]);
        e[26..32].copy_from_slice(&se[26..32]);
        self.mark()?;
        let r = self.replace_meta(key, (soff, sslots), doff, &e, &old);
        if r.is_err() {
            self.fail();
            return r;
        }
        let mtime = dos_to_unix(le16(&e, 24), le16(&e, 22));
        self.forget(key, soff);
        self.locs.remove(&(key, soff));
        let chain = self.nodes.remove(&src).and_then(|n| n.chain);
        if self.owner.get(&dfirst) == Some(&dst) {
            self.owner.remove(&dfirst);
        }
        if sfirst != 0 {
            self.owner.insert(sfirst, dst);
        }
        if let Some(dd) = self.dirs.get_mut(&key)
            && let Some(en) = dd.ents.iter_mut().find(|x| x.off == doff)
        {
            en.first = sfirst;
            en.size = ssize;
            en.mtime = mtime;
        }
        let node = self.node_mut(dst)?;
        node.first = sfirst;
        node.size = ssize;
        node.mtime = mtime;
        node.chain = chain;
        self.restart();
        Ok(())
    }

    fn replace_meta(&mut self, key: u32, src: (u32, u32), doff: u32, e: &[u8; 32], old: &[u32]) -> Result<(), Error> {
        self.erase(key, src.0, src.1)?;
        self.commit(0)?;
        self.disk.flush()?;
        self.put(key, doff, e)?;
        self.commit(0)?;
        self.disk.flush()?;
        if !old.is_empty() {
            self.release(old, (key, doff))?;
            self.commit(0)?;
        }
        Ok(())
    }

    fn count_free(&mut self) -> Result<u32, Error> {
        let mut free = 0u32;
        if self.bits == Bits::F12 {
            for c in 2..self.count + 2 {
                if self.get(c)? == 0 {
                    free += 1;
                }
            }
            return Ok(free);
        }
        let w = if self.bits == Bits::F32 { 4 } else { 2 };
        let mut buf = vec![0u8; MAX_IO];
        let total = (self.count as u64 + 2) * w;
        let mut pos = 0u64;
        while pos < total {
            let n = (total - pos).min(MAX_IO as u64) as usize;
            let rd = n.div_ceil(self.sec as usize) * self.sec as usize;
            self.disk.read(self.fat_off + pos, &mut buf[..rd])?;
            for i in (0..n).step_by(w as usize) {
                let c = (pos + i as u64) / w;
                if c < 2 {
                    continue;
                }
                let v = if w == 4 { le32(&buf, i) & 0x0FFF_FFFF } else { le16(&buf, i) as u32 };
                if v == 0 {
                    free += 1;
                }
            }
            pos += n as u64;
        }
        Ok(free)
    }

    fn read_at(&mut self, ino: Ino, off: u64, buf: &mut [u8]) -> Result<usize, Error> {
        let size = self.file(ino)?.size as u64;
        if off >= size || buf.is_empty() {
            return Ok(0);
        }
        let n = (buf.len() as u64).min(size - off) as usize;
        self.chain(ino, false)?;
        let mut done = 0;
        while done < n {
            let pos = off + done as u64;
            let (dev, avail) = self.map(ino, pos)?;
            let k = ((n - done) as u64).min(avail) as usize;
            if k >= DIRECT {
                self.disk.read(dev, &mut buf[done..done + k])?;
            } else {
                self.disk.read_ahead(dev, &mut buf[done..done + k], dev + avail)?;
            }
            done += k;
        }
        Ok(n)
    }
}

impl FileSystem for Fat {
    fn kind(&self) -> &'static str {
        "vfat"
    }

    fn label(&self) -> String {
        self.label.clone()
    }

    fn root(&self) -> Ino {
        ROOT
    }

    fn read_only(&self) -> bool {
        self.ro
    }

    fn meta(&mut self, ino: Ino) -> Result<Meta, Error> {
        let n = self.node(ino)?;
        let dir = n.attr & DIR != 0;
        Ok(Meta { dir, size: if dir { 0 } else { n.size as u64 }, mtime: n.mtime, read_only: n.attr & RO != 0, posix: None })
    }

    fn list(&mut self, dir: Ino) -> Result<Vec<(String, Ino)>, Error> {
        let key = self.dir_key(dir)?;
        let n = self.dirs.get(&key).map_or(0, |d| d.ents.len());
        let mut out = Vec::with_capacity(n);
        for i in 0..n {
            let ino = self.adopt(dir, key, i)?;
            let name = self.dirs.get(&key).and_then(|d| d.ents.get(i)).map(|e| e.name.clone()).ok_or(Error::Io)?;
            out.push((name, ino));
        }
        self.trim();
        Ok(out)
    }

    fn lookup(&mut self, dir: Ino, name: &str) -> Result<Ino, Error> {
        let key = self.dir_key(dir)?;
        let r = match name {
            "." => Ok(dir),
            ".." => Ok(self.node(dir)?.parent),
            _ => match self.find(key, name) {
                Some(i) => self.adopt(dir, key, i),
                None => Err(Error::NotFound),
            },
        };
        self.trim();
        r
    }

    fn read(&mut self, ino: Ino, offset: u64, buf: &mut [u8]) -> Result<usize, Error> {
        let r = self.read_at(ino, offset, buf);
        self.trim();
        r
    }

    fn write(&mut self, ino: Ino, offset: u64, data: &[u8]) -> Result<usize, Error> {
        self.writable()?;
        self.file(ino)?;
        if data.is_empty() {
            return Ok(0);
        }
        if offset >= MAX_SIZE {
            return Err(Error::TooBig);
        }
        let len = (data.len() as u64).min(MAX_SIZE - offset);
        let r = self.grow(ino, offset, Fill::Bytes(&data[..len as usize]), len).map(|n| n as usize);
        self.done(r)
    }

    fn truncate(&mut self, ino: Ino, size: u64) -> Result<(), Error> {
        self.writable()?;
        let cur = self.file(ino)?.size as u64;
        if size > MAX_SIZE {
            return Err(Error::TooBig);
        }
        let r = if size > cur {
            self.grow(ino, size, Fill::Zeros, 0).map(|_| ())
        } else {
            self.catch_up()?;
            self.shrink(ino, size)
        };
        self.done(r)
    }

    fn make_room(&mut self, ino: Ino, from: u64, size: u64) -> Result<(), Error> {
        self.writable()?;
        if size > MAX_SIZE {
            return Err(Error::TooBig);
        }
        let had = self.file(ino)?.size as u64;
        if size <= had {
            return Ok(());
        }
        let from = from.clamp(had, size);
        let r = self.grow(ino, from, Fill::Nothing, size - from).map(|_| ());
        self.done(r)
    }

    fn room(&mut self) -> Option<usize> {
        if self.ro || self.broken { None } else { self.disk.room() }
    }

    fn queued(&mut self) -> Option<u64> {
        self.disk.due()
    }

    fn create(&mut self, dir: Ino, name: &str, is_dir: bool) -> Result<Ino, Error> {
        self.catch_up()?;
        let r = self.create_at(dir, name, is_dir);
        self.done(r)
    }

    fn remove(&mut self, dir: Ino, name: &str) -> Result<(), Error> {
        self.catch_up()?;
        let r = self.remove_at(dir, name);
        self.done(r)
    }

    fn reserve(&mut self, dir: Ino, name: &str, bytes: u64) -> Result<Ino, Error> {
        self.writable()?;
        if bytes > MAX_SIZE {
            return Err(Error::TooBig);
        }
        let ino = self.create(dir, name, false)?;
        let r = self.grow(ino, 0, Fill::Nothing, bytes).map(|_| ());
        let r = self.done(r).and_then(|()| self.catch_up());
        if let Err(e) = r {
            let _ = self.remove(dir, name);
            return Err(e);
        }
        Ok(ino)
    }

    fn extend(&mut self, ino: Ino, bytes: u64) -> Result<(), Error> {
        self.writable()?;
        if bytes > MAX_SIZE {
            return Err(Error::TooBig);
        }
        let size = self.file(ino)?.size as u64;
        if bytes <= size {
            return Ok(());
        }
        let r = self.grow(ino, size, Fill::Nothing, bytes - size).map(|_| ());
        self.done(r)?;
        self.catch_up()
    }

    fn extents(&mut self, ino: Ino) -> Result<Vec<(u64, u64)>, Error> {
        self.disk.wait();
        self.chain(ino, true)?;
        let runs = self.file(ino)?.chain.as_ref().map(|c| c.0.clone()).ok_or(Error::Io)?;
        let bs = self.disk.bs;
        let mut out: Vec<(u64, u64)> = Vec::new();
        for r in runs {
            let start = self.disk.base + self.at(r.at);
            let count = r.len as u64 * self.cs as u64 / bs;
            match out.last_mut() {
                Some(last) if last.0 + last.1 == start / bs => last.1 += count,
                _ => out.push((start / bs, count)),
            }
        }
        Ok(out)
    }

    fn rename(&mut self, dir: Ino, name: &str, to_dir: Ino, to_name: &str) -> Result<(), Error> {
        self.catch_up()?;
        let r = self.rename_at(dir, name, to_dir, to_name);
        self.done(r)
    }

    fn replace(&mut self, dir: Ino, name: &str, from: &str) -> Result<(), Error> {
        self.catch_up()?;
        let r = self.replace_at(dir, name, from);
        self.done(r)
    }

    fn set_mtime(&mut self, ino: Ino, secs: u64) -> Result<(), Error> {
        let r = self.stamp_at(ino, secs);
        self.done(r)
    }

    fn usage(&mut self) -> Result<(u64, u64), Error> {
        let free = match self.free {
            Some(f) => f,
            None => {
                let f = self.count_free()?;
                self.free = Some(f);
                if self.info.is_some() && !self.ro {
                    self.info_dirty = true;
                }
                f
            }
        };
        Ok((self.count as u64 * self.cs as u64, free as u64 * self.cs as u64))
    }

    fn sync(&mut self) -> Result<(), Error> {
        if self.ro {
            return Ok(());
        }
        if self.broken {
            return Err(Error::Io);
        }
        let r = self.sync_all();
        if r.is_err() {
            self.fail();
        }
        // The disk refused some of what was written since the last sync; the volume itself is
        // whole. Whoever asks for the sync is told once.
        if core::mem::take(&mut self.disk.lost) { r.and(Err(Error::Io)) } else { r }
    }

    fn mark_step(&mut self, at: &mut Stage) -> Result<bool, Error> {
        if self.bits == Bits::F12 || self.unclean || self.marked || self.ro {
            return Ok(true);
        }
        if self.broken {
            return Err(Error::Io);
        }
        // Somebody else marked the volume and cleaned it again meanwhile: begin again.
        if at.step == 0 || at.seen != self.flags {
            if let Err(e) = self.flag(false) {
                self.fail();
                return Err(e);
            }
            (at.step, at.seen, at.flush) = (1, self.flags, None);
        }
        let r = self.disk.flush_step(&mut at.flush);
        match r {
            Ok(done) => self.marked |= done,
            Err(_) => self.fail(),
        }
        r
    }

    fn sync_step(&mut self, at: &mut Stage, last: bool) -> Result<bool, Error> {
        if self.ro {
            return Ok(true);
        }
        if self.broken {
            return Err(Error::Io);
        }
        let r = self.sync_staged(at, last);
        if r.is_err() {
            self.fail();
        }
        match r {
            Ok(false) => Ok(false),
            r if core::mem::take(&mut self.disk.lost) => r.and(Err(Error::Io)),
            r => r,
        }
    }

    fn background(&mut self, budget_us: u64) -> bool {
        if self.late.is_some_and(|t| clock_us().wrapping_sub(t) >= LATE_US) && !self.broken {
            let _ = self.commit(0);
        }
        if self.check.is_none() || self.broken || self.ro {
            return false;
        }
        let t0 = clock_us();
        loop {
            match self.step() {
                Ok(true) => {}
                Ok(false) => break,
                Err(_) => {
                    self.give_up(String::from("read error while checking"));
                    if self.cache.values().any(|c| c.dirty != 0) {
                        self.fail();
                    }
                    break;
                }
            }
            if clock_us().wrapping_sub(t0) >= budget_us {
                self.trim();
                return self.check.is_some();
            }
        }
        self.trim();
        false
    }

    fn first_aid(&mut self) -> Result<String, String> {
        if self.ro {
            return Err(String::from("the volume is read-only"));
        }
        if self.broken {
            return Err(self.problem.clone().unwrap_or_else(|| String::from("the volume has failed")));
        }
        if self.check.is_some() {
            return Ok(String::from("already checking"));
        }
        if self.count > MAX_CLUSTERS {
            return Err(String::from("too large to check"));
        }
        self.problem = None;
        self.last_check = None;
        self.start_check();
        Ok(String::from("checking"))
    }

    fn checked(&self) -> Option<String> {
        self.last_check.clone()
    }

    fn health(&self) -> Option<String> {
        if let Some(p) = &self.problem {
            return Some(p.clone());
        }
        if let Some(pct) = self.progress() {
            return Some(format!("checking… {pct}%"));
        }
        if self.unclean {
            return Some(String::from("not safely removed"));
        }
        None
    }
}

impl Fat {
    fn done<T>(&mut self, r: Result<T, Error>) -> Result<T, Error> {
        if r.is_err() && self.late.is_none() && self.cache.values().any(|c| c.dirty != 0) {
            self.fail();
        }
        self.trim();
        r
    }

    fn stamp_at(&mut self, ino: Ino, secs: u64) -> Result<(), Error> {
        self.writable()?;
        if ino == ROOT {
            self.node(ino)?;
            return Ok(());
        }
        let (d, t, _) = unix_to_dos(secs);
        let stamp = |e: &mut [u8; 32]| {
            e[22..24].copy_from_slice(&t.to_le_bytes());
            e[24..26].copy_from_slice(&d.to_le_bytes());
        };
        self.update(ino, stamp)?;
        let n = self.node(ino)?;
        if n.attr & DIR != 0 && self.owner.get(&n.first) == Some(&ino) {
            let key = n.first;
            self.dir(key)?;
            let mut e = self.entry(key, 0)?;
            if &e[..11] == b".          " {
                stamp(&mut e);
                self.put(key, 0, &e)?;
            }
        }
        self.commit_late(0)?;
        self.node_mut(ino)?.mtime = dos_to_unix(d, t);
        Ok(())
    }

    /// Everything a sync writes, before the first flush.
    fn put_down(&mut self) -> Result<(), Error> {
        self.commit(0)?;
        if self.info_dirty {
            if let Some((at, mut s)) = self.info.take() {
                s[488..492].copy_from_slice(&self.free.unwrap_or(u32::MAX).to_le_bytes());
                s[492..496].copy_from_slice(&self.hint.to_le_bytes());
                let r = self.disk.write(at, &s);
                self.info = Some((at, s));
                r?;
            }
            self.info_dirty = false;
        }
        Ok(())
    }

    /// [`Self::sync_all`] with the same writes in the same order, but every flush is asked for
    /// and then looked for on later passes. Others may write in between, so the volume is only
    /// marked clean when nothing went out since the flush; after a few tries it stays marked
    /// for the next sync, as any volume in use is.
    fn sync_staged(&mut self, at: &mut Stage, last: bool) -> Result<bool, Error> {
        loop {
            match at.step {
                0 => {
                    if self.disk.pending() {
                        return Ok(false);
                    }
                    self.put_down()?;
                    (at.step, at.seen) = (1, self.outs);
                }
                1 => {
                    if !self.disk.flush_step(&mut at.flush)? {
                        return Ok(false);
                    }
                    if !last || !self.marked {
                        return Ok(true);
                    }
                    if self.outs != at.seen || self.late.is_some() || self.disk.pending() || self.cache.values().any(|c| c.dirty != 0) {
                        if at.tries >= 3 {
                            return Ok(true);
                        }
                        at.tries += 1;
                        at.step = 0;
                        continue;
                    }
                    self.flag(true)?;
                    // From here on the next change has to mark the volume again.
                    self.marked = false;
                    at.step = 2;
                }
                _ => return self.disk.flush_step(&mut at.flush),
            }
        }
    }

    fn sync_all(&mut self) -> Result<(), Error> {
        self.put_down()?;
        self.disk.flush()?;
        if self.marked {
            self.flag(true)?;
            self.disk.flush()?;
            self.marked = false;
        }
        Ok(())
    }
}

impl Fat {
    fn seed(&mut self) {
        let root = self.root_key;
        let Some(ck) = self.check.as_mut() else { return };
        ck.phase = Phase::Walk;
        ck.chain = None;
        ck.cuts.clear();
        ck.lfn.clear();
        ck.lpend = false;
        ck.free = 0;
        ck.adj = 0;
        if root == 0 {
            ck.s.stack.push((0, 0, String::new()));
        } else {
            ck.chain = Some(Chain { c: root, n: 0, need: u32::MAX, dir: true, at: None, first: root, last: 0, next: 0, parent: root, path: String::new() });
        }
    }

    fn restart(&mut self) {
        if let Some(ck) = self.check.as_mut() {
            ck.s.reset();
            self.seed();
        }
    }

    fn touch(&mut self, first: u32) {
        if first != 0 && self.check.as_ref().is_some_and(|ck| ck.chain.as_ref().is_some_and(|c| c.first == first)) {
            self.restart();
        }
    }

    fn give_up(&mut self, why: String) {
        self.check = None;
        self.problem = Some(why);
    }

    fn step(&mut self) -> Result<bool, Error> {
        let Some(ck) = self.check.as_mut() else { return Ok(false) };
        match ck.phase {
            Phase::Walk => self.walk_step(),
            Phase::Fix => self.fix_step(),
            Phase::Sweep(c) => self.sweep_step(c),
            Phase::Mirror(k) => self.mirror_step(k),
            Phase::Count(c) => self.count_step(c),
            Phase::Finish => self.finish(),
        }
    }

    fn walk_step(&mut self) -> Result<bool, Error> {
        if self.check.as_ref().is_some_and(|ck| ck.chain.is_some()) {
            return self.chain_step();
        }
        let ck = self.check.as_mut().ok_or(Error::Io)?;
        if ck.s.cur.is_none() {
            let Some((key, parent, path)) = ck.s.stack.pop() else {
                ck.phase = Phase::Fix;
                return Ok(true);
            };
            ck.s.cur = Some((key, parent, 0, path));
            ck.lpend = false;
        }
        let (key, parent, start, path) = ck.s.cur.clone().ok_or(Error::Io)?;
        if let Err(e) = self.dir(key) {
            self.give_up(format!("unreadable folder {}", shown(&path)));
            return if e == Error::Io { Ok(false) } else { Err(e) };
        }
        let len = self.dirs.get(&key).map_or(0, |d| d.len) as u64;
        let root = key == self.root_key;
        let mut off = start;
        let mut end = false;
        for _ in 0..64 {
            if off >= len {
                end = true;
                break;
            }
            let e = self.entry(key, off as u32)?;
            off += 32;
            if e[0] == 0 {
                end = true;
                break;
            }
            if let Some(why) = self.walk_entry(key, parent, root, off - 32, &e, &path) {
                self.give_up(why);
                return Ok(false);
            }
            if self.check.as_ref().is_some_and(|ck| ck.chain.is_some()) {
                break;
            }
        }
        let ck = self.check.as_mut().ok_or(Error::Io)?;
        if end {
            if ck.lpend {
                ck.lfn.insert(key);
            }
            ck.s.done.insert(key);
            ck.s.cur = None;
        } else if let Some(c) = ck.s.cur.as_mut() {
            c.2 = off;
        }
        Ok(true)
    }

    fn walk_entry(&mut self, key: u32, parent: u32, root: bool, off: u64, e: &[u8; 32], path: &str) -> Option<String> {
        let (count, cs) = (self.count, self.cs as u64);
        let up = if parent == self.root_key { 0 } else { parent };
        let ck = self.check.as_mut()?;
        if !root && off < 64 {
            let want: &[u8; 11] = if off == 0 { b".          " } else { b"..         " };
            let c = if self.bits == Bits::F32 { (le16(e, 20) as u32) << 16 } else { 0 } | le16(e, 26) as u32;
            let good = if off == 0 { c == key } else { c == up || (up == 0 && c == self.root_key) };
            if &e[..11] != want || e[11] & DIR == 0 || !good {
                return Some(format!("damaged folder {}", shown(path)));
            }
            return None;
        }
        if e[0] == GONE {
            if ck.lpend {
                ck.lfn.insert(key);
                ck.lpend = false;
            }
            return None;
        }
        if e[11] & 0x3F == LFN {
            let ord = e[0] & 0x3F;
            if e[0] & 0x40 != 0 {
                if ck.lpend || !(1..=20).contains(&ord) {
                    ck.lfn.insert(key);
                }
                ck.lpend = (1..=20).contains(&ord);
                ck.lwant = ord.saturating_sub(1);
                ck.lsum = e[13];
            } else if ck.lpend && ord == ck.lwant && ord != 0 && e[13] == ck.lsum {
                ck.lwant -= 1;
            } else {
                ck.lfn.insert(key);
                ck.lpend = false;
            }
            return None;
        }
        if ck.lpend && (ck.lwant != 0 || e[11] & VOL != 0 || checksum(&e[..11]) != ck.lsum) {
            ck.lfn.insert(key);
        }
        ck.lpend = false;
        if e[11] & VOL != 0 || &e[..11] == b".          " || &e[..11] == b"..         " {
            return None;
        }
        let name = join(path, &short_text(e));
        let hi = if self.bits == Bits::F32 { (le16(e, 20) as u32) << 16 } else { 0 };
        let first = hi | le16(e, 26) as u32;
        let size = le32(e, 28) as u64;
        let dir = e[11] & DIR != 0;
        if first == 0 {
            return if dir || size > 0 { Some(format!("missing clusters: {}", shown(&name))) } else { None };
        }
        if first < 2 || first >= count + 2 {
            return Some(format!("bad cluster chain: {}", shown(&name)));
        }
        let need = if dir { u32::MAX } else { size.div_ceil(cs) as u32 };
        ck.chain = Some(Chain { c: first, n: 0, need, dir, at: Some((key, off as u32)), first, last: 0, next: first, parent: key, path: name });
        None
    }

    fn chain_step(&mut self) -> Result<bool, Error> {
        let (count, eoc) = (self.count, self.eoc);
        let cap = (MAX_DIR / self.cs).max(1);
        let mut ch = self.check.as_mut().and_then(|ck| ck.chain.take()).ok_or(Error::Io)?;
        for _ in 0..STEP {
            let c = ch.c;
            let ck = self.check.as_mut().ok_or(Error::Io)?;
            if c < 2 || c >= count + 2 {
                self.give_up(format!("bad cluster chain: {}", shown(&ch.path)));
                return Ok(false);
            }
            if !ck.s.mark(c) {
                self.give_up(format!("cross-linked clusters: {}", shown(&ch.path)));
                return Ok(false);
            }
            ch.n += 1;
            if ch.dir && ch.n > cap {
                self.give_up(format!("folder too large: {}", shown(&ch.path)));
                return Ok(false);
            }
            let v = self.get(c)?;
            if ch.n == ch.need {
                ch.last = c;
                ch.next = v;
            }
            if v >= eoc {
                return self.chain_done(ch);
            }
            if v < 2 || v >= eoc - 8 {
                self.give_up(format!("bad cluster chain: {}", shown(&ch.path)));
                return Ok(false);
            }
            ch.c = v;
        }
        if let Some(ck) = self.check.as_mut() {
            ck.chain = Some(ch);
        }
        Ok(true)
    }

    fn chain_done(&mut self, ch: Chain) -> Result<bool, Error> {
        let ck = self.check.as_mut().ok_or(Error::Io)?;
        if ch.dir {
            ck.s.stack.push((ch.first, ch.parent, ch.path));
            return Ok(true);
        }
        if ch.n < ch.need {
            self.give_up(format!("file shorter than its size: {}", shown(&ch.path)));
            return Ok(false);
        }
        if ch.n > ch.need
            && let Some((key, off)) = ch.at
        {
            ck.cuts.push(Cut { key, off, first: ch.first, keep: ch.need, last: ch.last, next: ch.next });
        }
        Ok(true)
    }

    fn fix_step(&mut self) -> Result<bool, Error> {
        let ck = self.check.as_mut().ok_or(Error::Io)?;
        if let Some(cut) = ck.cuts.pop() {
            self.apply_cut(cut)?;
            return Ok(true);
        }
        if let Some(key) = ck.lfn.pop_first() {
            self.fix_lfn(key)?;
            return Ok(true);
        }
        ck.phase = Phase::Sweep(2);
        Ok(true)
    }

    fn apply_cut(&mut self, cut: Cut) -> Result<(), Error> {
        if self.dir(cut.key).is_err() {
            return Ok(());
        }
        let mut e = self.entry(cut.key, cut.off)?;
        let hi = if self.bits == Bits::F32 { (le16(&e, 20) as u32) << 16 } else { 0 };
        let first = hi | le16(&e, 26) as u32;
        let size = le32(&e, 28) as u64;
        if e[0] == 0 || e[0] == GONE || e[11] & 0x3F == LFN || e[11] & (VOL | DIR) != 0 || first != cut.first || size.div_ceil(self.cs as u64) > cut.keep as u64 {
            return Ok(());
        }
        let from = if cut.keep > 0 {
            if self.get(cut.last)? != cut.next {
                return Ok(());
            }
            let m = self.end_mark();
            self.set(cut.last, m)?;
            self.commit(0)?;
            cut.next
        } else {
            e[20..22].fill(0);
            e[26..28].fill(0);
            self.put(cut.key, cut.off, &e)?;
            self.commit(0)?;
            if let Some(d) = self.dirs.get_mut(&cut.key)
                && let Some(x) = d.ents.iter_mut().find(|x| x.off == cut.off)
            {
                x.first = 0;
            }
            cut.first
        };
        if let Some(&ino) = self.locs.get(&(cut.key, cut.off))
            && let Some(n) = self.nodes.get_mut(&ino)
        {
            n.chain = None;
            if cut.keep == 0 {
                n.first = 0;
                if self.owner.get(&cut.first) == Some(&ino) {
                    self.owner.remove(&cut.first);
                }
            }
        }
        let mut c = from;
        for _ in 0..self.count {
            if c < 2 || c >= self.count + 2 {
                break;
            }
            let Some(ck) = self.check.as_mut() else { break };
            if !ck.s.seen.get(c) {
                break;
            }
            ck.s.seen.clear(c);
            let v = self.get(c)?;
            if v >= self.eoc {
                break;
            }
            c = v;
        }
        Ok(())
    }

    fn fix_lfn(&mut self, key: u32) -> Result<(), Error> {
        if self.dir(key).is_err() {
            return Ok(());
        }
        let len = self.dirs.get(&key).map_or(0, |d| d.len);
        let mut bad = Vec::new();
        let mut run: Vec<u32> = Vec::new();
        let (mut want, mut sum) = (0u8, 0u8);
        let mut off = if key == self.root_key { 0 } else { 64 };
        while off < len {
            let e = self.entry(key, off)?;
            if e[0] == 0 {
                break;
            }
            if e[0] == GONE {
                bad.append(&mut run);
            } else if e[11] & 0x3F == LFN {
                let ord = e[0] & 0x3F;
                if e[0] & 0x40 != 0 {
                    bad.append(&mut run);
                    if (1..=20).contains(&ord) {
                        run.push(off);
                        want = ord - 1;
                        sum = e[13];
                    } else {
                        bad.push(off);
                    }
                } else if !run.is_empty() && ord == want && ord != 0 && e[13] == sum {
                    run.push(off);
                    want -= 1;
                } else {
                    bad.append(&mut run);
                    bad.push(off);
                }
            } else if !run.is_empty() {
                if want == 0 && e[11] & VOL == 0 && checksum(&e[..11]) == sum {
                    run.clear();
                } else {
                    bad.append(&mut run);
                }
            }
            off += 32;
        }
        bad.append(&mut run);
        if bad.is_empty() {
            return Ok(());
        }
        for o in bad {
            let mut e = self.entry(key, o)?;
            e[0] = GONE;
            self.put(key, o, &e)?;
        }
        self.commit(0)?;
        self.dirs.remove(&key);
        Ok(())
    }

    fn sweep_step(&mut self, from: u32) -> Result<bool, Error> {
        let end = (from + 2 * STEP).min(self.count + 2);
        let bad = self.eoc - 8;
        for c in from..end {
            let v = self.get(c)?;
            if v == 0 || (bad..self.eoc).contains(&v) {
                continue;
            }
            let ck = self.check.as_ref().ok_or(Error::Io)?;
            if !ck.s.seen.get(c) && !ck.s.fresh.get(c) {
                self.set(c, 0)?;
            }
        }
        self.commit(0)?;
        let ck = self.check.as_mut().ok_or(Error::Io)?;
        ck.phase = if end >= self.count + 2 { Phase::Mirror(0) } else { Phase::Sweep(end) };
        Ok(true)
    }

    fn mirror_step(&mut self, k: u64) -> Result<bool, Error> {
        if k >= self.fat_need || self.copies.len() < 2 {
            if let Some(ck) = self.check.as_mut() {
                ck.phase = Phase::Count(2);
            }
            return Ok(true);
        }
        let len = self.chunk.min(self.fat_need - k) as usize;
        let key = self.fat_off + k;
        let want = self.load(key, len)?.buf.clone();
        let mut got = vec![0u8; len];
        let sec = self.sec as usize;
        for i in 1..self.copies.len() {
            let base = self.copies[i] + k;
            self.disk.read(base, &mut got)?;
            for s in 0..len / sec {
                if got[s * sec..(s + 1) * sec] != want[s * sec..(s + 1) * sec] {
                    self.disk.write(base + (s * sec) as u64, &want[s * sec..(s + 1) * sec])?;
                }
            }
        }
        if let Some(ck) = self.check.as_mut() {
            ck.phase = Phase::Mirror(k + self.chunk);
        }
        Ok(true)
    }

    fn count_step(&mut self, from: u32) -> Result<bool, Error> {
        let end = (from + 4 * STEP).min(self.count + 2);
        let mut n = 0;
        for c in from..end {
            if self.get(c)? == 0 {
                n += 1;
            }
        }
        let ck = self.check.as_mut().ok_or(Error::Io)?;
        ck.free += n;
        ck.phase = if end >= self.count + 2 { Phase::Finish } else { Phase::Count(end) };
        Ok(true)
    }

    fn start_check(&mut self) {
        let ck = Box::new(Fsck {
            s: Scan::new(self.count + 2),
            phase: Phase::Walk,
            chain: None,
            cuts: Vec::new(),
            lfn: BTreeSet::new(),
            lpend: false,
            lwant: 0,
            lsum: 0,
            free: 0,
            adj: 0,
        });
        self.check = Some(ck);
        self.seed();
    }

    fn finish(&mut self) -> Result<bool, Error> {
        let ck = self.check.take().ok_or(Error::Io)?;
        let mut freed = 0u32;
        for &c in &ck.s.deferred {
            if (2..self.count + 2).contains(&c) && self.get(c)? != 0 {
                self.set(c, 0)?;
                freed += 1;
            }
        }
        let cut = ck.cuts.len();
        self.last_check = Some(match (freed, cut) {
            (0, 0) => String::from("no problems found"),
            _ => format!("repaired: freed {freed} lost clusters, fixed {cut} damaged chains"),
        });
        self.commit(0)?;
        self.free = Some((ck.free + freed).saturating_sub(ck.adj).min(self.count));
        self.info_dirty = self.info.is_some();
        self.unclean = false;
        self.marked = true;
        self.sync_all()?;
        Ok(false)
    }

    fn progress(&self) -> Option<u32> {
        let ck = self.check.as_ref()?;
        Some(match ck.phase {
            Phase::Walk => {
                let used = self.count.saturating_sub(self.est.unwrap_or(self.count)) as u64;
                (ck.s.marked * 90).checked_div(used).unwrap_or(0).min(90) as u32
            }
            Phase::Fix => 90,
            Phase::Sweep(c) => 90 + (c as u64 * 9 / (self.count as u64 + 2)) as u32,
            _ => 99,
        })
    }
}

fn shown(path: &str) -> &str {
    if path.is_empty() { "/" } else { path }
}
