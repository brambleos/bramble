use alloc::collections::VecDeque;
use alloc::string::String;
use alloc::vec::Vec;

use super::{Poll, Want};
use super::commands::Ctx;
use crate::{console, timer};

pub const TERMIOS: usize = 36;
const ICRNL: u32 = 0o400;
const IXON: u32 = 0o2000;
const OPOST: u32 = 1;
const ONLCR: u32 = 4;
const CS8: u32 = 0o60;
const CREAD: u32 = 0o200;
const B38400: u32 = 0o17;
const ISIG: u32 = 1;
const ICANON: u32 = 2;
const ECHO: u32 = 0o10;
const ECHOE: u32 = 0o20;
const ECHOK: u32 = 0o40;
const ECHOCTL: u32 = 0o1000;
const ECHOKE: u32 = 0o4000;
const IEXTEN: u32 = 0o100000;
const CC: usize = 17;
const VERASE: usize = 2;
const VKILL: usize = 3;
const VEOF: usize = 4;
const VTIME: usize = 5;
const VMIN: usize = 6;
const VWERASE: usize = 14;
const DEFAULT_CC: [u8; 19] = [3, 0x1C, 0x7F, 0x15, 4, 0, 1, 0, 0x11, 0x13, 0x1A, 0, 0x12, 0x0F, 0x17, 0x16, 0, 0, 0];
const LINE_MAX: usize = 4096;
const AHEAD_MAX: usize = 4096;
const SLICE_US: u64 = 1_000_000;

pub struct Tty {
    termios: [u8; TERMIOS],
    ahead: VecDeque<u8>,
    line: Vec<u8>,
    ready: VecDeque<u8>,
    eof: bool,
}

pub enum Read {
    Data(Vec<u8>),
    Interrupted,
}

impl Tty {
    pub fn new() -> Self {
        let mut termios = [0u8; TERMIOS];
        termios[0..4].copy_from_slice(&(ICRNL | IXON).to_le_bytes());
        termios[4..8].copy_from_slice(&(OPOST | ONLCR).to_le_bytes());
        termios[8..12].copy_from_slice(&(B38400 | CS8 | CREAD).to_le_bytes());
        termios[12..16].copy_from_slice(&(ISIG | ICANON | ECHO | ECHOE | ECHOK | ECHOCTL | ECHOKE | IEXTEN).to_le_bytes());
        termios[CC..CC + DEFAULT_CC.len()].copy_from_slice(&DEFAULT_CC);
        Self { termios, ahead: VecDeque::new(), line: Vec::new(), ready: VecDeque::new(), eof: false }
    }

    pub fn termios(&self) -> [u8; TERMIOS] {
        self.termios
    }

    pub fn set_termios(&mut self, ctx: &mut Ctx, data: &[u8], flush: bool) {
        let was_canonical = self.canonical();
        self.termios.copy_from_slice(&data[..TERMIOS]);
        if flush {
            self.ahead.clear();
            self.line.clear();
            self.ready.clear();
            self.eof = false;
        } else if was_canonical && !self.canonical() {
            let typed: Vec<u8> = self.ready.drain(..).chain(self.line.drain(..)).collect();
            for b in typed.into_iter().rev() {
                self.ahead.push_front(b);
            }
        }
        ctx.keep_interrupt = !self.isig();
    }

    fn word(&self, at: usize) -> u32 {
        u32::from_le_bytes(self.termios[at..at + 4].try_into().unwrap())
    }

    fn lflag(&self) -> u32 {
        self.word(12)
    }

    fn canonical(&self) -> bool {
        self.lflag() & ICANON != 0
    }

    fn echo(&self) -> bool {
        self.lflag() & ECHO != 0
    }

    fn isig(&self) -> bool {
        self.lflag() & ISIG != 0
    }

    fn cc(&self, i: usize) -> u8 {
        self.termios[CC + i]
    }

    fn take(&mut self, ctx: &mut Ctx, until: Option<u64>) -> Option<Poll> {
        if self.ahead.len() >= AHEAD_MAX {
            return Some(Poll::Idle);
        }
        match (ctx.tick)(until, Want::Byte) {
            Poll::Byte(b) => {
                self.ahead.push_back(b);
                Some(Poll::Byte(b))
            }
            Poll::Interrupt if !self.isig() => {
                self.ahead.push_back(3);
                Some(Poll::Byte(3))
            }
            Poll::Interrupt | Poll::Hangup => {
                ctx.interrupt();
                None
            }
            Poll::Idle => Some(Poll::Idle),
        }
    }

    fn pull(&mut self, ctx: &mut Ctx) -> bool {
        loop {
            match self.take(ctx, None) {
                None => return false,
                Some(Poll::Idle) => break,
                Some(_) => {}
            }
        }
        if self.canonical() {
            self.cook();
        }
        true
    }

