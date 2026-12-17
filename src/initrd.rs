use core::ptr::read_volatile;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};

pub const ADDR: u64 = if cfg!(feature = "virt") { 0x5800_0000 } else { 0x2000_0000 };
const LIMIT: u64 = 1 << 30;
const S_IFMT: u64 = 0o170000;
const S_IFREG: u64 = 0o100000;
const S_IFDIR: u64 = 0o040000;
const S_IFLNK: u64 = 0o120000;
const TREES: [(&str, &str); 1] = [("usr/", "/usr")];
const FDT_MAGIC: u32 = 0xd00d_feed;
const HEADER: u64 = 110;
pub const FIRMWARE_DIR: &str = "lib/firmware/";
const PUBLISHED: [(&str, &str, u16); 8] = [
    (FIRMWARE_DIR, "/lib/firmware", 0o444),
    ("lib/", "/lib", 0o555),
    ("apps/", "/Applications", 0o555),
    ("docs/", "/System/Library/Documents", 0o444),
    ("system/", "/System/Library/CoreServices", 0o555),
    ("sysapps/", "/System/Applications", 0o555),
    ("daemons/", "/System/Library/LaunchDaemons", 0o444),
    ("agents/", "/System/Library/LaunchAgents", 0o444),
];

static START: AtomicU64 = AtomicU64::new(0);
pub static POWER_RESET: AtomicU64 = AtomicU64::new(u64::MAX);
pub static MAX_CURRENT: AtomicU64 = AtomicU64::new(u64::MAX);
pub static PM_RSTS: AtomicU64 = AtomicU64::new(u64::MAX);
pub static TRYBOOT: AtomicU64 = AtomicU64::new(u64::MAX);
/// The slot the UEFI loader started, as `bootinfo::SLOT_ROOT|A|B`. On a Pi the
/// loader does not say, so this stays `u32::MAX`.
#[cfg_attr(not(feature = "wyse"), allow(dead_code))]
pub static BOOT_SLOT: AtomicU32 = AtomicU32::new(u32::MAX);
/// 1 while this start is the loader's trial of the armed slot, 0 otherwise.
#[cfg_attr(not(feature = "wyse"), allow(dead_code))]
pub static BOOT_TRIAL: AtomicU32 = AtomicU32::new(0);
static END: AtomicU64 = AtomicU64::new(0);

fn byte(addr: u64) -> u8 {
    unsafe { read_volatile(addr as *const u8) }
}

fn be32(addr: u64) -> u32 {
    u32::from_be_bytes([byte(addr), byte(addr + 1), byte(addr + 2), byte(addr + 3)])
}

fn bytes(addr: u64, len: u64) -> &'static [u8] {
    unsafe { core::slice::from_raw_parts(addr as *const u8, len as usize) }
}

fn readable(start: u64, end: u64) -> bool {
    let mut page = start & !0xFFF;
    while page < end {
        if crate::exception::probe_faults(page.max(start), false) {
            return false;
        }
        page += 0x1000;
    }
    true
}

fn name_is(addr: u64, limit: u64, want: &[u8]) -> bool {
    addr + (want.len() as u64) < limit && bytes(addr, want.len() as u64) == want && byte(addr + want.len() as u64) == 0
}

fn cells(addr: u64, len: u32) -> Option<u64> {
    match len {
        4 => Some(be32(addr) as u64),
        8 => Some((be32(addr) as u64) << 32 | be32(addr + 4) as u64),
        _ => None,
    }
}

