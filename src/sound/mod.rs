#[cfg(feature = "pi5")]
#[allow(dead_code)]
pub mod bcm2712;
#[cfg(feature = "pi3")]
pub mod bcmdma;
pub mod dsp;
pub mod edid;
#[cfg(feature = "pi5")]
#[allow(dead_code)]
mod fdt;
mod hdmi;
#[cfg(feature = "pi5")]
pub mod hdmi5;
#[allow(dead_code)]
pub mod iec958;
pub mod oss;
#[cfg(feature = "pi3")]
mod pwm;
#[cfg(feature = "pi3")]
pub mod pwmfmt;
pub mod synth;
#[cfg(any(feature = "pi3", feature = "pi4"))]
mod vcaudio;
#[cfg(any(feature = "pi3", feature = "pi4"))]
#[allow(dead_code)]
mod vcmsg;
pub mod wav;

use alloc::collections::VecDeque;
use alloc::string::String;
use alloc::vec::Vec;

use crate::prefs;
use crate::sync::SpinLock;
use crate::syscall::{EAGAIN, EBADF, EFAULT, EINVAL};
use crate::task::Task;
use crate::{println, timer};
use dsp::{Frame, Ramp, Resampler};
pub use synth::ALERTS;

pub const MIX_RATE: u32 = 48_000;
const MAX_STREAMS: usize = 16;
const STREAM_MIN_FRAMES: usize = 4096;
const WRITE_MAX: u64 = 256 << 10;
const NULL_MAX_FRAMES: u64 = 4800;
const WAKE_US: u64 = 8_000;
pub const BLOCK: i64 = i64::MIN;

#[derive(Clone, Debug)]
pub struct Output {
    pub id: u32,
    pub key: String,
    pub name: String,
    pub rate: u32,
    pub auto: bool,
}

struct Stream {
    id: u32,
    rate: u32,
    channels: u8,
    fifo: VecDeque<Frame>,
    capacity: usize,
    rs: Resampler,
    out_rate: u32,
    closing: bool,
    padded: bool,
    started: bool,
    short: u32,
    gain: [f32; 2],
    held: bool,
    pad: usize,
}

impl Stream {
    fn new(id: u32, rate: u32, channels: u8, capacity: usize) -> Self {
        let rs = Resampler::new(rate, MIX_RATE);
        let mut fifo = VecDeque::new();
        rs.prime(&mut fifo);
        Self { id, rate, channels, fifo, capacity, rs, out_rate: MIX_RATE, closing: false, padded: false, started: false, short: 0, gain: [1.0; 2], held: false, pad: 0 }
    }

    fn pending(&self) -> usize {
        self.fifo.len().saturating_sub(self.rs.history() + self.pad)
    }

    fn room(&self) -> usize {
        self.capacity.saturating_sub(self.fifo.len())
    }

    fn done(&self) -> bool {
        self.closing && self.padded && self.rs.available(self.fifo.len()) == 0
    }
}

pub struct Settings {
    pub volume: f32,
    pub muted: bool,
    pub output: String,
    pub alert: usize,
    pub startup: bool,
}

struct State {
    outputs: Vec<Output>,
    next_output: u32,
    streams: Vec<Stream>,
    next_stream: u32,
    volume: f32,
    muted: bool,
    choice: String,
    alert: usize,
    startup: bool,
    seen: u64,
    synced: bool,
    ramp: Ramp,
    mix: Vec<[f32; 2]>,
    active: Option<u32>,
    pinned: Option<u32>,
    announced: Option<u32>,
    null_start: u64,
    null_done: u64,
    played: u64,
    underruns: u64,
    alerts: Vec<(usize, Vec<i16>)>,
}

static STATE: SpinLock<State> = SpinLock::new(State {
    outputs: Vec::new(),
    next_output: 1,
    streams: Vec::new(),
    next_stream: 1,
    volume: 0.75,
    muted: false,
    choice: String::new(),
    alert: 0,
    startup: true,
    seen: u64::MAX,
    synced: false,
    ramp: Ramp::new(0.0),
    mix: Vec::new(),
    active: None,
    pinned: None,
    announced: None,
    null_start: 0,
    null_done: 0,
    played: 0,
    underruns: 0,
    alerts: Vec::new(),
});

