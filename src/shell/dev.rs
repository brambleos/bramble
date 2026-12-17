use alloc::collections::VecDeque;
use alloc::string::String;
use alloc::vec::Vec;

use super::tty::{self, TERMIOS};
use crate::sync::SpinLock;
use crate::syscall::{self, EAGAIN, EIO, ENOENT};

pub const PTYS_MAX: usize = 64;
pub const PTY_DEV: u64 = 0x8800;
pub const PTMX_INO: u64 = 0x7fff_0000;
const PTY_KEY: usize = 0xf000_0000_0000_0000;
const IN_MAX: usize = 4096;
const OUT_MAX: usize = 64 << 10;
const SIGNALS_MAX: usize = 64;

const IGNCR: u32 = 0o200;
const INLCR: u32 = 0o100;
const ICRNL: u32 = 0o400;
const OPOST: u32 = 1;
const ONLCR: u32 = 4;
const ISIG: u32 = 1;
const ICANON: u32 = 2;
const ECHO: u32 = 0o10;
const ECHOE: u32 = 0o20;
const ECHOK: u32 = 0o40;
const ECHONL: u32 = 0o100;
const NOFLSH: u32 = 0o200;
const ECHOCTL: u32 = 0o1000;
const IEXTEN: u32 = 0o100000;
const CC: usize = 17;
const VINTR: usize = 0;
const VQUIT: usize = 1;
const VERASE: usize = 2;
const VKILL: usize = 3;
const VEOF: usize = 4;
const VTIME: usize = 5;
const VMIN: usize = 6;
const VSUSP: usize = 10;
const VEOL: usize = 11;
const VWERASE: usize = 14;
const VEOL2: usize = 16;

const SIGINT: u32 = 2;
const SIGQUIT: u32 = 3;
const SIGTSTP: u32 = 20;
const SIGWINCH: u32 = 28;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Device {
    Zero,
    Random,
    Full,
    Gpu(u32),
}

impl Device {
    pub fn by_path(path: &str) -> Option<Device> {
        match path {
            "/dev/zero" => Some(Device::Zero),
            "/dev/random" | "/dev/urandom" => Some(Device::Random),
            "/dev/full" => Some(Device::Full),
            _ => None,
        }
    }

    pub fn read(self, len: usize) -> Vec<u8> {
        if let Device::Gpu(_) = self {
            return Vec::new();
        }
        let mut out = alloc::vec![0u8; len];
        if self == Device::Random {
            syscall::getrandom(&mut out);
        }
        out
    }

    pub fn write(self, len: usize) -> i64 {
        match self {
            Device::Full => syscall::ENOSPC,
            Device::Gpu(_) => syscall::EINVAL,
            _ => len as i64,
        }
    }

    pub fn ino(self) -> u64 {
        match self {
            Device::Zero => 0x7fff_0001,
            Device::Random => 0x7fff_0002,
            Device::Full => 0x7fff_0003,
            Device::Gpu(_) => 0x7fff_00e0,
        }
    }

    pub fn rdev(self) -> u64 {
        match self {
            Device::Gpu(_) => 226 << 8,
            _ => 1 << 8,
        }
    }
}

struct Pty {
    generation: u32,
    masters: u32,
    slaves: u32,
    seen: bool,
    locked: bool,
    kernel: bool,
    mirror: bool,
    termios: [u8; TERMIOS],
    winsize: [u8; 8],
    raw: VecDeque<u8>,
    line: Vec<u8>,
    ready: VecDeque<Vec<u8>>,
    output: VecDeque<u8>,
    fg: u32,
    sid: u32,
    uid: u32,
    gid: u32,
    mode: u16,
}

impl Pty {
    fn flag(&self, at: usize) -> u32 {
        u32::from_le_bytes(self.termios[at..at + 4].try_into().unwrap())
    }

    fn iflag(&self) -> u32 {
        self.flag(0)
    }

