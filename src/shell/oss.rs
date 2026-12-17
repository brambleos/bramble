use alloc::vec::Vec;

use crate::sound::{self, oss};
use crate::syscall::{self, EACCES, EAGAIN, EBUSY, EFAULT, EINVAL, EIO};
use crate::task::Task;

const ENODEV: i64 = -19;
const O_ACCMODE: u64 = 3;
const O_NONBLOCK: u64 = 0o4000;
const WRITE_MAX: u64 = 256 << 10;

pub const DSP: &str = "/dev/dsp";
pub const MIXER: &str = "/dev/mixer";
const DSP_INO: u64 = 0x7fff_0010;
const MIXER_INO: u64 = 0x7fff_0011;
const RDEV_DSP: u64 = 14 << 8 | 3;
const RDEV_MIXER: u64 = 14 << 8;

const RESET: u64 = 0x5000;
const SYNC: u64 = 0x5001;
const SPEED: u64 = 0xc004_5002;
const STEREO: u64 = 0xc004_5003;
const GETBLKSIZE: u64 = 0xc004_5004;
const SETFMT: u64 = 0xc004_5005;
const CHANNELS: u64 = 0xc004_5006;
const POST: u64 = 0x5008;
const SUBDIVIDE: u64 = 0xc004_5009;
const SETFRAGMENT: u64 = 0xc004_500a;
const GETFMTS: u64 = 0x8004_500b;
const GETOSPACE: u64 = 0x8010_500c;
const GETISPACE: u64 = 0x8010_500d;
const NONBLOCK: u64 = 0x500e;
const GETCAPS: u64 = 0x8004_500f;
const GETTRIGGER: u64 = 0x8004_5010;
const SETTRIGGER: u64 = 0x4004_5010;
const GETIPTR: u64 = 0x800c_5011;
const GETOPTR: u64 = 0x800c_5012;
const GETODELAY: u64 = 0x8004_5017;
const READ_RATE: u64 = 0x8004_5002;
const READ_BITS: u64 = 0x8004_5005;
const READ_CHANNELS: u64 = 0x8004_5006;
const GETPLAYVOL: u64 = 0x8004_5018;
const SETPLAYVOL: u64 = 0xc004_5018;
const COOKEDMODE: u64 = 0x4004_501e;
const SILENCE: u64 = 0x501f;
const SKIP: u64 = 0x5020;
const HALT_OUTPUT: u64 = 0x5022;
const LOW_WATER: u64 = 0x4004_5022;
const CURRENT_OPTR: u64 = 0x8090_5024;
const POLICY: u64 = 0x4004_502d;
const SYSINFO: u64 = 0x84e0_5801;
const SYSINFO_SIZE: usize = 1248;
const GETVERSION: u64 = 0x8004_4d76;
const MIXER_INFO: u64 = 0x805c_4d65;
const OLD_MIXER_INFO: u64 = 0x8030_4d65;

const MIXER_READ: u64 = 0x8004_4d00;
const MIXER_WRITE: u64 = 0xc004_4d00;
const VOLUME: u64 = 0;
const PCM: u64 = 4;
const MUTES: [u64; 2] = [28, 31];
const STEREODEVS: u64 = 0xfb;
const CAPS: u64 = 0xfc;
const RECMASK: u64 = 0xfd;
const DEVMASK: u64 = 0xfe;
const RECSRC: u64 = 0xff;
const DEVICES: u32 = 1 << VOLUME | 1 << PCM;

const PCM_ENABLE_OUTPUT: u32 = 2;
const CAP_REVISION: u32 = 1;
const CAP_TRIGGER: u32 = 0x1000;
const CAP_MULTI: u32 = 0x4000;
const CAP_OUTPUT: u32 = 0x2_0000;
const CAP_VIRTUAL: u32 = 0x4_0000;
const CAP_FREERATE: u32 = 0x1000_0000;

pub enum Sound {
    Dsp(Dsp),
    Mixer,
}

pub struct Dsp {
    pub nonblock: bool,
    stream: Option<u32>,
    format: u32,
    rate: u32,
    channels: u8,
    request: u32,
    geometry: oss::Geometry,
    carry: Vec<u8>,
    written: u64,
    played_before: u64,
    blocks_seen: u64,
    volume: u32,
    trigger: u32,
    low_water: usize,
    progress: Option<(u64, u64, u64)>,
}

impl Drop for Dsp {
    fn drop(&mut self) {
        if let Some(id) = self.stream.take() {
            sound::close(id, true);
        }
    }
}

impl Dsp {
    fn frame(&self) -> usize {
        oss::width(self.format) * self.channels as usize
    }

