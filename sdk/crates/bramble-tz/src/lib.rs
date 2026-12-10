#![no_std]

extern crate alloc;
#[cfg(feature = "std")]
extern crate std;

use alloc::string::{String, ToString};
use alloc::vec::Vec;

pub mod places;
#[cfg(feature = "std")]
mod system;
pub mod tab;

#[cfg(feature = "std")]
pub use system::{Cache, load};

pub const ZONEINFO: &str = "/usr/share/zoneinfo";
pub const LOCALTIME: &str = "/etc/localtime";
const WINDOW: i64 = 30 * 3600;

#[derive(Clone, Debug, PartialEq, Eq)]
struct Kind {
    offset: i32,
    dst: bool,
    abbr: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Day {
    Julian(u16),
    Zero(u16),
    Month(u8, u8, u8),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Edge {
    day: Day,
    time: i32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Rule {
    std: Kind,
    summer: Option<(Kind, Edge, Edge)>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tz {
    times: Vec<i64>,
    index: Vec<u8>,
    kinds: Vec<Kind>,
    rule: Option<Rule>,
    footer: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Info<'a> {
    pub offset: i32,
    pub dst: bool,
    pub abbr: &'a str,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Local {
    One(i64),
    Two(i64, i64),
    Gap(i64),
}

impl Local {
    pub fn earliest(self) -> i64 {
        match self {
            Local::One(u) | Local::Two(u, _) | Local::Gap(u) => u,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Source<'a> {
    Rule(Tz),
    Name(&'a str),
    Path(&'a str),
}

pub fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let m = month as i64;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + day as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn year_of(days: i64) -> i64 {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    yoe + era * 400 + i64::from(mp >= 10)
}

fn leap(y: i64) -> bool {
    y % 4 == 0 && (y % 100 != 0 || y % 400 == 0)
}

impl Day {
    fn in_year(self, y: i64) -> i64 {
        let jan1 = days_from_civil(y, 1, 1);
        match self {
            Day::Julian(n) => jan1 + n as i64 - 1 + i64::from(leap(y) && n >= 60),
            Day::Zero(n) => jan1 + n as i64,
            Day::Month(m, w, d) => {
                let first = days_from_civil(y, m as u32, 1);
                let next = if m == 12 { days_from_civil(y + 1, 1, 1) } else { days_from_civil(y, m as u32 + 1, 1) };
                let mut day = first + (d as i64 - (first + 4)).rem_euclid(7) + (w as i64 - 1) * 7;
                while day >= next {
                    day -= 7;
                }
                day
            }
        }
    }
}

impl Rule {
    fn edges(&self, y: i64) -> Option<[(i64, bool); 2]> {
        let (dst, start, end) = self.summer.as_ref()?;
        let on = start.day.in_year(y) * 86_400 + start.time as i64 - self.std.offset as i64;
        let off = end.day.in_year(y) * 86_400 + end.time as i64 - dst.offset as i64;
        Some([(on, true), (off, false)])
    }

    fn around(&self, t: i64, ahead: i64) -> Vec<(i64, bool)> {
        let y = year_of((t + self.std.offset as i64).div_euclid(86_400));
        let mut v: Vec<(i64, bool)> = (y - 1..=y + ahead).filter_map(|y| self.edges(y)).flatten().collect();
        v.sort_unstable();
        v
    }

    fn kind(&self, t: i64) -> &Kind {
        let Some((dst, _, _)) = &self.summer else { return &self.std };
        let edges = self.around(t, 1);
        let on = match edges.iter().rev().find(|e| e.0 <= t) {
            Some(e) => e.1,
            None => !edges[0].1,
        };
        if on { dst } else { &self.std }
    }

    fn next(&self, t: i64) -> Option<i64> {
        self.summer.as_ref()?;
        self.around(t, 2).into_iter().map(|e| e.0).filter(|&at| at > t).find(|&at| self.kind(at - 1) != self.kind(at))
    }
}

fn num(b: &[u8], i: &mut usize) -> Option<i64> {
    let start = *i;
    let mut v = 0i64;
    while *i < b.len() && b[*i].is_ascii_digit() && *i - start < 3 {
        v = v * 10 + (b[*i] - b'0') as i64;
        *i += 1;
    }
    (*i > start).then_some(v)
}

fn hms(b: &[u8], i: &mut usize, hours: i64) -> Option<i32> {
    let sign = match b.get(*i) {
        Some(b'-') => {
            *i += 1;
            -1
        }
        Some(b'+') => {
            *i += 1;
            1
        }
        _ => 1,
    };
    let h = num(b, i).filter(|h| *h <= hours)?;
    let mut secs = h * 3600;
    for unit in [60, 1] {
        if b.get(*i) != Some(&b':') {
            break;
        }
        *i += 1;
        secs += num(b, i).filter(|v| *v <= 59)? * unit;
    }
    Some((sign * secs) as i32)
}

fn name(b: &[u8], i: &mut usize) -> Option<String> {
    let start = *i;
    if b.get(start) == Some(&b'<') {
        let close = start + 1 + b[start + 1..].iter().position(|&c| c == b'>')?;
        let inner = &b[start + 1..close];
        if inner.len() < 3 || !inner.iter().all(|c| c.is_ascii_alphanumeric() || *c == b'+' || *c == b'-') {
            return None;
        }
        *i = close + 1;
        return core::str::from_utf8(inner).ok().map(String::from);
    }
    while *i < b.len() && b[*i].is_ascii_alphabetic() {
        *i += 1;
    }
    if *i - start < 3 {
        return None;
    }
    core::str::from_utf8(&b[start..*i]).ok().map(String::from)
}

fn edge(b: &[u8], i: &mut usize) -> Option<Edge> {
    let day = match *b.get(*i)? {
        b'J' => {
            *i += 1;
            Day::Julian(num(b, i).filter(|n| (1..=365).contains(n))? as u16)
        }
        b'M' => {
            *i += 1;
            let m = num(b, i).filter(|m| (1..=12).contains(m))?;
            let mut part = || {
                if b.get(*i) != Some(&b'.') {
                    return None;
                }
                *i += 1;
                num(b, i)
            };
            let w = part().filter(|w| (1..=5).contains(w))?;
            let d = part().filter(|d| (0..=6).contains(d))?;
            Day::Month(m as u8, w as u8, d as u8)
        }
        c if c.is_ascii_digit() => Day::Zero(num(b, i).filter(|n| *n <= 365)? as u16),
        _ => return None,
    };
    let time = if b.get(*i) == Some(&b'/') {
        *i += 1;
        hms(b, i, 167)?
    } else {
        7200
    };
    Some(Edge { day, time })
}

fn rule(spec: &str) -> Option<Rule> {
    let b = spec.as_bytes();
    let mut i = 0;
    let std_abbr = name(b, &mut i)?;
    let std = Kind { offset: -hms(b, &mut i, 24)?, dst: false, abbr: std_abbr };
    if i == b.len() {
        return Some(Rule { std, summer: None });
    }
    let dst_abbr = name(b, &mut i)?;
    let offset = if i < b.len() && b[i] != b',' { -hms(b, &mut i, 24)? } else { std.offset + 3600 };
    let dst = Kind { offset, dst: true, abbr: dst_abbr };
    let (start, end) = if i == b.len() {
        (Edge { day: Day::Month(3, 2, 0), time: 7200 }, Edge { day: Day::Month(11, 1, 0), time: 7200 })
    } else {
        if b[i] != b',' {
            return None;
        }
        i += 1;
        let start = edge(b, &mut i)?;
        if b.get(i) != Some(&b',') {
            return None;
        }
        i += 1;
        (start, edge(b, &mut i)?)
    };
    (i == b.len()).then_some(Rule { std, summer: Some((dst, start, end)) })
}

fn be32(d: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(d.get(at..at + 4)?.try_into().ok()?))
}

fn be64(d: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_be_bytes(d.get(at..at + 8)?.try_into().ok()?))
}

fn counts(d: &[u8], at: usize) -> Option<[usize; 6]> {
    if d.get(at..at + 4)? != b"TZif" {
        return None;
    }
    let mut c = [0usize; 6];
    for (k, v) in c.iter_mut().enumerate() {
        *v = be32(d, at + 20 + 4 * k)? as usize;
    }
    Some(c)
}

fn body(c: [usize; 6], wide: usize) -> usize {
    let [isut, isstd, leap, time, kinds, chars] = c;
    time * wide + time + kinds * 6 + chars + leap * (wide + 4) + isstd + isut
}

pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 255
        && !name.starts_with('/')
        && name.split('/').all(|p| !p.is_empty() && p != "." && p != "..")
        && name.bytes().all(|c| c.is_ascii_alphanumeric() || b"/_-+.".contains(&c))
}

pub fn name_in(path: &str) -> Option<&str> {
    let at = path.rfind("zoneinfo/")?;
    Some(&path[at + 9..]).filter(|n| valid_name(n))
}

pub fn classify(spec: &str) -> Source<'_> {
    if spec.is_empty() {
        return Source::Rule(Tz::utc());
    }
    let rest = match spec.strip_prefix(':') {
        Some(rest) => rest,
        None => match Tz::posix(spec) {
            Some(tz) => return Source::Rule(tz),
            None => spec,
        },
    };
    if rest.starts_with('/') || rest.starts_with('.') { Source::Path(rest) } else { Source::Name(rest) }
}

impl Tz {
    pub fn utc() -> Tz {
        let std = Kind { offset: 0, dst: false, abbr: String::from("UTC") };
        Tz { times: Vec::new(), index: Vec::new(), kinds: alloc::vec![std.clone()], rule: Some(Rule { std, summer: None }), footer: String::from("UTC0") }
    }

    pub fn posix(spec: &str) -> Option<Tz> {
        let r = rule(spec)?;
        Some(Tz { times: Vec::new(), index: Vec::new(), kinds: alloc::vec![r.std.clone()], rule: Some(r), footer: spec.to_string() })
    }

    pub fn parse(d: &[u8]) -> Option<Tz> {
        let first = counts(d, 0)?;
        let version = *d.get(4)?;
        let (base, c, wide) = if version >= b'2' {
            let at = 44 + body(first, 4);
            (at + 44, counts(d, at)?, 8)
        } else {
            (44, first, 4)
        };
        let [_, _, _, time, kinds, chars] = c;
        let end = base + body(c, wide);
        if end > d.len() || kinds == 0 || kinds > 256 || chars == 0 {
            return None;
        }
        let mut times = Vec::with_capacity(time);
        for k in 0..time {
            let at = base + k * wide;
            times.push(if wide == 8 { be64(d, at)? as i64 } else { be32(d, at)? as i32 as i64 });
        }
        if times.windows(2).any(|w| w[0] >= w[1]) {
            return None;
        }
        let index = d[base + time * wide..base + time * wide + time].to_vec();
        if index.iter().any(|&k| k as usize >= kinds) {
            return None;
        }
        let at = base + time * wide + time;
        let abbrs = &d[at + kinds * 6..at + kinds * 6 + chars];
        let mut list = Vec::with_capacity(kinds);
        for k in 0..kinds {
            let p = at + k * 6;
            let from = d[p + 5] as usize;
            let tail = abbrs.get(from..)?;
            let len = tail.iter().position(|&c| c == 0)?;
            list.push(Kind { offset: be32(d, p)? as i32, dst: d[p + 4] != 0, abbr: String::from(core::str::from_utf8(&tail[..len]).ok()?) });
        }
        let mut footer = String::new();
        if wide == 8 && d.get(end) == Some(&b'\n') {
            let rest = &d[end + 1..];
            let len = rest.iter().position(|&c| c == b'\n')?;
            footer = String::from(core::str::from_utf8(&rest[..len]).ok()?);
        }
        let rule = if footer.is_empty() { None } else { Some(rule(&footer)?) };
        Some(Tz { times, index, kinds: list, rule, footer })
    }

    pub fn footer(&self) -> &str {
        &self.footer
    }

    fn kind(&self, t: i64) -> &Kind {
        let n = self.times.len();
        if let Some(r) = &self.rule
            && (n == 0 || t >= self.times[n - 1])
        {
            return r.kind(t);
        }
        match self.times.partition_point(|&x| x <= t) {
            0 => &self.kinds[0],
            i => &self.kinds[self.index[i - 1] as usize],
        }
    }

    pub fn info(&self, t: i64) -> Info<'_> {
        let k = self.kind(t);
        Info { offset: k.offset, dst: k.dst, abbr: &k.abbr }
    }

    pub fn offset(&self, t: i64) -> i32 {
        self.kind(t).offset
    }

    pub fn abbr(&self, t: i64) -> &str {
        &self.kind(t).abbr
    }

    pub fn local(&self, t: i64) -> i64 {
        t + self.offset(t) as i64
    }

    pub fn next_change(&self, t: i64) -> Option<i64> {
        let start = self.times.partition_point(|&x| x <= t);
        for &at in &self.times[start..] {
            if self.kind(at - 1) != self.kind(at) {
                return Some(at);
            }
        }
        let r = self.rule.as_ref()?;
        r.next(self.times.last().map_or(t, |&last| t.max(last)))
    }

    pub fn to_utc(&self, local: i64) -> Local {
        let mut found = [0i64; 2];
        let mut count = 0;
        let mut gap = None;
        let end = local + WINDOW;
        let mut a = local - WINDOW;
        loop {
            let off = self.offset(a) as i64;
            let b = self.next_change(a).filter(|&b| b <= end).unwrap_or(end + 1);
            let u = local - off;
            if u >= a && u < b && count < 2 {
                found[count] = u;
                count += 1;
            }
            if b > end {
                break;
            }
            if gap.is_none() && b + off <= local && local < b + self.offset(b) as i64 {
                gap = Some(b);
            }
            a = b;
        }
        match count {
            0 => Local::Gap(gap.unwrap_or(local)),
            1 => Local::One(found[0]),
            _ => Local::Two(found[0], found[1]),
        }
    }
}