    fn oflag(&self) -> u32 {
        self.flag(4)
    }

    fn lflag(&self) -> u32 {
        self.flag(12)
    }

    fn cc(&self, i: usize) -> u8 {
        self.termios[CC + i]
    }

    fn canonical(&self) -> bool {
        !self.kernel && self.lflag() & ICANON != 0
    }

    fn queued_in(&self) -> usize {
        self.raw.len() + self.line.len() + self.ready.iter().map(|l| l.len() + 1).sum::<usize>()
    }

    fn emit(&mut self, b: u8) {
        if self.output.len() >= OUT_MAX {
            return;
        }
        if b == b'\n' && self.oflag() & OPOST != 0 && self.oflag() & ONLCR != 0 {
            self.output.push_back(b'\r');
        }
        self.output.push_back(b);
    }

    fn echo(&mut self, b: u8) {
        if self.lflag() & ECHO == 0 {
            if b == b'\n' && self.lflag() & ECHONL != 0 {
                self.emit(b);
            }
            return;
        }
        if b < 0x20 && b != b'\n' && b != b'\t' && self.lflag() & ECHOCTL != 0 {
            self.emit(b'^');
            self.emit(b + 0x40);
        } else if b == 0x7f && self.lflag() & ECHOCTL != 0 {
            self.emit(b'^');
            self.emit(b'?');
        } else {
            self.emit(b);
        }
    }

    fn rub(&mut self) {
        if self.lflag() & ECHO != 0 && self.lflag() & ECHOE != 0 {
            for &b in b"\x08 \x08" {
                self.emit(b);
            }
        }
    }

    fn input(&mut self, mut b: u8, signals: &mut Vec<(u32, u32)>) {
        if self.kernel {
            self.raw.push_back(b);
            return;
        }
        let iflag = self.iflag();
        if b == b'\r' {
            if iflag & IGNCR != 0 {
                return;
            }
            if iflag & ICRNL != 0 {
                b = b'\n';
            }
        } else if b == b'\n' && iflag & INLCR != 0 {
            b = b'\r';
        }
        let lflag = self.lflag();
        if lflag & ISIG != 0 {
            let sig = if b == self.cc(VINTR) && b != 0 {
                Some(SIGINT)
            } else if b == self.cc(VQUIT) && b != 0 {
                Some(SIGQUIT)
            } else if b == self.cc(VSUSP) && b != 0 {
                Some(SIGTSTP)
            } else {
                None
            };
            if let Some(sig) = sig {
                if lflag & NOFLSH == 0 {
                    self.raw.clear();
                    self.line.clear();
                    self.ready.clear();
                }
                self.echo(b);
                if self.fg != 0 {
                    signals.push((self.fg, sig));
                }
                return;
            }
        }
        if !self.canonical() {
            self.raw.push_back(b);
            self.echo(b);
            return;
        }
        if b == self.cc(VERASE) && b != 0 {
            if self.line.pop().is_some() {
                self.rub();
            }
            return;
        }
        if b == self.cc(VKILL) && b != 0 {
            while self.line.pop().is_some() {
                if lflag & ECHOK != 0 {
                    self.rub();
                }
            }
            return;
        }
        if b == self.cc(VWERASE) && b != 0 && lflag & IEXTEN != 0 {
            while self.line.last() == Some(&b' ') {
                self.line.pop();
                self.rub();
            }
            while self.line.last().is_some_and(|&c| c != b' ') {
                self.line.pop();
                self.rub();
            }
            return;
        }
        if b == self.cc(VEOF) && b != 0 {
            let line = core::mem::take(&mut self.line);
            self.ready.push_back(line);
            return;
        }
        if b == b'\n' || (b == self.cc(VEOL) && b != 0) || (b == self.cc(VEOL2) && b != 0) {
            let mut line = core::mem::take(&mut self.line);
            line.push(b);
            self.ready.push_back(line);
            self.echo(b);
            return;
        }
        self.line.push(b);
        self.echo(b);
    }

