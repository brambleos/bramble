use std::collections::VecDeque;
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::fs::OpenOptions;
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use bramble_gui::sys;

#[repr(C)]
struct Info {
    has_video: c_int,
    has_audio: c_int,
    width: c_int,
    height: c_int,
    duration: f64,
    rate: c_int,
    channels: c_int,
    title: [u8; 256],
    artist: [u8; 256],
    album: [u8; 256],
    video_codec: [u8; 32],
    audio_codec: [u8; 32],
    format: [u8; 32],
}

unsafe extern "C" {
    fn pl_open(path: *const c_char, threads: c_int, info: *mut Info, err: *mut c_char, len: c_int) -> *mut c_void;
    fn pl_step(m: *mut c_void, want_audio: c_int, pts: *mut f64) -> c_int;
    fn pl_frame_step(m: *mut c_void) -> f64;
    fn pl_discard(m: *mut c_void, on: c_int);
    fn pl_audio(m: *mut c_void, pcm: *mut *const i16) -> c_int;
    fn pl_video(m: *mut c_void, dst: *mut u32, w: c_int, h: c_int, stride: c_int) -> c_int;
    fn pl_seek(m: *mut c_void, t: f64) -> c_int;
    fn pl_close(m: *mut c_void);
}

const SOFT_FRAMES: usize = 4;
const HARD_FRAMES: usize = 12;
const AUDIO_LOW: f64 = 0.25;
const AUDIO_HIGH: f64 = 4.0;
/* Below half a second of sound in the queue the next thing this thread makes is
   sound, and it keeps making sound until a second is queued. The old threshold
   decided what pictures were worth decoding, not what came next, so a film could
   sit behind a picture that had already missed its time. */
const SOUND_LOW: f64 = 0.5;
const SOUND_FILL: f64 = 1.0;
const PICTURE_FLOOR: Duration = Duration::from_millis(250);
const DSP: &str = "/dev/dsp";
const SETFMT: u64 = 0xc004_5005;
const CHANNELS: u64 = 0xc004_5006;
const SPEED: u64 = 0xc004_5002;
const SETFRAGMENT: u64 = 0xc004_500a;
const GETODELAY: u64 = 0x8004_5017;
const SETPLAYVOL: u64 = 0xc004_5018;
const SETTRIGGER: u64 = 0x4004_5010;
const HALT_OUTPUT: u64 = 0x5022;
const AFMT_S16_LE: u32 = 0x10;
const FRAGMENTS: u32 = 0x0008_000c;
const ENABLE_OUTPUT: u32 = 2;
const O_NONBLOCK: i32 = 0o4000;

fn text(raw: &[u8]) -> String {
    let end = raw.iter().position(|&c| c == 0).unwrap_or(raw.len());
    String::from_utf8_lossy(&raw[..end]).trim().to_string()
}

/// The playback clock as the decode thread sees it, or -1.0 when there is nothing to
/// compare a picture's time against: not playing, no sound device, or no clock written
/// yet. A paused film is never late, and neither is the first picture after a seek.
fn clock_of(s: &Shared) -> f64 {
    if !s.playing.load(Ordering::Relaxed) || s.dsp_failed.load(Ordering::Relaxed) {
        return -1.0;
    }
    let (base, at, _) = *s.clock_at.lock().unwrap();
    let limit = f64::from_bits(s.written.load(Ordering::Relaxed));
    let t = base + at.elapsed().as_secs_f64();
    if limit > base {
        t.min(limit)
    } else {
        base
    }
}

#[derive(Clone, Debug, Default)]
pub struct Media {
    pub video: Option<(i32, i32)>,
    pub audio: Option<u32>,
    pub duration: f64,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub video_codec: String,
    pub audio_codec: String,
    pub format: String,
}

struct Decoder(*mut c_void);

unsafe impl Send for Decoder {}

impl Drop for Decoder {
    fn drop(&mut self) {
        unsafe { pl_close(self.0) };
    }
}

