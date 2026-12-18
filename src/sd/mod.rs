use alloc::boxed::Box;
use alloc::collections::VecDeque;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::fmt;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};

use crate::{block, cpu, power, println, timer, usb};

#[cfg(not(feature = "pi3"))]
mod sdhci;
#[cfg(feature = "pi3")]
mod sdhost;

#[cfg(not(feature = "pi3"))]
use sdhci::Sdhci as Ctl;
#[cfg(feature = "pi3")]
use sdhost::Sdhost as Ctl;
// The host checks drive the PCI front end and the descriptor builder directly;
// the kernel itself reaches them inside sdhci.
#[cfg(test)]
pub use sdhci::{desc64_bytes, desc_attr, Runs};

const NAME: &str = "mmc0";
/// The Wyse 5070's eMMC is a fixed part of the machine, not a card in a
/// slot, so it registers under its own name rather than under `mmc0`.
#[cfg(feature = "wyse")]
const EMMC: &str = "emmc";
const BLOCK: usize = 512;
const MAX_BLOCKS: usize = 256;
const INIT_HZ: u32 = 400_000;
const DEFAULT_HZ: u32 = 25_000_000;
const HIGH_HZ: u32 = 50_000_000;

const CMD_US: u64 = 100_000;
const DATA_US: u64 = 1_000_000;
const BUSY_US: u64 = 5_000_000;
const POWER_UP_US: u64 = 2_000_000;
#[cfg(any(feature = "wyse", feature = "virt"))]
const MMC_SILENT_US: u64 = 50_000;
const SERVICE_US: u64 = 4_000;
const DOWN_US: u64 = 10_000_000;
const TRIES: usize = 3;
const STATUS_FAILS: usize = 3;

const IF_COND: u32 = 0x1AA;
const OCR_READY: u32 = 1 << 31;
const OCR_HIGH: u32 = 1 << 30;
const OCR_XPC: u32 = 1 << 28;
const OCR_33V: u32 = 0x0030_0000;
const SWITCH_CHECK: u32 = 0x00FF_FFF1;
const SWITCH_SET: u32 = 0x80FF_FFF1;

// The eMMC path (JESD84-B51). CMD1 takes the OCR pattern the host wants: bit
// 30 the access mode, sector for a device over 2 GB (A.6.1 step 4). The card
// answers R3 with its own OCR, and bit 31 of it says that the power-up is done
// (A.6.1 step 6). The RCA is host-assigned for eMMC and must be greater
// than 1 (A.6.1 step 17). SWITCH_ERROR is R1 bit 13 (6.6.1). SEC_COUNT is
// EXT_CSD bytes 212-215 in 512-byte units (7.4.2), and DEVICE_TYPE byte 196
// names the fast timings the device has (7.4.59).
#[cfg(any(feature = "wyse", feature = "virt"))]
const MMC_OCR: u32 = 0xC0FF_8080;
#[cfg(any(feature = "wyse", feature = "virt"))]
const MMC_READY: u32 = 1 << 31;
#[cfg(any(feature = "wyse", feature = "virt"))]
const MMC_RCA: u32 = 0x5070;
#[cfg(any(feature = "wyse", feature = "virt"))]
const R1_SWITCH_ERROR: u32 = 1 << 13;
// EXT_CSD indices (JESD84-B51 7.4.65 HS_TIMING, 7.4.67 BUS_WIDTH, 7.4.2
// SEC_COUNT, 7.4.59 DEVICE_TYPE).
#[cfg(any(feature = "wyse", feature = "virt"))]
const EXT_BUS_WIDTH: u8 = 183;
#[cfg(any(feature = "wyse", feature = "virt"))]
const EXT_HS_TIMING: u8 = 185;
#[cfg(any(feature = "wyse", feature = "virt"))]
const EXT_DEVICE_TYPE: u8 = 196;
#[cfg(any(feature = "wyse", feature = "virt"))]
const EXT_SEC_COUNT: usize = 212;

const R1_ERRORS: u32 = 0xFDF9_0008;
const R1_LOCKED: u32 = 1 << 25;
const R1_READY: u32 = 1 << 8;
const R1_APP: u32 = 1 << 5;
const TRAN: u32 = 4;
const DATA: u32 = 5;
const RCV: u32 = 6;
const PRG: u32 = 7;
const SDHC_MAX_SIZE: u32 = 0xFF5F;
const HOST: u8 = 0xFF;

const CHECK_BLOCKS: usize = 128;
const QUEUE: usize = 32;

static ID: AtomicU32 = AtomicU32::new(0);
static DEPTH: AtomicUsize = AtomicUsize::new(QUEUE);
static NEXT_SERVICE: AtomicU64 = AtomicU64::new(0);
static IRQS: AtomicU64 = AtomicU64::new(0);
static STRAYS: AtomicU64 = AtomicU64::new(0);
static LINE_LOST: AtomicBool = AtomicBool::new(false);
#[cfg_attr(feature = "pi3", allow(dead_code))]
const STRAY_LIMIT: u64 = 256;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Fault {
    Absent,
    NoCard,
    Silent,
    Crc,
    Timeout,
    Host(u32),
    Card(u32),
    Odd(&'static str),
}

impl fmt::Display for Fault {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Fault::Absent => f.write_str("the controller does not answer"),
            Fault::NoCard => f.write_str("no card"),
            Fault::Silent => f.write_str("no response"),
            Fault::Crc => f.write_str("CRC error"),
            Fault::Timeout => f.write_str("timed out"),
            Fault::Host(bits) => write!(f, "controller error {bits:#06x}"),
            Fault::Card(bits) => write!(f, "card status error {bits:#010x}"),
            Fault::Odd(what) => f.write_str(what),
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct Failure {
    cmd: u8,
    app: bool,
    fault: Fault,
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match (self.cmd, self.app) {
            (HOST, _) => write!(f, "controller: {}", self.fault),
            (cmd, true) => write!(f, "ACMD{cmd}: {}", self.fault),
            (cmd, false) => write!(f, "CMD{cmd}: {}", self.fault),
        }
    }
}

fn host_failure(fault: Fault) -> Failure {
    Failure { cmd: HOST, app: false, fault }
}

#[derive(Clone, Copy, PartialEq)]
enum Resp {
    None,
    R1,
    R1b,
    R2,
    R3,
}

trait Host {
    fn reset(&mut self) -> Result<(), Fault>;
    fn clock(&mut self, hz: u32, high: bool) -> Result<u32, Fault>;
    fn wide(&mut self, on: bool);
    /// Move the bus to 8 bits, for an embedded device. False when the
    /// controller has no 8-bit width; the caller then stays at four.
    #[cfg(any(feature = "wyse", feature = "virt"))]
    fn wide8(&mut self, on: bool) -> bool {
        let _ = on;
        false
    }
    fn cmd(&mut self, idx: u8, arg: u32, resp: Resp) -> Result<[u32; 4], Fault>;
    fn read(&mut self, idx: u8, arg: u32, size: usize, buf: &mut [u8]) -> Result<u32, Fault>;
    fn write(&mut self, idx: u8, arg: u32, buf: &[u8]) -> Result<u32, Fault>;
    fn abort(&mut self);
    fn low_voltage(&self) -> bool {
        false
    }
    fn waits_for_busy(&self) -> bool {
        false
    }
    fn dma_name(&self) -> Option<&'static str> {
        None
    }
    fn set_pio(&mut self, _on: bool) {}
    fn dma_off(&mut self, _why: &str) {}
    fn wrote_by_dma(&mut self) -> bool {
        false
    }
    fn dma_proven(&mut self) {}
    fn interrupts(&mut self, _rca: u32) -> Option<(u32, &'static str)> {
        None
    }
    fn can_queue(&self) -> bool {
        false
    }
    fn begin_read(&mut self, _idx: u8, _arg: u32, _at: usize, _len: usize) -> Result<bool, Fault> {
        Ok(false)
    }
    fn begin_write(&mut self, _idx: u8, _arg: u32, _at: usize, _len: usize) -> Result<bool, Fault> {
        Ok(false)
    }
    fn check_read(&mut self) -> Option<Result<(), Fault>> {
        Some(Err(Fault::Odd("no transfer is running")))
    }
    fn finish_read(&mut self) -> Result<(), Fault> {
        Err(Fault::Odd("no transfer is running"))
    }
}