    fn restart(&mut self) -> bool {
        if let Some(id) = self.stream.take() {
            let queued = sound::space(id).map_or(0, |(_, q)| q);
            sound::close(id, queued > 0);
            self.played_before += self.written;
        }
        self.written = 0;
        self.blocks_seen = 0;
        self.carry.clear();
        self.progress = None;
        self.geometry = oss::geometry(self.rate, self.frame(), self.request);
        self.stream = sound::open_sized(self.rate, self.channels, self.geometry.frames);
        if let Some(id) = self.stream {
            let (l, r) = oss::levels(self.volume);
            sound::set_gain(id, [oss::gain(l), oss::gain(r)]);
            sound::hold(id, self.trigger & PCM_ENABLE_OUTPUT == 0);
        }
        self.stream.is_some()
    }

    fn space(&self) -> (usize, usize) {
        self.stream.and_then(sound::space).unwrap_or((0, 0))
    }

    fn free(&self) -> usize {
        (self.space().0 * self.frame()).saturating_sub(self.carry.len())
    }

    fn delay(&self) -> usize {
        self.space().1 * self.frame() + self.carry.len()
    }

    /// Frames played since the buffer was set up.
    fn played_here(&self) -> u64 {
        self.written.saturating_sub(self.space().1 as u64)
    }

    fn played(&self) -> u64 {
        self.played_before + self.played_here()
    }

    fn accept(&mut self, data: &[u8]) {
        let Some(id) = self.stream else { return };
        self.carry.extend_from_slice(data);
        let frame = self.frame();
        let whole = self.carry.len() / frame * frame;
        if whole == 0 {
            return;
        }
        let mut samples = Vec::new();
        oss::decode(self.format, &self.carry[..whole], &mut samples);
        self.carry.drain(..whole);
        let mut at = 0;
        while at < samples.len() {
            match sound::write_samples(id, &samples[at..]) {
                Some(0) | None => break,
                Some(n) => at += n,
            }
        }
        self.written += (at / self.channels as usize) as u64;
    }

    pub fn poll(&self) -> (bool, bool, bool) {
        let fragment = if self.low_water > 0 { self.low_water } else { self.geometry.fragment };
        let total = self.geometry.bytes(self.frame());
        (false, self.stream.is_none() || self.free() >= fragment.min(total).max(1), false)
    }

    fn set(&mut self, format: u32, rate: u32, channels: u8) -> bool {
        if (format, rate, channels) == (self.format, self.rate, self.channels) && self.stream.is_some() {
            return true;
        }
        self.format = format;
        self.rate = rate;
        self.channels = channels;
        self.restart()
    }
}

impl Sound {
    pub fn poll(&self) -> (bool, bool, bool) {
        match self {
            Sound::Dsp(d) => d.poll(),
            Sound::Mixer => (true, true, false),
        }
    }

    pub fn nonblock(&self) -> bool {
        matches!(self, Sound::Dsp(d) if d.nonblock)
    }

    pub fn set_nonblock(&mut self, on: bool) {
        if let Sound::Dsp(d) = self {
            d.nonblock = on;
        }
    }

    pub fn path(&self) -> &'static str {
        match self {
            Sound::Dsp(_) => DSP,
            Sound::Mixer => MIXER,
        }
    }

    pub fn stat(&self) -> [u8; 128] {
        let (ino, rdev) = match self {
            Sound::Dsp(_) => (DSP_INO, RDEV_DSP),
            Sound::Mixer => (MIXER_INO, RDEV_MIXER),
        };
        super::dev::stat_bytes(ino, 0o020666, 0, 0, rdev)
    }
}

pub fn open(path: &str, flags: u64, sealed: bool) -> Option<Result<Sound, i64>> {
    if path != DSP && path != MIXER {
        return None;
    }
    if sealed {
        return Some(Err(EACCES));
    }
    if path == MIXER {
        return Some(Ok(Sound::Mixer));
    }
    if flags & O_ACCMODE == 0 {
        return Some(Err(ENODEV));
    }
    let mut d = Dsp {
        nonblock: flags & O_NONBLOCK != 0,
        stream: None,
        format: oss::DEFAULT_FORMAT,
        rate: oss::DEFAULT_RATE,
        channels: 1,
        request: 0,
        geometry: oss::geometry(oss::DEFAULT_RATE, 1, 0),
        carry: Vec::new(),
        written: 0,
        played_before: 0,
        blocks_seen: 0,
        volume: oss::word(100, 100),
        trigger: PCM_ENABLE_OUTPUT,
        low_water: 0,
        progress: None,
    };
    Some(if d.restart() { Ok(Sound::Dsp(d)) } else { Err(EBUSY) })
}

