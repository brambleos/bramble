use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};

use crate::framebuffer::Framebuffer;
use crate::mmio::Mmio;
use crate::sync::SpinLock;
use crate::timer;

static FB: SpinLock<Option<Framebuffer>> = SpinLock::new(None);
static TEST_BUFFER: SpinLock<usize> = SpinLock::new(0);
static ENGINE: SpinLock<Option<Engine>> = SpinLock::new(None);
static REASON: SpinLock<&'static str> = SpinLock::new("the desktop has not started");
static MADE: AtomicU64 = AtomicU64::new(0);

const END: u32 = 1 << 31;
const VALID: u32 = 1 << 30;
const CONTEXT: u32 = 0xC0C0_C0C0;
const UNITY: u32 = 1 << 4;
const RGBA8888: u32 = 7;
const ORDER_ABGR: u32 = 3 << 13;
const EXPAND_ROUND: u32 = 3 << 11;
const PLANE_WORDS: u32 = 7 << 24;
const ALPHA_FIXED: u32 = 1 << 30;
const ALPHA_PREMULT: u32 = 1 << 29;
const AREA_WORDS: usize = 320;
const AREAS: usize = 3;
const AREA_GAP: usize = 64;
const FIRMWARE_MAX: usize = 128;
const UNITY6: u32 = 1 << 15;
const PLANE6_WORDS: u32 = 8 << 24;
const ORDER6_ARGB: u32 = 2 << 13;
const UPM_UNIT: u32 = 256;
const UPM_FIRST: u32 = 256;
const UPM_END: u32 = 1024;
const HANDLE_FIRST: u32 = 16;
pub const MAX_PLANES: usize = 16;
const LATCH_US: u64 = 100_000;
const WALK_MAX: usize = 512;
const TEST_SIZE: u32 = 256;

#[derive(Clone, Copy, PartialEq)]
enum Gen {
    Four,
    Six,
}

#[derive(Clone, Copy)]
enum Io {
    #[cfg_attr(any(feature = "gpu-sim", not(any(feature = "pi3", feature = "pi5"))), allow(dead_code))]
    Mmio(Mmio),
    #[cfg(feature = "gpu-sim")]
    Sim,
}

impl Io {
    fn read(&self, offset: usize) -> u32 {
        match self {
            Io::Mmio(m) => m.read(offset),
            #[cfg(feature = "gpu-sim")]
            Io::Sim => sim::read(offset),
        }
    }

    fn write(&self, offset: usize, value: u32) {
        match self {
            Io::Mmio(m) => m.write(offset, value),
            #[cfg(feature = "gpu-sim")]
            Io::Sim => sim::write(offset, value),
        }
    }
}

struct Hvs {
    regs: Io,
    base: usize,
    kind: Gen,
}

pub fn init(fb: Option<Framebuffer>) {
    *FB.lock() = fb;
}

#[cfg(all(feature = "pi3", not(feature = "gpu-sim")))]
fn hvs() -> Option<Hvs> {
    Some(Hvs { regs: Io::Mmio(unsafe { Mmio::new(0x3F40_0000) }), base: 0x3F40_0000, kind: Gen::Four })
}

#[cfg(all(feature = "pi5", not(feature = "gpu-sim")))]
fn hvs() -> Option<Hvs> {
    Some(Hvs { regs: Io::Mmio(unsafe { Mmio::new(0x10_7C58_0000) }), base: 0x10_7C58_0000, kind: Gen::Six })
}

#[cfg(feature = "gpu-sim")]
fn hvs() -> Option<Hvs> {
    let fb = (*FB.lock())?;
    sim::ensure(&fb).then_some(Hvs { regs: Io::Sim, base: 0, kind: Gen::Four })
}

#[cfg(not(any(feature = "pi3", feature = "pi5", feature = "gpu-sim")))]
fn hvs() -> Option<Hvs> {
    None
}

struct Channel {
    on: bool,
    running: bool,
    width: u32,
    height: u32,
    line: u32,
    list: usize,
}

impl Hvs {
    fn six_d(&self) -> bool {
        self.regs.read(0) & 0xFF == 0x54
    }

    fn disp(&self, x: usize, field: usize) -> u32 {
        self.regs.read(self.disp_offset(x, field))
    }

    fn list_base(&self) -> usize {
        match self.kind {
            Gen::Four => 0x2000,
            Gen::Six => 0x4000,
        }
    }

    fn list_words(&self) -> usize {
        match self.kind {
            Gen::Four => 0x4000 / 4,
            Gen::Six => (self.regs.read(0x4) as usize).clamp(64, (0x1A000 - 0x4000) / 4),
        }
    }

    fn word(&self, at: usize) -> u32 {
        self.regs.read(self.list_base() + 4 * at)
    }

    fn set_word(&self, at: usize, value: u32) {
        self.regs.write(self.list_base() + 4 * at, value)
    }

    fn running(&self) -> bool {
        match self.kind {
            Gen::Four => self.regs.read(0) & (1 << 31) != 0,
            Gen::Six => self.regs.read(0x20) & (1 << 31) != 0,
        }
    }

    fn channel(&self, x: usize) -> Channel {
        match self.kind {
            Gen::Four => {
                let ctrl = self.regs.read(0x40 + 0x10 * x);
                let stat = self.regs.read(0x48 + 0x10 * x);
                Channel {
                    on: ctrl & (1 << 31) != 0,
                    running: stat >> 30 == 2,
                    width: (ctrl >> 12) & 0xFFF,
                    height: ctrl & 0xFFF,
                    line: stat & 0xFFF,
                    list: self.regs.read(0x20 + 4 * x) as usize,
                }
            }
            Gen::Six => {
                let ctrl = self.disp(x, 0);
                let stat = self.disp(x, 5);
                Channel {
                    on: ctrl & (1 << 31) != 0,
                    running: (stat >> 13) & 3 == 2,
                    width: ((ctrl >> 16) & 0x1FFF) + 1,
                    height: (ctrl & 0x1FFF) + 1,
                    line: stat & 0x1FFF,
                    list: (self.disp(x, 3) & 0xFFF) as usize,
                }
            }
        }
    }