struct Job {
    req: u64,
    runs: VecDeque<(u64, u64, usize)>,
    ok: bool,
    write: bool,
}

impl Job {
    fn overlaps(&self, lba: u64, n: u64) -> bool {
        self.runs.iter().any(|&(at, len, _)| at < lba + n && lba < at + len)
    }
}

#[derive(Clone, Copy)]
struct Part {
    lba: u64,
    n: usize,
    at: usize,
}

#[cfg(not(feature = "pi3"))]
pub fn on_irq() {
    #[cfg(feature = "wyse")]
    {
        // The MSI or the routed legacy line lands on whatever core the front
        // end named; counting it is all the bus needs, because the core that
        // waits for the transfer parks on its own timer and reads the status
        // the count marks. A level line masks itself here or it would fire
        // again on every EOI until that caller cleared the status.
        IRQS.fetch_add(1, Ordering::Relaxed);
        STRAYS.store(0, Ordering::Relaxed);
        if let Some(gsi) = wyse_intx_gsi() {
            intx_mask(gsi, true);
        }
        return;
    }
    #[cfg(not(feature = "wyse"))]
    if sdhci::quiet() {
        STRAYS.store(0, Ordering::Relaxed);
        IRQS.fetch_add(1, Ordering::Relaxed);
    } else if STRAYS.fetch_add(1, Ordering::Relaxed) == STRAY_LIMIT {
        LINE_LOST.store(true, Ordering::Relaxed);
        crate::irq::disable(crate::irq::Source::Sd);
    }
}

#[cfg_attr(feature = "pi3", allow(dead_code))]
fn line_lost() -> bool {
    LINE_LOST.load(Ordering::Relaxed)
}

#[cfg_attr(feature = "pi3", allow(dead_code))]
fn new_line() {
    STRAYS.store(0, Ordering::Relaxed);
    LINE_LOST.store(false, Ordering::Relaxed);
}

#[cfg_attr(feature = "pi3", allow(dead_code))]
fn irqs() -> u64 {
    IRQS.load(Ordering::Relaxed)
}

#[cfg_attr(feature = "pi3", allow(dead_code))]
fn next_service() -> u64 {
    NEXT_SERVICE.load(Ordering::Relaxed)
}

#[cfg_attr(feature = "pi3", allow(dead_code))]
fn sleep_until(until: u64) {
    let (ctl, cval) = timer::suspend_state();
    let wake = if ctl & 3 == 1 { cval.min(until) } else { until };
    timer::arm_deadline(wake);
    cpu::isb();
    // A bare hlt never sees the interrupt that arms it; the x86 nap enables
    // interrupts around the hlt, so the completion line ends the nap itself.
    #[cfg(feature = "wyse")]
    cpu::wait_event_irqs();
    #[cfg(not(feature = "wyse"))]
    cpu::wfi();
    timer::resume_state((ctl, cval));
    cpu::isb();
}

#[cfg(any(feature = "virt", feature = "wyse"))]
fn dma_refused() -> bool {
    false
}

#[cfg(all(not(feature = "virt"), not(feature = "wyse")))]
#[cfg_attr(feature = "pi3", allow(dead_code))]
fn dma_refused() -> bool {
    let mut line = [0u8; 1024];
    crate::mailbox::command_line(&mut line).is_some_and(|n| {
        line[..n].split(|&c| c == b' ' || c == b'\t' || c == b'\n' || c == b'\r' || c == 0).rfind(|w| w.starts_with(b"sddma=")).is_some_and(|w| matches!(&w[6..], b"off" | b"0" | b"no"))
    })
}

fn service(now: u64) {
    if now < NEXT_SERVICE.load(Ordering::Relaxed) {
        return;
    }
    NEXT_SERVICE.store(now + timer::us_to_ticks(SERVICE_US), Ordering::Relaxed);
    usb::poll_input(now);
    power::watchdog_pet(crate::WATCHDOG_SECONDS);
}

fn fell_back(why: &str) {
    #[cfg(not(feature = "wyse"))]
    crate::task::pagein::fell_back(why);
    let _ = why;
}

fn pause(us: u64) {
    let end = timer::deadline_us(us);
    loop {
        let now = timer::now();
        if now >= end {
            return;
        }
        service(now);
        core::hint::spin_loop();
    }
}

fn wait(us: u64, mut done: impl FnMut() -> bool) -> Result<(), Fault> {
    let deadline = timer::deadline_us(us);
    loop {
        if done() {
            return Ok(());
        }
        let now = timer::now();
        if now > deadline {
            return Err(Fault::Timeout);
        }
        service(now);
        core::hint::spin_loop();
    }
}

fn bits(r: &[u32; 4], hi: u32, lo: u32) -> u32 {
    let width = hi - lo + 1;
    let (word, shift) = ((lo / 32) as usize, lo % 32);
    let mut v = (r[word] >> shift) as u64;
    if shift + width > 32 {
        v |= (r[word + 1] as u64) << (32 - shift);
    }
    (v & ((1u64 << width) - 1)) as u32
}

fn state(r1: u32) -> u32 {
    (r1 >> 9) & 0xF
}

fn model(cid: &[u32; 4]) -> String {
    let name: String = (0..5)
        .map(|i| bits(cid, 103 - i * 8, 96 - i * 8) as u8)
        .filter(|c| (0x20..0x7F).contains(c))
        .map(|c| c as char)
        .collect();
    String::from(name.trim())
}

/// The product name from an eMMC CID: six ASCII characters at bits 103-56
/// (JESD84-B51 7.2.4), one more than the SD card's five at the same offset.
#[cfg(any(feature = "wyse", feature = "virt"))]
fn model_mmc(cid: &[u32; 4]) -> String {
    let name: String = (0..6)
        .map(|i| bits(cid, 103 - i * 8, 96 - i * 8) as u8)
        .filter(|c| (0x20..0x7F).contains(c))
        .map(|c| c as char)
        .collect();
    String::from(name.trim())
}

