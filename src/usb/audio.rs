use alloc::format;
use alloc::string::String;

use super::uac::{self, Format};
use super::{Bus, Data, Endpoint, EpKind, Host, Ids, Path, Setup, Speed};
use crate::sound::{self, dsp::Pacer};
use crate::{println, timer};

const TARGET_US: u64 = 48_000;
const IDLE_STOP_US: u64 = 2_000_000;
const WAKE_US: u64 = 6_000;
const MAX_FRAMES: usize = 200;
const DESC_STRING: u8 = 3;
const SET_INTERFACE: u8 = 11;
const RETRY_US: u64 = 5_000_000;

#[derive(Clone, Copy)]
pub struct Audio {
    pub output: u32,
    pipe: u8,
    interface: u8,
    alt: u8,
    endpoint: u8,
    rate: u32,
    channels: u8,
    bytes: u8,
    mps: u16,
    per_second: u32,
    set_rate: bool,
    streaming: bool,
    idle_since: Option<u64>,
    pacer: Pacer,
    packets: u64,
    failures: u32,
    retry_at: u64,
    reported: (u32, u32, u32),
}

impl Audio {
    pub fn next_wake(&self, now: u64) -> Option<u64> {
        self.streaming.then(|| now.saturating_add(timer::us_to_ticks(WAKE_US)))
    }

    fn target(&self) -> usize {
        (TARGET_US * self.per_second as u64 / 1_000_000) as usize
    }
}

pub(super) struct Plan {
    format: Format,
    rate: u32,
    control: u8,
    unit: Option<(u8, u32)>,
}

fn packets_per_second(speed: Speed, interval: u8) -> u32 {
    let base = if matches!(speed, Speed::High | Speed::Super) { 8000 } else { 1000 };
    base >> (interval.clamp(1, 16) - 1).min(10)
}

fn convert(pcm: &[i16], channels: u8, bytes: u8, out: &mut [u8]) -> usize {
    let mut at = 0;
    for f in pcm.as_chunks::<2>().0 {
        let vals = [f[0], f[1]];
        let take: &[i16] = if channels == 1 { &[((f[0] as i32 + f[1] as i32) / 2) as i16] } else { &vals };
        for &v in take {
            let b = v.to_le_bytes();
            match bytes {
                3 => out[at..at + 3].copy_from_slice(&[0, b[0], b[1]]),
                4 => out[at..at + 4].copy_from_slice(&[0, 0, b[0], b[1]]),
                _ => out[at..at + 2].copy_from_slice(&b),
            }
            at += bytes as usize;
        }
    }
    at
}

impl<H: Host> Bus<H> {
    pub(super) fn audio_plan(&mut self, index: usize, a: &uac::Audio, path: &Path, ids: &Ids) -> Option<(Plan, Endpoint)> {
        if a.version2 {
            println!("{path}: {ids} USB Audio Class 2 device; only Audio Class 1 is supported, no driver");
            return None;
        }
        let info = self.devices[index].info;
        let limit = self.host.iso_limit(&info);
        let per_second = |f: &Format| packets_per_second(info.speed, f.interval);
        let pick = a.choose_within(limit.unwrap_or(usize::MAX), a.formats.first().map_or(1000, per_second));
        let Some((format, rate)) = pick else {
            match limit {
                Some(n) => println!("{path}: {ids} audio device needs packets over {n} bytes, which this controller cannot split through a hub; no driver"),
                None => println!("{path}: {ids} audio device with no 1 or 2 channel PCM output, no driver"),
            }
            return None;
        };
        let unit = a.unit_for(format.terminal).map(|u| (u.id, u.master));
        let ep = Endpoint { number: format.endpoint & 0xF, mps: format.mps, interval: format.interval, kind: EpKind::IsochOut, burst: 0 };
        Some((Plan { format, rate, control: a.control.unwrap_or(0), unit }, ep))
    }

    fn class_request(&mut self, index: usize, request_type: u8, request: u8, value: u16, windex: u16, data: Data) -> Result<usize, super::Error> {
        let length = data.len() as u16;
        self.control(index, Setup { request_type, request, value, index: windex, length }, data)
    }

    fn product_name(&mut self, index: usize) -> Option<String> {
        let mut desc = [0u8; 18];
        self.control(index, Setup::get_descriptor(super::DESC_DEVICE, 0, 18), Data::In(&mut desc)).ok()?;
        let which = desc[15];
        if which == 0 {
            return None;
        }
        let mut langs = [0u8; 4];
        let n = self.control(index, Setup { request_type: 0x80, request: 6, value: (DESC_STRING as u16) << 8, index: 0, length: 4 }, Data::In(&mut langs)).ok()?;
        let lang = if n >= 4 { u16::from_le_bytes([langs[2], langs[3]]) } else { 0x0409 };
        let mut buf = [0u8; 128];
        let n = self
            .control(index, Setup { request_type: 0x80, request: 6, value: (DESC_STRING as u16) << 8 | which as u16, index: lang, length: 128 }, Data::In(&mut buf))
            .ok()?;
        let n = n.min(buf[0] as usize).min(buf.len());
        let units: alloc::vec::Vec<u16> = buf[2..n].as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect();
        let name: String = char::decode_utf16(units).map(|c| c.unwrap_or('?')).filter(|c| !c.is_control()).collect();
        let name = String::from(name.trim());
        (!name.is_empty()).then_some(name)
    }

