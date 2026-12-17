// The slot record the loader reads from the root of the boot volume, and the
// only file it ever changes: before it starts the trial it stamps the used
// line in place, so the next start can tell the trial it tried from the one
// that is working.
//
// The format is shared with the kernel's update engine (plan.rs keeps the
// writer). Slot values are four characters wide, left-justified, so a stamp
// is a fixed four-byte write:
//
//   bramble-boot 1
//   good root
//   trial a
//   used none
//   file a kernel 6554392 <128 hex digits of the SHA-512>
//   file a cpio 20639744 <128 hex digits of the SHA-512>
//
// `good` is ROOT, A or B; `trial` and `used` are NONE, A or B. The two file
// lines are present exactly when trial is not none, and they are the record
// the loader checks the trial against before it starts it.

pub const ROOT: u8 = 0;
pub const A: u8 = 1;
pub const B: u8 = 2;
pub const NONE: u8 = 3;
pub const ROLE_KERNEL: u8 = 0;
pub const ROLE_CPIO: u8 = 1;
pub const MAX: usize = 1024;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct FileRec {
    pub slot: u8,
    pub role: u8,
    pub size: u64,
    pub sha: [u8; 64],
}

#[derive(Clone, Copy, Debug)]
pub struct BootFile {
    pub good: u8,
    pub trial: u8,
    pub used: u8,
    pub files: [FileRec; 2],
    pub nfiles: u8,
}

/// One four-character slot value: `root`, `none`, or a slot letter padded
/// with spaces to four. Anything else is damage.
fn slot_token(s: u8) -> [u8; 4] {
    match s {
        ROOT => *b"root",
        A => *b"a   ",
        B => *b"b   ",
        _ => *b"none",
    }
}

fn parse_slot_token(t: &[u8]) -> Option<u8> {
    if t == b"root" {
        return Some(ROOT);
    }
    if t == b"none" {
        return Some(NONE);
    }
    // The kernel writes four-character tokens so the loader can rewrite a
    // slot in place; the short forms are accepted for records written by
    // anything else.
    if t == b"a" || t == b"b" || t.len() == 4 && t[1] == b' ' && t[2] == b' ' && t[3] == b' ' {
        return match t[0] {
            b'a' => Some(A),
            b'b' => Some(B),
            _ => None,
        };
    }
    None
}

fn parse_u64(bytes: &[u8]) -> Option<u64> {
    if bytes.is_empty() {
        return None;
    }
    let mut n: u64 = 0;
    for b in bytes {
        let d = match b {
            b'0'..=b'9' => (b - b'0') as u32,
            _ => return None,
        };
        n = n.checked_mul(10)?.checked_add(d as u64)?;
    }
    Some(n)
}

fn parse_hex(bytes: &[u8], out: &mut [u8; 64]) -> Option<()> {
    if bytes.len() != 128 {
        return None;
    }
    let h = |b: u8| -> Option<u32> {
        match b {
            b'0'..=b'9' => Some((b - b'0') as u32),
            b'a'..=b'f' => Some((b - b'a' + 10) as u32),
            b'A'..=b'F' => Some((b - b'A' + 10) as u32),
            _ => None,
        }
    };
    for i in 0..64 {
        let hi = h(bytes[2 * i])?;
        let lo = h(bytes[2 * i + 1])?;
        out[i] = (hi << 4 | lo) as u8;
    }
    Some(())
}

