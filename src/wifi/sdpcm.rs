use alloc::collections::VecDeque;
use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use super::chip::{self, Bus, Result};
use crate::{power, println, timer};

const HEADER: usize = 12;
const FIRST_READ: usize = 64;
const MAX_FRAME: usize = 2048;
const ONE_READ: bool = cfg!(feature = "pi5");

static GUESS: AtomicBool = AtomicBool::new(false);
static EXACT: AtomicBool = AtomicBool::new(false);
static LOGGED: AtomicU32 = AtomicU32::new(0);

pub fn set_guess(on: bool) {
    GUESS.store(on, Ordering::Relaxed);
}

pub fn read_mode() -> &'static str {
    match (ONE_READ, EXACT.load(Ordering::Relaxed), GUESS.load(Ordering::Relaxed)) {
        (false, _, _) => "exact lengths",
        (true, true, _) => "exact lengths (a frame went missing after reading past one)",
        (true, false, true) => "the announced or last length",
        (true, false, false) => "the announced length",
    }
}
const MAX_GLOM: usize = 64;
const MAX_SUPERFRAME: usize = 48 << 10;
const CONTROL: u8 = 0;
const EVENT: u8 = 1;
const DATA: u8 = 2;
const GLOM: u8 = 3;
const BDC_VERSION: u8 = 2 << 4;
const DCMD_ERROR: u32 = 1;
const DCMD_SET: u32 = 2;
const HMB_FRAME_IND: u32 = 1 << 6;
const HMB_HOST_INT: u32 = 1 << 7;
const SMB_INT_ACK: u32 = 2;
const HMB_DATA_FWHALT: u32 = 0x10;
const ETHERTYPE_EVENT: [u8; 2] = [0x88, 0x6C];
const BRCM_OUI: [u8; 3] = [0x00, 0x10, 0x18];
const MAX_QUEUE: usize = 256;
const MAX_EVENTS: usize = 256;
const IOCTL_TIMEOUT_US: u64 = 2_000_000;
const GET_VAR: u32 = 262;
const SET_VAR: u32 = 263;

pub struct Event {
    pub kind: u32,
    pub status: u32,
    pub reason: u32,
    pub flags: u16,
    pub data: Vec<u8>,
}

#[derive(Clone, Copy, Default)]
pub struct Counts {
    pub control: u32,
    pub events: u32,
    pub data_in: u32,
    pub data_out: u32,
    pub glom: u32,
    pub other: u32,
    pub dropped: u32,
    pub frames: u32,
    pub bytes: u64,
    pub read_ticks: u64,
    pub errors: u32,
    pub glom_frames: u32,
    pub glom_bad: u32,
    pub single: u32,
    pub hinted: u32,
    pub gaps: u32,
    pub sizes: [u32; 4],
    pub stale: u32,
}

pub struct Sdpcm {
    pub bus: Bus,
    pub counts: Counts,
    tx_seq: u8,
    tx_max: u8,
    flow: u8,
    reqid: u16,
    control: Option<Vec<u8>>,
    pub rx: VecDeque<Vec<u8>>,
    pub events: VecDeque<Event>,
    pub halted: bool,
    timeouts: u8,
    pending: bool,
    glom: Option<Vec<usize>>,
    next: usize,
    last_len: usize,
    rx_seq: Option<u8>,
    over: bool,
}

fn pad(len: usize) -> usize {
    let block = chip::f2_block();
    if len > block { len.next_multiple_of(block) } else { len.next_multiple_of(8) }
}

fn le16(b: &[u8]) -> u16 {
    u16::from_le_bytes([b[0], b[1]])
}

fn le32(b: &[u8]) -> u32 {
    u32::from_le_bytes([b[0], b[1], b[2], b[3]])
}

fn be32(b: &[u8]) -> u32 {
    u32::from_be_bytes([b[0], b[1], b[2], b[3]])
}

