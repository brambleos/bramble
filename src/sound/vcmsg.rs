use alloc::collections::VecDeque;
use alloc::vec;
use alloc::vec::Vec;

pub const SERVICE: u32 = u32::from_be_bytes(*b"AUDS");
pub const VERSION: u16 = 2;
pub const VERSION_MIN: u16 = 1;

pub const RESULT: u32 = 0;
pub const COMPLETE: u32 = 1;
pub const CONFIG: u32 = 2;
pub const CONTROL: u32 = 3;
pub const OPEN: u32 = 4;
pub const CLOSE: u32 = 5;
pub const START: u32 = 6;
pub const STOP: u32 = 7;
pub const WRITE: u32 = 8;
pub const MESSAGE: usize = 20;

pub const DEST_HEADPHONES: u32 = 1;
pub const DEST_HDMI: u32 = 2;
pub const RATE: u32 = 48_000;
pub const CHANNELS: u32 = 2;
pub const BITS: u32 = 16;
pub const PACKET_FRAMES: usize = 960;
pub const PACKET_BYTES: usize = PACKET_FRAMES * 4;
pub const CHUNK: usize = 1920;
pub const TARGET_BYTES: u32 = 8 * PACKET_BYTES as u32;
pub const PREFILL: u32 = 2;
pub const COOKIE: [u32; 2] = [u32::from_be_bytes(*b"BCMA"), u32::from_be_bytes(*b"DATA")];
pub const UNDERRUN: u32 = 1 << 30;
pub const IDLE_STOP_US: u64 = 2_000_000;
pub const STALL_US: u64 = 1_000_000;
pub const WAIT_US: u64 = 200_000;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Tune {
    pub control_first: bool,
    pub dest: Option<u32>,
    pub volume: u32,
    pub wait: bool,
}

impl Default for Tune {
    fn default() -> Self {
        Self { control_first: true, dest: None, volume: 0, wait: false }
    }
}

pub fn message(kind: u32, words: &[u32]) -> [u8; MESSAGE] {
    let mut m = [0u8; MESSAGE];
    m[..4].copy_from_slice(&kind.to_le_bytes());
    for (i, w) in words.iter().take(4).enumerate() {
        m[4 + 4 * i..8 + 4 * i].copy_from_slice(&w.to_le_bytes());
    }
    m
}

pub fn open() -> [u8; MESSAGE] {
    message(OPEN, &[])
}

pub fn config(channels: u32, rate: u32, bits: u32) -> [u8; MESSAGE] {
    message(CONFIG, &[channels, rate, bits])
}

pub fn control(volume: u32, dest: u32) -> [u8; MESSAGE] {
    message(CONTROL, &[volume, dest])
}

pub fn start() -> [u8; MESSAGE] {
    message(START, &[])
}

pub fn stop(draining: bool) -> [u8; MESSAGE] {
    message(STOP, &[draining as u32])
}

pub fn write(count: u32, max_packet: u16) -> [u8; MESSAGE] {
    message(WRITE, &[count, COOKIE[0], COOKIE[1], (max_packet as u32) << 16])
}