    fn active_list(&self, x: usize) -> usize {
        match self.kind {
            Gen::Four => self.regs.read(0x30 + 4 * x) as usize,
            Gen::Six => (self.disp(x, 6) & 0xFFF) as usize,
        }
    }

    fn disp_offset(&self, x: usize, field: usize) -> usize {
        if self.six_d() {
            0x100 + 0x40 * x + [0x0, 0x4, 0x8, 0x10, 0x14, 0x18, 0x1C, 0x20][field]
        } else {
            0x30 + 0x20 * x + 4 * field
        }
    }

    fn list(&self, x: usize) -> u32 {
        match self.kind {
            Gen::Four => self.regs.read(0x20 + 4 * x),
            Gen::Six => self.disp(x, 3) & 0xFFF,
        }
    }

    fn set_list(&self, x: usize, at: u32) {
        match self.kind {
            Gen::Four => self.regs.write(0x20 + 4 * x, at),
            Gen::Six => self.regs.write(self.disp_offset(x, 3), at & 0xFFF),
        }
    }

    fn clear_underflow(&self, x: usize) {
        if self.kind == Gen::Four {
            self.regs.write(0x4, 1 << (9 + 8 * x));
        }
    }

    fn busy(&self) -> Vec<(usize, usize)> {
        let mut out = Vec::new();
        for x in 0..3 {
            if !self.channel(x).on {
                continue;
            }
            for start in [self.active_list(x), self.list(x) as usize] {
                let span = self.entries(start).last().map_or(0, |&(at, n)| at + n - start);
                out.push((start, span + 1));
            }
        }
        out
    }

    fn free_areas(&self) -> Option<[usize; AREAS]> {
        let busy = self.busy();
        let need = AREAS * AREA_WORDS;
        let mut at = self.list_words().checked_sub(need)?;
        loop {
            if busy.iter().all(|&(s, n)| at + need + AREA_GAP <= s || at >= s + n + AREA_GAP) {
                return Some(core::array::from_fn(|i| at + i * AREA_WORDS));
            }
            at = at.checked_sub(AREA_GAP)?;
        }
    }

    fn frames(&self, x: usize) -> u32 {
        match self.kind {
            Gen::Four => match x {
                0 => (self.regs.read(0x58) >> 18) & 0x3F,
                1 => (self.regs.read(0x58) >> 12) & 0x3F,
                _ => (self.regs.read(0x68) >> 12) & 0x3F,
            },
            Gen::Six => (self.disp(x, 5) >> 16) & 0x3F,
        }
    }

    fn underflow(&self, x: usize) -> bool {
        self.kind == Gen::Four && self.regs.read(0x4) & (1 << (9 + 8 * x)) != 0
    }

    fn entries(&self, start: usize) -> Vec<(usize, usize)> {
        let mut out = Vec::new();
        let (mut at, limit) = (start, self.list_words());
        while at < limit && out.len() < WALK_MAX {
            let ctl = self.word(at);
            if ctl & END != 0 {
                break;
            }
            let size = ((ctl >> 24) & 0x3F) as usize;
            if size == 0 {
                break;
            }
            out.push((at, size));
            at += size;
        }
        out
    }

    fn describe(&self, at: usize, size: usize) -> String {
        let w: Vec<u32> = (0..size).map(|i| self.word(at + i)).collect();
        let ctl = w[0];
        if ctl & VALID == 0 {
            return format!("word {at}: not valid, {size} words");
        }
        match self.kind {
            Gen::Four => {
                let unity = ctl & (1 << 4) != 0;
                let pos0 = w.get(1).copied().unwrap_or(0);
                let pos2 = w.get(if unity { 2 } else { 3 }).copied().unwrap_or(0);
                let ptr = w.get(if unity { 4 } else { 5 }).copied().unwrap_or(0);
                let pitch = w.get(if unity { 6 } else { 7 }).copied().unwrap_or(0) & 0xFFFF;
                format!(
                    "word {at}: {} order {} at {},{} size {}x{} {}pointer 0x{ptr:08X} pitch {pitch} alpha {} {}{}",
                    format_name(ctl & 0xF),
                    (ctl >> 13) & 3,
                    pos0 & 0xFFF,
                    (pos0 >> 12) & 0xFFF,
                    pos2 & 0xFFF,
                    (pos2 >> 16) & 0xFFF,
                    if unity { "" } else { "scaled " },
                    pos0 >> 24,
                    ["pipeline", "fixed", "fixed nonzero", "fixed over 7"][(pos2 >> 30) as usize],
                    if pos2 & (1 << 29) != 0 { " premultiplied" } else { "" },
                )
            }
            Gen::Six => {
                let unity = ctl & (1 << 15) != 0;
                let pos0 = w.get(1).copied().unwrap_or(0);
                let pos2 = w.get(if unity { 3 } else { 4 }).copied().unwrap_or(0);
                let p = if unity { 5 } else { 6 };
                let (hi, lo, pitch) = (w.get(p).copied().unwrap_or(0), w.get(p + 1).copied().unwrap_or(0), w.get(p + 2).copied().unwrap_or(0));
                format!(
                    "word {at}: {} order {} at {},{} size {}x{} {}pointer 0x{:02X}_{lo:08X} pitch {} upm {} handle {} words {}",
                    format_name(ctl & 0x1F),
                    (ctl >> 13) & 3,
                    pos0 & 0x1FFF,
                    (pos0 >> 16) & 0x1FFF,
                    (pos2 & 0x1FFF) + 1,
                    ((pos2 >> 16) & 0x1FFF) + 1,
                    if unity { "" } else { "scaled " },
                    hi & 0xFF,
                    pitch & 0x1FFFF,
                    (hi >> 16) & 0x1FFF,
                    (hi >> 10) & 0x1F,
                    w.iter().map(|v| format!("{v:08X}")).collect::<Vec<_>>().join(" "),
                )
            }
        }
    }
}

fn format_name(f: u32) -> &'static str {
    match f {
        0 => "RGB332",
        1 => "RGBA4444",
        2 => "RGB555",
        3 => "RGBA5551",
        4 => "RGB565",
        5 => "RGB888",
        6 => "RGBA6666",
        7 => "RGBA8888",
        8..=12 => "YUV",
        13 => "palette",
        16 => "RGBA1010102",
        _ => "other",
    }
}