impl State {
    fn choose(&mut self) {
        let chosen = self
            .outputs
            .iter()
            .find(|o| Some(o.id) == self.pinned)
            .or_else(|| self.outputs.iter().find(|o| !self.choice.is_empty() && o.key == self.choice))
            .or_else(|| self.outputs.iter().find(|o| o.key.starts_with("usb")))
            .or_else(|| self.outputs.iter().find(|o| o.auto))
            .map(|o| o.id);
        self.active = chosen;
        if self.announced != chosen {
            self.announced = chosen;
            match self.outputs.iter().find(|o| Some(o.id) == chosen) {
                Some(o) => println!("sound: output is {} at {} Hz", o.name, o.rate),
                None => println!("sound: no output device; sound is mixed and dropped. {} {PLUG_IN}", why_none()),
            }
        }
    }

    fn sync(&mut self) {
        let g = prefs::generation();
        if self.synced && g == self.seen {
            return;
        }
        self.synced = true;
        self.seen = g;
        let p = prefs::get();
        self.volume = p.volume;
        self.muted = p.muted;
        self.alert = p.alert;
        self.startup = p.startup_sound;
        if self.choice != p.output {
            self.choice = p.output;
            self.choose();
        }
    }

    fn busy(&self) -> bool {
        self.streams.iter().any(|s| !s.held && (s.pending() > 0 || (s.closing && !s.done())))
    }

    fn render(&mut self, rate: u32, out: &mut [i16]) -> bool {
        let frames = out.len() / 2;
        if self.mix.len() < frames {
            self.mix.resize(frames, [0.0; 2]);
        }
        let mix = &mut self.mix[..frames];
        mix.iter_mut().for_each(|m| *m = [0.0; 2]);
        let mut any = false;
        for s in self.streams.iter_mut() {
            if s.held {
                continue;
            }
            if s.out_rate != rate {
                let old = s.rs.history();
                s.rs = Resampler::new(s.rate, rate);
                s.out_rate = rate;
                let new = s.rs.history();
                for _ in old..new {
                    s.fifo.push_front([0, 0]);
                }
                for _ in new..old {
                    s.fifo.pop_front();
                }
            }
            if s.closing && !s.padded && s.rs.available(s.fifo.len()) < frames {
                for _ in 0..s.rs.tail() {
                    s.fifo.push_back([0, 0]);
                }
                s.padded = true;
            }
            let n = s.rs.run(&mut s.fifo, mix, s.gain);
            if n > 0 {
                any = true;
                s.started = true;
            }
            if n < frames && s.started && !s.closing {
                s.short += 1;
                self.underruns += 1;
            }
        }
        self.streams.retain(|s| !s.done());
        let target = if self.muted { 0.0 } else { dsp::volume_gain(self.volume) };
        self.ramp.finish(&self.mix[..frames], target, out);
        self.played += frames as u64;
        any
    }

    fn add(&mut self, rate: u32, channels: u8, capacity: usize) -> Option<u32> {
        if self.streams.len() >= MAX_STREAMS || !(4000..=192_000).contains(&rate) || !(1..=2).contains(&channels) {
            return None;
        }
        let id = self.next_stream;
        self.next_stream = self.next_stream.wrapping_add(1).max(1);
        self.streams.push(Stream::new(id, rate, channels, capacity));
        Some(id)
    }

    fn stream(&mut self, id: u32) -> Option<&mut Stream> {
        self.streams.iter_mut().find(|s| s.id == id)
    }
}

pub fn init() {
    let screen = hdmi::probe();
    #[cfg(any(feature = "pi3", feature = "pi4"))]
    let firmware = vcaudio::init(&screen);
    #[cfg(feature = "pi5")]
    let firmware = hdmi5::init(&screen);
    #[cfg(feature = "virt")]
    let firmware = {
        drop(screen);
        false
    };
    hdmi::report(firmware);
    #[cfg(feature = "pi3")]
    if !firmware {
        pwm::init();
    }
    let mut st = STATE.lock();
    st.choose();
}

static DECLINED: SpinLock<Vec<(String, String)>> = SpinLock::new(Vec::new());