/// SEC_COUNT, EXT_CSD bytes 212-215 little endian, in 512-byte units
/// (JESD84-B51 7.4.2). For eMMC this, not the CSD, is the capacity.
#[cfg(any(feature = "wyse", feature = "virt"))]
pub fn sec_count(ext: &[u8; 512]) -> u64 {
    u32::from_le_bytes([ext[EXT_SEC_COUNT], ext[EXT_SEC_COUNT + 1], ext[EXT_SEC_COUNT + 2], ext[EXT_SEC_COUNT + 3]]) as u64
}

/// Which timings DEVICE_TYPE (EXT_CSD 196) says the device has, as
/// (High Speed SDR 52 MHz, DDR52, HS200, HS400) (JESD84-B51 7.4.59 Table
/// 137): High Speed SDR is bit 1, DDR52 bits 2-3, HS200 bits 4-5, HS400
/// bits 6-7. Phase 1 drives the first; the rest wait on the Intel vendor
/// register block.
#[cfg(any(feature = "wyse", feature = "virt"))]
pub fn fast_timings(dt: u8) -> (bool, bool, bool, bool) {
    (dt & 0x02 != 0, dt & 0x0C != 0, dt & 0x30 != 0, dt & 0xC0 != 0)
}

fn mhz(hz: u32) -> String {
    let tenths = (hz + 50_000) / 100_000;
    if tenths.is_multiple_of(10) { format!("{} MHz", tenths / 10) } else { format!("{}.{} MHz", tenths / 10, tenths % 10) }
}

struct Mode {
    kind: &'static str,
    hz: u32,
    bits: u8,
}

struct Card {
    host: Ctl,
    rca: u32,
    high: bool,
    mmc: bool,
    blocks: u64,
    cid: [u32; 4],
    read_only: bool,
    fast: bool,
    down: Option<u64>,
    gone: bool,
    jobs: VecDeque<Job>,
    running: Option<Part>,
    finished: Vec<(u64, bool)>,
}

impl Card {
    fn step(&mut self) {
        loop {
            if let Some(part) = self.running {
                let Some(r) = self.host.check_read() else { return };
                self.running = None;
                self.part_done(part, r);
            }
            // `usable` may start the card again, so it comes before the borrow
            // of the job.
            if self.jobs.is_empty() {
                return;
            }
            let total = self.blocks;
            let ok_card = self.usable().is_ok();
            let Some(job) = self.jobs.front_mut() else { return };
            let write = job.write;
            let Some(&(lba, blocks, at)) = job.runs.front().filter(|_| job.ok) else {
                if let Some(job) = self.jobs.pop_front() {
                    self.finished.push((job.req, job.ok));
                }
                continue;
            };
            if !ok_card {
                job.ok = false;
                continue;
            }
            let n = Card::span_of(total, Some(job), lba, blocks as usize);
            let part = Part { lba, n, at };
            let begun = match (write, n > 1) {
                (false, multi) => self.host.begin_read(if multi { 18 } else { 17 }, self.addr(lba), at, n * BLOCK),
                (true, multi) => self.host.begin_write(if multi { 25 } else { 24 }, self.addr(lba), at, n * BLOCK),
            };
            match begun {
                Ok(true) => {
                    self.running = Some(part);
                    return;
                }
                Ok(false) => {
                    if !write {
                        fell_back("the SD host would not start a queued read");
                    }
                    self.part_done(part, Err(Fault::Odd("not started")))
                }
                Err(f) => {
                    if !write {
                        fell_back("the SD host could not start a queued read");
                    }
                    self.part_done(part, Err(f))
                }
            }
        }
    }

    fn part_done(&mut self, part: Part, r: Result<(), Fault>) {
        let write = self.jobs.front().is_some_and(|j| j.write);
        let ok = match r {
            Ok(()) if !write || (part.n > 1 && self.host.waits_for_busy()) || self.ready().is_ok() => true,
            r => {
                if !matches!(r, Err(Fault::Odd(_))) {
                    self.recover();
                }
                if write {
                    let buf = unsafe { core::slice::from_raw_parts(part.at as *const u8, part.n * BLOCK) };
                    self.retry("write", Some(part.lba), |c| c.write_blocks(part.lba, buf)).is_ok()
                } else {
                    let buf = unsafe { core::slice::from_raw_parts_mut(part.at as *mut u8, part.n * BLOCK) };
                    self.retry("read", Some(part.lba), |c| c.read_blocks(part.lba, buf)).is_ok()
                }
            }
        };
        let Some(job) = self.jobs.front_mut() else { return };
        job.ok &= ok;
        // One transfer may cover several runs, see `span_of`.
        let mut take = part.n as u64;
        while take > 0 {
            let Some(run) = job.runs.front_mut() else { break };
            let t = take.min(run.1);
            run.0 += t;
            run.1 -= t;
            run.2 += (t * BLOCK as u64) as usize;
            take -= t;
            if run.1 == 0 {
                job.runs.pop_front();
            }
        }
    }

    fn drain(&mut self) {
        if let Some(part) = self.running.take() {
            let r = self.host.finish_read();
            self.part_done(part, r);
        }
    }

    fn settle(&mut self, clash: impl Fn(&Job) -> bool) {
        loop {
            self.drain();
            if !self.jobs.iter().any(&clash) {
                return;
            }
            self.step();
        }
    }

    fn cmd(&mut self, idx: u8, arg: u32, resp: Resp) -> Result<[u32; 4], Failure> {
        self.host.cmd(idx, arg, resp).map_err(|fault| Failure { cmd: idx, app: false, fault })
    }

    fn status(&mut self, idx: u8, arg: u32, resp: Resp) -> Result<u32, Failure> {
        let r = self.cmd(idx, arg, resp)?[0];
        if r & R1_ERRORS != 0 {
            return Err(Failure { cmd: idx, app: false, fault: Fault::Card(r & R1_ERRORS) });
        }
        Ok(r)
    }

    fn app_prefix(&mut self, idx: u8) -> Result<(), Failure> {
        let r = self.cmd(55, self.rca, Resp::R1)?[0];
        if r & R1_APP == 0 {
            return Err(Failure { cmd: idx, app: true, fault: Fault::Odd("the card did not take an application command") });
        }
        Ok(())
    }

    fn app(&mut self, idx: u8, arg: u32, resp: Resp) -> Result<u32, Failure> {
        self.app_prefix(idx)?;
        let r = self.host.cmd(idx, arg, resp).map_err(|fault| Failure { cmd: idx, app: true, fault })?[0];
        if resp == Resp::R1 && r & R1_ERRORS != 0 {
            return Err(Failure { cmd: idx, app: true, fault: Fault::Card(r & R1_ERRORS) });
        }
        Ok(r)
    }

    fn register(&mut self, idx: u8, app: bool, arg: u32, buf: &mut [u8]) -> Result<(), Failure> {
        if app {
            self.app_prefix(idx)?;
        }
        let size = buf.len();
        self.host.read(idx, arg, size, buf).map_err(|fault| Failure { cmd: idx, app, fault })?;
        Ok(())
    }

    fn start(&mut self) -> Result<Mode, Failure> {
        match self.start_sd() {
            Ok(mode) => Ok(mode),
            // A slot with nothing in it answers nothing, and an eMMC is
            // silent to ACMD41 too, so on a board that can host eMMC one CMD1
            // probe separates the empty slot from the soldered card
            // (JESD84-B51 A.6.1). On the Pis there is no eMMC and the SD path
            // is untouched.
            #[cfg(any(feature = "wyse", feature = "virt"))]
            Err(f) if f.fault == Fault::NoCard => self.start_mmc(),
            Err(f) => Err(f),
        }
    }

