mod drm;
mod hw;

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{AtomicBool, Ordering};

use super::heap;
use crate::mailbox::Request;
use crate::sync::SpinLock;
use crate::task::Task;
use crate::{cpu, println, timer};
use drm::{Device, Hw, Layout};
use hw::{Block, Bus, Gpu, Refused, Soc};

#[cfg(feature = "pi4")]
const SOC: Soc = Soc::Bcm2711;
#[cfg(feature = "pi5")]
const SOC: Soc = Soc::Bcm2712;

const TAG_GET_CLOCK_STATE: u32 = 0x0003_0001;
const TAG_SET_CLOCK_STATE: u32 = 0x0003_8001;
const TAG_SET_CLOCK_RATE: u32 = 0x0003_8002;
const TAG_GET_MAX_CLOCK_RATE: u32 = 0x0003_0004;
const TAG_GET_MIN_CLOCK_RATE: u32 = 0x0003_0007;
const CLOCK_V3D: u32 = 5;
const CARVE_SIZE: u64 = 128 << 20;
const CARVE_MIN_RAM: u64 = 512 << 20;
const CARVE_ALIGN: u64 = 2 << 20;

#[cfg(feature = "pi4")]
fn block(b: Block) -> Option<(usize, u32)> {
    match b {
        Block::Hub => Some((0xFEC0_0000, 0x4000)),
        Block::Core => Some((0xFEC0_4000, 0x4000)),
        Block::Pm => Some((0xFE10_0000, 0x114)),
        Block::Asb => Some((0xFEC1_1000, 0x24)),
        Block::Sms => None,
    }
}

#[cfg(feature = "pi5")]
fn block(b: Block) -> Option<(usize, u32)> {
    match b {
        Block::Hub => Some((0x10_0200_0000, 0x4000)),
        Block::Core => Some((0x10_0200_8000, 0x6000)),
        Block::Pm => Some((0x10_7D20_0000, 0x604)),
        Block::Asb => None,
        Block::Sms => Some((0x10_0203_0800, 0x700)),
    }
}

fn now_ns() -> u64 {
    (timer::now() as u128 * 1_000_000_000 / timer::freq().max(1) as u128) as u64
}

fn rates() -> Option<(u32, u32)> {
    let mut r = Request::new();
    let min = r.tag(TAG_GET_MIN_CLOCK_RATE, &[CLOCK_V3D], 2);
    let max = r.tag(TAG_GET_MAX_CLOCK_RATE, &[CLOCK_V3D], 2);
    r.send().ok()?;
    let (lo, hi) = (r.value(min, 1)?, r.value(max, 1)?);
    (r.value(min, 0)? == CLOCK_V3D && r.value(max, 0)? == CLOCK_V3D && hi > 0 && lo <= hi).then_some((lo, hi))
}

struct Mmio {
    min: u32,
    max: u32,
}

impl Bus for Mmio {
    fn read(&mut self, b: Block, offset: u32) -> u32 {
        match block(b) {
            Some((base, size)) if offset < size && offset.is_multiple_of(4) => unsafe { read_volatile((base + offset as usize) as *const u32) },
            _ => u32::MAX,
        }
    }

    fn write(&mut self, b: Block, offset: u32, value: u32) {
        if let Some((base, size)) = block(b)
            && offset < size
            && offset.is_multiple_of(4)
        {
            unsafe { write_volatile((base + offset as usize) as *mut u32, value) }
        }
    }

    fn now_ns(&mut self) -> u64 {
        now_ns()
    }

    fn clock(&mut self, on: bool) -> bool {
        let mut r = Request::new();
        if on {
            r.tag(TAG_SET_CLOCK_STATE, &[CLOCK_V3D, 1], 2);
            r.tag(TAG_SET_CLOCK_RATE, &[CLOCK_V3D, self.max, 0], 2);
        } else {
            r.tag(TAG_SET_CLOCK_RATE, &[CLOCK_V3D, self.min, 0], 2);
            r.tag(TAG_SET_CLOCK_STATE, &[CLOCK_V3D, 0], 2);
        }
        let state = r.tag(TAG_GET_CLOCK_STATE, &[CLOCK_V3D], 2);
        r.send().is_ok() && r.value(state, 0) == Some(CLOCK_V3D) && r.value(state, 1).is_some_and(|s| s & 1 == on as u32)
    }