    /// Typed-ahead input survives a change of mode. A program that switches
    /// to raw mode reads what was typed while the terminal was canonical, and
    /// a line ended by the EOF character comes back with that character, so a
    /// Ctrl-D typed while a shell was still running its last command reaches
    /// the shell's line editor as the 0x04 it was. Going the other way, raw
    /// bytes are cut into lines at the line ends the new settings name; no
    /// editing characters are applied to text that was typed as raw input.
    fn set_termios(&mut self, data: &[u8], flush: bool) {
        let was = self.canonical();
        let (eof, eol, eol2) = (self.cc(VEOF), self.cc(VEOL), self.cc(VEOL2));
        self.termios.copy_from_slice(&data[..TERMIOS]);
        if flush {
            self.raw.clear();
            self.line.clear();
            self.ready.clear();
        } else if was && !self.canonical() {
            for mut line in self.ready.drain(..) {
                let ended = line.last().is_some_and(|&b| b == b'\n' || (b == eol && eol != 0) || (b == eol2 && eol2 != 0));
                if !ended && eof != 0 {
                    line.push(eof);
                }
                self.raw.extend(line);
            }
            self.raw.extend(self.line.drain(..));
        } else if !was && self.canonical() {
            let (eof, eol, eol2) = (self.cc(VEOF), self.cc(VEOL), self.cc(VEOL2));
            for b in self.raw.drain(..).collect::<Vec<u8>>() {
                if b == eof && eof != 0 {
                    self.ready.push_back(core::mem::take(&mut self.line));
                } else if b == b'\n' || (b == eol && eol != 0) || (b == eol2 && eol2 != 0) {
                    self.line.push(b);
                    self.ready.push_back(core::mem::take(&mut self.line));
                } else {
                    self.line.push(b);
                }
            }
        }
    }
}

struct Table {
    ptys: Vec<Option<Pty>>,
    generation: u32,
    signals: Vec<(u32, u32)>,
}

static PTYS: SpinLock<Table> = SpinLock::new(Table { ptys: Vec::new(), generation: 0, signals: Vec::new() });

fn with<R>(n: usize, generation: u32, f: impl FnOnce(&mut Pty, &mut Vec<(u32, u32)>) -> R) -> Option<R> {
    let mut t = PTYS.lock();
    let Table { ptys, signals, .. } = &mut *t;
    match ptys.get_mut(n) {
        Some(Some(p)) if p.generation == generation => {
            let r = f(p, signals);
            if signals.len() > SIGNALS_MAX {
                let extra = signals.len() - SIGNALS_MAX;
                signals.drain(..extra);
            }
            Some(r)
        }
        _ => None,
    }
}

pub fn take_signals(owns: impl Fn(u32) -> bool) -> Vec<(u32, u32)> {
    let mut t = PTYS.lock();
    if t.signals.is_empty() {
        return Vec::new();
    }
    let all = core::mem::take(&mut t.signals);
    let (mine, rest): (Vec<_>, Vec<_>) = all.into_iter().partition(|(pgid, _)| owns(*pgid));
    t.signals = rest;
    mine
}

pub struct PtyEnd {
    n: usize,
    generation: u32,
    master: bool,
    pub nonblock: bool,
}

pub fn open_master(nonblock: bool) -> Option<PtyEnd> {
    let mut t = PTYS.lock();
    let n = match t.ptys.iter().position(Option::is_none) {
        Some(n) => n,
        None if t.ptys.len() < PTYS_MAX => {
            t.ptys.push(None);
            t.ptys.len() - 1
        }
        None => return None,
    };
    t.generation = t.generation.wrapping_add(1);
    let generation = t.generation;
    t.ptys[n] = Some(Pty {
        generation,
        masters: 1,
        slaves: 0,
        seen: false,
        locked: true,
        kernel: false,
        mirror: false,
        termios: tty::Tty::new().termios(),
        winsize: [0; 8],
        raw: VecDeque::new(),
        line: Vec::new(),
        ready: VecDeque::new(),
        output: VecDeque::new(),
        fg: 0,
        sid: 0,
        uid: 0,
        gid: 0,
        mode: 0o620,
    });
    Some(PtyEnd { n, generation, master: true, nonblock })
}