    fn start_sd(&mut self) -> Result<Mode, Failure> {
        self.host.reset().map_err(host_failure)?;
        self.rca = 0;
        let mut v2 = false;
        for _ in 0..2 {
            self.cmd(0, 0, Resp::None)?;
            pause(1000);
            match self.cmd(8, IF_COND, Resp::R1) {
                Ok(r) if r[0] & 0xFFF == IF_COND => {
                    v2 = true;
                    break;
                }
                Ok(_) => return Err(Failure { cmd: 8, app: false, fault: Fault::Odd("the card does not take 3.3 V") }),
                Err(f) if matches!(f.fault, Fault::Silent | Fault::Timeout) => {}
                Err(f) => return Err(f),
            }
        }
        let arg = OCR_33V | if v2 { OCR_HIGH | OCR_XPC } else { 0 };
        let deadline = timer::deadline_us(POWER_UP_US);
        let mut first = true;
        let ocr = loop {
            let ocr = match self.app(41, arg, Resp::R3) {
                Ok(ocr) => ocr,
                Err(f) if first && !v2 && f.cmd == 55 && matches!(f.fault, Fault::Silent | Fault::Timeout) => {
                    return Err(Failure { fault: Fault::NoCard, ..f });
                }
                Err(f) => return Err(f),
            };
            first = false;
            if ocr & OCR_READY != 0 {
                break ocr;
            }
            if timer::now() > deadline {
                return Err(Failure { cmd: 41, app: true, fault: Fault::Odd("the card did not finish powering up") });
            }
            pause(10_000);
        };
        if ocr & OCR_33V == 0 {
            return Err(Failure { cmd: 41, app: true, fault: Fault::Odd("the card does not run at 3.3 V") });
        }
        self.high = v2 && ocr & OCR_HIGH != 0;
        self.cid = self.cmd(2, 0, Resp::R2)?;
        for _ in 0..3 {
            self.rca = self.cmd(3, 0, Resp::R1)?[0] & 0xFFFF_0000;
            if self.rca != 0 {
                break;
            }
        }
        if self.rca == 0 {
            return Err(Failure { cmd: 3, app: false, fault: Fault::Odd("the card gave no address") });
        }
        let csd = self.cmd(9, self.rca, Resp::R2)?;
        let (blocks, kind) = capacity(&csd, self.high)
            .ok_or(Failure { cmd: 9, app: false, fault: Fault::Odd("the card's size register is not supported") })?;
        self.blocks = blocks;
        self.read_only = bits(&csd, 13, 12) != 0;
        let switch = bits(&csd, 95, 84) & 1 << 10 != 0;
        let st = self.status(7, self.rca, Resp::R1b)?;
        if st & R1_LOCKED != 0 {
            return Err(Failure { cmd: 7, app: false, fault: Fault::Odd("the card is locked with a password") });
        }
        let mut scr = [0u8; 8];
        self.register(51, true, 0, &mut scr)?;
        if !self.high {
            self.status(16, BLOCK as u32, Resp::R1)?;
        }
        let wide = scr[1] & 0x04 != 0;
        if wide {
            self.app(6, 2, Resp::R1)?;
            self.host.wide(true);
        }
        let mut hz = self.host.clock(DEFAULT_HZ, false).map_err(host_failure)?;
        if self.fast && switch && scr[0] & 0xF >= 1 && self.high_speed()? {
            hz = self.host.clock(HIGH_HZ, true).map_err(host_failure)?;
        }
        let st = self.status(13, self.rca, Resp::R1)?;
        if state(st) != TRAN {
            return Err(Failure { cmd: 13, app: false, fault: Fault::Odd("the card is not ready for transfers") });
        }
        Ok(Mode { kind, hz, bits: if wide { 4 } else { 1 } })
    }

    /// The eMMC bring-up (JESD84-B51 A.6.1): CMD0, CMD1 until the OCR shows
    /// the card ready, CMD2 for the CID, CMD3 with a host-chosen RCA, CMD9,
    /// CMD7 to select, CMD8 to read EXT_CSD, then the two switches - BUS_WIDTH
    /// to 8-bit when the controller has the width, and HS_TIMING to High
    /// Speed. HS200 (6.6.2.2) and HS400 (6.6.2.3) need a tuning run the Intel
    /// vendor register block owns and no public document names those
    /// registers, so phase 1 leaves them alone; a card already sitting in
    /// HS200 or HS400 timing is reported, not driven.
    #[cfg(any(feature = "wyse", feature = "virt"))]
    fn start_mmc(&mut self) -> Result<Mode, Failure> {
        self.host.reset().map_err(host_failure)?;
        self.rca = 0;
        self.mmc = true;
        self.cmd(0, 0, Resp::None)?;
        pause(1000);
        let deadline = timer::deadline_us(POWER_UP_US);
        // A device that is starting may miss the first CMD1. One that has not
        // answered after MMC_SILENT_US is not there: core 0 waits here.
        let silent = timer::deadline_us(MMC_SILENT_US);
        let mut answered = false;
        loop {
            match self.cmd(1, MMC_OCR, Resp::R3) {
                Ok(r) if r[0] & MMC_READY != 0 => break,
                Ok(_) => answered = true,
                Err(f) if f.fault == Fault::Silent && (answered || timer::now() < silent) => {}
                Err(f) => {
                    self.mmc = false;
                    let fault = if f.fault == Fault::Silent { Fault::NoCard } else { f.fault };
                    return Err(Failure { cmd: 1, app: false, fault });
                }
            }
            if timer::now() > deadline {
                return Err(Failure { cmd: 1, app: false, fault: Fault::Odd("the eMMC did not finish powering up") });
            }
            pause(10_000);
        }
        self.cid = self.cmd(2, 0, Resp::R2)?;
        // Kept in the form the commands take it, in the upper half.
        self.rca = MMC_RCA << 16;
        self.status(3, self.rca, Resp::R1)?;
        // CMD9 works in the standby state only, so before CMD7 selects.
        self.cmd(9, self.rca, Resp::R2)?;
        let st = self.status(7, self.rca, Resp::R1b)?;
        if st & R1_LOCKED != 0 {
            return Err(Failure { cmd: 7, app: false, fault: Fault::Odd("the eMMC is locked with a password") });
        }
        let mut ext = [0u8; 512];
        self.register(8, false, 0, &mut ext)?;
        let blocks = sec_count(&ext);
        if blocks == 0 || blocks > u32::MAX as u64 {
            return Err(Failure { cmd: 8, app: false, fault: Fault::Odd("the eMMC's SEC_COUNT is not usable") });
        }
        self.blocks = blocks;
        self.read_only = false;
        self.high = true; // the eMMC is block addressed, so addr() passes the LBA
        // The write-back cache is off after CMD0 (6.6.31) and stays off, so a
        // finished write is on the flash and `flush` has no command to send.
        let mut bits = 1;
        if self.host.wide8(true) {
            bits = 8;
            self.switch(EXT_BUS_WIDTH, 2)?;
        }
        let timing = ext[EXT_HS_TIMING as usize] & 0x0F;
        if timing > 1 {
            // TODO(phase 2): HS200 (JESD84-B51 6.6.2.2, tuning 6.6.5.1) and
            // HS400 (6.6.2.3, Enhanced Strobe 6.15.9) live behind the Intel
            // vendor registers, which no public document names; probe the
            // machine before driving them.
            return Err(Failure { cmd: 8, app: false, fault: Fault::Odd("the eMMC sits in HS200 or HS400 timing, which phase 1 does not drive") });
        }
        let (hs52, _ddr52, _hs200, _hs400) = fast_timings(ext[EXT_DEVICE_TYPE as usize]);
        let mut hz = self.host.clock(DEFAULT_HZ, false).map_err(host_failure)?;
        if timing == 0 && hs52 {
            self.switch(EXT_HS_TIMING, 1)?;
        }
        if timing != 0 || hs52 {
            hz = self.host.clock(HIGH_HZ, true).map_err(host_failure)?;
        }
        let st = self.status(13, self.rca, Resp::R1)?;
        if state(st) != TRAN {
            return Err(Failure { cmd: 13, app: false, fault: Fault::Odd("the eMMC is not ready for transfers") });
        }
        Ok(Mode { kind: "eMMC", hz, bits })
    }

