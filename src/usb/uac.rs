use alloc::vec::Vec;

pub const CLASS_AUDIO: u8 = 1;
pub const SUBCLASS_CONTROL: u8 = 1;
pub const SUBCLASS_STREAMING: u8 = 2;
const CS_INTERFACE: u8 = 0x24;
const CS_ENDPOINT: u8 = 0x25;
const AC_HEADER: u8 = 1;
const AC_INPUT_TERMINAL: u8 = 2;
const AC_OUTPUT_TERMINAL: u8 = 3;
const AC_FEATURE_UNIT: u8 = 6;
const AC_CLOCK_SOURCE: u8 = 0x0A;
const AC_CLOCK_SELECTOR: u8 = 0x0B;
const AC_CLOCK_MULTIPLIER: u8 = 0x0C;
const PROTOCOL_V2: u8 = 0x20;
const AS_GENERAL: u8 = 1;
const AS_FORMAT_TYPE: u8 = 2;
const FORMAT_PCM: u16 = 1;
const TERMINAL_STREAMING: u16 = 0x0101;
pub const SET_CUR: u8 = 0x01;
pub const GET_MAX: u8 = 0x83;
pub const CUR: u8 = 0x01;
pub const RANGE: u8 = 0x02;
pub const CLOCK_FREQ_CONTROL: u8 = 0x01;
pub const CLOCK_VALID_CONTROL: u8 = 0x02;
pub const SELECTOR_CONTROL: u8 = 0x01;
pub const MAX_SUBRANGES: usize = 32;
pub const MUTE_CONTROL: u8 = 0x01;
pub const VOLUME_CONTROL: u8 = 0x02;
pub const SAMPLING_FREQ_CONTROL: u8 = 0x01;
pub const PREFERRED: [u32; 4] = [48_000, 44_100, 96_000, 32_000];

#[derive(Clone, Debug, PartialEq)]
pub enum Rates {
    List(Vec<u32>),
    Range(u32, u32),
}

impl Rates {
    pub fn has(&self, rate: u32) -> bool {
        match self {
            Rates::List(l) => l.contains(&rate),
            Rates::Range(lo, hi) => (*lo..=*hi).contains(&rate),
        }
    }

    pub fn best_where(&self, ok: impl Fn(u32) -> bool) -> Option<u32> {
        PREFERRED.iter().copied().find(|&r| self.has(r) && ok(r)).or(match self {
            Rates::List(l) => l.iter().copied().filter(|&r| ok(r)).max(),
            Rates::Range(lo, hi) => [*hi, *lo].into_iter().find(|&r| ok(r)),
        })
    }