    fn barrier(&mut self) {
        cpu::dsb_sy();
    }

    fn log(&mut self, line: &str) {
        println!("{line}");
    }
}

struct Mem;

impl drm::Env for Mem {
    fn zero(&mut self, phys: u64, len: u64) {
        unsafe { core::ptr::write_bytes(phys as *mut u8, 0, len as usize) };
    }

    fn write32(&mut self, phys: u64, value: u32) {
        unsafe { write_volatile(phys as *mut u32, value) };
    }

    fn read32(&mut self, phys: u64) -> u32 {
        unsafe { read_volatile(phys as *const u32) }
    }

    fn bus(&self, phys: u64) -> u64 {
        phys
    }

    fn barrier(&mut self) {
        cpu::dsb_sy();
    }

    fn log(&mut self, line: &str) {
        println!("{line}");
    }
}

struct TaskUser<'a>(&'a mut Task);

impl drm::User for TaskUser<'_> {
    fn read(&mut self, at: u64, len: u64) -> Option<Vec<u8>> {
        self.0.read(at, len)
    }

    fn write(&mut self, at: u64, data: &[u8]) -> bool {
        self.0.write(at, data)
    }
}

#[derive(Clone, Copy)]
struct Probe {
    pool: (u64, u64),
    reason: &'static str,
    detail: Option<u32>,
}

static PROBE: SpinLock<Probe> = SpinLock::new(Probe { pool: (0, 0), reason: "the GPU was not probed", detail: None });
static STARTED: SpinLock<Option<Gpu<Mmio>>> = SpinLock::new(None);
static GPU: SpinLock<Option<Device<Gpu<Mmio>, Mem>>> = SpinLock::new(None);
static ACTIVE: AtomicBool = AtomicBool::new(false);

pub fn active() -> bool {
    ACTIVE.load(Ordering::Acquire)
}

pub fn probe(ram_end: u64) {
    let mut p = PROBE.lock();
    if super::switched_off() {
        p.reason = super::switch::REASON;
        return;
    }
    let Some((min, max)) = rates() else {
        p.reason = "the firmware did not report the V3D clock";
        return;
    };
    let mut gpu = match Gpu::start(Mmio { min, max }, SOC) {
        Ok(gpu) => gpu,
        Err(Refused(why, value)) => {
            p.reason = why;
            p.detail = Some(value);
            return;
        }
    };
    let end = ram_end.min(gpu.reach()) & !(CARVE_ALIGN - 1);
    if end < CARVE_MIN_RAM {
        gpu.stop();
        p.reason = "not enough memory the GPU can reach for its buffers";
        return;
    }
    p.pool = (end - CARVE_SIZE, end);
    p.reason = "";
    *STARTED.lock() = Some(gpu);
}

pub fn memory() -> Option<(u64, u64)> {
    let p = *PROBE.lock();
    (p.pool.1 > p.pool.0).then_some(p.pool)
}

fn refuse(gpu: &mut Gpu<Mmio>, why: &'static str) {
    gpu.stop();
    PROBE.lock().reason = why;
    println!("v3d: no GPU ({why}), OpenGL draws with softpipe");
}