pub const PLUG_IN: &str = "Plug in USB speakers, a USB headset or a USB sound adapter.";

pub fn why_none() -> &'static str {
    if cfg!(feature = "pi5") {
        "The Raspberry Pi 5 has no headphone jack, and HDMI sound didn't start (see dmesg)."
    } else if cfg!(feature = "pi4") {
        "The Raspberry Pi firmware's sound service didn't answer, so HDMI and the headphone jack can't be used."
    } else if cfg!(feature = "pi3") {
        "The Raspberry Pi firmware's sound service didn't answer and the headphone jack didn't start, so there's no built-in output."
    } else {
        "This computer has no built-in sound output."
    }
}

pub fn decline(place: &str, text: &str) {
    let mut d = DECLINED.lock();
    d.retain(|x| x.0 != place);
    d.push((String::from(place), String::from(text)));
}

pub fn forget(place: &str) {
    DECLINED.lock().retain(|x| x.0 != place);
}

pub fn declined() -> Vec<String> {
    DECLINED.lock().iter().map(|x| x.1.clone()).collect()
}

pub fn register(key: &str, name: &str, rate: u32) -> u32 {
    register_with(key, name, rate, true)
}

pub fn register_with(key: &str, name: &str, rate: u32, auto: bool) -> u32 {
    let mut st = STATE.lock();
    let id = st.next_output;
    st.next_output += 1;
    st.outputs.push(Output { id, key: String::from(key), name: String::from(name), rate, auto });
    st.choose();
    id
}

#[cfg_attr(not(feature = "pi5"), allow(dead_code))]
pub fn pin(id: Option<u32>) {
    let mut st = STATE.lock();
    st.pinned = id;
    st.choose();
}

#[cfg(feature = "pi5")]
pub fn on_irq() {
    hdmi5::on_irq();
}

pub fn unregister(id: u32) {
    let mut st = STATE.lock();
    st.outputs.retain(|o| o.id != id);
    st.choose();
}

pub fn is_active(id: u32) -> bool {
    STATE.lock().active == Some(id)
}

pub fn busy() -> bool {
    STATE.lock().busy()
}

pub fn pull(id: u32, rate: u32, out: &mut [i16]) -> bool {
    let mut st = STATE.lock();
    if st.active != Some(id) {
        out.fill(0);
        return false;
    }
    st.render(rate, out)
}

pub fn poll(now: u64) {
    let mut st = STATE.lock();
    st.sync();
    if st.active.is_none() {
        if !st.busy() {
            st.null_start = now;
            st.null_done = 0;
        } else {
            let elapsed = now.saturating_sub(st.null_start);
            let due = (elapsed as u128 * MIX_RATE as u128 / timer::freq().max(1) as u128) as u64;
            let mut n = due.saturating_sub(st.null_done);
            if n > NULL_MAX_FRAMES {
                st.null_done = due - NULL_MAX_FRAMES;
                n = NULL_MAX_FRAMES;
            }
            let mut scratch = [0i16; 960];
            let mut left = n as usize;
            while left > 0 {
                let k = left.min(480);
                st.render(MIX_RATE, &mut scratch[..2 * k]);
                left -= k;
            }
            st.null_done += n;
        }
    }
    drop(st);
    #[cfg(feature = "pi3")]
    pwm::poll(now);
    #[cfg(any(feature = "pi3", feature = "pi4"))]
    vcaudio::poll(now);
    #[cfg(feature = "pi5")]
    hdmi5::poll(now);
}

pub fn next_wake(now: u64) -> u64 {
    let st = STATE.lock();
    let running = st.busy() || st.streams.iter().any(|s| !s.closing);
    drop(st);
    #[cfg(feature = "pi3")]
    let running = running || pwm::running();
    #[cfg(any(feature = "pi3", feature = "pi4"))]
    let running = running || vcaudio::running();
    #[cfg(feature = "pi5")]
    let running = running || hdmi5::running();
    if running { now.saturating_add(timer::us_to_ticks(WAKE_US)) } else { u64::MAX }
}

pub fn settings() -> Settings {
    let mut st = STATE.lock();
    st.sync();
    Settings { volume: st.volume, muted: st.muted, output: st.choice.clone(), alert: st.alert, startup: st.startup }
}