#[cfg(not(feature = "gpu-sim"))]
impl Hvs {
    fn shows(&self, at: usize, ctl: u32, bus: u32) -> bool {
        match self.kind {
            Gen::Four => {
                let ptr = self.word(at + if ctl & UNITY != 0 { 4 } else { 5 });
                ptr & 0x3FFF_FFFF == bus & 0x3FFF_FFFF
            }
            Gen::Six => {
                let p = at + if ctl & UNITY6 != 0 { 5 } else { 6 };
                self.word(p) & 0xFF == 0 && self.word(p + 1) == bus
            }
        }
    }
}

#[cfg(not(feature = "gpu-sim"))]
pub fn output_of(fb: &Framebuffer) -> Option<(u32, u32)> {
    let h = hvs()?;
    if !h.running() {
        return None;
    }
    let limit = h.list_words();
    for x in 0..3 {
        let c = h.channel(x);
        if !(c.on && c.running) {
            continue;
        }
        let mut at = h.active_list(x);
        for _ in 0..WALK_MAX {
            if at >= limit {
                break;
            }
            let ctl = h.word(at);
            let size = ((ctl >> 24) & 0x3F) as usize;
            if ctl & END != 0 || size == 0 {
                break;
            }
            if ctl & VALID != 0 && h.shows(at, ctl, fb.bus) {
                return Some((c.width, c.height));
            }
            at += size;
        }
    }
    None
}

#[cfg(feature = "gpu-sim")]
pub fn output_of(_fb: &Framebuffer) -> Option<(u32, u32)> {
    None
}

/// The display engine by name, or None on a board Bramble composites on the CPU.
pub fn engine() -> Option<&'static str> {
    let h = hvs()?;
    Some(match h.kind {
        Gen::Four => "HVS (VideoCore IV)",
        Gen::Six => "HVS (BCM2712)",
    })
}

/// One line on who draws the desktop, for System Information.
pub fn compositing() -> String {
    match (engine(), active()) {
        (Some(name), true) => format!("by the display engine ({name})"),
        (Some(_), false) => format!("on the CPU: {}", *REASON.lock()),
        (None, _) => String::from("on the CPU; this board's display engine is not supported yet"),
    }
}

/// The framebuffer the firmware gave us.
pub fn framebuffer() -> Option<Framebuffer> {
    *FB.lock()
}

pub fn status(out: &mut String) -> bool {
    let Some(h) = hvs() else {
        out.push_str("gpu: this board's display engine is not supported yet; the desktop is composited on the CPU\n");
        return false;
    };
    let name = engine().unwrap_or("");
    out.push_str(&format!("gpu: {name} at 0x{:X}", h.base));
    if h.kind == Gen::Six {
        out.push_str(&format!(", version 0x{:02X}, list memory {} words", h.regs.read(0) & 0xFF, h.list_words()));
    }
    out.push('\n');
    if !h.running() {
        out.push_str("gpu: the display engine is not running (QEMU has none)\n");
        return false;
    }
    let before: Vec<u32> = (0..3).map(|x| h.frames(x)).collect();
    timer::delay_ms(100);
    let fb = *FB.lock();
    for (x, &was) in before.iter().enumerate() {
        let c = h.channel(x);
        if !c.on {
            out.push_str(&format!("channel {x}: off\n"));
            continue;
        }
        let frames = h.frames(x).wrapping_sub(was) & 0x3F;
        out.push_str(&format!(
            "channel {x}: {}x{} {} line {} list at word {} frames in 0.1 s: {frames}{}\n",
            c.width,
            c.height,
            if c.running { "running" } else { "stopped" },
            c.line,
            c.list,
            if h.underflow(x) { " underflow seen" } else { "" }
        ));
        let shown = h.active_list(x);
        if shown != c.list {
            out.push_str(&format!("  showing the list at word {shown}\n"));
        }
        for (at, size) in h.entries(shown) {
            out.push_str(&format!("  {}\n", h.describe(at, size)));
        }
    }
    if let Some(fb) = fb {
        out.push_str(&format!("framebuffer from the firmware: bus 0x{:08X} {}x{} pitch {}\n", fb.bus, fb.width, fb.height, fb.pitch));
    }
    #[cfg(not(feature = "wyse"))]
    if let Some(r) = crate::display::report() {
        out.push_str(&r.line());
        out.push('\n');
        out.push_str(&r.details());
    }
    if active() {
        out.push_str("desktop: composited by the display engine\n");
    } else {
        out.push_str(&format!("desktop: composited on the CPU: {}\n", *REASON.lock()));
    }
    true
}

#[cfg(not(feature = "qemu"))]
pub fn report() -> String {
    let mut out = String::new();
    status(&mut out);
    if let Some(h) = hvs()
        && h.kind == Gen::Six
    {
        out.push_str("registers:\n");
        for row in (0..0x200).step_by(0x20) {
            out.push_str(&format!("  {row:03X}:"));
            for i in 0..8 {
                out.push_str(&format!(" {:08X}", h.regs.read(row + 4 * i)));
            }
            out.push('\n');
        }
        let limit = h.list_words();
        for x in 0..3 {
            if !h.channel(x).on {
                continue;
            }
            let at = h.active_list(x);
            out.push_str(&format!("channel {x} list from word {at}:\n"));
            for row in (at..(at + 48).min(limit)).step_by(8) {
                out.push_str(&format!("  {row:4}:"));
                for k in row..(row + 8).min(limit) {
                    out.push_str(&format!(" {:08X}", h.word(k)));
                }
                out.push('\n');
            }
        }
    }
    out
}

