use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use super::uac::{self, Clock, Format, Pace};
use super::{Bus, Data, Endpoint, EpKind, Host, Ids, NONE, Path, Setup, Speed};
#[cfg(not(feature = "wyse"))]
use crate::sound;
// The Wyse build has no mixer: the HDA driver and the shared sound layer are
// their own Stage 2 step. The USB audio code above is shared and unchanged, so
// it reaches `mixer` here instead, and `Bus::audio_plan` refuses every audio
// device on wyse before any of these is called. Nothing is registered, so the
// stubs answer the way a mixer that was never opened does.
#[cfg(feature = "wyse")]
use self::mixer as sound;
use crate::{println, timer};

/// The six calls this file makes of the sound layer, with no mixer behind them.
/// `is_active` says false, so `poll_audio` never queues a packet and an
/// attached stream is stopped rather than fed.
#[cfg(feature = "wyse")]
mod mixer {
    pub fn decline(_place: &str, _text: &str) {}
    pub fn forget(_place: &str) {}
    pub fn register(_key: &str, _name: &str, _rate: u32) -> u32 {
        0
    }
    pub fn unregister(_id: u32) {}
    pub fn is_active(_id: u32) -> bool {
        false
    }
    pub fn busy() -> bool {
        false
    }
    pub fn pull(_id: u32, _rate: u32, _out: &mut [i16]) -> bool {
        false
    }
}

const TARGET_US: u64 = 48_000;
const IDLE_STOP_US: u64 = 2_000_000;
const WAKE_US: u64 = 6_000;
const MAX_FRAMES: usize = 200;
const DESC_STRING: u8 = 3;
const SET_INTERFACE: u8 = 11;
const RETRY_US: u64 = 5_000_000;
const GET: u8 = 0xA1;
const SET: u8 = 0x21;

#[derive(Clone, Copy)]
pub struct Audio {
    pub output: u32,
    pipe: u8,
    feedback: u8,
    feedback_ep: u8,
    interface: u8,
    alt: u8,
    endpoint: u8,
    rate: u32,
    channels: u8,
    bytes: u8,
    mps: u16,
    per_second: u32,
    high_speed: bool,
    set_rate: bool,
    clock: Option<(u8, u8)>,
    streaming: bool,
    idle_since: Option<u64>,
    pace: Pace,
    packets: u64,
    failures: u32,
    retry_at: u64,
    reported: (u32, u32, u32),
    fb_count: u32,
    fb_good: u32,
    fb_bad: u32,
    fb_last: u64,
    fb_told: bool,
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
    unit: Option<uac::Unit>,
    version2: bool,
    clock: Option<Clock>,
    name: String,
}