pub fn threads() -> i32 {
    std::thread::available_parallelism().map_or(1, |n| n.get()).min(4) as i32
}

fn open(path: &Path) -> Result<(Decoder, Media), String> {
    let c = CString::new(path.as_os_str().as_encoded_bytes()).map_err(|_| String::from("The file name has a zero byte in it"))?;
    let mut info: Info = unsafe { std::mem::zeroed() };
    let mut err = [0 as c_char; 256];
    let m = unsafe { pl_open(c.as_ptr(), threads(), &mut info, err.as_mut_ptr(), err.len() as c_int) };
    if m.is_null() {
        let why = unsafe { CStr::from_ptr(err.as_ptr()) }.to_string_lossy().into_owned();
        return Err(if why.is_empty() { String::from("The file could not be read") } else { why });
    }
    let media = Media {
        video: (info.has_video != 0 && info.width > 0 && info.height > 0).then_some((info.width, info.height)),
        audio: (info.has_audio != 0).then_some(info.rate.max(1) as u32),
        duration: if info.duration.is_finite() { info.duration.max(0.0) } else { 0.0 },
        title: text(&info.title),
        artist: text(&info.artist),
        album: text(&info.album),
        video_codec: text(&info.video_codec),
        audio_codec: text(&info.audio_codec),
        format: text(&info.format),
    };
    Ok((Decoder(m), media))
}

pub struct Frame {
    pub pts: f64,
    pub w: i32,
    pub h: i32,
    pub px: Vec<u32>,
}

struct Chunk {
    pts: f64,
    pcm: Vec<i16>,
}

#[derive(Default)]
struct Queue {
    frames: VecDeque<Frame>,
    chunks: VecDeque<Chunk>,
    queued_audio: usize,
    spare: Vec<Vec<u32>>,
    seek: Option<f64>,
    target: (i32, i32),
    ended: bool,
    quit: bool,
    flush_audio: bool,
    generation: u64,
}

struct Shared {
    q: Mutex<Queue>,
    wake: Condvar,
    playing: AtomicBool,
    volume: AtomicU32,
    clock_at: Mutex<(f64, Instant, u64)>,
    written: AtomicU64,
    audio_frames: AtomicU64,
    dsp_failed: AtomicBool,
    dry: AtomicU64,
    late: AtomicU64,
    decoded: AtomicU64,
}

pub struct Engine {
    pub media: Media,
    shared: Arc<Shared>,
    threads: Vec<JoinHandle<()>>,
    rate: u32,
    paused_at: f64,
    wall: Option<(f64, Instant)>,
    pub shown: u64,
}

fn ioctl(fd: i32, request: u64, value: u32) -> Option<u32> {
    let mut v = value;
    let r = sys::syscall(sys::SYS_IOCTL, fd as u64, request, &mut v as *mut u32 as u64, 0);
    (r >= 0).then_some(v)
}

impl Engine {
    pub fn open(path: &Path, volume: u32) -> Result<Engine, String> {
        let (dec, media) = open(path)?;
        let shared = Arc::new(Shared {
            q: Mutex::new(Queue { target: (0, 0), ..Queue::default() }),
            wake: Condvar::new(),
            playing: AtomicBool::new(false),
            volume: AtomicU32::new(volume.min(100)),
            clock_at: Mutex::new((0.0, Instant::now(), 0)),
            written: AtomicU64::new(0),
            audio_frames: AtomicU64::new(0),
            dsp_failed: AtomicBool::new(false),
            dry: AtomicU64::new(0),
            late: AtomicU64::new(0),
            decoded: AtomicU64::new(0),
        });
        let rate = media.audio.unwrap_or(0);
        let mut threads = Vec::new();
        let s = shared.clone();
        let has_video = media.video.is_some();
        threads.push(std::thread::spawn(move || decode_loop(dec, s, rate, has_video)));
        if rate > 0 {
            let s = shared.clone();
            threads.push(std::thread::spawn(move || audio_loop(s, rate)));
        }
        Ok(Engine { media, shared, threads, rate, paused_at: 0.0, wall: None, shown: 0 })
    }