pub fn test(out: &mut String, seconds: u64) -> bool {
    if active() {
        out.push_str("gpu: the desktop is using the display engine; run gpu off first\n");
        return false;
    }
    let mut e = match prepare() {
        Ok(e) => e,
        Err(why) => {
            out.push_str(&format!("gpu: {why}; nothing changed\n"));
            return false;
        }
    };
    let buffer = {
        let mut b = TEST_BUFFER.lock();
        if *b == 0 {
            *b = crate::dma::alloc((TEST_SIZE * TEST_SIZE * 4) as usize, 4096).unwrap_or(0);
        }
        *b
    };
    if buffer == 0 {
        out.push_str("gpu: no memory for the test plane\n");
        return false;
    }
    fill_test(buffer);
    clean(buffer, (TEST_SIZE * TEST_SIZE * 4) as usize);
    let (px, py) = ((e.width - TEST_SIZE as i32).max(0) / 2, (e.height - TEST_SIZE as i32).max(0) / 2);
    let plane = Plane { addr: buffer, stride: (TEST_SIZE * 4) as usize, x: px, y: py, w: TEST_SIZE as i32, h: TEST_SIZE as i32, opaque: false, alpha: 255 };
    let firmware = e.firmware_planes;
    let start = e.hvs.frames(e.channel);
    let shown = e.show(&[plane], None).and_then(|_| e.settle());
    timer::delay_ms(100);
    let moved = e.hvs.frames(e.channel).wrapping_sub(start) & 0x3F != 0;
    if shown.is_ok() {
        timer::delay_ms(seconds.saturating_mul(1000).saturating_sub(100));
    }
    let underflow = e.hvs.underflow(e.channel);
    let kept = e.hvs.list(e.channel) == e.current;
    let back = e.restore().is_ok() && e.hvs.list(e.channel) == e.firmware_list;
    match shown {
        Ok(()) => out.push_str(&format!(
            "gpu: showed a {TEST_SIZE}x{TEST_SIZE} plane at {px},{py} on channel {} for {seconds} s above the firmware's {firmware} plane(s) (lists at words {}, {} and {}){}{}; {}\n",
            e.channel,
            e.areas[0],
            e.areas[1],
            e.areas[2],
            if moved { "" } else { ", but the frame counter did not move" },
            if kept { "" } else { ", but the firmware changed the list meanwhile" },
            if underflow { "the display engine reported an underflow" } else { "no underflow" }
        )),
        Err(why) => out.push_str(&format!("gpu: {why}\n")),
    }
    out.push_str(if back { "gpu: the firmware's list is back\n" } else { "gpu: could not put the firmware's list back\n" });
    shown.is_ok() && back && !underflow
}

fn fill_test(buffer: usize) {
    let n = TEST_SIZE as i32;
    let px = buffer as *mut u32;
    for y in 0..n {
        for x in 0..n {
            let edge = x.min(y).min(n - 1 - x).min(n - 1 - y);
            let a: u32 = if edge < 8 { 255 } else { 176 };
            let r = (x * 255 / (n - 1)) as u32;
            let g = (y * 255 / (n - 1)) as u32;
            let b = 255 - r / 2;
            let pre = |c: u32| c * a / 255;
            unsafe { px.add((y * n + x) as usize).write_volatile((a << 24) | (pre(r) << 16) | (pre(g) << 8) | pre(b)) };
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
pub struct Plane {
    pub addr: usize,
    pub stride: usize,
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    pub opaque: bool,
    pub alpha: u8,
}

struct Engine {
    hvs: Hvs,
    channel: usize,
    width: i32,
    height: i32,
    firmware: Vec<u32>,
    firmware_planes: usize,
    firmware_list: u32,
    areas: [usize; AREAS],
    made: [u64; AREAS],
    cursors: [Option<Plane>; AREAS],
    floor: u64,
    pending: Option<u32>,
    since: u64,
    current: u32,
    alias: u32,
    cursor: Option<Plane>,
    last: Vec<Plane>,
    reserved: Vec<(u32, u32)>,
}

fn upm_units(pitch: u32) -> u32 {
    ((pitch + 62) / 32 * 32 * 2).div_ceil(UPM_UNIT)
}

impl Engine {
    fn settle(&mut self) -> Result<(), &'static str> {
        let Some(at) = self.pending else { return Ok(()) };
        #[cfg(feature = "gpu-sim")]
        sim::latch();
        let start = timer::now();
        while self.hvs.active_list(self.channel) as u32 != at {
            if timer::ticks_to_us(timer::now().saturating_sub(start)) > LATCH_US {
                return Err("the display engine did not take the new display list");
            }
            core::hint::spin_loop();
        }
        self.pending = None;
        Ok(())
    }

    fn encode(&self, p: &Plane, slot: usize, upm: &mut u32, out: &mut Vec<u32>) -> Result<(), &'static str> {
        let (x0, y0) = (p.x.max(0), p.y.max(0));
        let (x1, y1) = ((p.x + p.w).min(self.width), (p.y + p.h).min(self.height));
        if x1 <= x0 || y1 <= y0 || p.stride > 0xFFFF {
            return Ok(());
        }
        let addr = p.addr + (y0 - p.y) as usize * p.stride + (x0 - p.x) as usize * 4;
        let alpha = if p.opaque { ALPHA_FIXED } else { ALPHA_PREMULT };
        match self.hvs.kind {
            Gen::Four => out.extend_from_slice(&[
                VALID | PLANE_WORDS | ORDER_ABGR | EXPAND_ROUND | UNITY | RGBA8888,
                ((p.alpha as u32) << 24) | ((y0 as u32) << 12) | x0 as u32,
                alpha | (((y1 - y0) as u32) << 16) | (x1 - x0) as u32,
                CONTEXT,
                self.alias | (addr as u32 & 0x3FFF_FFFF),
                CONTEXT,
                p.stride as u32,
            ]),
            Gen::Six => {
                let pitch = p.stride as u32;
                let units = upm_units(pitch);
                let mut base = *upm;
                while let Some(&(b, n)) = self.reserved.iter().find(|&&(b, n)| base < b + n && b < base + units) {
                    base = b + n;
                }
                if base + units > UPM_END {
                    return Err("the display engine ran out of pixel memory");
                }
                *upm = base + units;
                let addr = addr as u64;
                out.extend_from_slice(&[
                    VALID | PLANE6_WORDS | UNITY6 | ORDER6_ARGB | RGBA8888,
                    ((y0 as u32) << 16) | x0 as u32,
                    alpha | ((p.alpha as u32 * 0xFFF / 255) << 4),
                    (((y1 - y0 - 1) as u32) << 16) | (x1 - x0 - 1) as u32,
                    CONTEXT,
                    ((addr >> 32) as u32 & 0xFF) | (base << 16) | ((HANDLE_FIRST + slot as u32) << 10),
                    addr as u32,
                    pitch,
                ]);
            }
        }
        Ok(())
    }

    fn latched(&mut self) -> bool {
        match self.pending {
            Some(at) if self.hvs.active_list(self.channel) as u32 == at => {
                self.pending = None;
                true
            }
            Some(_) => false,
            None => true,
        }
    }

    fn live(&self) -> u64 {
        let on = self.hvs.active_list(self.channel);
        self.areas.iter().position(|&a| a == on).map_or(self.floor, |i| self.made[i])
    }

    fn spare(&self) -> usize {
        let busy = [self.hvs.active_list(self.channel), self.hvs.list(self.channel) as usize];
        (0..AREAS).find(|&i| !busy.contains(&self.areas[i])).unwrap_or(0)
    }

    fn show(&mut self, planes: &[Plane], cursor: Option<Plane>) -> Result<u64, &'static str> {
        let covered = planes.iter().any(|p| p.opaque && p.alpha == 255 && p.x <= 0 && p.y <= 0 && p.x + p.w >= self.width && p.y + p.h >= self.height);
        let mut words = if covered { Vec::new() } else { self.firmware.clone() };
        let mut upm = UPM_FIRST;
        let room = if cursor.is_some() { MAX_PLANES - 1 } else { MAX_PLANES };
        for (slot, p) in planes.iter().take(room).enumerate() {
            self.encode(p, slot, &mut upm, &mut words)?;
        }
        if let Some(c) = cursor {
            self.encode(&c, planes.len().min(room), &mut upm, &mut words)?;
        }
        words.push(END);
        if words.len() > AREA_WORDS {
            return Err("the display list is too long");
        }
        if self.latched() {
            self.since = timer::now();
        }
        let i = self.spare();
        let area = self.areas[i];
        for (k, &w) in words.iter().enumerate() {
            self.hvs.set_word(area + k, w);
        }
        crate::cpu::dsb_sy();
        self.hvs.set_list(self.channel, area as u32);
        let seq = MADE.fetch_add(1, Ordering::AcqRel) + 1;
        self.made[i] = seq;
        self.cursors[i] = cursor;
        self.pending = Some(area as u32);
        self.current = area as u32;
        self.cursor = cursor;
        self.last = planes.to_vec();
        Ok(seq)
    }

    fn move_cursor(&mut self, p: &Plane) -> bool {
        if self.cursor == Some(*p) {
            return false;
        }
        let last = core::mem::take(&mut self.last);
        let shown = self.show(&last, Some(*p)).is_ok();
        if !shown {
            self.last = last;
        }
        shown
    }

    fn showing(&self, base: usize, len: usize) -> bool {
        let on = self.hvs.active_list(self.channel);
        let inside = |c: &Option<Plane>| c.is_some_and(|c| c.addr >= base && c.addr < base + len);
        inside(&self.cursor) || self.areas.iter().position(|&a| a == on).is_some_and(|i| inside(&self.cursors[i]))
    }

    fn restore(&mut self) -> Result<(), &'static str> {
        let _ = self.settle();
        self.cursor = None;
        self.hvs.set_list(self.channel, self.firmware_list);
        self.pending = Some(self.firmware_list);
        self.current = self.firmware_list;
        self.settle()
    }
}

