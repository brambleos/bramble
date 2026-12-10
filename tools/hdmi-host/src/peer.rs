use std::collections::VecDeque;

use crate::link::{self, Memory, Side, msgid};
use crate::vcmsg;

pub struct Mem {
    pub bytes: Vec<u8>,
    pub rings: u32,
}

impl Mem {
    pub fn new(len: usize) -> Self {
        Self { bytes: vec![0; len], rings: 0 }
    }
}

impl Memory for Mem {
    fn read32(&self, at: usize) -> u32 {
        u32::from_le_bytes(self.bytes[at..at + 4].try_into().unwrap())
    }

    fn write32(&mut self, at: usize, value: u32) {
        self.bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
    }

    fn read(&self, at: usize, out: &mut [u8]) {
        out.copy_from_slice(&self.bytes[at..at + out.len()]);
    }

    fn write(&mut self, at: usize, data: &[u8]) {
        self.bytes[at..at + data.len()].copy_from_slice(data);
    }

    fn fence(&self) {}

    fn doorbell(&mut self) {
        self.rings += 1;
    }
}

pub const AUDIO_PORT: u32 = 7;
const FRAME: usize = 4;

#[derive(Default)]
pub struct Audio {
    pub opened: bool,
    pub config: Option<(u32, u32, u32)>,
    pub control: Vec<(u32, u32)>,
    pub playing: bool,
    pub starts: u32,
    pub stops: u32,
    pub prefill: Vec<usize>,
    pub fifo: VecDeque<u8>,
    pub fifo_max: usize,
    pub writes: VecDeque<u32>,
    pub write_left: u32,
    pub done: u32,
    pub played: Vec<u8>,
    pub underruns: u32,
    pub starving: bool,
    pub clock_us: u64,
    pub frames: u64,
    pub total: u64,
    pub max_packet: u32,
}

pub struct Peer {
    pub master: Side,
    pub slave: Side,
    tx_pos: u32,
    tx_slot: u32,
    used: u32,
    rx_pos: u32,
    rx_slot: Option<u32>,
    pub connected: bool,
    pub audio_server: bool,
    pub service_version: u16,
    pub opens: Vec<(u32, u32, u16, u16)>,
    pub arm_port: Option<u32>,
    pub audio: Audio,
    pub result: i32,
    pub withhold: bool,
    held: Vec<u32>,
    pub silent: bool,
    pub kinds: Vec<u32>,
    pub audio_kinds: Vec<u32>,
    pub padding: u32,
    pub payloads: Vec<Vec<u8>>,
    pub errors: Vec<String>,
}

impl Peer {
    pub fn take(mem: &mut Mem) -> Result<Peer, String> {
        let r = |at| mem.read32(at);
        if r(link::ZERO_MAGIC) != u32::from_be_bytes(*b"VCHI") {
            return Err("bad magic".into());
        }
        let v = r(link::ZERO_VERSION);
        if (v as u16) < 3 || (v >> 16) as u16 > 8 {
            return Err(format!("version {v:#x}"));
        }
        if (r(link::ZERO_SIZE), r(link::ZERO_SLOT_SIZE), r(link::ZERO_MAX_SLOTS), r(link::ZERO_PER_SIDE)) != (1288, 4096, 128, 64) {
            return Err("sizes".into());
        }
        if r(link::SLAVE + link::INITIALISED) != 1 {
            return Err("slave not initialised".into());
        }
        let side = |base: usize| Side { sync: r(base + link::SLOT_SYNC), first: r(base + link::SLOT_FIRST), last: r(base + link::SLOT_LAST) };
        let (master, slave) = (side(link::MASTER), side(link::SLAVE));
        if r(link::SLAVE + link::SLOT_QUEUE_RECYCLE) != slave.count() {
            return Err("slave queue".into());
        }
        for i in 0..master.count() {
            mem.write32(link::MASTER + link::SLOT_QUEUE + 4 * i as usize, master.first + i);
        }
        mem.write32(link::MASTER + link::SLOT_QUEUE_RECYCLE, master.count());
        mem.write32(link::MASTER + link::TRIGGER + link::ARMED, 1);
        mem.write32(link::MASTER + link::RECYCLE + link::ARMED, 1);
        mem.write32(link::MASTER + link::DEBUG, link::DEBUG_MAX);
        mem.write32(link::MASTER + link::INITIALISED, 1);
        Ok(Peer {
            master,
            slave,
            tx_pos: 0,
            tx_slot: 0,
            used: 0,
            rx_pos: 0,
            rx_slot: None,
            connected: false,
            audio_server: true,
            service_version: vcmsg::VERSION,
            opens: Vec::new(),
            arm_port: None,
            audio: Audio { max_packet: 0, ..Default::default() },
            result: 0,
            withhold: false,
            held: Vec::new(),
            silent: false,
            kinds: Vec::new(),
            audio_kinds: Vec::new(),
            padding: 0,
            payloads: Vec::new(),
            errors: Vec::new(),
        })
    }