fn chosen(dtb: u64, lo: u64, hi: u64) -> Option<(u64, u64)> {
    if dtb == 0 || !dtb.is_multiple_of(8) || dtb < lo || dtb + 40 > hi || !readable(dtb, dtb + 40) || be32(dtb) != FDT_MAGIC {
        return None;
    }
    let size = be32(dtb + 4) as u64;
    if size < 40 || dtb + size > hi || !readable(dtb, dtb + size) {
        return None;
    }
    let structs = dtb + be32(dtb + 8) as u64;
    let strings = dtb + be32(dtb + 12) as u64;
    let end = (structs + be32(dtb + 36) as u64).min(dtb + size);
    let (mut p, mut depth, mut inside, mut sub) = (structs, 0u32, false, 0u8);
    let (mut start, mut stop) = (None, None);
    while p + 4 <= end {
        let token = be32(p);
        p += 4;
        match token {
            1 => {
                depth += 1;
                if depth == 2 {
                    inside = name_is(p, end, b"chosen");
                } else if depth == 3 && inside {
                    sub = if name_is(p, end, b"power") {
                        1
                    } else if name_is(p, end, b"bootloader") {
                        2
                    } else {
                        0
                    };
                }
                let mut q = p;
                while q < end && byte(q) != 0 {
                    q += 1;
                }
                p = (q + 1).next_multiple_of(4);
            }
            2 => {
                if inside && depth == 2 {
                    break;
                }
                if depth == 3 {
                    sub = 0;
                }
                depth = depth.checked_sub(1)?;
            }
            3 => {
                if p + 8 > end {
                    return None;
                }
                let len = be32(p);
                let name = strings + be32(p + 4) as u64;
                p += 8;
                if inside && depth == 2 {
                    if name_is(name, dtb + size, b"linux,initrd-start") {
                        start = cells(p, len);
                    } else if name_is(name, dtb + size, b"linux,initrd-end") {
                        stop = cells(p, len);
                    }
                } else if inside && depth == 3 && len == 4 {
                    let slot = match sub {
                        1 if name_is(name, dtb + size, b"power_reset") => Some(&POWER_RESET),
                        1 if name_is(name, dtb + size, b"max_current") => Some(&MAX_CURRENT),
                        2 if name_is(name, dtb + size, b"pm_rsts") => Some(&PM_RSTS),
                        2 if name_is(name, dtb + size, b"tryboot") => Some(&TRYBOOT),
                        _ => None,
                    };
                    if let Some(slot) = slot {
                        slot.store(be32(p) as u64, Ordering::Relaxed);
                    }
                }
                p = (p + len as u64).next_multiple_of(4);
            }
            4 => {}
            _ => break,
        }
    }
    let (start, stop) = (start?, stop?);
    (start < stop && start >= lo && stop <= hi && stop - start <= LIMIT).then_some((start, stop))
}

fn hex(field: &[u8]) -> Option<u64> {
    let mut v = 0u64;
    for &c in field {
        v = v << 4 | (c as char).to_digit(16)? as u64;
    }
    Some(v)
}

fn walk(start: u64, end: u64, mut f: impl FnMut(&'static str, u64, &'static [u8])) -> Option<u64> {
    let mut p = start;
    while p + HEADER <= end {
        let h = bytes(p, HEADER);
        if &h[..6] != b"070701" && &h[..6] != b"070702" {
            return None;
        }
        let field = |i: usize| hex(&h[6 + 8 * i..14 + 8 * i]);
        let (mode, size, namesize) = (field(1)?, field(6)?, field(11)?);
        let data = (p + HEADER + namesize).next_multiple_of(4);
        let next = (data + size).next_multiple_of(4);
        if namesize == 0 || next > end.next_multiple_of(4) || data + size > end {
            return None;
        }
        let name = core::str::from_utf8(bytes(p + HEADER, namesize - 1)).ok()?;
        if name == "TRAILER!!!" {
            return Some(next);
        }
        if matches!(mode & S_IFMT, S_IFREG | S_IFDIR | S_IFLNK) {
            f(name.trim_start_matches("./").trim_start_matches('/'), mode, bytes(data, size));
        }
        p = next;
    }
    None
}

pub fn locate(dtb: u64, ram_start: u64, ram_end: u64) -> Option<&'static str> {
    let (range, how) = match chosen(dtb, ram_start, ram_end) {
        Some(r) => (r, "device tree"),
        None if ram_start <= ADDR && ADDR + HEADER <= ram_end && readable(ADDR, ADDR + HEADER) && bytes(ADDR, 6) == b"070701" => {
            ((ADDR, walk(ADDR, ram_end.min(ADDR + LIMIT), |_, _, _| {})?), "fixed address")
        }
        None => return None,
    };
    if !range.0.is_multiple_of(4) || !readable(range.0, range.1) {
        return None;
    }
    START.store(range.0, Ordering::Relaxed);
    END.store(range.1, Ordering::Relaxed);
    Some(how)
}

/// Bind the archive straight at the address a boot table names, with no
/// device tree and no fixed load address: the UEFI handoff carries the
/// firmware archive address and size in its own struct, and the kernel
/// map already covers all of RAM where it lies. The cpio magic is the
/// only trust given.
#[cfg_attr(not(feature = "wyse"), allow(dead_code))]
pub fn bind(start: u64, end: u64) -> Option<&'static str> {
    if end <= start || !start.is_multiple_of(4) || !readable(start, start + HEADER) || bytes(start, 6) != b"070701" {
        return None;
    }
    START.store(start, Ordering::Relaxed);
    END.store(end, Ordering::Relaxed);
    Some("boot table")
}