    /// One EXT_CSD byte write through CMD6 SWITCH: access mode 11b writes the
    /// Value byte at Index (JESD84-B51 6.6.1 Table 6), the response is R1b
    /// with busy after it, and SWITCH_ERROR is checked once the card is out
    /// of busy (6.6.1). The argument shape is the one A.6.1 step 23 and
    /// A.6.3 step 35 print.
    #[cfg(any(feature = "wyse", feature = "virt"))]
    fn switch(&mut self, index: u8, value: u8) -> Result<(), Failure> {
        let arg = 3 << 24 | (index as u32) << 16 | (value as u32) << 8;
        self.status(6, arg, Resp::R1b)?;
        let st = self.status(13, self.rca, Resp::R1)?;
        if st & R1_SWITCH_ERROR != 0 {
            return Err(Failure { cmd: 6, app: false, fault: Fault::Odd("the eMMC refused the switch") });
        }
        Ok(())
    }

    fn high_speed(&mut self) -> Result<bool, Failure> {
        let mut s = [0u8; 64];
        self.register(6, false, SWITCH_CHECK, &mut s)?;
        if s[13] & 0x02 == 0 {
            return Ok(false);
        }
        self.register(6, false, SWITCH_SET, &mut s)?;
        if s[16] & 0xF != 1 {
            return Ok(false);
        }
        pause(1000);
        Ok(true)
    }

    fn addr(&self, lba: u64) -> u32 {
        if self.high { lba as u32 } else { (lba * BLOCK as u64) as u32 }
    }

    fn ready(&mut self) -> Result<(), Failure> {
        let deadline = timer::deadline_us(BUSY_US);
        loop {
            let r = self.status(13, self.rca, Resp::R1)?;
            match state(r) {
                TRAN if r & R1_READY != 0 => return Ok(()),
                TRAN | PRG | RCV => {}
                _ => return Err(Failure { cmd: 13, app: false, fault: Fault::Odd("the card is in an unexpected state") }),
            }
            let now = timer::now();
            if now > deadline {
                return Err(Failure { cmd: 13, app: false, fault: Fault::Timeout });
            }
            service(now);
        }
    }

    fn recover(&mut self) {
        self.host.abort();
        let deadline = timer::deadline_us(BUSY_US);
        let mut fails = 0;
        loop {
            match self.cmd(13, self.rca, Resp::R1) {
                Ok(r) => match state(r[0]) {
                    TRAN if r[0] & R1_READY != 0 => return,
                    DATA | RCV => {
                        if self.cmd(12, 0, Resp::R1b).is_err() {
                            self.host.abort();
                        }
                    }
                    TRAN | PRG => {}
                    _ => return,
                },
                Err(_) => {
                    fails += 1;
                    if fails >= STATUS_FAILS {
                        return;
                    }
                    self.host.abort();
                }
            }
            if timer::now() > deadline {
                return;
            }
            pause(1000);
        }
    }

    fn read_blocks(&mut self, lba: u64, buf: &mut [u8]) -> Result<(), Failure> {
        let idx = if buf.len() > BLOCK { 18 } else { 17 };
        let arg = self.addr(lba);
        self.host.read(idx, arg, BLOCK, buf).map_err(|fault| Failure { cmd: idx, app: false, fault })?;
        Ok(())
    }

    fn write_blocks(&mut self, lba: u64, buf: &[u8]) -> Result<(), Failure> {
        let multi = buf.len() > BLOCK;
        let idx = if multi { 25 } else { 24 };
        let arg = self.addr(lba);
        self.host.write(idx, arg, buf).map_err(|fault| Failure { cmd: idx, app: false, fault })?;
        if !(multi && self.host.waits_for_busy()) {
            self.ready()?;
        }
        if self.host.wrote_by_dma() {
            self.prove_write(lba, buf)?;
        }
        Ok(())
    }

    fn prove_write(&mut self, lba: u64, buf: &[u8]) -> Result<(), Failure> {
        let mut back = alloc::vec::Vec::new();
        if back.try_reserve_exact(buf.len()).is_err() {
            return Ok(());
        }
        back.resize(buf.len(), 0);
        self.host.set_pio(true);
        let read = self.read_blocks(lba, &mut back);
        self.host.set_pio(false);
        read?;
        if back == buf {
            self.host.dma_proven();
            return Ok(());
        }
        self.host.dma_off("a write by DMA did not reach the card intact");
        let idx = if buf.len() > BLOCK { 25 } else { 24 };
        self.host.write(idx, self.addr(lba), buf).map_err(|fault| Failure { cmd: idx, app: false, fault })?;
        self.ready()
    }