    pub fn send(&mut self, mem: &mut Mem, id: u32, data: &[u8]) -> bool {
        let st = link::stride(data.len() as u32);
        let available = mem.read32(link::MASTER + link::SLOT_QUEUE_RECYCLE);
        let off = self.tx_pos % 4096;
        let mut pos = self.tx_pos;
        if off != 0 && st > 4096 - off {
            pos += 4096 - off;
        }
        if pos.is_multiple_of(4096) && available.wrapping_sub(self.used) as i32 <= 0 {
            return false;
        }
        if pos != self.tx_pos {
            let at = link::slot_at(self.tx_slot) + off as usize;
            mem.write32(at, 0);
            mem.write32(at + 4, 4096 - off - 8);
            self.tx_pos = pos;
        }
        if self.tx_pos.is_multiple_of(4096) {
            let q = (self.tx_pos / 4096) % 64;
            self.tx_slot = mem.read32(link::MASTER + link::SLOT_QUEUE + 4 * q as usize);
            assert!((self.master.first..=self.master.last).contains(&self.tx_slot), "ARM recycled slot {} that is not the master's", self.tx_slot);
            self.used += 1;
        }
        let at = link::slot_at(self.tx_slot) + (self.tx_pos % 4096) as usize;
        mem.write32(at, id);
        mem.write32(at + 4, data.len() as u32);
        mem.write(at + 8, data);
        self.tx_pos = self.tx_pos.wrapping_add(st);
        mem.write32(link::MASTER + link::TX_POS, self.tx_pos);
        mem.write32(link::SLAVE + link::TRIGGER + link::FIRED, 1);
        true
    }

    pub fn tell_arm(&mut self, mem: &mut Mem, data: &[u8]) -> bool {
        let Some(p) = self.arm_port else { return false };
        self.send(mem, msgid(link::DATA, AUDIO_PORT, p), data)
    }

    pub fn release_held(&mut self, mem: &mut Mem) {
        for s in std::mem::take(&mut self.held) {
            self.recycle(mem, s);
        }
    }

    fn recycle(&mut self, mem: &mut Mem, slot: u32) {
        let r = mem.read32(link::SLAVE + link::SLOT_QUEUE_RECYCLE);
        mem.write32(link::SLAVE + link::SLOT_QUEUE + 4 * (r % 64) as usize, slot);
        mem.write32(link::SLAVE + link::SLOT_QUEUE_RECYCLE, r.wrapping_add(1));
        mem.write32(link::SLAVE + link::RECYCLE + link::FIRED, 1);
    }

    pub fn step(&mut self, mem: &mut Mem, now_us: u64) {
        let end = mem.read32(link::SLAVE + link::TX_POS);
        while self.rx_pos != end {
            let slot = match self.rx_slot {
                Some(s) => s,
                None => {
                    let q = (self.rx_pos / 4096) % 64;
                    let s = mem.read32(link::SLAVE + link::SLOT_QUEUE + 4 * q as usize);
                    assert!((self.slave.first..=self.slave.last).contains(&s), "ARM used slot {s}, not one of its own");
                    self.rx_slot = Some(s);
                    s
                }
            };
            let off = self.rx_pos % 4096;
            let at = link::slot_at(slot) + off as usize;
            let id = mem.read32(at);
            let size = mem.read32(at + 4);
            assert!(off + link::stride(size) <= 4096, "ARM message at {off} of {size} bytes overruns its slot");
            let mut data = vec![0u8; size as usize];
            mem.read(at + 8, &mut data);
            self.handle(mem, id, data);
            self.rx_pos = self.rx_pos.wrapping_add(link::stride(size));
            if self.rx_pos.is_multiple_of(4096) {
                self.rx_slot = None;
                if self.withhold {
                    self.held.push(slot);
                } else {
                    self.recycle(mem, slot);
                }
            }
        }
        self.play(mem, now_us);
    }

    fn handle(&mut self, mem: &mut Mem, id: u32, data: Vec<u8>) {
        let kind = link::kind(id);
        self.kinds.push(kind);
        let from = link::src(id);
        match kind {
            link::PADDING => self.padding += 1,
            link::CONNECT => {
                self.connected = true;
                self.send(mem, msgid(link::CONNECT, 0, 0), &[]);
            }
            link::OPEN => {
                let w = |i: usize| u32::from_le_bytes(data[i..i + 4].try_into().unwrap());
                let (fourcc, client) = (w(0), w(4));
                let (version, min) = (u16::from_le_bytes([data[8], data[9]]), u16::from_le_bytes([data[10], data[11]]));
                self.opens.push((fourcc, client, version, min));
                if fourcc == vcmsg::SERVICE && self.audio_server && min <= self.service_version {
                    self.arm_port = Some(from);
                    self.send(mem, msgid(link::OPENACK, AUDIO_PORT, from), &self.service_version.to_le_bytes());
                } else {
                    self.send(mem, msgid(link::CLOSE, 0, from), &[]);
                }
            }
            link::DATA => {
                if link::dst(id) == AUDIO_PORT && Some(from) == self.arm_port {
                    self.audio_message(mem, data);
                } else {
                    self.payloads.push(data);
                }
            }
            link::CLOSE | link::REMOTE_USE_ACTIVE | link::PAUSE => {}
            other => self.errors.push(format!("unexpected message type {other}")),
        }
    }