fn descriptor(p: &[u8]) -> Option<Vec<usize>> {
    let lens: Vec<usize> = p.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c) as usize).take_while(|&l| l != 0).collect();
    let total: usize = lens.iter().sum();
    let fits = lens.iter().all(|l| (HEADER..=MAX_FRAME).contains(l));
    (!lens.is_empty() && lens.len() <= MAX_GLOM && fits && total <= MAX_SUPERFRAME).then_some(lens)
}

fn subframe(f: &[u8]) -> Option<(u8, &[u8])> {
    if f.len() < HEADER {
        return None;
    }
    let (len, check, channel, offset) = (le16(&f[0..2]) as usize, le16(&f[2..4]), f[5] & 0x0F, f[7] as usize);
    let ok = len as u16 ^ check == 0xFFFF && (HEADER..=f.len()).contains(&len) && (HEADER..=len).contains(&offset);
    (ok && matches!(channel, CONTROL | EVENT | DATA)).then(|| (channel, &f[offset..len]))
}

fn event(eth: &[u8]) -> Option<Event> {
    if eth.len() < 72 || eth[12..14] != ETHERTYPE_EVENT || eth[19..22] != BRCM_OUI || eth[22..24] != [0, 1] {
        return None;
    }
    let len = (be32(&eth[44..48]) as usize).min(eth.len() - 72);
    Some(Event {
        kind: be32(&eth[28..32]),
        status: be32(&eth[32..36]),
        reason: be32(&eth[36..40]),
        flags: u16::from_be_bytes([eth[26], eth[27]]),
        data: eth[72..72 + len].to_vec(),
    })
}

impl Sdpcm {
    pub fn new(bus: Bus) -> Self {
        Sdpcm {
            bus,
            counts: Counts::default(),
            tx_seq: 0,
            tx_max: 1,
            flow: 0,
            reqid: 0,
            control: None,
            rx: VecDeque::new(),
            events: VecDeque::new(),
            halted: false,
            timeouts: 0,
            pending: false,
            glom: None,
            next: 0,
            last_len: 0,
            rx_seq: None,
            over: false,
        }
    }

    fn credit(&self) -> bool {
        let d = self.tx_max.wrapping_sub(self.tx_seq);
        d != 0 && d & 0x80 == 0
    }

    pub fn can_send_data(&self) -> bool {
        self.credit() && self.flow & 1 == 0
    }

    fn send(&mut self, channel: u8, payload: &[u8]) -> Result<()> {
        if self.halted {
            return Err(String::from("the Wi-Fi chip stopped answering"));
        }
        let deadline = timer::deadline_us(IOCTL_TIMEOUT_US);
        while !self.credit() {
            self.poll()?;
            if timer::now() > deadline {
                self.timed_out();
                return Err(String::from("the firmware gave no transmit credit"));
            }
        }
        let len = HEADER + payload.len();
        let mut f = vec![0u8; pad(len)];
        f[0..2].copy_from_slice(&(len as u16).to_le_bytes());
        f[2..4].copy_from_slice(&(!(len as u16)).to_le_bytes());
        f[4] = self.tx_seq;
        f[5] = channel;
        f[7] = HEADER as u8;
        f[HEADER..len].copy_from_slice(payload);
        self.bus.f2_write(&f)?;
        self.tx_seq = self.tx_seq.wrapping_add(1);
        Ok(())
    }

    pub fn send_data(&mut self, frame: &[u8]) -> Result<()> {
        let mut p = Vec::with_capacity(4 + frame.len());
        p.extend_from_slice(&[BDC_VERSION, 0, 0, 0]);
        p.extend_from_slice(frame);
        self.send(DATA, &p)?;
        self.counts.data_out += 1;
        Ok(())
    }