/// Parse a record read from the volume. `None` covers every damage: a bad
/// header, a broken line, a good with no value, a trial with no record or a
/// record for the wrong slot. The caller treats `None` as "no record at
/// all", and the files at the root of the volume start.
pub fn parse(buf: &[u8]) -> Option<BootFile> {
    let mut lines = buf.split(|&b| b == b'\n');
    if lines.next() != Some(b"bramble-boot 1") {
        return None;
    }
    let mut b = BootFile {
        good: ROOT,
        trial: NONE,
        used: NONE,
        files: [
            FileRec { slot: A, role: ROLE_KERNEL, size: 0, sha: [0; 64] },
            FileRec { slot: A, role: ROLE_CPIO, size: 0, sha: [0; 64] },
        ],
        nfiles: 0,
    };
    let mut seen_good = false;
    let mut seen_trial = false;
    let mut seen_used = false;
    for raw in lines {
        if raw.is_empty() {
            continue;
        }
        let sp = raw.iter().position(|&c| c == b' ')?;
        let (key, rest) = raw.split_at(sp);
        let rest = &rest[1..];
        match key {
            b"good" => {
                if seen_good {
                    return None;
                }
                let s = parse_slot_token(rest)?;
                if s == NONE {
                    return None;
                }
                b.good = s;
                seen_good = true;
            }
            b"trial" | b"used" => {
                let s = parse_slot_token(rest)?;
                if key == b"trial" {
                    if seen_trial {
                        return None;
                    }
                    b.trial = s;
                    seen_trial = true;
                } else {
                    if seen_used {
                        return None;
                    }
                    b.used = s;
                    seen_used = true;
                }
            }
            b"file" => {
                if b.nfiles >= 2 {
                    return None;
                }
                // file <slot> <role> <size> <sha512>; the slot token the
                // kernel writes is four characters wide, so run-on spaces
                // between the fields are ignored.
                let mut w = rest.split(|&c| c == b' ').filter(|t| !t.is_empty());
                let slot = w.next()?;
                let role = w.next()?;
                let size = w.next()?;
                let sha = w.next()?;
                if w.next().is_some() {
                    return None;
                }
                let s = if slot == b"a" {
                    A
                } else if slot == b"b" {
                    B
                } else {
                    return None;
                };
                let r = if role == b"kernel" {
                    ROLE_KERNEL
                } else if role == b"cpio" {
                    ROLE_CPIO
                } else {
                    return None;
                };
                let sz = parse_u64(size)?;
                if sz == 0 || sz > 64 << 20 {
                    return None;
                }
                let mut d = [0u8; 64];
                parse_hex(sha, &mut d)?;
                for i in 0..b.nfiles {
                    if b.files[i as usize].role == r {
                        return None; // the same role twice
                    }
                }
                b.files[b.nfiles as usize] = FileRec { slot: s, role: r, size: sz, sha: d };
                b.nfiles += 1;
            }
            _ => return None,
        }
    }
    if !seen_good || !seen_trial || !seen_used {
        return None;
    }
    if b.trial == NONE && b.nfiles != 0 {
        return None;
    }
    if b.trial != NONE && b.nfiles != 2 {
        return None;
    }
    for f in b.files.iter().take(b.nfiles as usize) {
        if f.slot != b.trial {
            return None;
        }
    }
    Some(b)
}

/// The offset of the four-character value in the used line, for the in-place
/// stamp. None when the line is missing or not at the head of a line.
pub fn used_offset(buf: &[u8]) -> Option<usize> {
    const MARK: &[u8] = b"used ";
    let mut at = 0;
    while let Some(i) = buf[at..].windows(MARK.len()).position(|w| w == MARK) {
        let line_start = at + i;
        if line_start == 0 || buf[line_start - 1] == b'\n' {
            let off = line_start + MARK.len();
            if off + 4 > buf.len() {
                return None;
            }
            // The in-place rewrite needs a four-character token to sit over;
            // a short-form record is left alone, not stretched.
            let tok = &buf[off..off + 4];
            if tok == b"none" || tok == b"a   " || tok == b"b   " {
                return Some(off);
            }
            return None;
        }
        at += i + 1;
    }
    None
}

/// Stamp the slot as used, in place, in the caller's buffer.
pub fn mark_used(buf: &mut [u8], off: usize, slot: u8) {
    buf[off..off + 4].copy_from_slice(&slot_token(slot));
}

/// The folder a slot's files live in: the root of the volume for a pre-slot
/// system, a folder per slot after the first update.
pub fn slot_dir(s: u8) -> &'static str {
    match s {
        A => "bramble-a",
        B => "bramble-b",
        _ => "",
    }
}
