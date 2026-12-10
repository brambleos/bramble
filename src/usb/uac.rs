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
const AS_GENERAL: u8 = 1;
const AS_FORMAT_TYPE: u8 = 2;
const FORMAT_PCM: u16 = 1;
const TERMINAL_STREAMING: u16 = 0x0101;
pub const SET_CUR: u8 = 0x01;
pub const GET_MAX: u8 = 0x83;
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
}

impl Audio {
    pub fn choose(&self) -> Option<(Format, u32)> {
        self.choose_within(usize::MAX, 1000)
    }

    pub fn choose_within(&self, limit: usize, per_second: u32) -> Option<(Format, u32)> {
        let rate_for = |f: &Format| f.rates.best_where(|r| packet_bytes(r, f.channels, f.bytes, per_second) <= limit.min(f.mps as usize));
        let usable = |f: &&Format| {
            f.pcm
                && f.endpoint & 0x80 == 0
                && f.mps > 0
                && (1..=2).contains(&f.channels)
                && matches!(f.bytes, 2..=4)
                && self.inputs.iter().any(|&(id, kind)| id == f.terminal && kind == TERMINAL_STREAMING)
                && rate_for(f).is_some()
        };
        let score = |f: &Format| -> (u8, u8, u8) {
            let rate = rate_for(f).map_or(0, |r| 4 - PREFERRED.iter().position(|&p| p == r).unwrap_or(4) as u8);
            (u8::from(f.bytes == 2), f.channels, rate)
        };
        let f = self.formats.iter().filter(usable).max_by_key(|f| score(f))?;
        Some((f.clone(), rate_for(f)?))
    }

    pub fn unit_for(&self, terminal: u8) -> Option<&Unit> {
        self.units.iter().find(|u| u.source == terminal).or(self.units.first())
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
                    a.version2 |= d[7] == 0x20;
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
                    });
                }
            }
            CS_INTERFACE if len >= 3 => match iface {
                Some((_, _, CLASS_AUDIO, SUBCLASS_CONTROL)) => match d[2] {
                    AC_INPUT_TERMINAL if len >= 8 => a.inputs.push((d[3], u16::from_le_bytes([d[4], d[5]]))),
                    AC_OUTPUT_TERMINAL if len >= 9 => a.outputs.push((d[3], u16::from_le_bytes([d[4], d[5]]), d[7])),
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
                    && f.endpoint == 0
                {
                    f.endpoint = d[2];
                    f.mps = u16::from_le_bytes([d[4], d[5]]) & 0x7FF;
                    f.interval = d[6].max(1);
                    f.sync = (d[3] >> 2) & 3;
                }
            }
            CS_ENDPOINT if len >= 4 => {
                if let Some(f) = pending.as_mut() {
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