    pub fn set_target(&self, w: i32, h: i32) {
        let mut q = self.shared.q.lock().unwrap();
        if q.target != (w, h) {
            q.target = (w, h);
            self.shared.wake.notify_all();
        }
    }

    pub fn playing(&self) -> bool {
        self.shared.playing.load(Ordering::Relaxed)
    }

    pub fn audio_written(&self) -> u64 {
        self.shared.audio_frames.load(Ordering::Relaxed)
    }

    /// The one line a run leaves behind. `dry` counts the times the sound device had
    /// nothing left to play while the file was still running, `late` the pictures that
    /// were already behind the clock before they were converted, `decoded` and `shown`
    /// the two halves of the picture path that say what the machine managed to do.
    pub fn summary(&self) -> String {
        let s = &self.shared;
        format!(
            "player: sound ran dry {} time(s), {} picture(s) late, {} decoded, {} shown",
            s.dry.load(Ordering::Relaxed),
            s.late.load(Ordering::Relaxed),
            s.decoded.load(Ordering::Relaxed),
            self.shown
        )
    }

    pub fn dsp_failed(&self) -> bool {
        self.shared.dsp_failed.load(Ordering::Relaxed)
    }

    pub fn clock(&self) -> f64 {
        if !self.playing() {
            return self.paused_at;
        }
        if self.rate > 0 && !self.dsp_failed() {
            let (base, at, _) = *self.shared.clock_at.lock().unwrap();
            let limit = f64::from_bits(self.shared.written.load(Ordering::Relaxed));
            let t = base + at.elapsed().as_secs_f64();
            return if limit > base { t.min(limit) } else { base };
        }
        self.wall.map_or(self.paused_at, |(b, at)| b + at.elapsed().as_secs_f64())
    }

    pub fn position(&self) -> f64 {
        let t = self.clock();
        if self.media.duration > 0.0 { t.clamp(0.0, self.media.duration) } else { t.max(0.0) }
    }

    fn set_clock(&mut self, t: f64) {
        self.paused_at = t;
        self.wall = Some((t, Instant::now()));
        let mut c = self.shared.clock_at.lock().unwrap();
        *c = (t, Instant::now(), c.2);
        self.shared.written.store(t.to_bits(), Ordering::Relaxed);
    }

    pub fn play(&mut self) {
        if self.playing() {
            return;
        }
        if self.finished() {
            self.seek(0.0);
        }
        let t = self.paused_at;
        self.set_clock(t);
        self.shared.playing.store(true, Ordering::Relaxed);
        self.shared.wake.notify_all();
    }

    pub fn pause(&mut self) {
        if !self.playing() {
            return;
        }
        self.paused_at = self.position();
        self.shared.playing.store(false, Ordering::Relaxed);
        self.shared.wake.notify_all();
    }

    pub fn seek(&mut self, t: f64) {
        let t = if self.media.duration > 0.0 { t.clamp(0.0, self.media.duration) } else { t.max(0.0) };
        {
            let mut q = self.shared.q.lock().unwrap();
            q.seek = Some(t);
            q.ended = false;
            q.flush_audio = true;
            q.generation += 1;
            let old: Vec<Frame> = q.frames.drain(..).collect();
            for f in old {
                q.spare.push(f.px);
            }
            q.chunks.clear();
            q.queued_audio = 0;
        }
        self.set_clock(t);
        self.shared.wake.notify_all();
    }

    pub fn set_volume(&self, v: u32) {
        self.shared.volume.store(v.min(100), Ordering::Relaxed);
        self.shared.wake.notify_all();
    }

    pub fn ended(&self) -> bool {
        let q = self.shared.q.lock().unwrap();
        q.ended && q.frames.is_empty() && q.chunks.is_empty() && q.seek.is_none()
    }