    fn check_dma(&mut self) -> Option<&'static str> {
        let name = self.host.dma_name()?;
        let n = CHECK_BLOCKS.min(self.blocks.saturating_sub(1) as usize);
        let layout = core::alloc::Layout::from_size_align(n * BLOCK + BLOCK + 64, 4096).ok()?;
        let p = unsafe { alloc::alloc::alloc_zeroed(layout) };
        if n == 0 || p.is_null() {
            return Some(name);
        }
        let space = unsafe { core::slice::from_raw_parts_mut(p, n * BLOCK + BLOCK + 64) };
        let mut pio = alloc::vec![0u8; n * BLOCK];
        self.host.set_pio(true);
        let first = self.read_blocks(0, &mut pio);
        self.host.set_pio(false);
        let bad = match first {
            Err(_) => None,
            Ok(()) => {
                let (direct, rest) = space.split_at_mut(n * BLOCK);
                let mut why = None;
                direct.fill(0xA5);
                if let Err(f) = self.read_blocks(0, direct) {
                    why = Some(alloc::format!("a test read by DMA failed: {f}"));
                } else if direct != pio.as_slice() {
                    why = Some(String::from("a test read by DMA brought back different data"));
                }
                let odd = &mut rest[8..8 + BLOCK];
                if why.is_none() {
                    odd.fill(0x5A);
                    if self.read_blocks(0, odd).is_err() || odd != &pio[..BLOCK] {
                        why = Some(String::from("a test read through the bounce buffer brought back different data"));
                    }
                }
                why
            }
        };
        unsafe { alloc::alloc::dealloc(p, layout) };
        if let Some(why) = bad {
            self.recover();
            self.host.dma_off(&why);
            return None;
        }
        Some(name)
    }

    fn describe(&self, mode: &Mode) -> String {
        format!(
            "{}-bit {}{}",
            mode.bits,
            mhz(mode.hz),
            if self.host.low_voltage() { ", 1.8 V signalling" } else { "" }
        )
    }

    fn kind_word(&self) -> &'static str {
        if self.mmc { "eMMC" } else { "SD" }
    }

    fn revive(&mut self, why: Option<Failure>) -> Result<(), block::Error> {
        let (cid, blocks, high) = (self.cid, self.blocks, self.high);
        self.fast = false;
        match self.start() {
            Ok(mode) if self.cid == cid && self.blocks == blocks && self.high == high => {
                self.down = None;
                let after = why.map(|f| format!(" after {f}")).unwrap_or_default();
                println!("{NAME}: reinitialised the {} card at {}{after}", self.kind_word(), self.describe(&mode));
                Ok(())
            }
            Ok(_) => {
                self.gone = true;
                block::remove(ID.load(Ordering::Relaxed));
                println!("{NAME}: a different {} card is in the slot; it is not used until a restart", self.kind_word());
                Err(block::Error::Gone)
            }
            Err(f) => {
                if self.down.is_none() {
                    println!("{NAME}: the {} card stopped responding ({f})", self.kind_word());
                }
                self.down = Some(timer::now());
                Err(block::Error::Io)
            }
        }
    }

    fn usable(&mut self) -> Result<(), block::Error> {
        if self.gone {
            return Err(block::Error::Gone);
        }
        match self.down {
            None => Ok(()),
            Some(t) if timer::now() < t.saturating_add(timer::us_to_ticks(DOWN_US)) => Err(block::Error::Io),
            Some(_) => self.revive(None),
        }
    }

    fn retry(
        &mut self,
        what: &str,
        lba: Option<u64>,
        mut op: impl FnMut(&mut Self) -> Result<(), Failure>,
    ) -> Result<(), block::Error> {
        self.usable()?;
        let mut last = None;
        for round in 0..2 {
            if round == 1 {
                self.revive(last)?;
            }
            for _ in 0..TRIES {
                match op(self) {
                    Ok(()) => return Ok(()),
                    Err(f) => {
                        last = Some(f);
                        self.recover();
                    }
                }
            }
        }
        match (last, lba) {
            (Some(f), Some(lba)) => println!("{NAME}: {what} at block {lba} failed: {f}"),
            (Some(f), None) => println!("{NAME}: {what} failed: {f}"),
            _ => {}
        }
        Err(block::Error::Io)
    }

    /// The blocks one transfer takes: the front run of the job and the runs
    /// after it, as long as they follow it on the card and in memory. Never
    /// the card's last block together with others.
    fn span_of(blocks: u64, job: Option<&Job>, at: u64, left: usize) -> usize {
        let mut n = left.min(MAX_BLOCKS);
        if let Some(job) = job
            && n == left
        {
            let from = job.runs[0].2;
            for &(lba, more, to) in job.runs.iter().skip(1) {
                if n == MAX_BLOCKS || lba != at + n as u64 || to != from + n * BLOCK {
                    break;
                }
                n = (n + more as usize).min(MAX_BLOCKS);
            }
        }
        if n > 1 && at + n as u64 == blocks { n - 1 } else { n }
    }

    fn check(&self, lba: u64, len: usize) -> Result<(), block::Error> {
        let n = (len / BLOCK) as u64;
        if len == 0 || !len.is_multiple_of(BLOCK) || lba.checked_add(n).is_none_or(|end| end > self.blocks) {
            return Err(block::Error::Range);
        }
        Ok(())
    }
}

fn capacity(csd: &[u32; 4], high: bool) -> Option<(u64, &'static str)> {
    match bits(csd, 127, 126) {
        0 if !high => {
            let len = bits(csd, 83, 80);
            if !(9..=11).contains(&len) {
                return None;
            }
            let size = bits(csd, 73, 62) as u64 + 1;
            let mult = bits(csd, 49, 47);
            Some((size << (mult + 2 + len - 9), "SDSC"))
        }
        1 if high => {
            let size = bits(csd, 69, 48);
            Some(((size as u64 + 1) << 10, if size > SDHC_MAX_SIZE { "SDXC" } else { "SDHC" }))
        }
        _ => None,
    }
}

impl block::Device for Card {
    fn block_size(&self) -> usize {
        BLOCK
    }

    fn blocks(&self) -> u64 {
        self.blocks
    }

    fn read_only(&self) -> bool {
        self.read_only
    }

    fn read(&mut self, lba: u64, buf: &mut [u8]) -> Result<(), block::Error> {
        self.check(lba, buf.len())?;
        let n = (buf.len() / BLOCK) as u64;
        self.settle(|j| j.write && j.overlaps(lba, n));
        let mut at = lba;
        let mut rest = buf;
        while !rest.is_empty() {
            let n = Card::span_of(self.blocks, None, at, rest.len() / BLOCK);
            let (part, tail) = rest.split_at_mut(n * BLOCK);
            self.retry("read", Some(at), |c| c.read_blocks(at, part))?;
            at += n as u64;
            rest = tail;
        }
        Ok(())
    }

    fn write(&mut self, lba: u64, buf: &[u8]) -> Result<(), block::Error> {
        if self.read_only {
            return Err(block::Error::ReadOnly);
        }
        self.check(lba, buf.len())?;
        let n = (buf.len() / BLOCK) as u64;
        self.settle(|j| j.write || j.overlaps(lba, n));
        let mut at = lba;
        let mut rest = buf;
        while !rest.is_empty() {
            let n = Card::span_of(self.blocks, None, at, rest.len() / BLOCK);
            let (part, tail) = rest.split_at(n * BLOCK);
            self.retry("write", Some(at), |c| c.write_blocks(at, part))?;
            at += n as u64;
            rest = tail;
        }
        Ok(())
    }

    fn flush(&mut self) -> Result<(), block::Error> {
        self.settle(|j| j.write);
        self.retry("flush", None, |c| c.ready())
    }

    fn queues(&self) -> bool {
        self.host.can_queue() && !self.gone
    }

    fn room(&self) -> usize {
        if self.host.can_queue() && !self.gone { depth().saturating_sub(self.jobs.len()) } else { 0 }
    }

    fn depth(&self) -> usize {
        if self.host.can_queue() && !self.gone { depth() } else { 0 }
    }

    fn queue(&mut self, req: u64, runs: &[(u64, u64, usize)], write: bool) -> bool {
        if !self.host.can_queue() || self.gone || (write && self.read_only) || self.jobs.len() >= depth() || runs.iter().any(|&(lba, n, _)| self.check(lba, n as usize * BLOCK).is_err()) {
            return false;
        }
        self.jobs.push_back(Job { req, runs: runs.iter().copied().collect(), ok: true, write });
        if self.running.is_none() {
            self.step();
        }
        true
    }

