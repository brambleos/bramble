#![cfg_attr(not(feature = "pi5"), allow(dead_code))]

use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicUsize, Ordering};

const FDT_MAGIC: u32 = 0xd00d_feed;
const CAP: usize = 256 << 10;
const DEPTH: usize = 16;
const BEGIN_NODE: u32 = 1;
const END_NODE: u32 = 2;
const PROP: u32 = 3;
const NOP: u32 = 4;

struct Blob(UnsafeCell<[u8; CAP]>);

unsafe impl Sync for Blob {}

static BLOB: Blob = Blob(UnsafeCell::new([0; CAP]));
static LEN: AtomicUsize = AtomicUsize::new(0);

fn be32(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(b.get(at..at.checked_add(4)?)?.try_into().ok()?))
}

fn cells(b: &[u8], at: usize, n: u32) -> Option<u64> {
    (0..n as usize).try_fold(0u64, |v, i| Some(v << 32 | be32(b, at + 4 * i)? as u64))
}

pub fn init(dtb: u64) -> Option<usize> {
    if LEN.load(Ordering::Acquire) != 0 || dtb == 0 || !dtb.is_multiple_of(8) || crate::exception::probe_faults(dtb, false) {
        return None;
    }
    let head = unsafe { core::slice::from_raw_parts(dtb as *const u8, 40) };
    if be32(head, 0)? != FDT_MAGIC {
        return None;
    }
    let field = |i: usize| be32(head, 4 * i).map(|v| v as usize);
    let used = (field(2)? + field(9)?).max(field(3)? + field(8)?).max(40);
    if used > CAP || used > field(1)? {
        return None;
    }
    let mut page = dtb & !0xFFF;
    while page < dtb + used as u64 {
        if crate::exception::probe_faults(page.max(dtb), false) {
            return None;
        }
        page += 0x1000;
    }
    unsafe { core::ptr::copy_nonoverlapping(dtb as *const u8, BLOB.0.get() as *mut u8, used) };
    LEN.store(used, Ordering::Release);
    Some(used)
}

pub fn raw() -> Option<&'static [u8]> {
    blob()
}

fn blob() -> Option<&'static [u8]> {
    let n = LEN.load(Ordering::Acquire);
    (n != 0).then(|| unsafe { &(&*BLOB.0.get())[..n] })
}

pub fn irq_for_reg(phys: u64) -> Option<u32> {
    irq_in(blob()?, phys)
}

enum Item<'a> {
    Begin,
    Prop(&'a [u8], usize, usize),
    End,
}

fn walk<'a>(b: &'a [u8], mut f: impl FnMut(Item<'a>) -> bool) -> Option<()> {
    if be32(b, 0)? != FDT_MAGIC {
        return None;
    }
    let field = |i: usize| be32(b, 4 * i).map(|v| v as usize);
    let (structs, strings) = (field(2)?, field(3)?);
    let end = structs.checked_add(field(9)?)?.min(b.len());
    let mut p = structs;
    while p + 4 <= end {
        let token = be32(b, p)?;
        p += 4;
        let go = match token {
            BEGIN_NODE => {
                p = (p + b.get(p..end)?.iter().position(|&c| c == 0)? + 1).next_multiple_of(4);
                f(Item::Begin)
            }
            END_NODE => f(Item::End),
            PROP => {
                let (len, name) = (be32(b, p)? as usize, strings.checked_add(be32(b, p + 4)? as usize)?);
                let value = p + 8;
                p = value.checked_add(len)?.next_multiple_of(4);
                if p > end {
                    return None;
                }
                let tail = b.get(name..)?;
                f(Item::Prop(&tail[..tail.iter().position(|&c| c == 0)?], value, len))
            }
            NOP => true,
            _ => return Some(()),
        };
        if !go {
            return Some(());
        }
    }
    Some(())
}

#[derive(Clone, Copy)]
struct Level {
    ac: u32,
    sc: u32,
    ranges: Option<(usize, usize)>,
    parent: u32,
    reg: Option<(usize, usize)>,
    irqs: Option<(usize, usize, bool)>,
}

const ROOT: Level = Level { ac: 2, sc: 1, ranges: None, parent: 0, reg: None, irqs: None };

fn translate(b: &[u8], levels: &[Level], mut addr: u64) -> Option<u64> {
    for k in (1..levels.len()).rev() {
        let (child, parent) = (levels[k], levels[k - 1]);
        let Some((at, len)) = child.ranges else { continue };
        if len == 0 {
            continue;
        }
        let step = 4 * (child.ac + parent.ac + child.sc) as usize;
        let mut q = at;
        let mut hit = None;
        while step > 0 && q + step <= at + len {
            let from = cells(b, q, child.ac)?;
            let to = cells(b, q + 4 * child.ac as usize, parent.ac)?;
            let size = cells(b, q + 4 * (child.ac + parent.ac) as usize, child.sc)?;
            if from <= addr && addr - from < size {
                hit = Some(to + (addr - from));
                break;
            }
            q += step;
        }
        addr = hit?;
    }
    Some(addr)
}