    pub fn finished(&self) -> bool {
        if !self.ended() {
            return false;
        }
        if self.rate == 0 || self.dsp_failed() || !self.playing() {
            return true;
        }
        self.clock() >= f64::from_bits(self.shared.written.load(Ordering::Relaxed)) - 0.02
    }

    pub fn stop_at_end(&mut self) {
        let end = if self.media.duration > 0.0 { self.media.duration } else { self.position() };
        self.paused_at = end;
        self.shared.playing.store(false, Ordering::Relaxed);
    }

    pub fn recycle(&self, f: Frame) {
        let mut q = self.shared.q.lock().unwrap();
        if q.spare.len() < HARD_FRAMES {
            q.spare.push(f.px);
        }
    }

    pub fn next_frame(&mut self, any: bool) -> (Option<Frame>, Option<f64>) {
        let clock = self.clock();
        let mut q = self.shared.q.lock().unwrap();
        if q.seek.is_some() {
            return (None, None);
        }
        let mut out = None;
        while let Some(f) = q.frames.front() {
            if !any && f.pts > clock + 0.004 {
                break;
            }
            let f = q.frames.pop_front().expect("front exists");
            if let Some(old) = out.replace(f) {
                q.spare.push(old.px);
            }
            if any {
                break;
            }
        }
        let due = q.frames.front().map(|f| f.pts - clock);
        if out.is_some() {
            self.shared.wake.notify_all();
            self.shown += 1;
        }
        (out, due)
    }

    pub fn step_clock(&mut self, t: f64) {
        self.paused_at = t;
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        {
            let mut q = self.shared.q.lock().unwrap();
            q.quit = true;
        }
        self.shared.playing.store(false, Ordering::Relaxed);
        self.shared.wake.notify_all();
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
    }
}