    fn read_frame(&mut self) -> Result<Option<Vec<u8>>> {
        let hint = (FIRST_READ..=MAX_FRAME).contains(&self.next).then_some(self.next);
        let guess = (GUESS.load(Ordering::Relaxed) && self.last_len > FIRST_READ).then_some(self.last_len);
        let wide = if ONE_READ && !EXACT.load(Ordering::Relaxed) { hint.or(guess) } else { None };
        let first = wide.map_or(FIRST_READ, pad);
        self.next = 0;
        let mut f = vec![0u8; first];
        self.bus.f2_read(&mut f)?;
        let (len, check) = (le16(&f[0..2]) as usize, le16(&f[2..4]));
        if len == 0 && check == 0 {
            return Ok(None);
        }
        if len as u16 ^ check != 0xFFFF || !(HEADER..=MAX_FRAME).contains(&len) {
            self.bus.rx_abort();
            return Err(format!("bad frame header (length {len:#x}, check {check:#x})"));
        }
        if len > first {
            f.resize(first + pad(len - first), 0);
            self.bus.f2_read(&mut f[first..])?;
        } else {
            self.counts.single += 1;
        }
        f.truncate(len);
        self.counts.hinted += hint.is_some() as u32;
        self.counts.sizes[match len {
            0..=64 => 0,
            65..=512 => 1,
            513..=1024 => 2,
            _ => 3,
        }] += 1;
        if let Some(prev) = self.rx_seq
            && f[4] != prev.wrapping_add(1)
        {
            self.counts.gaps += 1;
            if self.over && !EXACT.swap(true, Ordering::Relaxed) {
                println!("wifi: a frame went missing after reading past the end of the one before; reading exact lengths from now on");
            }
        }
        self.rx_seq = Some(f[4]);
        self.over = wide.is_some() && pad(len) < first;
        self.last_len = len;
        self.next = f[6] as usize * 16;
        Ok(Some(f))
    }

    fn take_credit(&mut self, f: &[u8]) {
        let mut window = f[9];
        if window.wrapping_sub(self.tx_seq) > 0x40 {
            window = self.tx_seq.wrapping_add(2);
        }
        self.tx_max = window;
        self.flow = f[8];
    }

    fn dispatch(&mut self, f: Vec<u8>) {
        self.take_credit(&f);
        let (channel, offset) = (f[5] & 0x0F, f[7] as usize);
        if offset < HEADER || offset > f.len() {
            return;
        }
        if channel == GLOM {
            self.counts.glom += 1;
            self.glom = descriptor(&f[offset..]);
            if self.glom.is_none() {
                self.glom_failed("descriptor", &f);
            } else if self.counts.glom == 1 {
                crate::println!("wifi: the chip combines frames ({} in the first)", self.glom.as_ref().map_or(0, Vec::len));
            }
            return;
        }
        self.deliver(channel, &f[offset..]);
    }

    fn glom_failed(&mut self, what: &str, f: &[u8]) {
        self.counts.glom_bad += 1;
        if self.counts.glom_bad == 1 {
            let head: Vec<String> = f.iter().take(16).map(|b| format!("{b:02x}")).collect();
            crate::println!("wifi: a combined frame's {what} did not check out ({} bytes: {}); dropped", f.len(), head.join(" "));
        }
    }

    fn read_glom(&mut self, lens: &[usize]) -> Result<()> {
        let total: usize = lens.iter().sum();
        let mut s = vec![0u8; pad(total)];
        self.bus.f2_read(&mut s)?;
        self.counts.frames += 1;
        self.counts.bytes += total as u64;
        let (len, check, doff) = (le16(&s[0..2]) as usize, le16(&s[2..4]), s[7] as usize);
        if len as u16 ^ check != 0xFFFF || s[5] & 0x0F != GLOM || !(HEADER..=s.len()).contains(&len) || doff < HEADER || doff > lens[0] {
            self.glom_failed("header", &s);
            self.bus.rx_abort();
            return Err(format!("bad combined frame header (length {len:#x}, check {check:#x})"));
        }
        self.take_credit(&s);
        self.next = s[6] as usize * 16;
        self.rx_seq = None;
        self.over = false;
        let mut at = 0;
        for (i, &l) in lens.iter().enumerate() {
            let sub = &s[if i == 0 { doff } else { at }..at + l];
            at += l;
            let Some((channel, body)) = subframe(sub) else {
                self.glom_failed("part", sub);
                break;
            };
            self.counts.glom_frames += 1;
            self.deliver(channel, body);
        }
        Ok(())
    }