pub fn start() -> Result<(), &'static str> {
    stop();
    let r = prepare().map(|e| *ENGINE.lock() = Some(e));
    *REASON.lock() = match r {
        Ok(()) => "",
        Err(why) => why,
    };
    r
}

fn prepare() -> Result<Engine, &'static str> {
    let fb = (*FB.lock()).ok_or("there is no framebuffer")?;
    let h = hvs().ok_or("this board's display engine is not supported yet")?;
    if !h.running() {
        return Err("the display engine is not running");
    }
    let live: Vec<usize> = (0..3)
        .filter(|&x| {
            let c = h.channel(x);
            c.on && c.running
        })
        .collect();
    if live.is_empty() {
        return Err("no display channel is running");
    }
    let x = live
        .into_iter()
        .find(|&x| {
            let c = h.channel(x);
            c.width == fb.width && c.height == fb.height
        })
        .ok_or("the display size differs from the framebuffer")?;
    let list = h.active_list(x);
    let entries = h.entries(list);
    let &(last, size) = entries.last().ok_or("the firmware's display list is empty")?;
    let span = last + size - list;
    let areas = h.free_areas().ok_or("there is no free room in the display list memory")?;
    let keep: Vec<(usize, usize)> = match h.kind {
        Gen::Four => alloc::vec![(list, span)],
        Gen::Six => entries.iter().copied().filter(|&(at, _)| h.word(at) & VALID != 0).collect(),
    };
    let firmware: Vec<u32> = keep.iter().flat_map(|&(at, n)| (0..n).map(move |i| at + i)).map(|i| h.word(i)).collect();
    if firmware.len() > FIRMWARE_MAX {
        return Err("the firmware's display list is longer than expected");
    }
    #[cfg(feature = "gpu-sim")]
    let bus = sim::base().map_or(0, |b| b as u32 & 0x3FFF_FFFF);
    #[cfg(not(feature = "gpu-sim"))]
    let bus = fb.bus & 0x3FFF_FFFF;
    let shows_fb = entries.iter().any(|&(at, n)| {
        let ctl = h.word(at);
        if ctl & VALID == 0 {
            return false;
        }
        match h.kind {
            Gen::Four => {
                n == 7
                    && ctl & UNITY != 0
                    && h.word(at + 1) & 0xFF_FFFF == 0
                    && h.word(at + 2) & 0x0FFF_0FFF == (fb.height << 16) | fb.width
                    && h.word(at + 4) & 0x3FFF_FFFF == bus
            }
            Gen::Six => {
                n >= 8
                    && ctl & UNITY6 != 0
                    && ctl & 0x1F == RGBA8888
                    && h.word(at + 1) & 0x1FFF_1FFF == 0
                    && h.word(at + 3) & 0x1FFF_1FFF == ((fb.height - 1) << 16) | (fb.width - 1)
                    && h.word(at + 5) & 0xFF == 0
                    && h.word(at + 6) == fb.bus
            }
        }
    });
    if !shows_fb {
        return Err("the firmware does not show the framebuffer unscaled at 0,0");
    }
    h.clear_underflow(x);
    let firmware_planes = if h.kind == Gen::Four { entries.len() } else { keep.len() };
    let reserved = match h.kind {
        Gen::Four => Vec::new(),
        Gen::Six => keep
            .iter()
            .map(|&(at, _)| {
                let p = if h.word(at) & UNITY6 != 0 { 5 } else { 6 };
                (((h.word(at + p) >> 16) & 0x1FFF), upm_units(h.word(at + p + 2) & 0x1FFFF))
            })
            .collect(),
    };
    Ok(Engine {
        hvs: h,
        channel: x,
        width: fb.width as i32,
        height: fb.height as i32,
        firmware,
        firmware_planes,
        firmware_list: list as u32,
        areas,
        made: [0; AREAS],
        cursors: [None; AREAS],
        floor: MADE.load(Ordering::Acquire),
        pending: None,
        since: 0,
        current: list as u32,
        alias: fb.bus & 0xC000_0000,
        cursor: None,
        last: Vec::new(),
        reserved,
    })
}