    fn progress(&mut self, done: &mut dyn FnMut(u64, bool)) {
        self.step();
        for (req, ok) in self.finished.drain(..) {
            done(req, ok);
        }
    }
}

fn depth() -> usize {
    DEPTH.load(Ordering::Relaxed)
}

#[cfg(feature = "qemu")]
pub fn set_depth(n: Option<usize>) -> usize {
    if let Some(n) = n {
        DEPTH.store(n.clamp(1, QUEUE), Ordering::Relaxed);
    }
    depth()
}

/// The GIC host's entry: the controller answers on its own door, and the
/// card behind it registers as the system disk under `mmc0`.
#[cfg(not(feature = "wyse"))]
pub fn init() {
    let host = match Ctl::open() {
        Ok(host) => host,
        Err(Fault::Absent) if cfg!(feature = "virt") => return,
        Err(f) => {
            println!("{NAME}: SD card controller not started: {f}");
            return;
        }
    };
    bring_up(host, NAME, true);
}

/// One card, one name, one registration: the bring-up both `init` paths end
/// in. The name is the device's; the label is what the model string says.
fn bring_up(host: Ctl, dev: &str, system: bool) {
    let mut card =
        Card { host, rca: 0, high: false, mmc: false, blocks: 0, cid: [0; 4], read_only: false, fast: true, down: None, gone: false, jobs: VecDeque::new(), running: None, finished: Vec::new() };
    let mode = match card.start() {
        Ok(mode) => mode,
        Err(f) if f.fault == Fault::NoCard => {
            println!("{dev}: no {} card", card.kind_word());
            return;
        }
        Err(_) => {
            card.fast = false;
            match card.start() {
                Ok(mode) => mode,
                Err(f) => {
                    println!("{dev}: {} card not started: {f}", card.kind_word());
                    return;
                }
            }
        }
    };
    let dma = card.check_dma();
    let irq = dma.and_then(|_| card.host.interrupts(card.rca));
    #[cfg(all(feature = "wyse", target_os = "none"))]
    self_test(&mut card);
    #[cfg(any(feature = "wyse", feature = "virt"))]
    let name = if card.mmc { model_mmc(&card.cid) } else { model(&card.cid) };
    #[cfg(not(any(feature = "wyse", feature = "virt")))]
    let name = model(&card.cid);
    let line = format!(
        "{dev}: {} card {} \"{name}\", {}, {}{}{}",
        card.kind_word(),
        mode.kind,
        block::size_text(card.blocks as u128 * BLOCK as u128),
        card.describe(&mode),
        match (dma, irq) {
            (Some(d), Some((i, how))) => format!(", {d} with interrupt {i} ({how})"),
            (Some(d), None) => format!(", {d}, polled"),
            _ => String::new(),
        },
        if card.read_only { ", read-only" } else { "" }
    );
    let label = if name.is_empty() { alloc::format!("{} card", card.kind_word()) } else { name };
    let id = if system { block::add_system(dev, &label, Box::new(card)) } else { block::add(dev, &label, false, Box::new(card)) };
    ID.store(id, Ordering::Relaxed);
    println!("{line}");
}

/// The PCI function the controller sits on, found by [`find_host`]. The
/// interrupt needs it to aim the MSI, and the self-test asks its vendor of
/// it, so it outlives `init`.
#[cfg(feature = "wyse")]
static FUNCTION: crate::sync::SpinLock<Option<&'static crate::pci::Function>> = crate::sync::SpinLock::new(None);

/// The claim on that function: the BAR mapping and the mastering it carries
/// live as long as the function is claimed, so the claim outlives `init` too.
#[cfg(feature = "wyse")]
static CLAIM: crate::sync::SpinLock<Option<crate::pci::Claim>> = crate::sync::SpinLock::new(None);

/// The interrupt the front end wired: zero for none, an MSI vector in the
/// low word, or bit 32 set with the legacy GSI. The handler counts it; the
/// core that waits for a transfer parks on its own timer and reads the status
/// the count marks.
#[cfg(feature = "wyse")]
static WYSE_IRQ: AtomicU64 = AtomicU64::new(0);

/// A legacy pin the function has, before the probe decided: the GSI in the
/// low word, and in bits 16 and 17 the polarity and trigger the MADT asks
/// for, which is how COM1 is routed. Zero when there is nothing to route.
#[cfg(feature = "wyse")]
static WYSE_INTX: AtomicU32 = AtomicU32::new(0);

#[cfg(feature = "wyse")]
fn wyse_msi() -> Option<u32> {
    let v = WYSE_IRQ.load(Ordering::Relaxed);
    (v != 0 && v >> 32 == 0).then_some(v as u32)
}

/// The GSI of a routed legacy line, `None` until the probe has accepted it:
/// a line that is only half wired must not be masked or unmasked by anyone.
#[cfg(feature = "wyse")]
fn wyse_intx_gsi() -> Option<u32> {
    let v = WYSE_IRQ.load(Ordering::Relaxed);
    (v >> 32 != 0).then_some((WYSE_INTX.load(Ordering::Relaxed) & 0xFFFF) as u32)
}

/// The IDT entry the wired interrupt lands in, MSI or legacy. It counts, and
/// it masks a level line; waking the core that waits is the timer's job, and
/// the wait is bounded by the next service tick, not by the interrupt.
#[cfg(all(feature = "wyse", target_os = "none"))]
pub fn irq_entry(_cookie: usize) {
    on_irq();
}

/// Mask or unmask the routed legacy line. The unmask is the next transfer's
/// to lift, and it happens only after the status the previous one set was
/// cleared, so an old assert cannot ride through it.
#[cfg(feature = "wyse")]
fn intx_mask(gsi: u32, masked: bool) {
    #[cfg(target_os = "none")]
    crate::irq::x86::mask_gsi(gsi, masked);
    #[cfg(not(target_os = "none"))]
    { let _ = (gsi, masked); }
}

/// The one chance a function without an MSI capability has at an interrupt:
/// route its legacy pin through the I/O APIC, fire a CMD13 at the card, and
/// keep the route only if the line moved. A pin that does not fire goes back
/// to its masked hole and the card runs on timers, which is exactly how it
/// ran before this function existed.
#[cfg(feature = "wyse")]
fn try_intx(host: &mut Ctl, rca: u32) -> Option<(u32, &'static str)> {
    #[cfg(target_os = "none")]
    {
        use crate::ioapic::{Polarity, Trigger};
        let raw = WYSE_INTX.load(Ordering::Relaxed);
        let gsi = (raw & 0xFFFF) as u32;
        let polarity = if raw >> 16 & 1 != 0 { Polarity::Low } else { Polarity::High };
        let trigger = if raw >> 17 & 1 != 0 { Trigger::Level } else { Trigger::Edge };
        let core = crate::irq::x86::pick_core();
        let Some(vector) = crate::irq::x86::route_gsi(gsi, polarity, trigger, core, crate::irq::Handler::Entry(irq_entry, 0)) else {
            return None;
        };
        if !host.probe_intx(rca) {
            crate::irq::x86::free(core, vector);
            crate::irq::x86::mask_gsi(gsi, true);
            return None;
        }
        WYSE_IRQ.store(1 << 32 | gsi as u64, Ordering::Relaxed);
        Some((gsi, "INTx"))
    }
    #[cfg(not(target_os = "none"))]
    { let _ = (host, rca); None }
}