fn word(data: &[u8], i: usize) -> Option<u32> {
    data.get(4 * i..4 * i + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Reply {
    Result(i32),
    Complete { bytes: u32, underrun: bool, ours: bool },
    Other(u32),
}

pub fn decode(data: &[u8]) -> Option<Reply> {
    match word(data, 0)? {
        RESULT => Some(Reply::Result(word(data, 1)? as i32)),
        COMPLETE => {
            let count = word(data, 1)?;
            let ours = [word(data, 2)?, word(data, 3)?] == COOKIE;
            Some(Reply::Complete { bytes: count & 0xFFFF, underrun: count & UNDERRUN != 0, ours })
        }
        other => Some(Reply::Other(other)),
    }
}

pub fn order(screen: bool, audio: bool) -> [u32; 2] {
    if screen && audio { [DEST_HDMI, DEST_HEADPHONES] } else { [DEST_HEADPHONES, DEST_HDMI] }
}

pub fn dest_name(dest: u32) -> &'static str {
    if dest == DEST_HDMI { "HDMI" } else { "the headphone jack" }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Note {
    Started(u32),
    Stopped { packets: u64, underruns: u64, peak: u16 },
    Refused(i32),
    Underrun,
    Stalled,
}

pub struct Player {
    dest: Option<u32>,
    started: bool,
    queued: u32,
    inflight: u32,
    control: VecDeque<[u8; MESSAGE]>,
    idle_since: Option<u64>,
    heard: u64,
    held: bool,
    pcm: Vec<i16>,
    bytes: Vec<u8>,
    pub packets: u64,
    pub underruns: u64,
    pub refused: u64,
    pub stalls: u64,
    peak: u16,
    pub tune: Tune,
    awaiting: Option<u64>,
    pub answers: u64,
    pub last_refusal: Option<i32>,
    pub completes: u64,
    pub others: u64,
    pub last_other: u32,
}

impl Default for Player {
    fn default() -> Self {
        Self::new()
    }
}

impl Player {
    pub fn new() -> Self {
        Self {
            dest: None,
            started: false,
            queued: 0,
            inflight: 0,
            control: VecDeque::new(),
            idle_since: None,
            heard: 0,
            held: false,
            pcm: vec![0; 2 * PACKET_FRAMES],
            bytes: vec![0; PACKET_BYTES],
            packets: 0,
            underruns: 0,
            refused: 0,
            stalls: 0,
            peak: 0,
            tune: Tune::default(),
            awaiting: None,
            answers: 0,
            last_refusal: None,
            completes: 0,
            others: 0,
            last_other: 0,
        }
    }

    pub fn playing(&self) -> bool {
        self.dest.is_some() || !self.control.is_empty()
    }

    pub fn dest(&self) -> Option<u32> {
        self.dest
    }

    pub fn inflight(&self) -> u32 {
        self.inflight
    }

    pub fn receive(&mut self, data: &[u8], now: u64) -> Option<Note> {
        match decode(data)? {
            Reply::Result(code) => {
                self.awaiting = None;
                self.answers += 1;
                if code == 0 {
                    return None;
                }
                self.refused += 1;
                self.last_refusal = Some(code);
                Some(Note::Refused(code))
            }
            Reply::Complete { bytes, underrun, ours: true } => {
                self.completes += 1;
                self.heard = now;
                if !underrun {
                    self.inflight = self.inflight.saturating_sub(bytes);
                    None
                } else if self.started {
                    self.underruns += 1;
                    self.inflight = 0;
                    Some(Note::Underrun)
                } else {
                    None
                }
            }
            other => {
                self.others += 1;
                self.last_other = if let Reply::Other(t) = other { t } else { COMPLETE };
                None
            }
        }
    }

    fn waiting(&self, now: u64) -> bool {
        self.tune.wait && self.awaiting.is_some_and(|t| now.saturating_sub(t) < WAIT_US)
    }

    fn halt(&mut self, notes: &mut Vec<Note>) {
        self.control.push_back(stop(false));
        self.dest = None;
        self.started = false;
        self.queued = 0;
        self.inflight = 0;
        self.idle_since = None;
        self.held = false;
        notes.push(Note::Stopped { packets: self.packets, underruns: self.underruns, peak: self.peak });
        self.peak = 0;
    }

    fn begin(&mut self, dest: u32, now: u64, notes: &mut Vec<Note>) {
        let cfg = config(CHANNELS, RATE, BITS);
        let ctl = control(self.tune.volume, self.tune.dest.unwrap_or(dest));
        let (first, second) = if self.tune.control_first { (ctl, cfg) } else { (cfg, ctl) };
        self.control.push_back(first);
        self.control.push_back(second);
        self.dest = Some(dest);
        self.heard = now;
        notes.push(Note::Started(dest));
    }

    fn flush(&mut self, now: u64, send: &mut dyn FnMut(&[&[u8]]) -> bool) {
        while let Some(m) = self.control.front() {
            if self.waiting(now) || !send(&[m]) {
                return;
            }
            self.control.pop_front();
            if self.tune.wait {
                self.awaiting = Some(now);
            }
        }
    }

    fn feed(&mut self, now: u64, send: &mut dyn FnMut(&[&[u8]]) -> bool, pull: &mut dyn FnMut(&mut [i16])) {
        loop {
            if !self.started && self.queued >= PREFILL {
                if !send(&[&start()]) {
                    return;
                }
                self.started = true;
                self.heard = now;
            }
            if self.inflight + PACKET_BYTES as u32 > TARGET_BYTES {
                return;
            }
            if !self.held {
                pull(&mut self.pcm);
                self.peak = self.pcm.iter().fold(self.peak, |m, s| m.max(s.unsigned_abs()));
                for (b, s) in self.bytes.as_chunks_mut::<2>().0.iter_mut().zip(&self.pcm) {
                    *b = s.to_le_bytes();
                }
                self.held = true;
            }
            let w = write(PACKET_BYTES as u32, CHUNK as u16);
            if !send(&[&w, &self.bytes[..CHUNK], &self.bytes[CHUNK..]]) {
                return;
            }
            self.held = false;
            self.inflight += PACKET_BYTES as u32;
            self.packets += 1;
            self.queued += 1;
        }
    }

    pub fn tick(&mut self, now: u64, want: Option<u32>, busy: bool, send: &mut dyn FnMut(&[&[u8]]) -> bool, pull: &mut dyn FnMut(&mut [i16])) -> Vec<Note> {
        let mut notes = Vec::new();
        if self.dest.is_some() && want != self.dest {
            self.halt(&mut notes);
        }
        if self.dest.is_none()
            && busy
            && let Some(d) = want
        {
            self.begin(d, now, &mut notes);
        }
        self.flush(now, send);
        if self.dest.is_none() || !self.control.is_empty() || self.waiting(now) {
            return notes;
        }
        if busy {
            self.idle_since = None;
        } else if self.idle_since.is_none() {
            self.idle_since = Some(now);
        }
        if self.idle_since.is_some_and(|t| now.saturating_sub(t) >= IDLE_STOP_US) {
            self.halt(&mut notes);
            self.flush(now, send);
            return notes;
        }
        self.feed(now, send, pull);
        if self.started && self.inflight > 0 && now.saturating_sub(self.heard) >= STALL_US {
            self.stalls += 1;
            self.inflight = 0;
            self.heard = now;
            notes.push(Note::Stalled);
        }
        notes
    }
}
