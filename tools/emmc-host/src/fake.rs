//! A fake SDHCI controller and the globals the stub `Mmio` routes through.
//!
//! The controller models exactly the bits the driver relies on: the register
//! file at the HC 4.20 offsets, commands answered with the responses the card
//! models give (SD with ACMD41, eMMC with CMD1 and an EXT_CSD), data moved by
//! programmed I/O or by walking the ADMA2 descriptor table the driver built,
//! and the interrupt status the driver polls. Every command is recorded with
//! its argument, in order, so a check can pin the init sequence against
//! JESD84-B51.

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use std::collections::BTreeMap;
use std::sync::Mutex;

/// Tests that share the one controller take this in turn.
pub static GUARD: Mutex<()> = Mutex::new(());

static LOG: Mutex<Vec<String>> = Mutex::new(Vec::new());

pub fn log(args: core::fmt::Arguments<'_>) {
    LOG.lock().unwrap().push(alloc::format!("{args}"));
}

pub fn log_lines() -> Vec<String> {
    std::mem::take(&mut *LOG.lock().unwrap())
}

// Register offsets, byte addresses (HC 4.20 §2.2).
const BLKSIZECNT: usize = 0x04;
const ARG1: usize = 0x08;
const CMDTM: usize = 0x0C;
const RESP0: usize = 0x10;
const RESP3: usize = 0x1C;
const DATA: usize = 0x20;
const STATUS: usize = 0x24;
const CONTROL0: usize = 0x28;
const CONTROL1: usize = 0x2C;
const INTERRUPT: usize = 0x30;
const CAPS: usize = 0x40;
const ADMA_ADDR: usize = 0x58;
const ADMA_ADDR_HI: usize = 0x5C;
const VERSION: usize = 0xFC;

const CMD_DONE: u32 = 1 << 0;
const DATA_DONE: u32 = 1 << 1;
const CMD_TIMEOUT: u32 = 1 << 16; // the error half, bit 16: no response came

const CAN_WRITE: u32 = 1 << 10;
const CAN_READ: u32 = 1 << 11;

const SRST: u32 = 7 << 24;
const CLK_STABLE: u32 = 1 << 1;

/// R1 in the transfer state with READY_FOR_DATA set: state bits 12:9 = 0100,
/// bit 8. No error bits.
const R1_TRAN_READY: u32 = 0x0900;

static BUS: Mutex<Option<Fake>> = Mutex::new(None);

pub fn install(fake: Fake) {
    *BUS.lock().unwrap() = Some(fake);
}

pub fn read(offset: usize) -> u32 {
    BUS.lock().unwrap().as_mut().unwrap().read(offset)
}

pub fn write(offset: usize, value: u32) {
    BUS.lock().unwrap().as_mut().unwrap().write(offset, value)
}

/// The commands the controller saw, in order, with their arguments.
pub fn cmds() -> Vec<(u8, u32)> {
    BUS.lock().unwrap().as_ref().map(|f| f.cmds.clone()).unwrap_or_default()
}

/// One register of the controller, by byte offset.
pub fn dword(offset: usize) -> u32 {
    BUS.lock().unwrap().as_ref().map(|f| f.regs[offset / 4]).unwrap_or(0)
}

pub struct Fake {
    pub regs: [u32; 0x400],
    /// Every command issued, with its argument, in order.
    pub cmds: Vec<(u8, u32)>,
    /// The card model: an SD card answers ACMD41, an eMMC answers CMD1.
    pub sd: bool,
    pub ext: [u8; 512],
    /// Blocks written through the controller, by first LBA.
    pub store: BTreeMap<u32, Vec<u8>>,
    /// The OCR ACMD41 answers with; the busy bit clears for the tests that
    /// want to see the retry loop.
    pub ocr: u32,
    phase: Option<Phase>,
    writes: Vec<u8>,
}

enum Phase {
    /// A programmed-I/O read: the bytes, and how far along.
    Pio { bytes: Vec<u8>, at: usize },
    /// A programmed-I/O write waiting for its bytes to arrive.
    PioWrite { total: usize },
}

impl Fake {
    /// A controller with the capabilities the Wyse block is expected to carry
    /// (docs/emmc-pci.md §2): 3.00, 200 MHz, ADMA2, 8-bit and 64-bit
    /// addressing, an embedded slot. `sd` picks the card model on the bus.
    pub fn new(sd: bool) -> Fake {
        let mut regs = [0u32; 0x400];
        regs[VERSION / 4] = 0x0003_0000;
        regs[CAPS / 4] = 200 << 8 | 1 << 19 | 1 << 24 | 1 << 26 | 1 << 30 | 1 << 18 | 1 << 28;
        regs[STATUS / 4] = CAN_READ | CAN_WRITE;
        let mut ext = [0u8; 512];
        // SEC_COUNT 100_000 sectors (JESD84-B51 7.4.2), DEVICE_TYPE 0x0B
        // (High Speed at 26 and 52 MHz plus DDR52, 7.4.59), timing and width
        // at their power-on values (7.4.65, 7.4.67).
        ext[212] = 0xA0;
        ext[213] = 0x86;
        ext[214] = 0x01;
        ext[196] = 0x0B;
        Fake { regs, cmds: Vec::new(), sd, ext, store: BTreeMap::new(), ocr: 0xC0FF_8080, phase: None, writes: Vec::new() }
    }