pub fn write(task: &Task, s: &mut Sound, ptr: u64, len: u64) -> i64 {
    let Sound::Dsp(d) = s else { return EINVAL };
    if len == 0 {
        return 0;
    }
    if d.stream.is_none() && !d.restart() {
        return EIO;
    }
    let mut done = match d.progress.take() {
        Some((p, l, n)) if p == ptr && l == len => n,
        _ => 0,
    };
    while done < len {
        let take = (len - done).min(d.free() as u64).min(WRITE_MAX);
        if take == 0 {
            break;
        }
        let Some(data) = task.read(ptr + done, take) else { return if done > 0 { done as i64 } else { EFAULT } };
        d.accept(&data);
        done += take;
    }
    if done == len {
        return len as i64;
    }
    if d.nonblock {
        return if done > 0 { done as i64 } else { EAGAIN };
    }
    d.progress = Some((ptr, len, done));
    super::files::BLOCK
}

fn get(task: &Task, arg: u64) -> Option<u32> {
    task.read(arg, 4).map(|v| u32::from_le_bytes([v[0], v[1], v[2], v[3]]))
}

fn put(task: &mut Task, arg: u64, v: u32) -> i64 {
    if task.write(arg, &v.to_le_bytes()) { 0 } else { EFAULT }
}

fn put_words(task: &mut Task, arg: u64, words: &[u32]) -> i64 {
    let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
    if task.write(arg, &bytes) { 0 } else { EFAULT }
}

fn system_level() -> u32 {
    let s = sound::settings();
    if s.muted { 0 } else { oss::percent(s.volume) }
}

fn mixer(task: &mut Task, request: u64, arg: u64) -> Option<i64> {
    let level = |task: &mut Task| {
        let v = system_level();
        put(task, arg, oss::word(v, v))
    };
    Some(match request {
        r if r == MIXER_READ | VOLUME || r == MIXER_READ | PCM => level(task),
        r if r == MIXER_WRITE | VOLUME || r == MIXER_WRITE | PCM => {
            let Some(w) = get(task, arg) else { return Some(EFAULT) };
            let (l, r) = oss::levels(w);
            sound::set_volume((l + r) as f32 / 200.0);
            level(task)
        }
        r if MUTES.iter().any(|&m| r == MIXER_READ | m) => put(task, arg, sound::settings().muted as u32),
        r if MUTES.iter().any(|&m| r == MIXER_WRITE | m) => {
            let Some(v) = get(task, arg) else { return Some(EFAULT) };
            sound::set_muted(v != 0);
            put(task, arg, (v != 0) as u32)
        }
        r if r == MIXER_READ | DEVMASK || r == MIXER_READ | STEREODEVS => put(task, arg, DEVICES),
        r if r == MIXER_READ | RECMASK || r == MIXER_READ | RECSRC || r == MIXER_READ | CAPS => put(task, arg, 0),
        r if r == MIXER_WRITE | RECSRC => put(task, arg, 0),
        r if (r & !0xff == MIXER_READ || r & !0xff == MIXER_WRITE) && r & 0xff < 32 => EINVAL,
        MIXER_INFO | OLD_MIXER_INFO => {
            let mut info = alloc::vec![0u8; if request == MIXER_INFO { 92 } else { 48 }];
            info[..7].copy_from_slice(b"Bramble");
            info[16..29].copy_from_slice(b"Bramble mixer");
            if request == MIXER_INFO {
                info[48..52].copy_from_slice(&(crate::prefs::generation() as u32).to_le_bytes());
            }
            if task.write(arg, &info) { 0 } else { EFAULT }
        }
        GETVERSION => put(task, arg, oss::VERSION),
        SYSINFO => {
            let mut info = alloc::vec![0u8; SYSINFO_SIZE];
            info[..7].copy_from_slice(b"Bramble");
            info[32..35].copy_from_slice(b"4.0");
            info[64..68].copy_from_slice(&oss::VERSION.to_le_bytes());
            for at in [196, 244, 280, 284] {
                info[at..at + 4].copy_from_slice(&1u32.to_le_bytes());
            }
            for f in info[560..].chunks_mut(4) {
                f.copy_from_slice(&u32::MAX.to_le_bytes());
            }
            if task.write(arg, &info) { 0 } else { EFAULT }
        }
        _ => return None,
    })
}