/// The Wyse 5070's eMMC first, by its function; then any SD host class
/// function, which is where QEMU's `sdhci-pci` (1b36:0007, class 08/08/01)
/// is found in the test machine. The 5070's function enumerates under the
/// legacy class, so the class walk looks at both 05 and 08.
#[cfg(feature = "wyse")]
pub fn find_host(table: &'static crate::pci::Pci) -> Option<&'static crate::pci::Function> {
    // The eMMC is the fixed disk and the reader is a slot, so the eMMC wins
    // even when the reader happens to scan first.
    table
        .find_where(|f| f.vendor == 0x8086 && f.device == 0x31cc)
        .or_else(|| table.find_where(|f| f.vendor == 0x8086 && f.device == 0x31d0))
        .or_else(|| table.iter().find(|f| f.class == 0x08 && (f.subclass == 0x05 || f.subclass == 0x08)))
}

/// The guarded boot-time self-test: write a pattern to sector zero and read
/// it back through whatever path the card settled on, DMA or PIO.
///
/// The guard is the function's vendor. QEMU's Red Hat `sdhci-pci` (1b36)
/// presents a file image from the command line; any other function is real
/// hardware, and its sector zero is somebody's disk, so it is never written.
/// The QEMU image is not scratch as much as it used to look: the card tests
/// (`storegrow`, `sd`, `persist`) boot the same file again and read the state
/// their previous boot left, so the sector's old contents are put back when
/// the round trip ends. A failure prints and moves on: the card is registered
/// either way, and the first real DMA write proves the same thing again,
/// quietly, in `prove_write`.
#[cfg(all(feature = "wyse", target_os = "none"))]
fn self_test(card: &mut Card) {
    let Some(f) = *FUNCTION.lock() else {
        return;
    };
    if f.vendor != 0x1B36 {
        return;
    }
    let mut back = [0u8; BLOCK];
    let mut pattern = [0u8; BLOCK];
    for (i, b) in pattern.iter_mut().enumerate() {
        *b = ((i & 0xFF) ^ 0xA5) as u8;
    }
    let mut saved = [0u8; BLOCK];
    let read = card.read_blocks(0, &mut saved);
    if read.is_err() {
        println!("{EMMC}: self-test skipped: the sector cannot be read ({read:?})");
        return;
    }
    let wrote = card.write_blocks(0, &pattern);
    let got = card.read_blocks(0, &mut back);
    let restored = card.write_blocks(0, &saved);
    let round = match (wrote, &got) {
        (Ok(()), Ok(())) if back == pattern => Ok(()),
        (w, r) => Err((w, r)),
    };
    match (round, restored) {
        (Ok(()), Ok(())) => println!("{EMMC}: self-test: wrote and read back sector 0"),
        (Ok(()), Err(e)) => println!("{EMMC}: self-test lost the sector: restore {e:?}"),
        (Err((w, r)), _) => println!("{EMMC}: self-test failed: write {w:?}, read {r:?}"),
    }
}

/// The memory for the ADMA2 descriptors. `crate::dma` hands out a range that
/// a driver gives it, and the only other giver here, the network driver,
/// starts later. In `.bss` by name: the linker would put a zero array of this
/// size among the read-only pages.
#[cfg(all(feature = "wyse", target_os = "none"))]
#[repr(align(4096))]
struct EmmcPool([u8; crate::dma::POOL_SIZE as usize]);
#[cfg(all(feature = "wyse", target_os = "none"))]
#[unsafe(link_section = ".bss.emmcpool")]
static EMMC_POOL: EmmcPool = EmmcPool([0; crate::dma::POOL_SIZE as usize]);

#[cfg(all(feature = "wyse", target_os = "none"))]
fn install_pool() {
    if crate::dma::installed() {
        return;
    }
    let base = core::ptr::addr_of!(EMMC_POOL) as *mut u8;
    unsafe { core::ptr::write_bytes(base, 0, crate::dma::POOL_SIZE as usize) };
    crate::dma::set_pool(base as u64, base as u64 + crate::dma::POOL_SIZE as u64);
}

/// The Wyse 5070's eMMC, brought up as the second disk: the SD host function
/// is found on the PCI bus, claimed and given its interrupt, and the card
/// that answers in it registers under `emmc`. QEMU's `sdhci-pci` runs the
/// same path with a file image for a card.
///
/// Cost: one pass of the table and one PCI claim at boot; an MSI message
/// when the function has one; one CMD13 probe when it does not; one guarded
/// sector write when it is the QEMU function. Nothing here runs after boot.
#[cfg(all(feature = "wyse", target_os = "none"))]
pub fn init(_acpi: &crate::acpi::Acpi) {
    if CLAIM.lock().is_some() {
        return;
    }
    install_pool();
    let Some(f) = find_host(crate::pci::table()) else {
        println!("{NAME}: no SD host function on the bus");
        return;
    };
    *FUNCTION.lock() = Some(f);
    let Some(claim) = crate::pci::claim(f) else {
        println!("{NAME}: the SD host function is not claimable");
        return;
    };
    let Some((at, _)) = claim.bar(0) else {
        println!("{NAME}: the SD host function has no memory BAR 0");
        crate::pci::release(&claim);
        return;
    };
    sdhci::wyse_base(at as usize);
    // MSI first: the message names the core the vector lives on, and a
    // level legacy pin shared with anything else is not worth arming.
    if let Some((core, msg)) = claim.enable_msi_any(crate::irq::Handler::Entry(irq_entry, 0)) {
        WYSE_IRQ.store(msg.vector() as u64, Ordering::Relaxed);
        println!("{EMMC}: MSI to core {core}, vector {}", msg.vector());
    } else if let Some(gsi) = crate::pci::intx_gsi(f) {
        // The fallback until the probe decides: GSI in the low word, active low
        // in bit 16, level in bit 17. Every PCI INTx pin is both; the MADT's
        // overrides are about the ISA sources.
        WYSE_INTX.store(gsi | (1 << 16) | (1 << 17), Ordering::Relaxed);
    }
    let host = match Ctl::open() {
        Ok(host) => host,
        Err(Fault::Absent) => {
            println!("{NAME}: controller not present");
            crate::pci::release(&claim);
            return;
        }
        Err(f) => {
            println!("{NAME}: controller not started: {f}");
            crate::pci::release(&claim);
            return;
        }
    };
    *CLAIM.lock() = Some(claim);
    // Every SD host function on this board registers as `emmc`, the emulator's
    // included: the eMMC install tests present the target disk through QEMU's
    // `sdhci-pci` and expect the installer to list it as eMMC.
    bring_up(host, EMMC, false);
}

/// The host check's entry: the fake controller answers at any address and
/// routes no interrupt, so this just opens it and lets the card register,
/// which is how the same front end builds on the development machine.
#[cfg(all(feature = "wyse", not(target_os = "none")))]
pub fn init() {
    sdhci::wyse_base(1);
    let host = match Ctl::open() {
        Ok(host) => host,
        Err(f) => {
            println!("{NAME}: controller not started: {f}");
            return;
        }
    };
    bring_up(host, EMMC, false);
}