pub fn pts_number(path: &str) -> Option<usize> {
    let rest = path.strip_prefix("/dev/pts/")?;
    if rest.is_empty() || rest.len() > 3 || !rest.bytes().all(|b| b.is_ascii_digit()) || (rest.len() > 1 && rest.starts_with('0')) {
        return None;
    }
    rest.parse().ok()
}

fn current(n: usize) -> Option<u32> {
    match PTYS.lock().ptys.get(n) {
        Some(Some(p)) => Some(p.generation),
        _ => None,
    }
}

fn pty_key(n: usize, generation: u32) -> usize {
    PTY_KEY | (n << 32) | generation as usize
}

fn stir(n: usize, generation: u32) {
    super::files::stir(pty_key(n, generation));
}

pub fn open_slave(n: usize, nonblock: bool) -> Result<PtyEnd, i64> {
    let generation = current(n).ok_or(ENOENT)?;
    let r = with(n, generation, |p, _| {
        if p.locked || p.masters == 0 {
            return Err(EIO);
        }
        p.slaves += 1;
        p.seen = true;
        Ok(PtyEnd { n, generation, master: false, nonblock })
    })
    .unwrap_or(Err(ENOENT));
    stir(n, generation);
    r
}

pub struct Info {
    pub uid: u32,
    pub gid: u32,
    pub mode: u16,
}

pub fn info(n: usize) -> Option<Info> {
    let g = current(n)?;
    with(n, g, |p, _| Info { uid: p.uid, gid: p.gid, mode: p.mode })
}

pub fn set_owner(n: usize, uid: Option<u32>, gid: Option<u32>) -> bool {
    let Some(g) = current(n) else { return false };
    with(n, g, |p, _| {
        if let Some(u) = uid {
            p.uid = u;
        }
        if let Some(g) = gid {
            p.gid = g;
        }
    })
    .is_some()
}

pub fn set_mode(n: usize, mode: u16) -> bool {
    let Some(g) = current(n) else { return false };
    with(n, g, |p, _| p.mode = mode & 0o7777).is_some()
}

pub fn stat_bytes(ino: u64, mode: u32, uid: u32, gid: u32, rdev: u64) -> [u8; 128] {
    let mut out = [0u8; 128];
    out[..8].copy_from_slice(&PTY_DEV.to_le_bytes());
    out[8..16].copy_from_slice(&ino.to_le_bytes());
    out[16..20].copy_from_slice(&mode.to_le_bytes());
    out[20..24].copy_from_slice(&1u32.to_le_bytes());
    out[24..28].copy_from_slice(&uid.to_le_bytes());
    out[28..32].copy_from_slice(&gid.to_le_bytes());
    out[32..40].copy_from_slice(&rdev.to_le_bytes());
    out[56..60].copy_from_slice(&1024u32.to_le_bytes());
    out
}

pub fn slave_stat(n: usize) -> Option<[u8; 128]> {
    let i = info(n)?;
    Some(stat_bytes(slave_ino(n), 0o020000 | i.mode as u32, i.uid, i.gid, (136 << 8) | n as u64))
}

pub fn slave_ino(n: usize) -> u64 {
    0x7ffe_0000 + n as u64
}

impl PtyEnd {
    pub fn number(&self) -> usize {
        self.n
    }

    pub fn is_master(&self) -> bool {
        self.master
    }

    pub fn path(&self) -> String {
        if self.master { String::from("/dev/ptmx") } else { alloc::format!("/dev/pts/{}", self.n) }
    }