pub(crate) fn irq_in(b: &[u8], phys: u64) -> Option<u32> {
    let mut levels = [ROOT; DEPTH];
    let mut depth = 0usize;
    let mut found: Option<(u32, usize, usize)> = None;
    walk(b, |item| {
        match item {
            Item::Begin => {
                if depth >= DEPTH {
                    return false;
                }
                let parent = if depth > 0 { levels[depth - 1].parent } else { 0 };
                levels[depth] = Level { parent, ..ROOT };
                depth += 1;
            }
            Item::Prop(name, at, len) => {
                let Some(l) = depth.checked_sub(1).map(|d| &mut levels[d]) else { return false };
                match name {
                    b"#address-cells" if len == 4 => l.ac = be32(b, at).unwrap_or(2).min(4),
                    b"#size-cells" if len == 4 => l.sc = be32(b, at).unwrap_or(1).min(4),
                    b"ranges" => l.ranges = Some((at, len)),
                    b"interrupt-parent" if len == 4 => l.parent = be32(b, at).unwrap_or(0),
                    b"reg" => l.reg = Some((at, len)),
                    b"interrupts" => l.irqs = Some((at, len, false)),
                    b"interrupts-extended" if l.irqs.is_none() => l.irqs = Some((at, len, true)),
                    _ => {}
                }
            }
            Item::End => {
                let Some(d) = depth.checked_sub(1) else { return false };
                let node = levels[d];
                depth = d;
                if d == 0 {
                    return false;
                }
                if let (Some((reg, _)), Some((at, len, ext))) = (node.reg, node.irqs)
                    && let Some(addr) = cells(b, reg, levels[d - 1].ac)
                    && translate(b, &levels[..d], addr) == Some(phys)
                {
                    found = Some(if ext { (be32(b, at).unwrap_or(0), at + 4, len.saturating_sub(4)) } else { (node.parent, at, len) });
                    return false;
                }
            }
        }
        true
    })?;
    let (phandle, at, len) = found?;
    let (gic, n) = controller(b, phandle)?;
    if !gic || n != 3 || len < 12 {
        return None;
    }
    let (kind, line) = (be32(b, at)?, be32(b, at + 4)?);
    match kind {
        0 if line < 988 => Some(32 + line),
        1 if line < 16 => Some(16 + line),
        _ => None,
    }
}

fn controller(b: &[u8], phandle: u32) -> Option<(bool, u32)> {
    if phandle == 0 {
        return None;
    }
    let mut depth = 0usize;
    let mut stack = [(false, false, 0u32); DEPTH];
    let mut result = None;
    walk(b, |item| {
        match item {
            Item::Begin => {
                if depth >= DEPTH {
                    return false;
                }
                stack[depth] = (false, false, 0);
                depth += 1;
            }
            Item::Prop(name, at, len) => {
                let Some(s) = depth.checked_sub(1).map(|d| &mut stack[d]) else { return false };
                match name {
                    b"phandle" | b"linux,phandle" if len == 4 => s.0 |= be32(b, at) == Some(phandle),
                    b"compatible" => s.1 = b.get(at..at + len).is_some_and(|v| v.split(|&c| c == 0).any(|c| c.starts_with(b"arm,") && c.windows(3).any(|w| w == b"gic"))),
                    b"#interrupt-cells" if len == 4 => s.2 = be32(b, at).unwrap_or(0),
                    _ => {}
                }
            }
            Item::End => {
                let Some(d) = depth.checked_sub(1) else { return false };
                depth = d;
                if stack[d].0 {
                    result = Some((stack[d].1, stack[d].2));
                    return false;
                }
            }
        }
        true
    })?;
    result
}

pub fn find(want: impl Fn(&[u8]) -> bool) -> Option<(&'static [u8], u64)> {
    find_in(blob()?, want)
}

pub(crate) fn find_in(b: &[u8], want: impl Fn(&[u8]) -> bool) -> Option<(&[u8], u64)> {
    let mut levels = [ROOT; DEPTH];
    let mut names: [Option<&[u8]>; DEPTH] = [None; DEPTH];
    let mut off = [false; DEPTH];
    let mut depth = 0usize;
    let mut found = None;
    walk(b, |item| {
        match item {
            Item::Begin => {
                if depth >= DEPTH {
                    return false;
                }
                levels[depth] = ROOT;
                names[depth] = None;
                off[depth] = false;
                depth += 1;
            }
            Item::Prop(name, at, len) => {
                let Some(d) = depth.checked_sub(1) else { return false };
                let value = b.get(at..at + len).unwrap_or(&[]);
                match name {
                    b"#address-cells" if len == 4 => levels[d].ac = be32(b, at).unwrap_or(2).min(4),
                    b"#size-cells" if len == 4 => levels[d].sc = be32(b, at).unwrap_or(1).min(4),
                    b"ranges" => levels[d].ranges = Some((at, len)),
                    b"reg" => levels[d].reg = Some((at, len)),
                    b"status" => off[d] = !(value.starts_with(b"okay") || value.starts_with(b"ok\0")),
                    b"compatible" => names[d] = value.split(|&c| c == 0).find(|c| !c.is_empty() && want(c)),
                    _ => {}
                }
            }
            Item::End => {
                let Some(d) = depth.checked_sub(1) else { return false };
                depth = d;
                if d == 0 {
                    return false;
                }
                if let (Some(name), Some((reg, _)), false) = (names[d], levels[d].reg, off[d])
                    && let Some(addr) = cells(b, reg, levels[d - 1].ac)
                    && let Some(phys) = translate(b, &levels[..d], addr)
                {
                    found = Some((name, phys));
                    return false;
                }
            }
        }
        true
    })?;
    found
}