    fn deliver(&mut self, channel: u8, payload: &[u8]) {
        match channel {
            CONTROL => {
                self.counts.control += 1;
                if payload.len() >= 16 {
                    self.control = Some(payload.to_vec());
                }
            }
            EVENT | DATA if payload.len() > 4 => {
                let start = 4 + payload[3] as usize * 4;
                if start >= payload.len() {
                    return;
                }
                let eth = &payload[start..];
                if let Some(e) = event(eth) {
                    self.counts.events += 1;
                    if self.events.len() >= MAX_EVENTS {
                        self.events.pop_front();
                    }
                    self.events.push_back(e);
                } else if channel == DATA && eth.len() >= 14 {
                    self.counts.data_in += 1;
                    if self.rx.len() >= MAX_QUEUE {
                        self.rx.pop_front();
                        self.counts.dropped += 1;
                    }
                    self.rx.push_back(eth.to_vec());
                } else {
                    self.counts.other += 1;
                }
            }
            _ => self.counts.other += 1,
        }
    }

    pub fn more(&self) -> bool {
        self.pending && !self.halted
    }

    pub fn poll(&mut self) -> Result<()> {
        let sdio = self.bus.sdio;
        let status = self.bus.read32(sdio + chip::SD_INTSTATUS)?;
        if status != 0 {
            self.bus.write32(sdio + chip::SD_INTSTATUS, status)?;
        }
        if status & HMB_HOST_INT != 0 {
            let mail = self.bus.read32(sdio + chip::SD_TOHOSTMAILBOXDATA)?;
            self.bus.write32(sdio + chip::SD_TOSBMAILBOX, SMB_INT_ACK)?;
            if mail & HMB_DATA_FWHALT != 0 {
                self.halted = true;
                return Err(String::from("the Wi-Fi firmware halted"));
            }
        }
        if status & HMB_FRAME_IND != 0 || self.pending {
            self.pending = true;
            for _ in 0..32 {
                if let Some(lens) = self.glom.take() {
                    let start = timer::now();
                    let got = self.read_glom(&lens);
                    self.counts.read_ticks += timer::now() - start;
                    if let Err(e) = got {
                        self.counts.errors += 1;
                        self.pending = false;
                        self.rx_seq = None;
                        return Err(e);
                    }
                    continue;
                }
                let start = timer::now();
                let got = self.read_frame();
                self.counts.read_ticks += timer::now() - start;
                match got {
                    Ok(Some(f)) => {
                        self.counts.frames += 1;
                        self.counts.bytes += f.len() as u64;
                        self.dispatch(f);
                    }
                    Ok(None) => {
                        self.pending = false;
                        break;
                    }
                    Err(e) => {
                        self.counts.errors += 1;
                        self.pending = false;
                        self.glom = None;
                        self.next = 0;
                        self.rx_seq = None;
                        self.over = false;
                        return Err(e);
                    }
                }
            }
        }
        Ok(())
    }

    pub fn ioctl(&mut self, cmd: u32, set: bool, data: &[u8], out: usize) -> Result<Vec<u8>> {
        let (seq, window) = (self.tx_seq, self.tx_max);
        let r = self.ioctl_once(cmd, set, data, out);
        if LOGGED.fetch_add(1, Ordering::Relaxed) < 40 {
            let name = if matches!(cmd, GET_VAR | SET_VAR) { String::from_utf8_lossy(&data[..data.iter().position(|&b| b == 0).unwrap_or(data.len())]).into_owned() } else { String::new() };
            let bytes = HEADER + 16 + data.len().max(out);
            let what = match &r {
                Ok(_) => "answered",
                Err(e) => e.as_str(),
            };
            println!("wifi: command {cmd} {name} {} {bytes} bytes, seq {seq} window {window}: {what}", if set { "set" } else { "get" });
        }
        r
    }