pub fn range() -> Option<(u64, u64)> {
    let start = START.load(Ordering::Relaxed);
    (start != 0).then(|| (start, END.load(Ordering::Relaxed)))
}

pub fn each(mut f: impl FnMut(&'static str, &'static [u8])) {
    if let Some((start, end)) = range() {
        walk(start, end, |name, mode, data| {
            if mode & S_IFMT == S_IFREG {
                f(name, data)
            }
        });
    }
}

#[cfg_attr(not(all(any(feature = "pi3", feature = "pi5"), not(feature = "qemu"))), allow(dead_code))]
pub fn file(name: &str) -> Option<&'static [u8]> {
    let mut found = None;
    each(|n, data| {
        if found.is_none() && n == name {
            found = Some(data);
        }
    });
    found
}

pub fn summary() -> (usize, usize) {
    let (mut files, mut bytes) = (0, 0);
    each(|_, data| {
        files += 1;
        bytes += data.len();
    });
    (files, bytes)
}

pub fn publish() -> usize {
    let mut published = 0;
    each(|name, data| {
        for &(prefix, dir, mode) in &PUBLISHED {
            if let Some(base) = name.strip_prefix(prefix).filter(|b| !b.contains('/'))
                && publish_file(dir, base, data, mode)
            {
                published += 1;
            }
        }
    });
    if let Some((start, end)) = range() {
        walk(start, end, |name, mode, data| {
            for &(prefix, dir) in &TREES {
                if let Some(rest) = name.strip_prefix(prefix).filter(|r| !r.is_empty())
                    && publish_tree(dir, rest, mode, data)
                {
                    published += 1;
                }
            }
        });
    }
        if cfg!(feature = "wyse") {
        crate::println!("initrd: published {published} file(s) from the boot archive");
    }
    published
}

fn publish_tree(root: &str, rest: &str, mode: u64, data: &'static [u8]) -> bool {
    if rest.split('/').any(|p| p.is_empty() || p == "." || p == "..") {
        return false;
    }
    let full = alloc::format!("{root}/{rest}");
    let (dir, name) = full.rsplit_once('/').unwrap_or(("/", &full));
    crate::ramfs::with(|fs| {
        let Ok(parent) = fs.mkdir_all(dir, 0, 0) else { return false };
        for end in dir.match_indices('/').skip(1).map(|(i, _)| i).chain([dir.len()]) {
            if let Ok(id) = fs.resolve(crate::ramfs::ROOT, &dir[..end]) {
                let _ = fs.set_mode(id, 0o555);
            }
        }
        match mode & S_IFMT {
            S_IFDIR => fs.mkdir_all(&full, 0, 0).and_then(|id| fs.set_mode(id, 0o555)).is_ok(),
            S_IFLNK => core::str::from_utf8(data).ok().is_some_and(|target| fs.symlink(parent, name, target, 0, 0).is_ok()),
            _ => {
                let Ok(id) = fs.create(parent, name, false, 0, 0) else { return false };
                fs.set_static(id, data).is_ok() && fs.set_mode(id, if mode & 0o111 != 0 { 0o555 } else { 0o444 }).is_ok()
            }
        }
    })
    .unwrap_or(false)
}

pub fn publish_fonts() -> usize {
    crate::gfx::font::files().iter().filter(|(name, data)| publish_file("/System/Library/Fonts", name, data, 0o444)).count()
}

fn publish_file(dir: &str, name: &str, data: &'static [u8], mode: u16) -> bool {
    crate::ramfs::with(|fs| {
        let Ok(parent) = fs.mkdir_all(dir, 0, 0) else { return false };
        for end in dir.match_indices('/').skip(1).map(|(i, _)| i).chain([dir.len()]) {
            if let Ok(id) = fs.resolve(crate::ramfs::ROOT, &dir[..end]) {
                let _ = fs.set_mode(id, 0o555);
            }
        }
        let Ok(id) = fs.create(parent, name, false, 0, 0) else { return false };
        fs.set_static(id, data).is_ok() && fs.set_mode(id, mode).is_ok()
    })
    .unwrap_or(false)
}

