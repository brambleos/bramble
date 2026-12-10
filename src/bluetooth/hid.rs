use alloc::vec::Vec;

use crate::usb::hid::{Mouse, parse_mouse};

pub const BOOT_KEYBOARD_ID: u8 = 1;
pub const BOOT_MOUSE_ID: u8 = 2;
pub const DATA_INPUT: u8 = 0xA1;
pub const SET_PROTOCOL_BOOT: u8 = 0x70;
pub const CONTROL_UNPLUG: u8 = 0x15;

const PAGE_DESKTOP: u32 = 0x01;
const PAGE_KEYS: u32 = 0x07;
const USAGE_KEYBOARD: u32 = 0x06;
const USAGE_KEYPAD: u32 = 0x07;
const STACK: usize = 4;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Report {
    Keys([u8; 8]),
    Mouse(u8, i32, i32, i32),
}

#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct Keyboard {
    pub id: u8,
    pub mods: Option<u16>,
    pub array: Option<(u16, u8, u8, u16)>,
    pub bitmap: Option<(u16, u16, u16)>,
}

#[derive(Clone, Copy, Default)]
struct Globals {
    page: u32,
    size: u32,
    count: u32,
    id: u8,
}

pub fn parse_keyboard(desc: &[u8]) -> Option<Keyboard> {
    let mut g = Globals::default();
    let mut stack = [Globals::default(); STACK];
    let mut depth = 0usize;
    let mut usage: Option<u32> = None;
    let (mut umin, mut umax) = (None::<u32>, None::<u32>);
    let mut offsets: Vec<(u8, u32)> = Vec::new();
    let mut level = 0u32;
    let mut kb_level: Option<u32> = None;
    let mut kb = Keyboard::default();
    let mut found: Option<u8> = None;
    let mut done = false;
    let mut at = 0usize;
    while at < desc.len() {
        let prefix = desc[at];
        if prefix == 0xFE {
            at += 3 + *desc.get(at + 1)? as usize;
            continue;
        }
        let size = [0usize, 1, 2, 4][(prefix & 3) as usize];
        let data = desc.get(at + 1..at + 1 + size)?;
        at += 1 + size;
        let raw = data.iter().enumerate().fold(0u32, |r, (i, &b)| r | (b as u32) << (8 * i));
        let full = |u: u32, page: u32| if size == 4 || u >> 16 != 0 { u } else { page << 16 | u };
        match ((prefix >> 2) & 3, prefix >> 4) {
            (0, 0x8) => {
                let slot = match offsets.iter().position(|(id, _)| *id == g.id) {
                    Some(i) => i,
                    None => {
                        offsets.push((g.id, 0));
                        offsets.len() - 1
                    }
                };
                let start = offsets[slot].1;
                offsets[slot].1 = start.checked_add(g.size.checked_mul(g.count)?)?;
                let constant = raw & 1 != 0;
                let variable = raw & 2 != 0;
                let page = umin.or(usage).map_or(g.page, |u| u >> 16);
                if kb_level.is_some() && !done && !constant && page == PAGE_KEYS && found.is_none_or(|id| id == g.id) && start + g.size * g.count < 0xFFFF {
                    let lo = umin.map_or(0, |u| u & 0xFFFF);
                    let hi = umax.map_or(lo, |u| u & 0xFFFF);
                    if variable && g.size == 1 && lo == 0xE0 && hi >= 0xE7 && kb.mods.is_none() {
                        kb.mods = Some(start as u16);
                        found = Some(g.id);
                    } else if variable && g.size == 1 && hi > lo && lo < 0xE0 && kb.bitmap.is_none() {
                        kb.bitmap = Some((start as u16, lo as u16, (hi - lo + 1).min(g.count) as u16));
                        found = Some(g.id);
                    } else if !variable && (1..=16).contains(&g.size) && kb.array.is_none() {
                        kb.array = Some((start as u16, g.size as u8, g.count.min(32) as u8, lo as u16));
                        found = Some(g.id);
                    }
                }
                usage = None;
                umin = None;
                umax = None;
            }
            (0, 0xA) => {
                level += 1;
                let u = usage.unwrap_or(0);
                if kb_level.is_none() && !done && raw == 1 && (u == PAGE_DESKTOP << 16 | USAGE_KEYBOARD || u == PAGE_DESKTOP << 16 | USAGE_KEYPAD) {
                    kb_level = Some(level);
                }
                usage = None;
                umin = None;
                umax = None;
            }
            (0, 0xC) => {
                if kb_level == Some(level) {
                    kb_level = None;
                    done = found.is_some();
                }
                level = level.saturating_sub(1);
                usage = None;
            }
            (0, _) => {
                usage = None;
                umin = None;
                umax = None;
            }
            (1, 0x0) => g.page = raw,
            (1, 0x7) => g.size = raw,
            (1, 0x8) => g.id = raw as u8,
            (1, 0x9) => g.count = raw,
            (1, 0xA) => {
                if depth < STACK {
                    stack[depth] = g;
                    depth += 1;
                }
            }
            (1, 0xB) => {
                if depth > 0 {
                    depth -= 1;
                    g = stack[depth];
                }
            }
            (2, 0x0) => {
                if usage.is_none() {
                    usage = Some(full(raw, g.page));
                }
            }
            (2, 0x1) => umin = Some(full(raw, g.page)),
            (2, 0x2) => umax = Some(full(raw, g.page)),
            _ => {}
        }
    }
    let id = found?;
    let with_id = offsets.len() > 1 || offsets.iter().any(|(i, _)| *i != 0);
    kb.id = if with_id { id } else { 0 };
    (kb.array.is_some() || kb.bitmap.is_some()).then_some(kb)
}