    pub fn stat(&self) -> [u8; 128] {
        if self.master {
            return stat_bytes(PTMX_INO, 0o020666, 0, 0, (5 << 8) | 2);
        }
        slave_stat(self.n).unwrap_or_else(|| stat_bytes(slave_ino(self.n), 0o020620, 0, 0, (136 << 8) | self.n as u64))
    }

    fn with<R>(&self, f: impl FnOnce(&mut Pty, &mut Vec<(u32, u32)>) -> R) -> Option<R> {
        with(self.n, self.generation, f)
    }

    pub fn key(&self) -> usize {
        pty_key(self.n, self.generation)
    }

    fn stir(&self) {
        stir(self.n, self.generation);
    }

    pub fn read(&self, len: usize) -> Result<Vec<u8>, i64> {
        let master = self.master;
        let r = self.with(|p, _| {
            if master {
                if p.output.is_empty() {
                    return if p.seen && p.slaves == 0 { Err(EIO) } else { Err(EAGAIN) };
                }
                let n = len.min(p.output.len());
                return Ok(p.output.drain(..n).collect());
            }
            if p.canonical() {
                if let Some(mut line) = p.ready.pop_front() {
                    if line.len() > len {
                        let rest = line.split_off(len);
                        p.ready.push_front(rest);
                    }
                    return Ok(line);
                }
            } else if !p.raw.is_empty() {
                let n = len.min(p.raw.len());
                return Ok(p.raw.drain(..n).collect());
            } else if !p.kernel && p.cc(VMIN) == 0 && p.cc(VTIME) == 0 {
                return Ok(Vec::new());
            }
            if p.masters == 0 { Ok(Vec::new()) } else { Err(EAGAIN) }
        });
        if matches!(&r, Some(Ok(d)) if !d.is_empty()) {
            self.stir();
        }
        r.unwrap_or(Err(EIO))
    }

    pub fn write(&self, data: &[u8]) -> Result<usize, i64> {
        let master = self.master;
        let r = self.with(|p, signals| {
            if master {
                let mut n = 0;
                for &b in data {
                    if p.queued_in() >= IN_MAX && !(p.canonical() && (b == b'\n' || b == b'\r')) {
                        break;
                    }
                    p.input(b, signals);
                    n += 1;
                }
                return if n == 0 && !data.is_empty() { Err(EAGAIN) } else { Ok(n) };
            }
            if p.masters == 0 {
                return Err(EIO);
            }
            let mut n = 0;
            for &b in data {
                if p.output.len() + 2 > OUT_MAX {
                    break;
                }
                if p.oflag() & OPOST != 0 && p.oflag() & ONLCR != 0 && b == b'\n' {
                    p.output.push_back(b'\r');
                }
                p.output.push_back(b);
                n += 1;
            }
            if p.mirror {
                crate::console::mirror(&data[..n]);
            }
            if n == 0 && !data.is_empty() { Err(EAGAIN) } else { Ok(n) }
        });
        if matches!(r, Some(Ok(n)) if n > 0) {
            self.stir();
        }
        r.unwrap_or(Err(EIO))
    }

    pub fn poll(&self) -> (bool, bool, bool) {
        let master = self.master;
        self.with(|p, _| {
            if master {
                let hup = p.seen && p.slaves == 0;
                (!p.output.is_empty() || hup, p.queued_in() < IN_MAX, hup)
            } else {
                let readable = if p.canonical() { !p.ready.is_empty() } else { !p.raw.is_empty() };
                (readable || p.masters == 0, p.masters > 0 && p.output.len() < OUT_MAX, p.masters == 0)
            }
        })
        .unwrap_or((true, false, true))
    }

    pub fn queued(&self) -> usize {
        let master = self.master;
        self.with(|p, _| {
            if master {
                p.output.len()
            } else if p.canonical() {
                p.ready.front().map_or(0, |l| l.len())
            } else {
                p.raw.len()
            }
        })
        .unwrap_or(0)
    }

