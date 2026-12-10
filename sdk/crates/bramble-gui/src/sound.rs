use alloc::vec;
use alloc::vec::Vec;

use crate::sys;

pub const SYS_SOUND_OPEN: u64 = 1042;
pub const SYS_SOUND_WRITE: u64 = 1043;
pub const SYS_SOUND_CLOSE: u64 = 1044;
pub const SYS_SOUND_QUEUED: u64 = 1045;
pub const SYS_SOUND_ALERT: u64 = 1046;

const NO_WAIT: u64 = 1;
const DRAIN_STEP_US: u64 = 10_000;

pub const ALERTS: [&str; 4] = ["Chime", "Ping", "Pop", "Bloom"];

pub struct Stream {
    handle: u64,
    rate: u32,
    channels: u8,
    open: bool,
}

impl Stream {
    pub fn open(rate: u32, channels: u8) -> Result<Stream, i64> {
        let r = sys::syscall(SYS_SOUND_OPEN, rate as u64, channels as u64, 0, 0);
        if r <= 0 {
            return Err(if r == 0 { sys::EIO } else { r });
        }
        Ok(Stream { handle: r as u64, rate, channels, open: true })
    }

    pub fn rate(&self) -> u32 {
        self.rate
    }

    pub fn channels(&self) -> u8 {
        self.channels
    }

    fn send(&mut self, pcm: &[i16], flags: u64) -> Result<usize, i64> {
        let bytes = pcm.len() * 2;
        let r = sys::syscall(SYS_SOUND_WRITE, self.handle, pcm.as_ptr() as u64, bytes as u64, flags);
        if r < 0 { Err(r) } else { Ok(r as usize / 2) }
    }

    pub fn write(&mut self, pcm: &[i16]) -> Result<usize, i64> {
        self.send(pcm, NO_WAIT)
    }

    pub fn write_all(&mut self, mut pcm: &[i16]) -> Result<(), i64> {
        let frame = self.channels.max(1) as usize;
        pcm = &pcm[..pcm.len() / frame * frame];
        while !pcm.is_empty() {
            let n = self.send(pcm, 0)?;
            if n == 0 {
                sys::sleep_us(2_000);
            }
            pcm = &pcm[n.min(pcm.len())..];
        }
        Ok(())
    }

    pub fn queued(&self) -> usize {
        let r = sys::syscall(SYS_SOUND_QUEUED, self.handle, 0, 0, 0);
        if r < 0 { 0 } else { r as usize }
    }

    pub fn drain(&mut self) {
        while self.queued() > 0 {
            sys::sleep_us(DRAIN_STEP_US);
        }
    }

    pub fn finish(mut self) {
        self.close(true);
    }

    pub fn stop(mut self) {
        self.close(false);
    }

    fn close(&mut self, drain: bool) {
        if self.open {
            sys::syscall(SYS_SOUND_CLOSE, self.handle, drain as u64, 0, 0);
            self.open = false;
        }
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        self.close(true);
    }
}

pub fn play(rate: u32, channels: u8, pcm: &[i16]) -> Result<(), i64> {
    let mut s = Stream::open(rate, channels)?;
    s.write_all(pcm)?;
    s.finish();
    Ok(())
}

pub fn play_and_wait(rate: u32, channels: u8, pcm: &[i16]) -> Result<(), i64> {
    let mut s = Stream::open(rate, channels)?;
    s.write_all(pcm)?;
    s.drain();
    s.finish();
    Ok(())
}

pub fn alert() {
    sys::syscall(SYS_SOUND_ALERT, u64::MAX, 0, 0, 0);
}

pub fn alert_named(index: usize) {
    sys::syscall(SYS_SOUND_ALERT, index.min(ALERTS.len() - 1) as u64, 0, 0, 0);
}

fn turn(w: f64) -> (f64, f64) {
    let mut x = w % core::f64::consts::TAU;
    if x > core::f64::consts::PI {
        x -= core::f64::consts::TAU;
    }
    let x2 = x * x;
    let s = x * (1.0 - x2 / 6.0 * (1.0 - x2 / 20.0 * (1.0 - x2 / 42.0 * (1.0 - x2 / 72.0 * (1.0 - x2 / 110.0 * (1.0 - x2 / 156.0))))));
    let c = 1.0 - x2 / 2.0 * (1.0 - x2 / 12.0 * (1.0 - x2 / 30.0 * (1.0 - x2 / 56.0 * (1.0 - x2 / 90.0 * (1.0 - x2 / 132.0)))));
    (c, s)
}

pub fn tone(freq: f64, seconds: f64, rate: u32, channels: u8, level: f64) -> Vec<i16> {
    let frames = (rate as f64 * seconds.max(0.0)) as usize;
    let ch = channels.clamp(1, 2) as usize;
    let mut out = vec![0i16; frames * ch];
    let (cw, sw) = turn(core::f64::consts::TAU * freq / rate.max(1) as f64);
    let (mut re, mut im) = (1.0f64, 0.0f64);
    let edge = ((rate as f64 * 0.005) as usize).max(1);
    for i in 0..frames {
        let ramp = (i.min(frames - 1 - i) as f64 / edge as f64).min(1.0);
        let v = (im * level.clamp(0.0, 1.0) * ramp * 32767.0) as i16;
        for c in 0..ch {
            out[i * ch + c] = v;
        }
        let r = re * cw - im * sw;
        im = re * sw + im * cw;
        re = r;
    }
    out
}