pub fn show(planes: &[Plane]) -> Result<u64, &'static str> {
    let cursor = crate::cursor::plane();
    ENGINE.lock().as_mut().ok_or("the display engine is off")?.show(planes, cursor)
}

pub fn live() -> Result<u64, &'static str> {
    let mut g = ENGINE.lock();
    let e = g.as_mut().ok_or("the display engine is off")?;
    e.latched();
    Ok(e.live())
}

pub fn made() -> u64 {
    MADE.load(Ordering::Acquire)
}

pub fn showing_cursor(base: usize, len: usize) -> bool {
    ENGINE.lock().as_ref().is_some_and(|e| e.showing(base, len))
}

pub fn move_cursor(plane: Option<Plane>, from: Option<crate::gfx::Rect>) {
    let Some(p) = plane else { return };
    let moved = ENGINE.lock().as_mut().is_some_and(|e| e.move_cursor(&p));
    #[cfg(feature = "gpu-sim")]
    if moved {
        let to = crate::gfx::Rect::new(p.x, p.y, p.w, p.h);
        match from {
            Some(f) => scanout(&[f, to]),
            None => scanout(&[to]),
        }
    }
    #[cfg(not(feature = "gpu-sim"))]
    let _ = (moved, from);
}

pub fn wait() -> Result<(), &'static str> {
    ENGINE.lock().as_mut().ok_or("the display engine is off")?.settle()
}

pub fn health() -> Result<(), &'static str> {
    let r = check();
    if let Err(why) = r {
        *REASON.lock() = why;
    }
    r
}

fn check() -> Result<(), &'static str> {
    let mut g = ENGINE.lock();
    let e = g.as_mut().ok_or("the display engine is off")?;
    let now = e.hvs.list(e.channel);
    if now != e.current {
        if !e.areas.iter().any(|&a| a as u32 == now) {
            e.firmware_list = now;
            e.current = now;
            e.pending = None;
        }
        return Err("the firmware changed the display list");
    }
    if e.hvs.underflow(e.channel) {
        return Err("the display engine could not keep up (underflow)");
    }
    if !e.latched() && timer::ticks_to_us(timer::now().saturating_sub(e.since)) > LATCH_US {
        return Err("the display engine did not take the new display list");
    }
    Ok(())
}

pub fn stop() {
    let Some(mut e) = ENGINE.lock().take() else { return };
    let _ = e.restore();
}

pub fn fail(why: &'static str) {
    stop();
    *REASON.lock() = why;
}



pub fn active() -> bool {
    ENGINE.lock().is_some()
}

pub fn base() -> Option<usize> {
    #[cfg(feature = "gpu-sim")]
    if active() {
        return sim::base();
    }
    None
}

pub fn clean(addr: usize, len: usize) {
    crate::cache::clean(addr, len);
}

#[cfg(feature = "gpu-sim")]
pub fn sim_summary() -> String {
    sim::summary()
}

#[cfg(feature = "gpu-sim")]
pub fn scanout(rects: &[crate::gfx::Rect]) {
    if let Some(fb) = *FB.lock() {
        sim::scanout(&fb, rects);
    }
}

#[cfg(feature = "gpu-sim")]
mod sim {
    use alloc::format;
    use alloc::string::String;
    use alloc::vec;
    use alloc::vec::Vec;

    use super::{ALPHA_FIXED, ALPHA_PREMULT, CONTEXT, END, EXPAND_ROUND, ORDER_ABGR, PLANE_WORDS, RGBA8888, UNITY, VALID};
    use crate::framebuffer::Framebuffer;
    use crate::gfx::{Rect, blend};
    use crate::sync::SpinLock;
    use crate::timer;

    const REFRESH_US: u64 = 16_667;
    const REPORTS: u32 = 20;
    const SUM_PIXELS: usize = 1920 * 1080;

    struct Sim {
        dlist: Vec<u32>,
        list: [u32; 3],
        active: [u32; 3],
        frames: u32,
        width: u32,
        height: u32,
        base: Vec<u32>,
        warned: bool,
        vsync: u64,
        seen: Seen,
        watched: u64,
        crowded: u64,
        checks: u64,
        listed: u64,
        changes: u64,
        reports: u32,
    }

    #[derive(Default)]
    struct Seen {
        at: usize,
        words: Vec<u32>,
        planes: Vec<(Layer, u64)>,
    }

    #[derive(Clone, Copy, PartialEq)]
    struct Layer {
        addr: usize,
        pitch: usize,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        opaque: bool,
        alpha: u32,
        swap: bool,
    }

    static SIM: SpinLock<Option<Sim>> = SpinLock::new(None);

    pub fn ensure(fb: &Framebuffer) -> bool {
        let mut g = SIM.lock();
        if g.is_none() {
            let base = vec![0u32; fb.pitch as usize / 4 * fb.height as usize];
            let mut dlist = vec![0u32; 4096];
            let bus = 0xC000_0000 | (base.as_ptr() as usize as u32 & 0x3FFF_FFFF);
            let order = if fb.swap_rb { 2 << 13 } else { ORDER_ABGR };
            dlist[..8].copy_from_slice(&[
                VALID | PLANE_WORDS | order | EXPAND_ROUND | UNITY | RGBA8888,
                0xFF << 24,
                ALPHA_FIXED | (fb.height << 16) | fb.width,
                CONTEXT,
                bus,
                CONTEXT,
                fb.pitch,
                END,
            ]);
            *g = Some(Sim {
                dlist,
                list: [0; 3],
                active: [0; 3],
                frames: 0,
                width: fb.width,
                height: fb.height,
                base,
                warned: false,
                vsync: 0,
                seen: Seen::default(),
                watched: 0,
                crowded: 0,
                checks: 0,
                listed: 0,
                changes: 0,
                reports: 0,
            });
        }
        true
    }