pub fn init(dtb: u64) {
    let p = *PROBE.lock();
    let Some(mut gpu) = STARTED.lock().take() else {
        match p.detail {
            Some(v) => println!("v3d: no GPU ({}, register {v:#x}), OpenGL draws with softpipe", p.reason),
            None => println!("v3d: no GPU ({}), OpenGL draws with softpipe", p.reason),
        }
        return;
    };
    let (start, end) = p.pool;
    let clash = |s: u64, e: u64| s < end && start < e;
    let map = crate::initrd::memory(dtb, crate::board::RAM_START, end);
    let reserved = map.as_ref().is_some_and(|m| m.reserved[..m.reserved_len].iter().any(|&(s, e)| clash(s, e)));
    if reserved || crate::initrd::range().is_some_and(|(s, e)| clash(s, e)) {
        return refuse(&mut gpu, "the initrd or device tree sits where GPU buffers would go");
    }
    let Some(layout) = Layout::new(start, end, 1 << gpu.va_bits().min(32)) else {
        return refuse(&mut gpu, "the GPU's memory is too small for its page table");
    };
    let (ident, warning) = (gpu.ident(), gpu.warning);
    let dev = match Device::new(gpu, Mem, layout) {
        Ok(dev) => dev,
        Err(why) => {
            PROBE.lock().reason = why;
            println!("v3d: no GPU ({why}), OpenGL draws with softpipe");
            return;
        }
    };
    *GPU.lock() = Some(dev);
    ACTIVE.store(true, Ordering::Release);
    crate::irq::enable(crate::irq::Source::V3d);
    let (major, minor) = ident.version();
    let clock = crate::mailbox::clock_rate(CLOCK_V3D).unwrap_or(0) / 1_000_000;
    println!(
        "v3d: {} V3D {major}.{minor}.{}, {} slices, {} QPUs at {clock} MHz, {} MiB for GPU buffers at {start:#x}, /dev/dri/card0",
        name(),
        ident.revision(),
        ident.slices(),
        ident.qpus(),
        (end - start) >> 20
    );
    if let Some(w) = warning {
        println!("v3d: {w}");
    }
}

fn name() -> &'static str {
    match SOC {
        Soc::Bcm2711 => "VideoCore VI",
        Soc::Bcm2712 => "VideoCore VII",
    }
}

pub fn proc_text() -> Option<String> {
    if !active() {
        let p = *PROBE.lock();
        let detail = p.detail.map(|v| format!(", register {v:#x}")).unwrap_or_default();
        return Some(format!("driver: softpipe\ngpu: none ({}{detail})\n", p.reason));
    }
    let guard = GPU.lock();
    let dev = guard.as_ref()?;
    let ident = dev.ident();
    let (major, minor) = ident.version();
    let (free, total) = dev.memory();
    let (emitted, finished, bos) = dev.counts();
    let s = dev.stats;
    let state = match dev.dead() {
        Some(why) => format!("off ({why}); OpenGL draws with softpipe"),
        None => String::from("on"),
    };
    let power = if dev.hw.up() { "on" } else { "off" };
    Some(format!(
        "driver: v3d\ngpu: {} V3D {major}.{minor}.{}, {} slices, {} QPUs\nstate: {state}\npower: {power}\nbuffers: {} KiB free of {} KiB, {bos} in use\njobs submitted: {emitted}\njobs finished: {finished}\njobs failed: {}\nrejected: {}\nresets: {}\nmmu faults: {}\nbinner overflow: {}\n",
        name(),
        ident.revision(),
        ident.slices(),
        ident.qpus(),
        free / 1024,
        total / 1024,
        s.failed,
        s.rejected,
        s.resets,
        s.faults,
        s.overflow
    ))
}

pub fn on_irq() {
    let mut guard = GPU.lock();
    let quiet = match guard.as_mut() {
        Some(dev) if dev.dead().is_none() => {
            dev.interrupt(now_ns());
            dev.dead().is_some()
        }
        _ => true,
    };
    if quiet {
        crate::irq::disable(crate::irq::Source::V3d);
    }
}

pub fn open() -> Option<u32> {
    GPU.lock().as_mut()?.open()
}

pub fn close(client: u32) {
    if let Some(dev) = GPU.lock().as_mut() {
        dev.close(client);
    }
}

pub fn map(client: u32, offset: u64, len: u64) -> Result<(Vec<u64>, u64, u32), i64> {
    GPU.lock().as_mut().ok_or(drm::ENODEV)?.map(client, offset, len)
}

pub fn unref(id: u32) {
    if let Some(dev) = GPU.lock().as_mut() {
        dev.unref(id);
    }
}

pub fn ioctl(client: u32, task: &mut Task, retry: &mut Option<u64>, request: u64, arg: u64) -> Option<i64> {
    let mut user = TaskUser(task);
    let mut call = match drm::parse(request, arg, &mut user) {
        Ok(call) => call,
        Err(e) => return Some(e),
    };
    let r = match GPU.lock().as_mut() {
        Some(dev) => dev.call(client, &mut call, now_ns(), retry),
        None => drm::ENODEV,
    };
    if r == drm::BLOCK {
        return None;
    }
    Some(drm::finish(&call, arg, r, &mut user))
}