fn decode_loop(dec: Decoder, s: Arc<Shared>, rate: u32, has_video: bool) {
    let mut q = s.q.lock().unwrap();
    let mut prev_gen = 0u64;
    let mut was_playing = false;
    let mut exempt = true;
    let mut filling = false;
    let mut last_conv = Instant::now();
    let mut behind_since: Option<Instant> = None;
    let mut back_at: Option<Instant> = None;
    let mut discarding = false;
    let mut sound_blocked = false;
    loop {
        if q.quit {
            return;
        }
        if let Some(t) = q.seek {
            drop(q);
            unsafe { pl_seek(dec.0, t) };
            q = s.q.lock().unwrap();
            if q.seek == Some(t) {
                q.seek = None;
            }
            continue;
        }
        let failed = s.dsp_failed.load(Ordering::Relaxed);
        let audio_secs = if rate > 0 && !failed { q.queued_audio as f64 / rate as f64 } else { f64::MAX };
        if audio_secs >= SOUND_FILL {
            filling = false;                            // a second queued: pictures
        } else if audio_secs < SOUND_LOW && !sound_blocked {
            filling = true;
        }
        // "No sound before pictures are taken" holds until a picture has been taken: asking again
        // earlier would stand still.
        let generation = q.generation;
        let playing = s.playing.load(Ordering::Relaxed);
        if generation != prev_gen || (playing && !was_playing) {
            // The first picture after a seek or after a pause is the one the screen has to
            // answer with, whatever its time says, so it is never treated as late. The
            // measure of "still behind" starts again from that picture too: time spent
            // behind before a seek says nothing about where the film is now.
            exempt = true;
            behind_since = None;
        }
        prev_gen = generation;
        was_playing = playing;
        // Sound comes first only while the film plays and no picture is owed: after a seek or a pause
        // the first picture is what the screen waits for.
        let want_audio = filling && !sound_blocked && playing && !exempt && rate > 0 && !failed;
        /* A full picture queue used to stop this thread, which is exactly the case
           where the sound is starving and pictures are piling up. Sound keeps being
           fetched while that is true, and the queue is drained by the screen. */
        let video_full = has_video && !want_audio && (q.frames.len() >= HARD_FRAMES || (q.frames.len() >= SOFT_FRAMES && audio_secs >= AUDIO_LOW));
        let audio_full = rate > 0 && !failed && audio_secs >= AUDIO_HIGH;
        if q.ended || video_full || audio_full || (has_video && !want_audio && q.target.0 <= 0) {
            q = s.wake.wait_timeout(q, Duration::from_millis(100)).unwrap().0;
            continue;
        }
        let (w, h) = q.target;
        let mut buf = q.spare.pop().unwrap_or_default();
        let frames_queued = q.frames.len() as i32;
        drop(q);
        let mut pts = 0.0;
        let r = unsafe { pl_step(dec.0, c_int::from(want_audio), &mut pts) };
        match r {
            1 => {
                sound_blocked = false;      // the queue that refused has moved
                s.decoded.fetch_add(1, Ordering::Relaxed);
                /* The clock, once per picture, is what the audio thread already does
                   once per write: it costs a mutex the audio loop holds for a
                   microsecond, and it is the only way to know whether this picture
                   is still worth the conversion. */
                let clock = clock_of(&s);
                let step = unsafe { pl_frame_step(dec.0) };
                let behind = if clock >= 0.0 && step > 0.0 { clock - pts } else { -1.0 };
                // Two frame times: a picture only one behind is still the one the screen would show.
                let late = !exempt && behind > step * 2.0;
                exempt = false;
                if late {
                    s.late.fetch_add(1, Ordering::Relaxed);
                }
                // A late picture is not converted when enough others wait for the screen, but at least
                // four a second are, so a slow machine still shows the film moving.
                let deep = frames_queued >= SOFT_FRAMES as i32;
                if late && deep && last_conv.elapsed() < PICTURE_FLOOR {
                    q = s.q.lock().unwrap();
                    q.spare.push(buf);
                } else {
                    last_conv = Instant::now();
                    buf.resize((w * h) as usize, 0xFF00_0000);
                    let ok = unsafe { pl_video(dec.0, buf.as_mut_ptr(), w, h, w) } == 0;
                    q = s.q.lock().unwrap();
                    if ok && q.generation == generation && q.seek.is_none() {
                        q.frames.push_back(Frame { pts, w, h, px: buf });
                        s.wake.notify_all();
                    } else {
                        q.spare.push(buf);
                    }
                }
                /* Still behind after a while: stop decoding pictures that are only
                   reference material and stop filtering the ones that are. dav1d has
                   no such knob, and there the skipping above is all there is. */
                if behind > 0.25 {
                    let since = *behind_since.get_or_insert_with(Instant::now);
                    if !discarding && since.elapsed() >= Duration::from_millis(500) {
                        unsafe { pl_discard(dec.0, 1) };
                        discarding = true;
                        back_at = Some(Instant::now() + Duration::from_secs(1));
                    }
                } else {
                    behind_since = None;
                }
                if discarding && back_at.is_some_and(|at| Instant::now() >= at) {
                    unsafe { pl_discard(dec.0, 0) };
                    discarding = false;
                    behind_since = None;
                }
            }
            0 => {
                /* Asked for sound, and none can be reached without taking pictures
                   first - or none is left in the file. Asking again would spin, so
                   pictures get their turn until the queue runs down again. */
                filling = false;
                sound_blocked = true;
                q = s.q.lock().unwrap();
                if !buf.is_empty() {
                    q.spare.push(buf);
                }
            }
            2 => {
                let mut ptr: *const i16 = std::ptr::null();
                let n = unsafe { pl_audio(dec.0, &mut ptr) }.max(0) as usize;
                let pcm = if ptr.is_null() { Vec::new() } else { unsafe { std::slice::from_raw_parts(ptr, n * 2) }.to_vec() };
                q = s.q.lock().unwrap();
                if !buf.is_empty() {
                    q.spare.push(buf);
                }
                if q.generation == generation && q.seek.is_none() && n > 0 && !s.dsp_failed.load(Ordering::Relaxed) {
                    q.queued_audio += n;
                    q.chunks.push_back(Chunk { pts, pcm });
                    s.wake.notify_all();
                }
            }
            _ => {
                q = s.q.lock().unwrap();
                if !buf.is_empty() {
                    q.spare.push(buf);
                }
                if q.generation == generation && q.seek.is_none() {
                    q.ended = true;
                    s.wake.notify_all();
                }
            }
        }
    }
}