pub fn outputs() -> (Vec<Output>, Option<u32>) {
    let st = STATE.lock();
    (st.outputs.clone(), st.active)
}

pub fn stats() -> (usize, u64, u64) {
    let st = STATE.lock();
    (st.streams.len(), st.played, st.underruns)
}

pub fn set_volume(v: f32) {
    let v = if v.is_finite() { v.clamp(0.0, 1.0) } else { 0.75 };
    prefs::update(|p| {
        p.volume = v;
        p.muted = false;
    });
    let mut st = STATE.lock();
    st.volume = v;
    st.muted = false;
}

pub fn set_muted(m: bool) {
    prefs::update(|p| p.muted = m);
    STATE.lock().muted = m;
}

pub fn set_output(key: &str) {
    prefs::update(|p| p.output = String::from(key));
    let mut st = STATE.lock();
    st.choice = String::from(key);
    st.choose();
}

pub fn set_alert(i: usize) {
    let i = i.min(synth::ALERTS.len() - 1);
    prefs::update(|p| p.alert = i);
    STATE.lock().alert = i;
}

pub fn set_startup(on: bool) {
    prefs::update(|p| p.startup_sound = on);
    STATE.lock().startup = on;
}

pub fn nudge(up: bool) -> f32 {
    let s = settings();
    let step = 1.0 / 16.0;
    let v = ((s.volume / step + if up { 1.0 } else { -1.0 }) + 0.5) as i32;
    let v = (v.clamp(0, 16) as f32 * step).clamp(0.0, 1.0);
    set_volume(v);
    v
}

pub fn play(rate: u32, channels: u8, samples: &[i16]) -> Option<u32> {
    let mut st = STATE.lock();
    let frames = samples.len() / channels.max(1) as usize;
    let id = st.add(rate, channels, frames + STREAM_MIN_FRAMES)?;
    let s = st.stream(id)?;
    if channels == 2 {
        s.fifo.extend(samples.as_chunks::<2>().0.iter().copied());
    } else {
        s.fifo.extend(samples.iter().map(|&v| [v, v]));
    }
    s.closing = true;
    Some(id)
}

pub fn alert(which: Option<usize>) -> Option<u32> {
    let mut st = STATE.lock();
    st.sync();
    let i = which.unwrap_or(st.alert).min(synth::ALERTS.len() - 1);
    let clip = match st.alerts.iter().position(|(k, _)| *k == i) {
        Some(at) => st.alerts[at].1.clone(),
        None => {
            let c = synth::alert(i, MIX_RATE);
            st.alerts.push((i, c.clone()));
            c
        }
    };
    drop(st);
    play(MIX_RATE, 2, &clip)
}

pub fn startup() {
    if !settings().startup {
        return;
    }
    let clip = synth::startup(MIX_RATE);
    play(MIX_RATE, 2, &clip);
}

pub fn open(rate: u32, channels: u8) -> Option<u32> {
    let capacity = (rate as usize / 2).max(STREAM_MIN_FRAMES);
    STATE.lock().add(rate, channels, capacity)
}

pub fn write_frames(id: u32, pcm: &[u8]) -> Option<usize> {
    let mut st = STATE.lock();
    let s = st.stream(id)?;
    if s.closing {
        return None;
    }
    let width = 2 * s.channels as usize;
    let n = (pcm.len() / width).min(s.room());
    let ch = s.channels;
    s.fifo.extend(dsp::frames_from(&pcm[..n * width], ch));
    Some(n * width)
}

pub fn write_samples(id: u32, samples: &[i16]) -> Option<usize> {
    let mut st = STATE.lock();
    let s = st.stream(id)?;
    if s.closing {
        return None;
    }
    let ch = s.channels as usize;
    let n = (samples.len() / ch).min(s.room());
    if n > 0 {
        s.pad = 0;
    }
    if ch == 2 {
        s.fifo.extend(samples[..2 * n].as_chunks::<2>().0.iter().copied());
    } else {
        s.fifo.extend(samples[..n].iter().map(|&v| [v, v]));
    }
    Some(n * ch)
}

pub fn room(id: u32) -> Option<usize> {
    let mut st = STATE.lock();
    let s = st.stream(id)?;
    Some(s.room() * 2 * s.channels as usize)
}