    fn say(lines: Vec<String>) {
        for l in lines {
            crate::println!("{l}");
        }
    }

    pub fn read(offset: usize) -> u32 {
        let mut said = Vec::new();
        let v = {
            let mut g = SIM.lock();
            let Some(s) = g.as_mut() else { return 0 };
            if matches!(offset, 0x30 | 0x34 | 0x38 | 0x58) {
                tick(s, &mut said);
            }
            match offset {
                0x0 => 1 << 31,
                0x20 | 0x24 | 0x28 => s.list[(offset - 0x20) / 4],
                0x30 | 0x34 | 0x38 => s.active[(offset - 0x30) / 4],
                0x40 => (1 << 31) | (s.width << 12) | s.height,
                0x48 => 2 << 30,
                0x58 => (s.frames & 0x3F) << 18,
                0x2000..0x6000 => s.dlist[(offset - 0x2000) / 4],
                _ => 0,
            }
        };
        say(said);
        v
    }

    pub fn write(offset: usize, value: u32) {
        let mut g = SIM.lock();
        let Some(s) = g.as_mut() else { return };
        match offset {
            0x20 | 0x24 | 0x28 => s.list[(offset - 0x20) / 4] = value,
            0x2000..0x6000 => s.dlist[(offset - 0x2000) / 4] = value,
            _ => {}
        }
    }

    pub fn latch() {
        let mut said = Vec::new();
        if let Some(s) = SIM.lock().as_mut() {
            tick(s, &mut said);
        }
        say(said);
    }

    fn tick(s: &mut Sim, said: &mut Vec<String>) {
        let now = timer::now();
        if now < s.vsync {
            return;
        }
        let period = timer::us_to_ticks(REFRESH_US).max(1);
        let n = if s.vsync == 0 { 1 } else { (now - s.vsync) / period + 1 };
        s.vsync = if s.vsync == 0 { now + period } else { s.vsync + n * period };
        s.frames = s.frames.wrapping_add(n as u32);
        let now_sums = check(s, said);
        s.active = s.list;
        watch(s, &now_sums, said);
    }

    fn sum(l: &Layer) -> u64 {
        let (mut a, mut b) = ([0u64; 4], [0u64; 4]);
        let step = (l.w.max(0) as usize * l.h.max(0) as usize).div_ceil(SUM_PIXELS).max(1);
        for y in (0..l.h.max(0) as usize).step_by(step) {
            let at = (l.addr + y * l.pitch) as *const u64;
            let w = l.w.max(0) as usize;
            for i in 0..w / 8 {
                for k in 0..4 {
                    let v = unsafe { at.add(4 * i + k).read_unaligned() };
                    a[k] = a[k].wrapping_add(v ^ 1);
                    b[k] = b[k].wrapping_add(a[k]);
                }
            }
            let tail = unsafe { core::slice::from_raw_parts((l.addr + y * l.pitch) as *const u32, w) };
            for (k, &v) in tail[w / 8 * 8..].iter().enumerate() {
                a[k % 4] = a[k % 4].wrapping_add(v as u64 + 1);
                b[k % 4] = b[k % 4].wrapping_add(a[k % 4]);
            }
            for v in &mut b {
                *v = v.rotate_left(7) ^ y as u64;
            }
        }
        (0..4).fold(0u64, |h, k| (h ^ a[k] ^ b[k].rotate_left(32)).rotate_left(13))
    }

    fn check(s: &mut Sim, said: &mut Vec<String>) -> Vec<(Layer, u64)> {
        let seen = core::mem::take(&mut s.seen);
        if seen.planes.is_empty() && seen.words.is_empty() {
            return Vec::new();
        }
        s.watched += 1;
        if seen.planes.len() >= 4 {
            s.crowded += 1;
        }
        let mut bad = Vec::new();
        if let Some(i) = (0..seen.words.len()).find(|&i| s.dlist.get(seen.at + i) != Some(&seen.words[i])) {
            s.listed += 1;
            bad.push(format!(
                "gpu: sim flicker: display list word {} changed from {:08X} to {:08X} while the display engine was reading it",
                seen.at + i,
                seen.words[i],
                s.dlist.get(seen.at + i).copied().unwrap_or(0)
            ));
        }
        let mut now = Vec::with_capacity(seen.planes.len());
        for &(l, was) in &seen.planes {
            let got = sum(&l);
            s.checks += 1;
            if got != was {
                bad.push(format!("gpu: sim flicker: the plane at {},{} size {}x{} (memory 0x{:X}) changed while the display engine showed it", l.x, l.y, l.w, l.h, l.addr));
            }
            now.push((l, got));
        }
        s.changes += bad.len() as u64;
        for line in bad {
            if s.reports < REPORTS {
                s.reports += 1;
                said.push(line);
            }
        }
        now
    }

    fn watch(s: &mut Sim, known: &[(Layer, u64)], said: &mut Vec<String>) {
        let at = s.active[0] as usize;
        let base = s.base.as_ptr() as usize & 0x3FFF_FFFF;
        let layers = layers(s, at, said);
        let mut end = at;
        while end < s.dlist.len() {
            let ctl = s.dlist[end];
            let size = ((ctl >> 24) & 0x3F) as usize;
            if ctl & END != 0 || size == 0 {
                break;
            }
            end += size;
        }
        let words = s.dlist[at..(end + 1).min(s.dlist.len())].to_vec();
        let planes = layers
            .into_iter()
            .filter(|l| l.addr != base)
            .map(|l| {
                let v = known.iter().find(|k| k.0 == l).map_or_else(|| sum(&l), |k| k.1);
                (l, v)
            })
            .collect();
        s.seen = Seen { at, words, planes };
    }