enum Sent {
    Done,
    Stopped(usize),
    Failed,
}

fn send(fd: i32, s: &Shared, bytes: &[u8], generation: u64) -> Sent {
    let mut at = 0;
    while at < bytes.len() {
        let n = sys::syscall(sys::SYS_WRITE, fd as u64, bytes[at..].as_ptr() as u64, (bytes.len() - at) as u64, 0);
        if n > 0 {
            at += n as usize;
            continue;
        }
        if n < 0 && n != sys::EAGAIN && n != sys::EINTR {
            return Sent::Failed;
        }
        let q = s.q.lock().unwrap();
        if q.quit || q.flush_audio || q.generation != generation || !s.playing.load(Ordering::Relaxed) {
            return Sent::Stopped(at);
        }
        drop(q);
        std::thread::sleep(Duration::from_millis(4));
    }
    Sent::Done
}

fn audio_loop(s: Arc<Shared>, rate: u32) {
    let file = match OpenOptions::new().write(true).custom_flags(O_NONBLOCK).open(DSP) {
        Ok(f) => f,
        Err(e) => {
            println!("player: {DSP} could not be opened ({e}); playing without sound");
            s.dsp_failed.store(true, Ordering::Relaxed);
            let mut q = s.q.lock().unwrap();
            q.chunks.clear();
            q.queued_audio = 0;
            s.wake.notify_all();
            return;
        }
    };
    let fd = file.as_raw_fd();
    ioctl(fd, SETFRAGMENT, FRAGMENTS);
    ioctl(fd, SETFMT, AFMT_S16_LE);
    ioctl(fd, CHANNELS, 2);
    let real = ioctl(fd, SPEED, rate).unwrap_or(rate).max(1);
    let bytes_per_sec = real as f64 * 4.0;
    let mut volume = u32::MAX;
    let mut running: Option<bool> = None;
    let mut carry: Option<(f64, Vec<u8>, u64)> = None;
    let mut last_gen = u64::MAX;
    let mut gen_writes = 0u32;
    let mut q = s.q.lock().unwrap();
    loop {
        if q.quit {
            return;
        }
        if q.flush_audio {
            q.flush_audio = false;
            carry = None;
            drop(q);
            ioctl(fd, HALT_OUTPUT, 0);
            volume = u32::MAX;
            running = None;
            q = s.q.lock().unwrap();
            continue;
        }
        let v = s.volume.load(Ordering::Relaxed);
        if v != volume {
            volume = v;
            ioctl(fd, SETPLAYVOL, v | v << 8);
        }
        let playing = s.playing.load(Ordering::Relaxed);
        if running != Some(playing) {
            running = Some(playing);
            ioctl(fd, SETTRIGGER, if playing { ENABLE_OUTPUT } else { 0 });
        }
        if !playing || (carry.is_none() && q.chunks.is_empty()) {
            q = s.wake.wait_timeout(q, Duration::from_millis(50)).unwrap().0;
            continue;
        }
        let generation = q.generation;
        if generation != last_gen {
            last_gen = generation;
            gen_writes = 0;
        }
        let (end, bytes, frames) = match carry.take() {
            Some(c) if c.2 == generation => c,
            _ => {
                let Some(c) = q.chunks.pop_front() else { continue };
                let frames = (c.pcm.len() / 2) as u64;
                q.queued_audio = q.queued_audio.saturating_sub(frames as usize);
                let bytes: Vec<u8> = c.pcm.iter().flat_map(|v| v.to_le_bytes()).collect();
                (c.pts + frames as f64 / real as f64, bytes, frames)
            }
        };
        drop(q);
        s.wake.notify_all();
        // Was anything left to play when this thread came looking for work? Sampled
        // before the write: read after a write the device always holds the bytes that
        // were just pushed into it, so the check there cannot read zero, and that is
        // how the first build of this line reported "ran dry 0 time(s)" on a run
        // whose tone table arrived four seconds late. An ioctl that does not answer
        // counts as not dry.
        let waiting = ioctl(fd, GETODELAY, 0).unwrap_or(1) as f64 / bytes_per_sec;
        let sent = send(fd, &s, &bytes, generation);
        let delay = ioctl(fd, GETODELAY, 0).unwrap_or(0) as f64 / bytes_per_sec;
        q = s.q.lock().unwrap();
        if waiting == 0.0 && gen_writes >= 1 && s.playing.load(Ordering::Relaxed) && !q.ended {
            s.dry.fetch_add(1, Ordering::Relaxed);
        }
        match sent {
            Sent::Done => {}
            Sent::Stopped(at) => {
                if q.generation == generation && !q.flush_audio && at < bytes.len() {
                    let left = bytes[at..].to_vec();
                    let frames = (left.len() / 4) as u64;
                    carry = Some((end, left, frames));
                }
                continue;
            }
            Sent::Failed => {
                println!("player: writing to {DSP} failed; playing without sound");
                s.dsp_failed.store(true, Ordering::Relaxed);
                q.chunks.clear();
                q.queued_audio = 0;
                s.wake.notify_all();
                return;
            }
        }
        s.audio_frames.fetch_add(frames, Ordering::Relaxed);
        gen_writes += 1;
        if q.generation == generation && q.seek.is_none() && !q.flush_audio && s.playing.load(Ordering::Relaxed) {
            let mut at = s.clock_at.lock().unwrap();
            *at = (end - delay, Instant::now(), generation);
            s.written.store(end.to_bits(), Ordering::Relaxed);
        }
    }
}