    fn reset_regs(&mut self) {
        let keep = [self.regs[VERSION / 4], self.regs[CAPS / 4], self.regs[0x44 / 4], self.regs[0x48 / 4]];
        self.regs = [0u32; 0x400];
        self.regs[VERSION / 4] = keep[0];
        self.regs[CAPS / 4] = keep[1];
        self.regs[0x44 / 4] = keep[2];
        self.regs[0x48 / 4] = keep[3];
        self.regs[STATUS / 4] = CAN_READ | CAN_WRITE;
        self.phase = None;
    }

    pub fn read(&mut self, offset: usize) -> u32 {
        match offset {
            DATA => self.data_read(),
            _ if offset % 4 == 0 && offset < self.regs.len() * 4 => self.regs[offset / 4],
            _ => 0,
        }
    }

    pub fn write(&mut self, offset: usize, value: u32) {
        match offset {
            BLKSIZECNT => self.regs[BLKSIZECNT / 4] = value,
            ARG1 => self.regs[ARG1 / 4] = value,
            CMDTM => self.command(value),
            DATA => self.data_write(value),
            CONTROL1 => self.control1(value),
            INTERRUPT => self.regs[INTERRUPT / 4] &= !value, // write one to clear
            _ if offset % 4 == 0 && offset < self.regs.len() * 4 => self.regs[offset / 4] = value,
            _ => {}
        }
    }

    fn control1(&mut self, value: u32) {
        if value & SRST != 0 {
            // A software reset clears everything but the identity registers,
            // and the reset bits themselves clear when the reset is done
            // (HC 4.20 §3.10).
            self.reset_regs();
            return;
        }
        self.regs[CONTROL1 / 4] = value | CLK_STABLE;
    }

    fn command(&mut self, value: u32) {
        let tm = value & 0x3FF;
        let idx = ((value >> 24) & 0x3F) as u8;
        let arg = self.regs[ARG1 / 4];
        let data = (value >> 21) & 1 != 0; // Data Present Select
        self.cmds.push((idx, arg));
        if data {
            let size = (self.regs[BLKSIZECNT / 4] & 0xFFFF) as usize;
            let count = ((self.regs[BLKSIZECNT / 4] >> 16) & 0xFFFF).max(1) as usize;
            self.start_data(idx, arg, size, count, tm & 1 != 0, tm & 0x10 != 0);
            if count > 1 {
                // The Auto CMD12 traceback the driver reads after a multi-block
                // transfer: the card, idle and ready.
                self.regs[RESP3 / 4] = R1_TRAN_READY;
            }
        }
        self.respond(idx, arg, (value >> 16) & 7, data);
        self.set_status(CMD_DONE);
        if data && self.phase.is_none() {
            // A transfer that finished inside start_data (ADMA, or a read the
            // fake serves in one go) is already complete.
            self.set_status(DATA_DONE);
        }
    }

    fn start_data(&mut self, idx: u8, arg: u32, size: usize, count: usize, dma: bool, read: bool) {
        let total = size * count;
        if dma {
            let mut bytes = if idx == 8 { self.ext.to_vec() } else { self.source(arg, total) };
            // Walk the descriptor table the driver built (HC 4.20 §1.13.3):
            // the attribute word with its length first, the address after,
            // 8 bytes a line in 32-bit mode and 16 in 64-bit.
            let table = (self.regs[ADMA_ADDR / 4] as u64) | (self.regs[ADMA_ADDR_HI / 4] as u64) << 32;
            let wide = (self.regs[CONTROL0 / 4] >> 3) & 3 == 3;
            let mut at = table;
            let mut done = 0;
            while done < total {
                let attr = get(at);
                let len = ((attr >> 16) & 0xFFFF) as usize;
                let addr = if wide { get(at + 4) as u64 | (get(at + 8) as u64) << 32 } else { get(at + 4) as u64 };
                let n = len.min(total - done);
                if read {
                    for i in 0..n {
                        unsafe { ((addr + i as u64) as *mut u8).write_volatile(bytes[done + i]) };
                    }
                } else {
                    for i in 0..n {
                        bytes[done + i] = unsafe { ((addr + i as u64) as *const u8).read_volatile() };
                    }
                }
                done += n;
                if attr & 2 != 0 {
                    break; // END
                }
                at += if wide { 16 } else { 8 };
            }
            if !read {
                self.store.insert(arg, bytes);
            }
            self.phase = None;
            return;
        }
        if read {
            // The EXT_CSD read answers from the card's register file whether
            // it runs by DMA or by programmed I/O.
            let bytes = if idx == 8 { self.ext.to_vec() } else { self.source(arg, total) };
            self.phase = Some(Phase::Pio { bytes, at: 0 });
        } else {
            self.writes.clear();
            self.phase = Some(Phase::PioWrite { total });
        }
    }