pub fn ioctl(task: &mut Task, s: &mut Sound, request: u64, arg: u64) -> i64 {
    let d = match s {
        Sound::Mixer => return mixer(task, request, arg).unwrap_or(syscall::ENOTTY),
        Sound::Dsp(d) => d,
    };
    match request {
        RESET | HALT_OUTPUT => {
            if let Some(id) = d.stream.take() {
                sound::close(id, false);
            }
            d.played_before = 0;
            if d.restart() { 0 } else { EBUSY }
        }
        SYNC => {
            let held = d.trigger & PCM_ENABLE_OUTPUT == 0;
            if let Some(id) = d.stream {
                sound::flush(id);
            }
            if held || d.stream.is_none() || d.space().1 == 0 { 0 } else { super::files::BLOCK }
        }
        POST => {
            if let Some(id) = d.stream {
                sound::flush(id);
            }
            0
        }
        SILENCE | SKIP => 0,
        NONBLOCK => {
            d.nonblock = true;
            0
        }
        SPEED => {
            let Some(v) = get(task, arg) else { return EFAULT };
            let rate = if v as i32 > 0 { oss::rate(v) } else { d.rate };
            if !d.set(d.format, rate, d.channels) {
                return EBUSY;
            }
            put(task, arg, d.rate)
        }
        STEREO => {
            let Some(v) = get(task, arg) else { return EFAULT };
            if !d.set(d.format, d.rate, if v != 0 { 2 } else { 1 }) {
                return EBUSY;
            }
            put(task, arg, d.channels as u32 - 1)
        }
        CHANNELS => {
            let Some(v) = get(task, arg) else { return EFAULT };
            let channels = if v == 0 { d.channels } else { v.min(2) as u8 };
            if !d.set(d.format, d.rate, channels) {
                return EBUSY;
            }
            put(task, arg, d.channels as u32)
        }
        SETFMT => {
            let Some(v) = get(task, arg) else { return EFAULT };
            if v != oss::AFMT_QUERY && !d.set(oss::choose(v), d.rate, d.channels) {
                return EBUSY;
            }
            put(task, arg, d.format)
        }
        GETFMTS => put(task, arg, oss::FORMATS),
        GETBLKSIZE => put(task, arg, d.geometry.fragment as u32),
        SETFRAGMENT => {
            let Some(v) = get(task, arg) else { return EFAULT };
            d.request = v;
            if d.restart() { 0 } else { EBUSY }
        }
        SUBDIVIDE => match get(task, arg) {
            Some(v @ (0 | 1 | 2 | 4 | 8 | 16)) => put(task, arg, v.max(1)),
            Some(_) => EINVAL,
            None => EFAULT,
        },
        GETOSPACE => {
            let (frame, free) = (d.frame(), d.free());
            let fragment = d.geometry.fragment;
            put_words(task, arg, &[(free / fragment) as u32, d.geometry.fragments(frame) as u32, fragment as u32, free as u32])
        }
        GETCAPS => put(task, arg, CAP_REVISION | CAP_TRIGGER | CAP_MULTI | CAP_OUTPUT | CAP_VIRTUAL | CAP_FREERATE),
        GETTRIGGER => put(task, arg, d.trigger),
        SETTRIGGER => {
            let Some(v) = get(task, arg) else { return EFAULT };
            d.trigger = v & PCM_ENABLE_OUTPUT;
            if let Some(id) = d.stream {
                sound::hold(id, d.trigger == 0);
            }
            0
        }
        GETOPTR => {
            let frame = d.frame() as u64;
            // The total goes on over a change of format; the place in the buffer
            // and the blocks start again with the new buffer.
            let bytes = d.played() * frame;
            let here = d.played_here() * frame;
            let blocks = here / d.geometry.fragment as u64;
            let total = d.geometry.bytes(frame as usize) as u64;
            let since = blocks.saturating_sub(d.blocks_seen);
            d.blocks_seen = blocks;
            put_words(task, arg, &[bytes as u32, since as u32, (here % total.max(1)) as u32])
        }
        GETODELAY => put(task, arg, d.delay() as u32),
        CURRENT_OPTR => {
            let mut out = [0u8; 144];
            out[..8].copy_from_slice(&d.played().to_le_bytes());
            out[8..12].copy_from_slice(&(d.space().1 as u32).to_le_bytes());
            if task.write(arg, &out) { 0 } else { EFAULT }
        }
        READ_RATE => put(task, arg, d.rate),
        READ_CHANNELS => put(task, arg, d.channels as u32),
        READ_BITS => put(task, arg, oss::width(d.format) as u32 * 8),
        r if r == GETPLAYVOL || r == MIXER_READ | PCM => put(task, arg, d.volume),
        r if r == SETPLAYVOL || r == MIXER_WRITE | PCM => {
            let Some(v) = get(task, arg) else { return EFAULT };
            let (l, r) = oss::levels(v);
            d.volume = oss::word(l, r);
            if let Some(id) = d.stream {
                sound::set_gain(id, [oss::gain(l), oss::gain(r)]);
            }
            put(task, arg, d.volume)
        }
        COOKEDMODE | POLICY => 0,
        LOW_WATER => {
            let Some(v) = get(task, arg) else { return EFAULT };
            d.low_water = (v as i32).max(0) as usize;
            0
        }
        GETISPACE | GETIPTR => EINVAL,
        _ => mixer(task, request, arg).unwrap_or(syscall::ENOTTY),
    }
}