    pub fn many(&self) -> bool {
        !matches!(self, Rates::List(l) if l.len() <= 1)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Format {
    pub interface: u8,
    pub alt: u8,
    pub endpoint: u8,
    pub mps: u16,
    pub interval: u8,
    pub sync: u8,
    pub channels: u8,
    pub bytes: u8,
    pub bits: u8,
    pub rates: Rates,
    pub freq_control: bool,
    pub terminal: u8,
    pub pcm: bool,
    pub feedback: Option<(u8, u16, u8)>,
}

impl Format {
    pub fn sync_name(&self) -> &'static str {
        match self.sync {
            1 => "asynchronous",
            2 => "adaptive",
            3 => "synchronous",
            _ => "unsynchronised",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ClockKind {
    Source,
    Selector,
    Multiplier,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Clock {
    pub id: u8,
    pub kind: ClockKind,
    pub sources: Vec<u8>,
    pub attributes: u8,
    pub controls: u8,
}

impl Clock {
    pub fn programmable(&self) -> bool {
        self.controls & 3 == 3
    }

    pub fn readable(&self) -> bool {
        self.controls & 3 != 0
    }

    pub fn validity(&self) -> bool {
        (self.controls >> 2) & 3 != 0
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Unit {
    pub id: u8,
    pub source: u8,
    pub master: u32,
    pub channels: Vec<u32>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Audio {
    pub control: Option<u8>,
    pub version2: bool,
    pub formats: Vec<Format>,
    pub units: Vec<Unit>,
    pub outputs: Vec<(u8, u16, u8)>,
    pub inputs: Vec<(u8, u16)>,
    pub clocks: Vec<Clock>,
    pub input_clocks: Vec<(u8, u8)>,
}

pub fn has_control(controls: u32, selector: u8, v2: bool) -> bool {
    let n = selector.max(1) as u32 - 1;
    if v2 { (controls >> (2 * n)) & 3 == 3 } else { (controls >> n) & 1 != 0 }
}

impl Audio {
    pub fn choose(&self) -> Option<(Format, u32)> {
        self.choose_within(usize::MAX, 1000)
    }

    pub fn choose_within(&self, limit: usize, per_second: u32) -> Option<(Format, u32)> {
        let rate_for = |f: &Format| f.rates.best_where(|r| packet_bytes(r, f.channels, f.bytes, per_second) <= limit.min(f.mps as usize));
        let usable = |f: &&Format| self.playable(f) && rate_for(f).is_some();
        let score = |f: &Format| -> (u8, u8, u8) {
            let rate = rate_for(f).map_or(0, |r| 4 - PREFERRED.iter().position(|&p| p == r).unwrap_or(4) as u8);
            (u8::from(f.bytes == 2), f.channels, rate)
        };
        let f = self.formats.iter().filter(usable).max_by_key(|f| score(f))?;
        Some((f.clone(), rate_for(f)?))
    }

    pub fn playable(&self, f: &Format) -> bool {
        f.pcm
            && f.endpoint & 0x80 == 0
            && f.mps > 0
            && (1..=2).contains(&f.channels)
            && matches!(f.bytes, 2..=4)
            && self.inputs.iter().any(|&(id, kind)| id == f.terminal && kind == TERMINAL_STREAMING)
    }

    pub fn candidates(&self) -> Vec<&Format> {
        self.formats.iter().filter(|f| self.playable(f)).collect()
    }

    pub fn unit_for(&self, terminal: u8) -> Option<&Unit> {
        self.units.iter().find(|u| u.source == terminal).or(self.units.first())
    }

    pub fn clock_for(&self, terminal: u8) -> Option<u8> {
        self.input_clocks.iter().find(|c| c.0 == terminal).map(|c| c.1)
    }

    pub fn clock(&self, id: u8) -> Option<&Clock> {
        self.clocks.iter().find(|c| c.id == id)
    }

    pub fn clock_source(&self, id: u8, mut pin: impl FnMut(&Clock) -> Option<u8>) -> Option<&Clock> {
        let mut at = self.clock(id)?;
        for _ in 0..8 {
            match at.kind {
                ClockKind::Source => return Some(at),
                ClockKind::Multiplier => at = self.clock(*at.sources.first()?)?,
                ClockKind::Selector => {
                    let p = pin(at).unwrap_or(1).max(1) as usize;
                    let next = at.sources.get(p - 1).or(at.sources.first())?;
                    at = self.clock(*next)?;
                }
            }
        }
        None
    }

    pub fn set_rates(&mut self, clock: u8, rates: &Rates) {
        let terminals: Vec<u8> = self.input_clocks.iter().filter(|c| c.1 == clock).map(|c| c.0).collect();
        for f in self.formats.iter_mut().filter(|f| terminals.contains(&f.terminal)) {
            f.rates = rates.clone();
        }
    }
}

pub fn parse(config: &[u8]) -> Option<Audio> {
    let mut a = Audio::default();
    let mut iface: Option<(u8, u8, u8, u8)> = None;
    let mut pending: Option<Format> = None;
    let mut at = 0;
    let push = |a: &mut Audio, f: Option<Format>| {
        if let Some(f) = f
            && f.endpoint != 0
        {
            a.formats.push(f);
        }
    };
    while at + 2 <= config.len() {
        let len = config[at] as usize;
        if len < 2 || at + len > config.len() {
            break;
        }
        let d = &config[at..at + len];
        match d[1] {
            4 if len >= 9 => {
                push(&mut a, pending.take());
                iface = Some((d[2], d[3], d[5], d[6]));
                if d[5] == CLASS_AUDIO && d[6] == SUBCLASS_CONTROL {
                    a.control.get_or_insert(d[2]);
                    a.version2 |= d[7] == PROTOCOL_V2;
                }
                if d[5] == CLASS_AUDIO && d[6] == SUBCLASS_STREAMING && d[3] != 0 {
                    pending = Some(Format {
                        interface: d[2],
                        alt: d[3],
                        endpoint: 0,
                        mps: 0,
                        interval: 1,
                        sync: 0,
                        channels: 0,
                        bytes: 0,
                        bits: 0,
                        rates: Rates::List(Vec::new()),
                        freq_control: false,
                        terminal: 0,
                        pcm: false,
                        feedback: None,
                    });
                }
            }
            CS_INTERFACE if len >= 3 => match iface {
                Some((_, _, CLASS_AUDIO, SUBCLASS_CONTROL)) => match d[2] {
                    AC_INPUT_TERMINAL if len >= 8 => {
                        a.inputs.push((d[3], u16::from_le_bytes([d[4], d[5]])));
                        if a.version2 {
                            a.input_clocks.push((d[3], d[7]));
                        }
                    }
                    AC_OUTPUT_TERMINAL if len >= 9 => a.outputs.push((d[3], u16::from_le_bytes([d[4], d[5]]), d[7])),
                    AC_FEATURE_UNIT if a.version2 && len >= 6 => {
                        let controls: Vec<u32> = d[5..len - 1].as_chunks::<4>().0.iter().map(|c| u32::from_le_bytes(*c)).collect();
                        a.units.push(Unit { id: d[3], source: d[4], master: controls.first().copied().unwrap_or(0), channels: controls.get(1..).map(|c| c.to_vec()).unwrap_or_default() });
                    }
                    AC_CLOCK_SOURCE if a.version2 && len >= 8 => {
                        a.clocks.push(Clock { id: d[3], kind: ClockKind::Source, sources: Vec::new(), attributes: d[4], controls: d[5] });
                    }
                    AC_CLOCK_SELECTOR if a.version2 && len >= 7 && len >= 7 + d[4] as usize => {
                        let p = d[4] as usize;
                        a.clocks.push(Clock { id: d[3], kind: ClockKind::Selector, sources: d[5..5 + p].to_vec(), attributes: 0, controls: d[5 + p] });
                    }
                    AC_CLOCK_MULTIPLIER if a.version2 && len >= 7 => {
                        a.clocks.push(Clock { id: d[3], kind: ClockKind::Multiplier, sources: alloc::vec![d[4]], attributes: 0, controls: d[5] });
                    }
                    AC_FEATURE_UNIT if len >= 7 => {
                        let size = (d[5] as usize).max(1);
                        let controls: Vec<u32> = d[6..len.saturating_sub(1).max(6)]
                            .chunks_exact(size)
                            .map(|c| c.iter().rev().fold(0u32, |v, &b| v << 8 | b as u32))
                            .collect();
                        a.units.push(Unit { id: d[3], source: d[4], master: controls.first().copied().unwrap_or(0), channels: controls.get(1..).map(|c| c.to_vec()).unwrap_or_default() });
                    }
                    AC_HEADER => {}
                    _ => {}
                },
                Some((_, _, CLASS_AUDIO, SUBCLASS_STREAMING)) => {
                    if let Some(f) = pending.as_mut() {
                        match d[2] {
                            AS_GENERAL if a.version2 && len >= 11 => {
                                f.terminal = d[3];
                                f.pcm = d[5] == 1 && u32::from_le_bytes([d[6], d[7], d[8], d[9]]) & 1 != 0;
                                f.channels = d[10];
                            }
                            AS_FORMAT_TYPE if a.version2 && len >= 6 && d[3] == 1 => {
                                f.bytes = d[4];
                                f.bits = d[5];
                            }
                            AS_GENERAL if len >= 7 => {
                                f.terminal = d[3];
                                f.pcm = u16::from_le_bytes([d[5], d[6]]) == FORMAT_PCM;
                            }
                            AS_FORMAT_TYPE if len >= 8 && d[3] == 1 => {
                                f.channels = d[4];
                                f.bytes = d[5];
                                f.bits = d[6];
                                let n = d[7] as usize;
                                let freq = |i: usize| -> Option<u32> {
                                    let o = 8 + 3 * i;
                                    (o + 3 <= len).then(|| u32::from_le_bytes([d[o], d[o + 1], d[o + 2], 0]))
                                };
                                f.rates = if n == 0 {
                                    match (freq(0), freq(1)) {
                                        (Some(lo), Some(hi)) => Rates::Range(lo, hi),
                                        _ => Rates::List(Vec::new()),
                                    }
                                } else {
                                    Rates::List((0..n).filter_map(freq).collect())
                                };
                            }
                            _ => {}
                        }
                    }
                }
                _ => {}
            },
            5 if len >= 7 => {
                if let Some(f) = pending.as_mut()
                    && d[3] & 3 == 1
                {
                    let mps = u16::from_le_bytes([d[4], d[5]]) & 0x7FF;
                    if (d[3] >> 4) & 3 == 1 && d[2] & 0x80 != 0 {
                        f.feedback.get_or_insert((d[2], mps, d[6].max(1)));
                    } else if f.endpoint == 0 {
                        f.endpoint = d[2];
                        f.mps = mps;
                        f.interval = d[6].max(1);
                        f.sync = (d[3] >> 2) & 3;
                    }
                }
            }
            CS_ENDPOINT if len >= 4 => {
                if let Some(f) = pending.as_mut()
                    && !a.version2
                {
                    f.freq_control = d[3] & 1 != 0;
                }
            }
            _ => {}
        }
        at += len;
    }
    push(&mut a, pending.take());
    a.control.map(|_| a)
}

pub fn packet_bytes(rate: u32, channels: u8, bytes: u8, per_second: u32) -> usize {
    (rate as usize).div_ceil(per_second.max(1) as usize) * channels as usize * bytes as usize
}

pub fn ranges32(data: &[u8]) -> Vec<(u32, u32, u32)> {
    let n = data.get(..2).map_or(0, |b| u16::from_le_bytes([b[0], b[1]]) as usize).min(MAX_SUBRANGES);
    data.get(2..)
        .unwrap_or(&[])
        .as_chunks::<12>()
        .0
        .iter()
        .take(n)
        .map(|c| {
            let v = |i: usize| u32::from_le_bytes([c[i], c[i + 1], c[i + 2], c[i + 3]]);
            (v(0), v(4), v(8))
        })
        .collect()
}

pub fn ranges16(data: &[u8]) -> Vec<(i16, i16, i16)> {
    let n = data.get(..2).map_or(0, |b| u16::from_le_bytes([b[0], b[1]]) as usize).min(MAX_SUBRANGES);
    data.get(2..)
        .unwrap_or(&[])
        .as_chunks::<6>()
        .0
        .iter()
        .take(n)
        .map(|c| {
            let v = |i: usize| i16::from_le_bytes([c[i], c[i + 1]]);
            (v(0), v(2), v(4))
        })
        .collect()
}

pub fn rates_from(ranges: &[(u32, u32, u32)]) -> Rates {
    let mut out: Vec<u32> = Vec::new();
    for &(lo, hi, res) in ranges {
        let (lo, hi) = (lo.min(hi), lo.max(hi));
        for r in [lo, hi].into_iter().chain(PREFERRED.iter().copied().filter(|&r| r > lo && r < hi && (res == 0 || (r - lo) % res == 0))) {
            if r > 0 && !out.contains(&r) {
                out.push(r);
            }
        }
    }
    out.sort_unstable();
    Rates::List(out)
}

pub fn volume_level(ranges: &[(i16, i16, i16)]) -> Option<i16> {
    let lo = ranges.iter().map(|r| r.0.min(r.1)).min()?;
    let hi = ranges.iter().map(|r| r.0.max(r.1)).max()?;
    let lo = lo.max(-0x7FFF);
    Some(0i16.clamp(lo, hi.max(lo)))
}

pub fn db(level: i16) -> (i16, u16) {
    let v = level as i32;
    let whole = v / 256;
    let frac = ((v % 256).unsigned_abs() * 100 / 256) as u16;
    (whole as i16, frac)
}

pub fn nominal_q16(rate: u32, base: u32) -> u64 {
    ((rate as u64) << 16) / base.max(1) as u64
}

pub fn feedback_q16(raw: &[u8], high_speed: bool, rate: u32) -> Option<(u64, bool)> {
    if raw.len() < 3 {
        return None;
    }
    let v = raw.iter().take(4).rev().fold(0u64, |acc, &b| acc << 8 | b as u64);
    let base = if high_speed { 8000 } else { 1000 };
    let nominal = nominal_q16(rate, base);
    let declared = if high_speed && raw.len() >= 4 { v } else { v << 2 };
    let ok = |x: u64| x.abs_diff(nominal) <= nominal / 8;
    if ok(declared) {
        return Some((declared, true));
    }
    [v, v << 2, v >> 3, v << 3, v >> 2].into_iter().find(|&x| ok(x)).map(|x| (x, false))
}

pub fn per_packet_q16(per_frame_q16: u64, high_speed: bool, per_second: u32) -> u64 {
    let base = if high_speed { 8000u64 } else { 1000 };
    per_frame_q16 * base / per_second.max(1) as u64
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pace {
    rate: u32,
    per: u32,
    acc: u64,
    step: Option<u64>,
    max: usize,
}

impl Pace {
    pub fn new(rate: u32, per_second: u32, max_frames: usize) -> Self {
        Self { rate, per: per_second.max(1), acc: 0, step: None, max: max_frames.max(1) }
    }

    pub fn nominal(&self) -> u64 {
        ((self.rate as u64) << 16) / self.per as u64
    }

    pub fn adjust(&mut self, per_packet_q16: u64) -> bool {
        let n = self.nominal();
        let fits = per_packet_q16 >> 16 < self.max as u64;
        if per_packet_q16.abs_diff(n) > n / 8 || !fits {
            return false;
        }
        if self.step.is_none() {
            self.acc = 0;
        }
        self.step = Some(per_packet_q16);
        true
    }

    pub fn restart(&mut self) {
        self.acc = 0;
        self.step = None;
    }

    pub fn next(&mut self) -> usize {
        let n = match self.step {
            Some(step) => {
                self.acc += step;
                let n = self.acc >> 16;
                self.acc &= 0xFFFF;
                n as usize
            }
            None => {
                self.acc += self.rate as u64;
                let n = self.acc / self.per as u64;
                self.acc -= n * self.per as u64;
                n as usize
            }
        };
        n.min(self.max)
    }
}