pub fn probe(path: &Path, frames: u32) -> Result<String, String> {
    let (dec, media) = open(path)?;
    let start = Instant::now();
    let (mut v, mut a, mut last) = (0u32, 0u64, 0.0f64);
    let (w, h) = media.video.map_or((0, 0), |(w, h)| (w.min(320), h.min(320)));
    let mut buf = vec![0u32; (w * h).max(1) as usize];
    while v < frames && a < 48_000 * 4 {
        let mut pts = 0.0;
        // A probe wants both kinds of item and has no clock to keep, so it asks for
        // pictures and takes whatever the file gives in order.
        match unsafe { pl_step(dec.0, 0, &mut pts) } {
            1 => {
                if unsafe { pl_video(dec.0, buf.as_mut_ptr(), w, h, w) } == 0 {
                    v += 1;
                    last = pts;
                }
            }
            2 => {
                let mut ptr: *const i16 = std::ptr::null();
                a += unsafe { pl_audio(dec.0, &mut ptr) }.max(0) as u64;
                if media.video.is_none() {
                    last = pts;
                }
            }
            _ => break,
        }
        if media.video.is_none() && a >= 48_000 {
            break;
        }
    }
    let video = media.video.map_or(String::from("no video"), |(w, h)| format!("{} {w}x{h}", media.video_codec));
    let audio = media.audio.map_or(String::from("no sound"), |r| format!("{} {r} Hz", media.audio_codec));
    Ok(format!("{}, {video}, {audio}, {:.1} s long; decoded {v} frames and {a} sound frames up to {last:.2} s in {} ms", media.format, media.duration, start.elapsed().as_millis()))
}