type Planned = (Plan, Endpoint, Option<Endpoint>);
type Failed = (&'static str, String);

fn packets_per_second(speed: Speed, interval: u8) -> u32 {
    let base = if matches!(speed, Speed::High | Speed::Super) { 8000 } else { 1000 };
    base >> (interval.clamp(1, 16) - 1).min(10)
}

fn hz(per_frame_q16: u64, high_speed: bool) -> String {
    let base = if high_speed { 8000 } else { 1000 };
    let tenths = (per_frame_q16 * base * 10) >> 16;
    format!("{}.{}", tenths / 10, tenths % 10)
}

fn rates_text(r: &uac::Rates) -> String {
    match r {
        uac::Rates::List(l) => l.iter().map(|v| format!("{v}")).collect::<Vec<_>>().join("/"),
        uac::Rates::Range(lo, hi) => format!("{lo}-{hi}"),
    }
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
    pub(super) fn audio_plan(&mut self, index: usize, a: &uac::Audio, path: &Path, ids: &Ids) -> Option<Planned> {
        let name = self.product_name(index).unwrap_or_else(|| String::from("USB audio"));
        let class = if a.version2 { "USB Audio Class 2.0" } else { "USB Audio Class 1.0" };
        let result = if a.version2 { self.plan_v2(index, a, &name) } else { self.plan_v1(index, a, &name) };
        match result {
            Ok(p) => Some(p),
            Err((step, why)) => {
                println!("{path}: {ids} audio device \"{name}\", {class}, not used: failed at {step}: {why}");
                sound::decline(&format!("{path}"), &format!("{name} was found but can't be used ({class}: {why})."));
                None
            }
        }
    }

    fn plan_v1(&mut self, index: usize, a: &uac::Audio, name: &str) -> Result<Planned, Failed> {
        let info = self.devices[index].info;
        let limit = self.host.iso_limit(&info);
        let per_second = |f: &Format| packets_per_second(info.speed, f.interval);
        let pick = a.choose_within(limit.unwrap_or(usize::MAX), a.formats.first().map_or(1000, per_second));
        let Some((format, rate)) = pick else {
            return Err((
                "format",
                match limit {
                    Some(n) => format!("it needs packets over {n} bytes, which this controller cannot split through a hub"),
                    None => String::from("it has no 1 or 2 channel PCM output"),
                },
            ));
        };
        let unit = a.unit_for(format.terminal).cloned();
        let ep = Endpoint { number: format.endpoint & 0xF, mps: format.mps, interval: format.interval, kind: EpKind::IsochOut, burst: 0 };
        Ok((Plan { format, rate, control: a.control.unwrap_or(0), unit, version2: false, clock: None, name: String::from(name) }, ep, None))
    }

    fn plan_v2(&mut self, index: usize, a: &uac::Audio, name: &str) -> Result<Planned, Failed> {
        if !self.host.audio_class2() {
            return Err(("controller", String::from("Audio Class 2.0 is played through the xHCI controller of a Pi 4 or Pi 5, not the Pi 3B's")));
        }
        let info = self.devices[index].info;
        let control = a.control.unwrap_or(0);
        let Some(first) = a.candidates().first().map(|f| (*f).clone()) else {
            return Err(("formats", format!("none of its {} streaming settings is 1 or 2 channel PCM playback", a.formats.len())));
        };
        let Some(clock_id) = a.clock_for(first.terminal) else {
            return Err(("clock", format!("its streaming terminal {} names no clock", first.terminal)));
        };
        let source = a
            .clock_source(clock_id, |sel| {
                let mut pin = [0u8; 1];
                let windex = (sel.id as u16) << 8 | control as u16;
                match self.class_request(index, GET, uac::CUR, (uac::SELECTOR_CONTROL as u16) << 8, windex, Data::In(&mut pin)) {
                    Ok(1) => Some(pin[0]),
                    _ => None,
                }
            })
            .cloned();
        let Some(source) = source else {
            return Err(("clock", format!("clock {clock_id} does not lead to a clock source")));
        };
        let windex = (source.id as u16) << 8 | control as u16;
        let rates = match self.clock_range(index, windex) {
            Ok(r) => r,
            Err(e) => {
                let mut cur = [0u8; 4];
                match self.class_request(index, GET, uac::CUR, (uac::CLOCK_FREQ_CONTROL as u16) << 8, windex, Data::In(&mut cur)) {
                    Ok(4) if u32::from_le_bytes(cur) > 0 => uac::Rates::List(alloc::vec![u32::from_le_bytes(cur)]),
                    _ => return Err(("clock rates", format!("RANGE of the sampling frequency on clock {} failed ({e}), and so did CUR", source.id))),
                }
            }
        };
        let mut a = a.clone();
        a.set_rates(clock_id, &rates);
        let per_second = packets_per_second(info.speed, first.interval);
        let Some((format, rate)) = a.choose_within(usize::MAX, per_second) else {
            return Err((
                "format",
                format!("none of its rates ({} Hz) fits packets of up to {} bytes at {per_second} packets/s", rates_text(&rates), first.mps),
            ));
        };
        let feedback = format
            .feedback
            .filter(|_| format.sync == 1)
            .map(|(ep, mps, interval)| Endpoint { number: ep & 0xF, mps, interval, kind: EpKind::IsochIn, burst: 0 });
        let unit = a.unit_for(format.terminal).cloned();
        let ep = Endpoint { number: format.endpoint & 0xF, mps: format.mps, interval: format.interval, kind: EpKind::IsochOut, burst: 0 };
        Ok((Plan { format, rate, control, unit, version2: true, clock: Some(source), name: String::from(name) }, ep, feedback))
    }

    fn clock_range(&mut self, index: usize, windex: u16) -> Result<uac::Rates, super::Error> {
        let value = (uac::CLOCK_FREQ_CONTROL as u16) << 8;
        let mut head = [0u8; 2];
        self.class_request(index, GET, uac::RANGE, value, windex, Data::In(&mut head))?;
        let n = (u16::from_le_bytes(head) as usize).clamp(1, uac::MAX_SUBRANGES);
        let mut buf = [0u8; 2 + 12 * uac::MAX_SUBRANGES];
        let got = self.class_request(index, GET, uac::RANGE, value, windex, Data::In(&mut buf[..2 + 12 * n]))?;
        let rates = uac::rates_from(&uac::ranges32(&buf[..got]));
        if matches!(&rates, uac::Rates::List(l) if l.is_empty()) {
            return Err(super::Error::Protocol);
        }
        Ok(rates)
    }

    fn volume_v2(&mut self, index: usize, cn: u8, windex: u16) -> Option<i16> {
        let value = (uac::VOLUME_CONTROL as u16) << 8 | cn as u16;
        let mut head = [0u8; 2];
        self.class_request(index, GET, uac::RANGE, value, windex, Data::In(&mut head)).ok()?;
        let n = (u16::from_le_bytes(head) as usize).clamp(1, uac::MAX_SUBRANGES);
        let mut buf = [0u8; 2 + 6 * uac::MAX_SUBRANGES];
        let got = self.class_request(index, GET, uac::RANGE, value, windex, Data::In(&mut buf[..2 + 6 * n])).ok()?;
        uac::volume_level(&uac::ranges16(&buf[..got]))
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
        let units: Vec<u16> = buf[2..n].as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect();
        let name: String = char::decode_utf16(units).map(|c| c.unwrap_or('?')).filter(|c| !c.is_control()).collect();
        let name = String::from(name.trim());
        (!name.is_empty()).then_some(name)
    }

    fn setup_unit(&mut self, index: usize, plan: &Plan) -> Option<String> {
        let u = plan.unit.as_ref()?;
        let v2 = plan.version2;
        let windex = (u.id as u16) << 8 | plan.control as u16;
        let mut targets = alloc::vec![(0u8, u.master)];
        if v2 {
            targets.extend(u.channels.iter().enumerate().map(|(i, &c)| (i as u8 + 1, c)));
        }
        let (mut unmuted, mut levels) = (0, Vec::new());
        for (cn, controls) in targets {
            if uac::has_control(controls, uac::MUTE_CONTROL, v2) {
                let ok = self.class_request(index, SET, uac::SET_CUR, (uac::MUTE_CONTROL as u16) << 8 | cn as u16, windex, Data::Out(&[0])).is_ok();
                unmuted += usize::from(ok);
            }
            if uac::has_control(controls, uac::VOLUME_CONTROL, v2) {
                let level = if v2 {
                    self.volume_v2(index, cn, windex)
                } else {
                    let mut max = [0u8; 2];
                    match self.class_request(index, GET, uac::GET_MAX, (uac::VOLUME_CONTROL as u16) << 8, windex, Data::In(&mut max)) {
                        Ok(2) => Some(i16::from_le_bytes(max).min(0)),
                        _ => Some(0),
                    }
                };
                if let Some(level) = level
                    && self.class_request(index, SET, uac::SET_CUR, (uac::VOLUME_CONTROL as u16) << 8 | cn as u16, windex, Data::Out(&level.to_le_bytes())).is_ok()
                {
                    levels.push(level);
                }
            }
        }
        let volume = levels.first().map(|&l| {
            let (w, f) = uac::db(l);
            format!(", volume {}{}.{f:02} dB on {} control(s)", if l < 0 && w == 0 { "-" } else { "" }, w, levels.len())
        });
        Some(format!("feature unit {}: {} mute control(s) off{}", u.id, unmuted, volume.unwrap_or_default()))
    }

    fn setup_clock(&mut self, index: usize, plan: &Plan, rate: &mut u32) -> Option<String> {
        let c = plan.clock.as_ref()?;
        let windex = (c.id as u16) << 8 | plan.control as u16;
        let value = (uac::CLOCK_FREQ_CONTROL as u16) << 8;
        let asked = *rate;
        let set = if c.programmable() { Some(self.class_request(index, SET, uac::CUR, value, windex, Data::Out(&asked.to_le_bytes()))) } else { None };
        let mut cur = [0u8; 4];
        let now = match c.readable() {
            true => match self.class_request(index, GET, uac::CUR, value, windex, Data::In(&mut cur)) {
                Ok(4) => Some(u32::from_le_bytes(cur)).filter(|&r| r > 0),
                _ => None,
            },
            false => None,
        };
        let mut note = match (set, now) {
            (Some(Err(e)), Some(r)) => {
                *rate = r;
                format!("clock {} refused {asked} Hz ({e}), runs at {r} Hz", c.id)
            }
            (Some(Err(e)), None) => format!("clock {} refused {asked} Hz ({e})", c.id),
            (_, Some(r)) if r != asked => {
                *rate = r;
                format!("clock {} runs at {r} Hz, not {asked} Hz", c.id)
            }
            (Some(Ok(_)), _) => format!("clock {} set to {asked} Hz", c.id),
            (None, _) => format!("clock {} fixed at {asked} Hz", c.id),
        };
        let mut valid = [0u8; 1];
        if c.validity()
            && let Ok(1) = self.class_request(index, GET, uac::CUR, (uac::CLOCK_VALID_CONTROL as u16) << 8, windex, Data::In(&mut valid))
            && valid[0] == 0
        {
            note.push_str(", not valid yet");
        }
        Some(note)
    }

    pub(super) fn setup_audio(&mut self, index: usize, plan: &Plan, pipe: u8, feedback: u8, path: &Path, ids: &Ids) {
        let f = &plan.format;
        let unit = self.setup_unit(index, plan);
        let mut rate = plan.rate;
        let clock = self.setup_clock(index, plan, &mut rate);
        let d = self.devices[index];
        let name = plan.name.as_str();
        let key = format!("usb:{:04x}:{:04x}", d.vendor, d.product);
        let output = sound::register(&key, name, rate);
        sound::forget(&format!("{path}"));
        let per_second = packets_per_second(d.info.speed, f.interval);
        let high_speed = matches!(d.info.speed, Speed::High | Speed::Super);
        let max_frames = (f.mps as usize / (f.channels as usize * f.bytes as usize).max(1)).min(MAX_FRAMES);
        self.devices[index].audio = Some(Audio {
            output,
            pipe,
            feedback,
            feedback_ep: f.feedback.map_or(0, |x| x.0),
            interface: f.interface,
            alt: f.alt,
            endpoint: f.endpoint,
            rate,
            channels: f.channels,
            bytes: f.bytes,
            mps: f.mps,
            per_second,
            high_speed,
            set_rate: !plan.version2 && (f.freq_control || f.rates.many()),
            clock: plan.clock.as_ref().filter(|c| c.programmable()).map(|c| (c.id, plan.control)),
            streaming: false,
            idle_since: None,
            pace: Pace::new(rate, per_second, max_frames),
            packets: 0,
            failures: 0,
            retry_at: 0,
            reported: (0, 0, 0),
            fb_count: 0,
            fb_good: 0,
            fb_bad: 0,
            fb_last: 0,
            fb_told: false,
        });
        let class = if plan.version2 { "USB Audio Class 2.0" } else { "USB Audio Class 1.0" };
        let slots = if f.bytes as u32 * 8 != f.bits as u32 { format!(" in {}-byte slots", f.bytes) } else { String::new() };
        let sync = match (plan.version2, f.sync, f.feedback, feedback != NONE) {
            (false, _, _, _) => String::new(),
            (true, 1, Some((ep, _, _)), true) => format!(" asynchronous with feedback endpoint {ep:#04x}"),
            (true, 1, Some((ep, _, _)), false) => format!(" asynchronous; feedback endpoint {ep:#04x} could not be opened, so packets follow the nominal rate"),
            (true, 1, None, _) => String::from(" asynchronous without a feedback endpoint (implicit feedback is not supported), so packets follow the nominal rate"),
            _ => format!(" {}", f.sync_name()),
        };
        let mut extra = String::new();
        for part in [clock, unit].into_iter().flatten() {
            extra.push_str(", ");
            extra.push_str(&part);
        }
        println!(
            "{path}: {ids} audio output \"{name}\", {class}, {} ch {}-bit{slots} at {rate} Hz{extra}, interface {} alt {}, endpoint {:#04x}{sync}, {} packets/s of up to {} bytes, {}",
            f.channels,
            f.bits,
            f.interface,
            f.alt,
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
        if let Some((id, control)) = a.clock {
            let _ = self.class_request(index, SET, uac::CUR, (uac::CLOCK_FREQ_CONTROL as u16) << 8, (id as u16) << 8 | control as u16, Data::Out(&a.rate.to_le_bytes()));
        }
        a.pace.restart();
        a.fb_count = 0;
        if a.feedback != NONE && !self.host.feedback_start(a.feedback) {
            a.failures += 1;
            if a.failures == 1 {
                println!("usb audio: feedback endpoint {:#04x} could not be started; packets follow the nominal rate", a.feedback_ep);
            }
        }
        a.streaming = true;
        a.idle_since = None;
        true
    }

    fn stop_audio(&mut self, index: usize, a: &mut Audio) {
        self.host.iso_stop(a.pipe);
        if a.feedback != NONE {
            self.host.feedback_stop(a.feedback);
        }
        let _ = self.class_request(index, 0x01, SET_INTERFACE, 0, a.interface as u16, Data::None);
        a.streaming = false;
        if let Some(r) = self.host.iso_report(a.pipe)
            && (r != a.reported || a.feedback != NONE)
        {
            let fb = match (a.feedback != NONE, a.fb_good) {
                (false, _) => String::new(),
                (true, 0) => format!("; no usable feedback from endpoint {:#04x} ({} ignored), packets followed the nominal rate", a.feedback_ep, a.fb_bad),
                (true, n) => format!("; feedback {} Hz from {n} reports, {} ignored", hz(a.fb_last, a.high_speed), a.fb_bad),
            };
            println!("usb audio: stopped after {} packets; {} underruns, {} missed, {} errors so far{fb}", a.packets, r.0, r.1, r.2);
            a.reported = r;
        }
    }

    fn take_feedback(&mut self, a: &mut Audio) {
        let Some((raw, len, count)) = self.host.feedback_value(a.feedback) else { return };
        if count == a.fb_count {
            return;
        }
        a.fb_count = count;
        let raw = &raw[..len.min(4)];
        match uac::feedback_q16(raw, a.high_speed, a.rate) {
            Some((q, declared)) if a.pace.adjust(uac::per_packet_q16(q, a.high_speed, a.per_second)) => {
                a.fb_good += 1;
                a.fb_last = q;
                if !a.fb_told {
                    a.fb_told = true;
                    let how = if declared { "in the USB 2.0 format for its speed" } else { "in the other USB 2.0 format" };
                    println!("usb audio: feedback endpoint {:#04x} says the device plays {} Hz ({} bytes, {how})", a.feedback_ep, hz(q, a.high_speed), raw.len());
                }
            }
            _ => {
                a.fb_bad += 1;
                if a.fb_bad == 1 {
                    println!("usb audio: feedback {raw:02x?} from endpoint {:#04x} is not within 12.5% of {} Hz; ignored", a.feedback_ep, a.rate);
                }
            }
        }
    }

    fn feed_audio(&mut self, a: &mut Audio) -> bool {
        if a.feedback != NONE {
            self.take_feedback(a);
        }
        let Some((room, flight)) = self.host.iso_space(a.pipe) else { return false };
        let want = a.target().saturating_sub(flight).min(room);
        let mut pcm = [0i16; 2 * MAX_FRAMES];
        let mut packet = [0u8; 1024];
        for _ in 0..want {
            let frames = a.pace.next().min(MAX_FRAMES);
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