    pub fn base() -> Option<usize> {
        SIM.lock().as_ref().map(|s| s.base.as_ptr() as usize)
    }

    pub fn summary() -> String {
        let g = SIM.lock();
        let Some(s) = g.as_ref() else { return String::new() };
        format!(
            "display engine sim: {} frames watched, {} with 4 or more planes, {} plane checks, {} changes on screen ({} to the display list, {} to plane pictures)\n",
            s.watched,
            s.crowded,
            s.checks,
            s.changes,
            s.listed,
            s.changes - s.listed
        )
    }

    fn swap(p: u32) -> u32 {
        (p & 0xFF00_FF00) | ((p >> 16) & 0xFF) | ((p & 0xFF) << 16)
    }

    fn fade(d: u32, v: u32, a: u32) -> u32 {
        let ch = |s: u32| {
            let (x, y) = ((v >> s) & 0xFF, (d >> s) & 0xFF);
            ((x * a + y * (255 - a) + 127) / 255) << s
        };
        0xFF00_0000 | ch(16) | ch(8) | ch(0)
    }

    fn layers(s: &mut Sim, start: usize, said: &mut Vec<String>) -> Vec<Layer> {
        let mut out = Vec::new();
        let mut at = start;
        while at + 7 <= s.dlist.len() {
            let ctl = s.dlist[at];
            if ctl & END != 0 {
                break;
            }
            let size = ((ctl >> 24) & 0x3F) as usize;
            let (pos0, pos2, ptr, pitch) = (s.dlist[at + 1], s.dlist[at + 2], s.dlist[at + 4], s.dlist[at + 6]);
            let order = (ctl >> 13) & 3;
            let mode = pos2 >> 30;
            let fine = ctl & VALID != 0
                && size == 7
                && ctl & UNITY != 0
                && ctl & 0xF == RGBA8888
                && (order == 2 || order == 3)
                && (mode == 1 || (mode == 0 && pos2 & ALPHA_PREMULT != 0 && pos0 >> 24 == 0xFF))
                && pitch & !0xFFFF == 0;
            if !fine {
                if !s.warned {
                    s.warned = true;
                    said.push(format!("gpu: sim cannot show the display list entry at word {at}: {:08X} {:08X} {:08X}", ctl, pos0, pos2));
                }
                if size == 0 {
                    break;
                }
                at += size;
                continue;
            }
            out.push(Layer {
                addr: (ptr & 0x3FFF_FFFF) as usize,
                pitch: pitch as usize,
                x: (pos0 & 0xFFF) as i32,
                y: ((pos0 >> 12) & 0xFFF) as i32,
                w: (pos2 & 0xFFF) as i32,
                h: ((pos2 >> 16) & 0xFFF) as i32,
                opaque: pos2 & ALPHA_FIXED != 0,
                alpha: pos0 >> 24,
                swap: order == 2,
            });
            at += size;
        }
        out
    }

    pub fn scanout(fb: &Framebuffer, rects: &[Rect]) {
        latch();
        let mut said = Vec::new();
        let (layers, jobs) = {
            let mut g = SIM.lock();
            let Some(s) = g.as_mut() else { return };
            let newest = s.list[0] as usize;
            let layers = layers(s, newest, &mut said);
            let screen = Rect::new(0, 0, s.width as i32, s.height as i32);
            let mut list: Vec<Rect> = rects.iter().map(|r| r.intersect(&screen)).filter(|r| !r.is_empty()).collect();
            list.sort_unstable_by_key(|r| (r.y, r.x, r.w, r.h));
            list.dedup();
            if list.contains(&screen) {
                list = vec![screen];
            }
            let jobs: Vec<Rect> = list
                .iter()
                .flat_map(|r| {
                    let n = r.h.clamp(1, 16);
                    (0..n).map(move |k| {
                        let (y0, y1) = (r.y + r.h * k / n, r.y + r.h * (k + 1) / n);
                        Rect::new(r.x, y0, r.w, y1 - y0)
                    })
                })
                .filter(|r| !r.is_empty())
                .collect();
            (layers, jobs)
        };
        let fb = *fb;
        crate::smp::parallel(jobs.len(), &|i| rows(&fb, &layers, jobs[i]));
        say(said);
    }

    fn rows(fb: &Framebuffer, layers: &[Layer], r: Rect) {
        let mut row = vec![0u32; r.w as usize];
        for y in r.y..r.bottom() {
            let covers = |l: &Layer| l.opaque && l.alpha == 255 && y >= l.y && y < l.y + l.h && l.x <= r.x && l.x + l.w >= r.right();
            let first = layers.iter().rposition(covers);
            if first.is_none() {
                row.fill(0xFF00_0000);
            }
            for l in &layers[first.unwrap_or(0)..] {
                let (x0, x1) = (r.x.max(l.x), r.right().min(l.x + l.w));
                if y < l.y || y >= l.y + l.h || x0 >= x1 {
                    continue;
                }
                let at = l.addr + (y - l.y) as usize * l.pitch + (x0 - l.x) as usize * 4;
                let src = unsafe { core::slice::from_raw_parts(at as *const u32, (x1 - x0) as usize) };
                let dst = &mut row[(x0 - r.x) as usize..(x1 - r.x) as usize];
                match (l.opaque, l.alpha, l.swap) {
                    (true, 255, false) => dst.iter_mut().zip(src).for_each(|(d, &v)| *d = v | 0xFF00_0000),
                    (true, 255, true) => dst.iter_mut().zip(src).for_each(|(d, &v)| *d = swap(v) | 0xFF00_0000),
                    _ => {
                        for (d, &v) in dst.iter_mut().zip(src) {
                            let v = if l.swap { swap(v) } else { v };
                            *d = if l.opaque { fade(*d, v, l.alpha) } else { blend(*d, v) };
                        }
                    }
                }
            }
            let out = (fb.base + y as usize * fb.pitch as usize + r.x as usize * 4) as *mut u32;
            if fb.swap_rb {
                for (i, &v) in row.iter().enumerate() {
                    unsafe { out.add(i).write_volatile(swap(v)) };
                }
            } else {
                unsafe { core::ptr::copy_nonoverlapping(row.as_ptr(), out, row.len()) };
            }
        }
    }
}