    pub fn termios(&self) -> [u8; TERMIOS] {
        self.with(|p, _| p.termios).unwrap_or([0; TERMIOS])
    }

    pub fn set_termios(&self, data: &[u8], flush: bool) {
        self.with(|p, _| p.set_termios(data, flush));
        self.stir();
    }

    pub fn flush(&self, what: u64) {
        self.with(|p, _| {
            if what != 1 {
                p.raw.clear();
                p.line.clear();
                p.ready.clear();
            }
            if what != 0 {
                p.output.clear();
            }
        });
        self.stir();
    }

    pub fn winsize(&self) -> [u8; 8] {
        self.with(|p, _| p.winsize).unwrap_or([0; 8])
    }

    pub fn set_winsize(&self, w: &[u8]) {
        self.with(|p, signals| {
            if p.winsize[..] != w[..8] {
                p.winsize.copy_from_slice(&w[..8]);
                if p.fg != 0 {
                    signals.push((p.fg, SIGWINCH));
                }
            }
        });
    }

    pub fn size(&self) -> (usize, usize) {
        let w = self.winsize();
        (u16::from_le_bytes([w[2], w[3]]) as usize, u16::from_le_bytes([w[0], w[1]]) as usize)
    }

    pub fn set_lock(&self, locked: bool) {
        self.with(|p, _| p.locked = locked);
    }

    pub fn set_mirror(&self) {
        self.with(|p, _| p.mirror = true);
    }

    pub fn kernel(&self) -> bool {
        self.with(|p, _| p.kernel).unwrap_or(false)
    }

    pub fn set_kernel(&self, on: bool) {
        self.with(|p, signals| {
            if on {
                p.kernel = true;
                let mut all: Vec<u8> = p.ready.drain(..).flatten().collect();
                all.append(&mut p.line);
                for b in all.into_iter().rev() {
                    p.raw.push_front(b);
                }
            } else if p.kernel {
                p.kernel = false;
                let left: Vec<u8> = p.raw.drain(..).collect();
                for b in left {
                    p.input(b, signals);
                }
            }
        });
        self.stir();
    }

    /// Puts back what a kernel shell took off the terminal and did not use.
    pub fn unread(&self, left: impl Iterator<Item = u8>) {
        let left: Vec<u8> = left.collect();
        if left.is_empty() {
            return;
        }
        self.with(|p, signals| {
            if p.kernel {
                for b in left.into_iter().rev() {
                    p.raw.push_front(b);
                }
            } else {
                for b in left {
                    p.input(b, signals);
                }
            }
        });
        self.stir();
    }

    pub fn control(&self) -> (u32, u32) {
        self.with(|p, _| (p.fg, p.sid)).unwrap_or((0, 0))
    }

    pub fn set_control(&self, fg: Option<u32>, sid: Option<u32>) {
        self.with(|p, _| {
            if let Some(f) = fg {
                p.fg = f;
            }
            if let Some(s) = sid {
                p.sid = s;
            }
        });
    }

    pub fn peer(&self, nonblock: bool) -> Result<PtyEnd, i64> {
        if !self.master {
            return Err(syscall::EINVAL);
        }
        let generation = self.generation;
        self.with(|p, _| {
            p.slaves += 1;
            p.seen = true;
        })
        .ok_or(EIO)?;
        self.stir();
        Ok(PtyEnd { n: self.n, generation, master: false, nonblock })
    }

}

impl Drop for PtyEnd {
    fn drop(&mut self) {
        let mut t = PTYS.lock();
        let free = match t.ptys.get_mut(self.n) {
            Some(Some(p)) if p.generation == self.generation => {
                if self.master {
                    p.masters -= 1;
                } else {
                    p.slaves -= 1;
                }
                p.masters == 0 && p.slaves == 0
            }
            _ => false,
        };
        if free {
            t.ptys[self.n] = None;
        }
        drop(t);
        self.stir();
        super::files::wake();
    }
}