    fn reply(&mut self, mem: &mut Mem, code: i32) {
        let m = vcmsg::message(vcmsg::RESULT, &[code as u32]);
        self.tell_arm(mem, &m);
    }

    fn audio_message(&mut self, mem: &mut Mem, data: Vec<u8>) {
        let a = &mut self.audio;
        if a.write_left > 0 {
            if data.len() as u32 > a.write_left || data.len() as u32 > a.max_packet {
                self.errors.push(format!("{} bytes of samples against {} left, packets of {}", data.len(), a.write_left, a.max_packet));
            }
            a.write_left = a.write_left.saturating_sub(data.len() as u32);
            a.fifo.extend(&data);
            a.fifo_max = a.fifo_max.max(a.fifo.len());
            return;
        }
        if data.len() != vcmsg::MESSAGE {
            self.errors.push(format!("audio message of {} bytes", data.len()));
            return;
        }
        let w = |i: usize| u32::from_le_bytes(data[4 * i..4 * i + 4].try_into().unwrap());
        self.audio_kinds.push(w(0));
        match w(0) {
            vcmsg::OPEN => a.opened = true,
            vcmsg::CONFIG => {
                a.config = Some((w(1), w(2), w(3)));
                let code = self.result;
                self.reply(mem, code);
            }
            vcmsg::CONTROL => {
                a.control.push((w(1), w(2)));
                let code = self.result;
                self.reply(mem, code);
            }
            vcmsg::START => {
                if !a.opened || a.config.is_none() || a.control.is_empty() {
                    self.errors.push("START before OPEN, CONFIG and CONTROL".into());
                }
                a.playing = true;
                a.starts += 1;
                a.prefill.push(a.fifo.len());
                a.starving = false;
                a.clock_us = 0;
            }
            vcmsg::STOP => {
                a.playing = false;
                a.stops += 1;
                a.fifo.clear();
                a.writes.clear();
                a.write_left = 0;
                a.done = 0;
            }
            vcmsg::WRITE => {
                if [w(2), w(3)] != vcmsg::COOKIE {
                    self.errors.push("WRITE without our cookies".into());
                }
                a.write_left = w(1);
                a.max_packet = w(4) >> 16;
                if w(1) % FRAME as u32 != 0 || a.max_packet == 0 || a.max_packet > 4000 {
                    self.errors.push(format!("WRITE of {} in packets of {}", w(1), a.max_packet));
                }
                a.writes.push_back(w(1));
            }
            other => self.errors.push(format!("unknown audio message {other}")),
        }
    }

    fn play(&mut self, mem: &mut Mem, now_us: u64) {
        if !self.audio.playing {
            return;
        }
        if self.audio.clock_us == 0 {
            self.audio.clock_us = now_us;
            self.audio.frames = 0;
        }
        let due = ((now_us - self.audio.clock_us) * vcmsg::RATE as u64 / 1_000_000).saturating_sub(self.audio.frames) as usize;
        let mut completes = Vec::new();
        let mut starved = false;
        for _ in 0..due {
            let a = &mut self.audio;
            if a.fifo.len() < FRAME {
                starved = true;
                break;
            }
            a.played.extend(a.fifo.drain(..FRAME));
            a.frames += 1;
            a.total += 1;
            a.starving = false;
            a.done += FRAME as u32;
            while let Some(&w) = a.writes.front() {
                if a.done < w {
                    break;
                }
                a.done -= w;
                a.writes.pop_front();
                completes.push(w);
            }
        }
        if !self.silent {
            for w in completes {
                let m = vcmsg::message(vcmsg::COMPLETE, &[w, vcmsg::COOKIE[0], vcmsg::COOKIE[1]]);
                self.tell_arm(mem, &m);
            }
        }
        if starved {
            self.audio.clock_us = now_us;
            self.audio.frames = 0;
        }
        if starved && !self.audio.starving {
            self.audio.starving = true;
            self.audio.underruns += 1;
            if !self.silent {
                let m = vcmsg::message(vcmsg::COMPLETE, &[vcmsg::UNDERRUN, vcmsg::COOKIE[0], vcmsg::COOKIE[1]]);
                self.tell_arm(mem, &m);
            }
        }
    }
}