    fn ioctl_once(&mut self, cmd: u32, set: bool, data: &[u8], out: usize) -> Result<Vec<u8>> {
        self.reqid = self.reqid.wrapping_add(1);
        let len = data.len().max(out);
        let mut p = vec![0u8; 16 + len];
        p[0..4].copy_from_slice(&cmd.to_le_bytes());
        p[4..8].copy_from_slice(&(len as u32).to_le_bytes());
        let flags = (self.reqid as u32) << 16 | if set { DCMD_SET } else { 0 };
        p[8..12].copy_from_slice(&flags.to_le_bytes());
        p[16..16 + data.len()].copy_from_slice(data);
        self.control = None;
        self.send(CONTROL, &p)?;
        let deadline = timer::deadline_us(IOCTL_TIMEOUT_US);
        loop {
            self.poll()?;
            if let Some(r) = self.control.take()
                && r.len() >= 16
                && (le32(&r[8..12]) >> 16 == self.reqid as u32 || {
                    self.counts.stale += 1;
                    false
                })
            {
                self.timeouts = 0;
                let flags = le32(&r[8..12]);
                if flags & DCMD_ERROR != 0 {
                    let status = le32(&r[12..16]) as i32;
                    return Err(match status {
                        -23 => format!("command {cmd} is not supported by this Wi-Fi firmware"),
                        -17 => format!("command {cmd} failed: not associated"),
                        -16 => format!("command {cmd} failed: the chip is busy"),
                        _ => format!("command {cmd} failed with status {status}"),
                    });
                }
                let n = (le32(&r[4..8]) as usize).min(r.len() - 16);
                return Ok(r[16..16 + n].to_vec());
            }
            if timer::now() > deadline {
                self.timed_out();
                let c = self.counts;
                return Err(format!(
                    "no answer to command {cmd} (frames {}, replies {}, replies to earlier commands {}, events {}, other {}, gaps {}, read errors {}, combined {}, sent {} of window {})",
                    c.frames, c.control, c.stale, c.events, c.other, c.gaps, c.errors, c.glom, self.tx_seq, self.tx_max
                ));
            }
            power::watchdog_pet(crate::WATCHDOG_SECONDS);
            timer::delay_us(200);
        }
    }

    fn timed_out(&mut self) {
        self.timeouts += 1;
        if self.timeouts >= 3 {
            self.halted = true;
        }
    }

    pub fn set_int(&mut self, cmd: u32, v: u32) -> Result<()> {
        self.ioctl(cmd, true, &v.to_le_bytes(), 0).map(|_| ())
    }

    pub fn set_var(&mut self, name: &str, data: &[u8]) -> Result<()> {
        let mut p = Vec::with_capacity(name.len() + 1 + data.len());
        p.extend_from_slice(name.as_bytes());
        p.push(0);
        p.extend_from_slice(data);
        self.ioctl(SET_VAR, true, &p, 0).map(|_| ()).map_err(|e| format!("{name}: {e}"))
    }

    pub fn set_var_int(&mut self, name: &str, v: u32) -> Result<()> {
        self.set_var(name, &v.to_le_bytes())
    }

    pub fn get_var(&mut self, name: &str, len: usize) -> Result<Vec<u8>> {
        let mut p = Vec::with_capacity(name.len() + 1);
        p.extend_from_slice(name.as_bytes());
        p.push(0);
        self.ioctl(GET_VAR, false, &p, len).map_err(|e| format!("{name}: {e}"))
    }
}