fn bit(data: &[u8], at: usize) -> bool {
    data.get(at / 8).is_some_and(|b| b >> (at % 8) & 1 != 0)
}

fn field(data: &[u8], at: usize, size: usize) -> Option<u32> {
    if at + size > data.len() * 8 {
        return None;
    }
    Some((0..size).fold(0u32, |v, i| v | (bit(data, at + i) as u32) << i))
}

impl Keyboard {
    pub fn read(&self, report: &[u8]) -> Option<[u8; 8]> {
        let data = if self.id != 0 {
            if report.first() != Some(&self.id) {
                return None;
            }
            &report[1..]
        } else {
            report
        };
        let mut out = [0u8; 8];
        let mut n = 2;
        if let Some(m) = self.mods {
            out[0] = field(data, m as usize, 8)? as u8;
        }
        let mut push = |usage: u32, out: &mut [u8; 8]| {
            if (0xE0..=0xE7).contains(&usage) {
                out[0] |= 1 << (usage - 0xE0);
            } else if usage == 1 {
                out[2..].fill(1);
                n = 8;
            } else if (4..=0xFF).contains(&usage) && n < 8 && !out[2..n].contains(&(usage as u8)) {
                out[n] = usage as u8;
                n += 1;
            }
        };
        if let Some((at, size, count, base)) = self.array {
            for i in 0..count as usize {
                let v = field(data, at as usize + i * size as usize, size as usize)?;
                if v != 0 {
                    push(v + base as u32, &mut out);
                }
            }
        }
        if let Some((at, first, count)) = self.bitmap {
            for i in 0..count as usize {
                if bit(data, at as usize + i) {
                    push(first as u32 + i as u32, &mut out);
                }
            }
        }
        Some(out)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct Decoder {
    pub keyboard: Option<Keyboard>,
    pub mouse: Option<Mouse>,
}

impl Decoder {
    pub fn new(map: &[u8]) -> Decoder {
        Decoder { keyboard: parse_keyboard(map), mouse: parse_mouse(map) }
    }

    pub fn decode(&self, report: &[u8]) -> Option<Report> {
        if let Some(k) = self.keyboard
            && let Some(keys) = k.read(report)
        {
            return Some(Report::Keys(keys));
        }
        let (b, x, y, w) = self.mouse?.read(report)?;
        Some(Report::Mouse(b, x, y, w))
    }

    pub fn decode_with_id(&self, id: u8, value: &[u8]) -> Option<Report> {
        if id == 0 {
            return self.decode(value);
        }
        let mut r = Vec::with_capacity(1 + value.len());
        r.push(id);
        r.extend_from_slice(value);
        self.decode(&r)
    }
}

pub fn boot(packet: &[u8]) -> Option<Report> {
    if packet.first() != Some(&DATA_INPUT) {
        return None;
    }
    let r = packet.get(2..)?;
    match *packet.get(1)? {
        BOOT_KEYBOARD_ID if r.len() >= 3 => {
            let mut k = [0u8; 8];
            k[..r.len().min(8)].copy_from_slice(&r[..r.len().min(8)]);
            Some(Report::Keys(k))
        }
        BOOT_MOUSE_ID if r.len() >= 3 => Some(Report::Mouse(r[0], r[1] as i8 as i32, r[2] as i8 as i32, r.get(3).map_or(0, |&w| w as i8 as i32))),
        _ => None,
    }
}

pub fn key_changes(old: &[u8; 8], new: &[u8; 8]) -> Vec<(u8, bool)> {
    if new[2..].contains(&1) {
        return Vec::new();
    }
    let mut out = Vec::new();
    for &k in &old[2..] {
        if k >= 4 && !new[2..].contains(&k) {
            out.push((k, false));
        }
    }
    for &k in &new[2..] {
        if k >= 4 && !old[2..].contains(&k) {
            out.push((k, true));
        }
    }
    out
}
