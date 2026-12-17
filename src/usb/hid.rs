const PAGE_DESKTOP: u32 = 0x01;
const PAGE_BUTTON: u32 = 0x09;
const USAGE_MOUSE: u32 = 0x02;
const USAGE_POINTER: u32 = 0x01;
const USAGE_X: u32 = 0x30;
const USAGE_Y: u32 = 0x31;
const USAGE_WHEEL: u32 = 0x38;
const MAX_USAGES: usize = 16;
const MAX_IDS: usize = 16;
const STACK: usize = 4;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Field {
    pub bit: u16,
    pub size: u8,
    pub signed: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Mouse {
    pub id: u8,
    pub buttons: Option<(u16, u8)>,
    pub x: Field,
    pub y: Field,
    pub wheel: Option<Field>,
    /// True when the descriptor carries absolute positions (a tablet):
    /// `read` then returns positions in the device's logical range, not
    /// deltas, and the USB layer converts them against its last reading.
    pub absolute: bool,
}

#[derive(Clone, Copy, Default)]
struct Globals {
    page: u32,
    min: i32,
    size: u32,
    count: u32,
    id: u8,
}

#[derive(Default)]
struct Found {
    buttons: Option<(u16, u8)>,
    x: Option<Field>,
    y: Option<Field>,
    wheel: Option<Field>,
}

pub fn parse_mouse(desc: &[u8]) -> Option<Mouse> {
    let mut g = Globals::default();
    let mut stack = [Globals::default(); STACK];
    let mut depth_stack = 0usize;
    let mut usages = [0u32; MAX_USAGES];
    let mut n_usages = 0usize;
    let (mut umin, mut umax) = (None::<u32>, None::<u32>);
    let mut offsets = [(0u8, 0u32); MAX_IDS];
    let mut n_ids = 0usize;
    let mut level = 0u32;
    let mut mouse_level: Option<u32> = None;
    let mut done_mouse = false;
    let mut found = Found::default();
    let mut x_relative = true;
    let mut found_id: Option<u8> = None;
    let mut at = 0usize;
    while at < desc.len() {
        let prefix = desc[at];
        if prefix == 0xFE {
            let len = *desc.get(at + 1)? as usize;
            at += 3 + len;
            continue;
        }
        let size = [0usize, 1, 2, 4][(prefix & 3) as usize];
        let data = desc.get(at + 1..at + 1 + size)?;
        at += 1 + size;
        let mut raw = 0u32;
        for (i, &b) in data.iter().enumerate() {
            raw |= (b as u32) << (8 * i);
        }
        let signed = match size {
            1 => raw as u8 as i8 as i32,
            2 => raw as u16 as i16 as i32,
            _ => raw as i32,
        };
        let kind = (prefix >> 2) & 3;
        let tag = prefix >> 4;
        match (kind, tag) {
            (0, 0x8) => {
                let constant = raw & 1 != 0;
                let variable = raw & 2 != 0;
                let relative = raw & 4 != 0;
                let slot = match offsets[..n_ids].iter().position(|(id, _)| *id == g.id) {
                    Some(i) => i,
                    None if n_ids < MAX_IDS => {
                        offsets[n_ids] = (g.id, 0);
                        n_ids += 1;
                        n_ids - 1
                    }
                    None => return None,
                };
                let start = offsets[slot].1;
                let total = g.size.checked_mul(g.count)?;
                offsets[slot].1 = start.checked_add(total)?;
                if mouse_level.is_some() && !constant && variable && found_id.is_none_or(|id| id == g.id) {
                    for i in 0..g.count {
                        let usage = if n_usages > 0 {
                            usages[(i as usize).min(n_usages - 1)]
                        } else if let (Some(lo), Some(hi)) = (umin, umax) {
                            let u = lo + i;
                            if u > hi {
                                continue;
                            }
                            u
                        } else {
                            continue;
                        };
                        let usage = if usage >> 16 == 0 { g.page << 16 | usage } else { usage };
                        let bit = start + i * g.size;
                        if bit + g.size > 0xFFFF || g.size == 0 || g.size > 32 {
                            continue;
                        }
                        let field = Field { bit: bit as u16, size: g.size as u8, signed: g.min < 0 };
                        let mut took = true;
                        match (usage >> 16, usage & 0xFFFF) {
                            (PAGE_BUTTON, b) if (1..=8).contains(&b) && g.size == 1 => {
                                if b == 1 {
                                    found.buttons = Some((bit as u16, 1));
                                } else if let Some((first, n)) = &mut found.buttons
                                    && bit as u16 == *first + (b as u16 - 1)
                                {
                                    *n = (*n).max(b as u8);
                                } else {
                                    took = false;
                                }
                            }
                            // X and Y are accepted absolute as well (a
                            // tablet): the caller gets the flag and turns
                            // the positions into deltas. The wheel stays
                            // relative-only.
                            (PAGE_DESKTOP, USAGE_X) if found.x.is_none() => {
                                found.x = Some(field);
                                x_relative = relative;
                            }
                            (PAGE_DESKTOP, USAGE_Y) if found.y.is_none() => found.y = Some(field),
                            (PAGE_DESKTOP, USAGE_WHEEL) if relative && found.wheel.is_none() => found.wheel = Some(field),
                            _ => took = false,
                        }
                        if took {
                            found_id = Some(g.id);
                        }
                    }
                }
                n_usages = 0;
                umin = None;
                umax = None;
            }
            (0, 0xA) => {
                level += 1;
                let usage = if n_usages > 0 { usages[0] } else { 0 };
                let usage = if usage >> 16 == 0 { g.page << 16 | usage } else { usage };
                if mouse_level.is_none() && !done_mouse && raw == 1 && (usage == PAGE_DESKTOP << 16 | USAGE_MOUSE || usage == PAGE_DESKTOP << 16 | USAGE_POINTER) {
                    mouse_level = Some(level);
                }
                n_usages = 0;
                umin = None;
                umax = None;
            }
            (0, 0xC) => {
                if mouse_level == Some(level) {
                    mouse_level = None;
                    if found.x.is_some() && found.y.is_some() {
                        done_mouse = true;
                    }
                }
                level = level.saturating_sub(1);
                n_usages = 0;
                umin = None;
                umax = None;
            }
            (0, _) => {
                n_usages = 0;
                umin = None;
                umax = None;
            }
            (1, 0x0) => g.page = raw,
            (1, 0x1) => g.min = signed,
            (1, 0x7) => g.size = raw,
            (1, 0x8) => g.id = raw as u8,
            (1, 0x9) => g.count = raw,
            (1, 0xA) => {
                if depth_stack < STACK {
                    stack[depth_stack] = g;
                    depth_stack += 1;
                }
            }
            (1, 0xB) => {
                if depth_stack > 0 {
                    depth_stack -= 1;
                    g = stack[depth_stack];
                }
            }
            (1, _) => {}
            (2, 0x0) => {
                if n_usages < MAX_USAGES {
                    usages[n_usages] = if size == 4 { raw } else { raw & 0xFFFF };
                    n_usages += 1;
                }
            }
            (2, 0x1) => umin = Some(raw),
            (2, 0x2) => umax = Some(raw),
            _ => {}
        }
    }
    let id = found_id?;
    let (x, y) = (found.x?, found.y?);
    let with_id = n_ids > 1 || offsets[..n_ids].iter().any(|(i, _)| *i != 0);
    Some(Mouse { id: if with_id { id } else { 0 }, buttons: found.buttons, x, y, wheel: found.wheel, absolute: !x_relative })
}

fn bits(data: &[u8], f: Field) -> Option<i32> {
    let end = f.bit as usize + f.size as usize;
    if end > data.len() * 8 {
        return None;
    }
    let mut v: u64 = 0;
    for i in 0..f.size as usize {
        let b = f.bit as usize + i;
        if data[b / 8] >> (b % 8) & 1 != 0 {
            v |= 1 << i;
        }
    }
    if f.signed && f.size < 64 && v >> (f.size - 1) & 1 != 0 {
        v |= !0u64 << f.size;
    }
    Some(if f.signed { v as i64 as i32 } else { v.min(i32::MAX as u64) as i32 })
}

impl Mouse {
    pub fn read(&self, report: &[u8]) -> Option<(u8, i32, i32, i32)> {
        let data = if self.id != 0 {
            if report.first() != Some(&self.id) {
                return None;
            }
            &report[1..]
        } else {
            report
        };
        let mut buttons = 0u8;
        if let Some((first, n)) = self.buttons {
            for i in 0..n.min(8) {
                if bits(data, Field { bit: first + i as u16, size: 1, signed: false })? != 0 {
                    buttons |= 1 << i;
                }
            }
        }
        let x = bits(data, self.x)?;
        let y = bits(data, self.y)?;
        let wheel = self.wheel.and_then(|w| bits(data, w)).unwrap_or(0);
        Some((buttons, x, y, wheel))
    }
}