    fn cook(&mut self) {
        while self.ready.is_empty() && !self.eof {
            let Some(b) = self.ahead.pop_front() else { return };
            self.discipline(b);
        }
    }

    fn put(&self, text: &[u8]) {
        if self.echo() {
            let _session = console::session_output();
            console::print(format_args!("{}", core::str::from_utf8(text).unwrap_or("")));
        }
    }

    fn erase(&mut self) {
        let Some(mut last) = self.line.pop() else { return };
        while last & 0xC0 == 0x80 {
            match self.line.pop() {
                Some(b) => last = b,
                None => break,
            }
        }
        if (last < 0x20 && last != b'\t' || last == 0x7F) && self.lflag() & ECHOCTL != 0 {
            self.put(b"\x08\x08  \x08\x08");
        } else {
            self.put(b"\x08 \x08");
        }
    }

    fn echo_last(&self) {
        let start = self.line.iter().rposition(|b| *b & 0xC0 != 0x80).unwrap_or(0);
        if let Ok(text) = core::str::from_utf8(&self.line[start..]) {
            self.put(text.as_bytes());
        }
    }

    fn discipline(&mut self, b: u8) {
        let b = if b == b'\r' && self.word(0) & ICRNL != 0 { b'\n' } else { b };
        if b == self.cc(VERASE) || b == 0x08 {
            self.erase();
        } else if b == self.cc(VKILL) {
            while !self.line.is_empty() {
                self.erase();
            }
        } else if b == self.cc(VWERASE) {
            while self.line.last() == Some(&b' ') {
                self.erase();
            }
            while self.line.last().is_some_and(|c| *c != b' ') {
                self.erase();
            }
        } else if b == self.cc(VEOF) {
            if self.line.is_empty() {
                self.eof = true;
            } else {
                self.ready.extend(self.line.drain(..));
            }
        } else if b == b'\n' {
            self.line.push(b'\n');
            self.put(b"\n");
            self.ready.extend(self.line.drain(..));
        } else if b != 0 && self.line.len() < LINE_MAX {
            self.line.push(b);
            if b >= 0x20 && b != 0x7F {
                self.echo_last();
            } else if b == b'\t' {
                self.put(b"\t");
            } else if self.lflag() & ECHOCTL != 0 {
                self.put(&[b'^', b ^ 0x40]);
            }
        }
    }

    pub fn readable(&mut self, ctx: &mut Ctx) -> Option<bool> {
        if !self.pull(ctx) {
            return None;
        }
        Some(if self.canonical() { !self.ready.is_empty() || self.eof } else { !self.ahead.is_empty() })
    }

    pub fn read(&mut self, ctx: &mut Ctx, len: usize) -> Read {
        if len == 0 {
            return Read::Data(Vec::new());
        }
        if !self.pull(ctx) {
            return Read::Interrupted;
        }
        if self.canonical() {
            loop {
                if !self.ready.is_empty() {
                    let mut out = Vec::new();
                    while out.len() < len
                        && let Some(b) = self.ready.pop_front()
                    {
                        out.push(b);
                        if b == b'\n' {
                            break;
                        }
                    }
                    return Read::Data(out);
                }
                if self.eof {
                    self.eof = false;
                    return Read::Data(Vec::new());
                }
                let until = timer::now() + timer::us_to_ticks(SLICE_US);
                if self.take(ctx, Some(until)).is_none() {
                    return Read::Interrupted;
                }
                self.cook();
            }
        }
        let (vmin, vtime) = (self.cc(VMIN), self.cc(VTIME));
        if self.ahead.is_empty() && !(vmin == 0 && vtime == 0) {
            let deadline = (vmin == 0).then(|| timer::now() + timer::us_to_ticks(vtime as u64 * 100_000));
            loop {
                let slice = timer::now() + timer::us_to_ticks(SLICE_US);
                let until = deadline.map_or(slice, |d| d.min(slice));
                match self.take(ctx, Some(until)) {
                    None => return Read::Interrupted,
                    Some(Poll::Idle) => {
                        if deadline.is_some_and(|d| timer::now() >= d) {
                            break;
                        }
                    }
                    Some(_) => break,
                }
            }
            if !self.pull(ctx) {
                return Read::Interrupted;
            }
        }
        let crnl = self.word(0) & ICRNL != 0;
        let mut out = Vec::new();
        while out.len() < len
            && let Some(b) = self.ahead.pop_front()
        {
            out.push(if b == b'\r' && crnl { b'\n' } else { b });
        }
        if self.echo() {
            let shown: Vec<u8> = out.iter().copied().filter(|b| *b >= 0x20 || *b == b'\n').collect();
            self.put(&String::from_utf8_lossy(&shown).into_owned().into_bytes());
        }
        Read::Data(out)
    }
}