pub fn queued(id: u32) -> Option<usize> {
    let mut st = STATE.lock();
    st.stream(id).map(|s| s.pending())
}

pub fn close(id: u32, drain: bool) {
    let mut st = STATE.lock();
    if drain {
        if let Some(s) = st.stream(id) {
            s.closing = true;
            s.held = false;
        }
    } else {
        st.streams.retain(|s| s.id != id);
    }
}

pub fn open_sized(rate: u32, channels: u8, frames: usize) -> Option<u32> {
    STATE.lock().add(rate, channels, frames.max(STREAM_MIN_FRAMES / 16))
}

pub fn space(id: u32) -> Option<(usize, usize)> {
    let mut st = STATE.lock();
    st.stream(id).map(|s| (s.room(), s.pending()))
}

pub fn set_gain(id: u32, gain: [f32; 2]) {
    if let Some(s) = STATE.lock().stream(id) {
        s.gain = gain.map(|g| if g.is_finite() { g.clamp(0.0, 1.0) } else { 1.0 });
    }
}

pub fn flush(id: u32) {
    if let Some(s) = STATE.lock().stream(id)
        && s.pad == 0
        && s.pending() > 0
    {
        s.pad = s.rs.tail();
        s.fifo.extend(core::iter::repeat_n([0, 0], s.pad));
    }
}

pub fn hold(id: u32, held: bool) {
    if let Some(s) = STATE.lock().stream(id) {
        s.held = held && !s.closing;
    }
}

pub fn playing(id: u32) -> bool {
    STATE.lock().streams.iter().any(|s| s.id == id)
}

#[derive(Default)]
pub struct Handles(Vec<u32>);

impl Drop for Handles {
    fn drop(&mut self) {
        for id in self.0.drain(..) {
            close(id, true);
        }
    }
}

impl Handles {
    fn has(&self, h: u64) -> Option<u32> {
        let id = u32::try_from(h).ok()?;
        self.0.contains(&id).then_some(id)
    }
}

pub const SND_OPEN: u64 = 1042;
pub const SND_WRITE: u64 = 1043;
pub const SND_CLOSE: u64 = 1044;
pub const SND_QUEUED: u64 = 1045;
pub const SND_ALERT: u64 = 1046;
const WRITE_NOWAIT: u64 = 1;

pub fn syscall(handles: &mut Handles, task: &Task, number: u64, a: [u64; 4]) -> i64 {
    match number {
        SND_OPEN => {
            let (Ok(rate), Ok(ch)) = (u32::try_from(a[0]), u8::try_from(a[1])) else { return EINVAL };
            if !(4000..=192_000).contains(&rate) || !(1..=2).contains(&ch) {
                return EINVAL;
            }
            if handles.0.len() >= MAX_STREAMS / 2 {
                return EAGAIN;
            }
            match open(rate, ch) {
                Some(id) => {
                    handles.0.push(id);
                    id as i64
                }
                None => EAGAIN,
            }
        }
        SND_WRITE => {
            let Some(id) = handles.has(a[0]) else { return EBADF };
            let Some(room) = room(id) else { return EBADF };
            let len = a[2].min(WRITE_MAX).min(room as u64);
            if len == 0 {
                return if a[2] == 0 || a[3] & WRITE_NOWAIT != 0 { 0 } else { BLOCK };
            }
            let Some(data) = task.read(a[1], len) else { return EFAULT };
            match write_frames(id, &data) {
                Some(0) if a[3] & WRITE_NOWAIT == 0 && a[2] > 0 => BLOCK,
                Some(n) => n as i64,
                None => EBADF,
            }
        }
        SND_CLOSE => {
            let Some(id) = handles.has(a[0]) else { return EBADF };
            handles.0.retain(|&h| h != id);
            close(id, a[1] != 0);
            0
        }
        SND_QUEUED => {
            let Some(id) = handles.has(a[0]) else { return EBADF };
            queued(id).map_or(0, |n| n as i64)
        }
        SND_ALERT => {
            alert(if a[0] == u64::MAX { None } else { Some(a[0] as usize) });
            0
        }
        _ => EINVAL,
    }
}