    pub(super) fn setup_audio(&mut self, index: usize, plan: &Plan, pipe: u8, path: &Path, ids: &Ids) {
        let f = &plan.format;
        if let Some((unit, master)) = plan.unit {
            let windex = (unit as u16) << 8 | plan.control as u16;
            if master & 1 != 0 {
                let _ = self.class_request(index, 0x21, uac::SET_CUR, (uac::MUTE_CONTROL as u16) << 8, windex, Data::Out(&[0]));
            }
            if master & 2 != 0 {
                let mut max = [0u8; 2];
                let level = match self.class_request(index, 0xA1, uac::GET_MAX, (uac::VOLUME_CONTROL as u16) << 8, windex, Data::In(&mut max)) {
                    Ok(2) => i16::from_le_bytes(max).min(0),
                    _ => 0,
                };
                let _ = self.class_request(index, 0x21, uac::SET_CUR, (uac::VOLUME_CONTROL as u16) << 8, windex, Data::Out(&level.to_le_bytes()));
            }
        }
        let d = self.devices[index];
        let name = self.product_name(index).unwrap_or_else(|| String::from("USB audio"));
        let key = format!("usb:{:04x}:{:04x}", d.vendor, d.product);
        let output = sound::register(&key, &name, plan.rate);
        let per_second = packets_per_second(d.info.speed, f.interval);
        self.devices[index].audio = Some(Audio {
            output,
            pipe,
            interface: f.interface,
            alt: f.alt,
            endpoint: f.endpoint,
            rate: plan.rate,
            channels: f.channels,
            bytes: f.bytes,
            mps: f.mps,
            per_second,
            set_rate: f.freq_control || f.rates.many(),
            streaming: false,
            idle_since: None,
            pacer: Pacer::new(plan.rate, per_second),
            packets: 0,
            failures: 0,
            retry_at: 0,
            reported: (0, 0, 0),
        });
        println!(
            "{path}: {ids} audio output \"{name}\", {} ch {}-bit at {} Hz, endpoint {:#04x}, {} packets/s of up to {} bytes, {}",
            f.channels,
            f.bits,
            plan.rate,
            f.endpoint,
            per_second,
            f.mps,
            d.info.speed.name()
        );
    }

    fn start_audio(&mut self, index: usize, a: &mut Audio) -> bool {
        if let Err(e) = self.class_request(index, 0x01, SET_INTERFACE, a.alt as u16, a.interface as u16, Data::None) {
            a.failures += 1;
            if a.failures == 1 {
                println!("usb audio: could not select alternate setting {} of interface {}: {e}", a.alt, a.interface);
            }
            return false;
        }
        if a.set_rate {
            let r = a.rate.to_le_bytes();
            let _ = self.class_request(index, 0x22, uac::SET_CUR, (uac::SAMPLING_FREQ_CONTROL as u16) << 8, a.endpoint as u16, Data::Out(&r[..3]));
        }
        a.pacer = Pacer::new(a.rate, a.per_second);
        a.streaming = true;
        a.idle_since = None;
        true
    }

    fn stop_audio(&mut self, index: usize, a: &mut Audio) {
        self.host.iso_stop(a.pipe);
        let _ = self.class_request(index, 0x01, SET_INTERFACE, 0, a.interface as u16, Data::None);
        a.streaming = false;
        if let Some(r) = self.host.iso_report(a.pipe)
            && r != a.reported
        {
            println!("usb audio: stopped after {} packets; {} underruns, {} missed, {} errors so far", a.packets, r.0, r.1, r.2);
            a.reported = r;
        }
    }

    fn feed_audio(&mut self, a: &mut Audio) -> bool {
        let Some((room, flight)) = self.host.iso_space(a.pipe) else { return false };
        let want = a.target().saturating_sub(flight).min(room);
        let mut pcm = [0i16; 2 * MAX_FRAMES];
        let mut packet = [0u8; 1024];
        for _ in 0..want {
            let frames = a.pacer.next().min(MAX_FRAMES);
            let pcm = &mut pcm[..2 * frames];
            sound::pull(a.output, a.rate, pcm);
            let n = convert(pcm, a.channels, a.bytes, &mut packet).min(a.mps as usize);
            if self.host.iso_send(a.pipe, &packet[..n]).is_err() {
                return false;
            }
            a.packets += 1;
        }
        true
    }

    pub(super) fn poll_audio(&mut self, index: usize, now: u64) {
        let Some(mut a) = self.devices[index].audio else { return };
        let active = sound::is_active(a.output);
        let busy = active && sound::busy();
        if !a.streaming && busy && now >= a.retry_at && !self.start_audio(index, &mut a) {
            a.retry_at = now + timer::us_to_ticks(RETRY_US);
        }
        if a.streaming {
            if busy {
                a.idle_since = None;
            } else if a.idle_since.is_none() {
                a.idle_since = Some(now);
            }
            let idle = a.idle_since.is_some_and(|t| timer::ticks_to_us(now.saturating_sub(t)) > IDLE_STOP_US);
            if idle || !active {
                self.stop_audio(index, &mut a);
            } else if !self.feed_audio(&mut a) {
                a.failures += 1;
                if a.failures == 1 {
                    println!("usb audio: the controller would not take isochronous packets; stopping");
                }
                self.stop_audio(index, &mut a);
                a.retry_at = now + timer::us_to_ticks(RETRY_US);
            }
        }
        if let Some(slot) = self.devices[index].audio.as_mut() {
            *slot = a;
        }
    }
}