    fn data_read(&mut self) -> u32 {
        let Some(Phase::Pio { bytes, at }) = self.phase.as_mut() else { return 0 };
        let mut chunk = [0u8; 4];
        for (i, byte) in chunk.iter_mut().enumerate() {
            *byte = bytes.get(*at + i).copied().unwrap_or(0);
        }
        *at += 4;
        if *at >= bytes.len() {
            self.phase = None;
            self.set_status(DATA_DONE);
        }
        u32::from_le_bytes(chunk)
    }

    fn data_write(&mut self, value: u32) {
        let Some(Phase::PioWrite { total }) = self.phase else { return };
        self.writes.extend_from_slice(&value.to_le_bytes());
        if self.writes.len() >= total {
            // The whole block arrived: it is on the card now.
            let taken = core::mem::take(&mut self.writes);
            let arg = self.cmds.last().map(|&(_, arg)| arg).unwrap_or(0);
            self.store.insert(arg, taken);
            self.phase = None;
            self.set_status(DATA_DONE);
        }
    }

    /// The bytes a read of `total` bytes from `arg` brings back: what was
    /// written there, or a pattern that depends only on the LBA and the
    /// offset inside the block, so a PIO read and a DMA read of the same
    /// place agree.
    fn source(&self, arg: u32, total: usize) -> Vec<u8> {
        if let Some(stored) = self.store.get(&arg) {
            return stored.clone();
        }
        let mut bytes = vec![0u8; total];
        for (i, byte) in bytes.iter_mut().enumerate() {
            let lba = arg as u64 + (i / 512) as u64;
            *byte = (lba.wrapping_mul(0x9E37_79B1) ^ (i as u64).wrapping_mul(0x27D4_EB2D) >> 7) as u8;
        }
        bytes
    }

    fn set_status(&mut self, bits: u32) {
        self.regs[INTERRUPT / 4] |= bits;
    }

    /// The response of one command, into the response registers.
    fn respond(&mut self, idx: u8, arg: u32, resp: u32, data: bool) {
        let silent = if self.sd {
            idx == 1 // an SD card never takes CMD1
        } else {
            // An eMMC answers neither CMD8 nor CMD55/ACMD41 as plain commands;
            // the SD probe's silence is what finds it. CMD8 with data is the
            // EXT_CSD read, which it does answer.
            matches!(idx, 8 | 41 | 55) && !data
        };
        if silent {
            self.set_status(CMD_TIMEOUT);
            return;
        }
        match (self.sd, idx) {
            (_, 0) => {} // no response, ever
            (false, 1) => self.regs[RESP0 / 4] = if arg & 1 << 30 != 0 { 0x40FF_8080 } else { 0x00FF_8080 },
            (true, 8) => self.regs[RESP0 / 4] = 0x01AA, // the check pattern, no state bits over it
            (true, 41) => self.regs[RESP0 / 4] = self.ocr,
            (true, 3) => self.regs[RESP0 / 4] = R1_TRAN_READY | 0x1234_0000,
            (true, 55) => self.regs[RESP0 / 4] = R1_TRAN_READY | 1 << 5, // the APP_CMD bit, as a card answers CMD55
            _ => {
                if idx == 6 && !self.sd {
                    self.switch_write();
                }
                self.regs[RESP0 / 4] = R1_TRAN_READY;
            }
        }
        if resp == 1 {
            // A 136-bit response. The kernel unpacks it as four dwords shifted
            // eight places each (sdhci.rs, Resp::R2), so the fake lays the
            // fields out where that unpack reads them: the CSD structure in
            // the top two bits of the last register, the SDHC size in the
            // second register's high half.
            if self.sd {
                self.regs[RESP0 / 4] = 0;
                self.regs[(RESP0 + 4) / 4] = 0x03E8_0000; // bits 69-48: a size of 1000
                self.regs[(RESP0 + 8) / 4] = 0;
                self.regs[(RESP0 + 12) / 4] = 0x4000_0000; // CSD_STRUCTURE 01b
            }
        }
    }

    /// A SWITCH write: access mode 11b writes the Value byte at Index
    /// (JESD84-B51 6.6.1 Table 6).
    fn switch_write(&mut self) {
        let Some(&(_, arg)) = self.cmds.last() else { return };
        if (arg >> 24) & 3 != 3 {
            return;
        }
        let index = (arg >> 16) & 0xFF;
        let value = (arg >> 8) & 0xFF;
        match index {
            183 => self.ext[183] = value as u8,
            185 => self.ext[185] = value as u8,
            _ => {}
        }
    }
}

/// One 32-bit word at a host address the ADMA engine may reach.
fn get(at: u64) -> u32 {
    unsafe { (at as *const u32).read_unaligned() }
}
