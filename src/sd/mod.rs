use alloc::boxed::Box;
use alloc::format;
use alloc::string::String;
use core::fmt;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use crate::{block, power, println, timer, usb};

#[cfg(any(feature = "pi4", feature = "pi5"))]
mod sdhci;
#[cfg(feature = "pi3")]
mod sdhost;

#[cfg(any(feature = "pi4", feature = "pi5"))]
use sdhci::Sdhci as Ctl;
#[cfg(feature = "pi3")]
use sdhost::Sdhost as Ctl;

const NAME: &str = "mmc0";
const BLOCK: usize = 512;
const MAX_BLOCKS: usize = 256;
const INIT_HZ: u32 = 400_000;
const DEFAULT_HZ: u32 = 25_000_000;
const HIGH_HZ: u32 = 50_000_000;

const CMD_US: u64 = 100_000;
const DATA_US: u64 = 1_000_000;
const BUSY_US: u64 = 5_000_000;
const POWER_UP_US: u64 = 2_000_000;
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

static ID: AtomicU32 = AtomicU32::new(0);
static NEXT_SERVICE: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy, PartialEq, Debug)]
enum Fault {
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
    fn cmd(&mut self, idx: u8, arg: u32, resp: Resp) -> Result<[u32; 4], Fault>;
    fn read(&mut self, idx: u8, arg: u32, size: usize, buf: &mut [u8]) -> Result<u32, Fault>;
    fn write(&mut self, idx: u8, arg: u32, buf: &[u8]) -> Result<u32, Fault>;
    fn abort(&mut self);
    fn low_voltage(&self) -> bool {
        false
    }
}

fn service(now: u64) {
    if now < NEXT_SERVICE.load(Ordering::Relaxed) {
        return;
    }
    NEXT_SERVICE.store(now + timer::us_to_ticks(SERVICE_US), Ordering::Relaxed);
    usb::poll_input(now);
    power::watchdog_pet(crate::WATCHDOG_SECONDS);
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

fn mhz(hz: u32) -> String {
    let tenths = (hz + 50_000) / 100_000;
    if tenths.is_multiple_of(10) { format!("{} MHz", tenths / 10) } else { format!("{}.{} MHz", tenths / 10, tenths % 10) }
}

struct Mode {
    kind: &'static str,
    hz: u32,
    wide: bool,
}

struct Card {
    host: Ctl,
    rca: u32,
    high: bool,
    blocks: u64,
    cid: [u32; 4],
    read_only: bool,
    fast: bool,
    down: Option<u64>,
    gone: bool,
}

impl Card {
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
        Ok(Mode { kind, hz, wide })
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
        let idx = if buf.len() > BLOCK { 25 } else { 24 };
        let arg = self.addr(lba);
        self.host.write(idx, arg, buf).map_err(|fault| Failure { cmd: idx, app: false, fault })?;
        self.ready()
    }

    fn describe(&self, mode: &Mode) -> String {
        format!(
            "{}-bit {}{}",
            if mode.wide { 4 } else { 1 },
            mhz(mode.hz),
            if self.host.low_voltage() { ", 1.8 V signalling" } else { "" }
        )
    }

    fn revive(&mut self, why: Option<Failure>) -> Result<(), block::Error> {
        let (cid, blocks, high) = (self.cid, self.blocks, self.high);
        self.fast = false;
        match self.start() {
            Ok(mode) if self.cid == cid && self.blocks == blocks && self.high == high => {
                self.down = None;
                let after = why.map(|f| format!(" after {f}")).unwrap_or_default();
                println!("{NAME}: reinitialised the SD card at {}{after}", self.describe(&mode));
                Ok(())
            }
            Ok(_) => {
                self.gone = true;
                block::remove(ID.load(Ordering::Relaxed));
                println!("{NAME}: a different SD card is in the slot; it is not used until a restart");
                Err(block::Error::Gone)
            }
            Err(f) => {
                if self.down.is_none() {
                    println!("{NAME}: the SD card stopped responding ({f})");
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

    fn span(&self, at: u64, left: usize) -> usize {
        let n = left.min(MAX_BLOCKS);
        if n > 1 && at + n as u64 == self.blocks { n - 1 } else { n }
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
        let mut at = lba;
        let mut rest = buf;
        while !rest.is_empty() {
            let n = self.span(at, rest.len() / BLOCK);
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
        let mut at = lba;
        let mut rest = buf;
        while !rest.is_empty() {
            let n = self.span(at, rest.len() / BLOCK);
            let (part, tail) = rest.split_at(n * BLOCK);
            self.retry("write", Some(at), |c| c.write_blocks(at, part))?;
            at += n as u64;
            rest = tail;
        }
        Ok(())
    }

    fn flush(&mut self) -> Result<(), block::Error> {
        self.retry("flush", None, |c| c.ready())
    }
}

pub fn init() {
    let host = match Ctl::open() {
        Ok(host) => host,
        Err(f) => {
            println!("{NAME}: SD card controller not started: {f}");
            return;
        }
    };
    let mut card =
        Card { host, rca: 0, high: false, blocks: 0, cid: [0; 4], read_only: false, fast: true, down: None, gone: false };
    let mode = match card.start() {
        Ok(mode) => mode,
        Err(f) if f.fault == Fault::NoCard => {
            println!("{NAME}: no SD card");
            return;
        }
        Err(_) => {
            card.fast = false;
            match card.start() {
                Ok(mode) => mode,
                Err(f) => {
                    println!("{NAME}: SD card not started: {f}");
                    return;
                }
            }
        }
    };
    let name = model(&card.cid);
    let line = format!(
        "{NAME}: SD card {} \"{name}\", {}, {}{}",
        mode.kind,
        block::size_text(card.blocks as u128 * BLOCK as u128),
        card.describe(&mode),
        if card.read_only { ", read-only" } else { "" }
    );
    let label = if name.is_empty() { String::from("SD card") } else { name };
    ID.store(block::add_system(NAME, &label, Box::new(card)), Ordering::Relaxed);
    println!("{line}");
}