fn node_is(addr: u64, limit: u64, want: &[u8]) -> bool {
    addr + (want.len() as u64) < limit && bytes(addr, want.len() as u64) == want && matches!(byte(addr + want.len() as u64), 0 | b'@')
}

fn read_cells(addr: u64, n: u32) -> u64 {
    (0..n as u64).fold(0u64, |v, i| v << 32 | be32(addr + 4 * i) as u64)
}

pub struct MemoryMap {
    pub ram: [(u64, u64); 16],
    pub ram_len: usize,
    pub reserved: [(u64, u64); 24],
    pub reserved_len: usize,
}

fn push(list: &mut [(u64, u64)], len: &mut usize, start: u64, size: u64) {
    if size > 0 && *len < list.len() {
        list[*len] = (start, start.saturating_add(size));
        *len += 1;
    }
}

pub fn memory(dtb: u64, lo: u64, hi: u64) -> Option<MemoryMap> {
    if dtb == 0 || !dtb.is_multiple_of(8) || dtb < lo || dtb + 40 > hi || !readable(dtb, dtb + 40) || be32(dtb) != FDT_MAGIC {
        return None;
    }
    let size = be32(dtb + 4) as u64;
    if size < 40 || dtb + size > hi || !readable(dtb, dtb + size) {
        return None;
    }
    let mut map = MemoryMap { ram: [(0, 0); 16], ram_len: 0, reserved: [(0, 0); 24], reserved_len: 0 };
    push(&mut map.reserved, &mut map.reserved_len, dtb, size);
    let mut r = dtb + be32(dtb + 16) as u64;
    while r + 16 <= dtb + size {
        let (at, len) = (read_cells(r, 2), read_cells(r + 8, 2));
        if at == 0 && len == 0 {
            break;
        }
        push(&mut map.reserved, &mut map.reserved_len, at, len);
        r += 16;
    }
    let structs = dtb + be32(dtb + 8) as u64;
    let strings = dtb + be32(dtb + 12) as u64;
    let end = (structs + be32(dtb + 36) as u64).min(dtb + size);
    let (mut ac, mut sc, mut rac, mut rsc) = (2u32, 1u32, 2u32, 1u32);
    let (mut p, mut depth, mut node) = (structs, 0u32, 0u8);
    while p + 4 <= end {
        let token = be32(p);
        p += 4;
        match token {
            1 => {
                depth += 1;
                if depth == 2 {
                    node = if node_is(p, end, b"memory") {
                        1
                    } else if node_is(p, end, b"reserved-memory") {
                        2
                    } else {
                        0
                    };
                }
                let mut q = p;
                while q < end && byte(q) != 0 {
                    q += 1;
                }
                p = (q + 1).next_multiple_of(4);
            }
            2 => {
                if depth == 2 {
                    node = 0;
                }
                depth = depth.checked_sub(1)?;
            }
            3 => {
                if p + 8 > end {
                    return None;
                }
                let len = be32(p);
                let name = strings + be32(p + 4) as u64;
                p += 8;
                let limit = dtb + size;
                match (depth, node) {
                    (1, _) if len == 4 && name_is(name, limit, b"#address-cells") => ac = be32(p),
                    (1, _) if len == 4 && name_is(name, limit, b"#size-cells") => sc = be32(p),
                    (2, 2) if len == 4 && name_is(name, limit, b"#address-cells") => rac = be32(p),
                    (2, 2) if len == 4 && name_is(name, limit, b"#size-cells") => rsc = be32(p),
                    (2, 1) | (3, 2) if name_is(name, limit, b"reg") => {
                        let (a, s) = if node == 1 { (ac, sc) } else { (rac, rsc) };
                        if (1..=2).contains(&a) && (1..=2).contains(&s) {
                            let step = 4 * (a + s) as u64;
                            let mut q = p;
                            while q + step <= p + len as u64 {
                                let (at, n) = (read_cells(q, a), read_cells(q + 4 * a as u64, s));
                                if node == 1 {
                                    push(&mut map.ram, &mut map.ram_len, at, n);
                                } else {
                                    push(&mut map.reserved, &mut map.reserved_len, at, n);
                                }
                                q += step;
                            }
                        }
                    }
                    _ => {}
                }
                p = (p + len as u64).next_multiple_of(4);
            }
            4 => {}
            _ => break,
        }
    }
    Some(map)
}
