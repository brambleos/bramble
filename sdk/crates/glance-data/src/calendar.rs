use std::fs;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::PathBuf;
use std::time::UNIX_EPOCH;

use bramble_tz::Tz;

use crate::Event;
use crate::config::home;

const DIR: &str = "Library/Calendars";
const MAX_FILE: u64 = 4 << 20;
const MAX_EVENTS: usize = 50;

fn dir() -> PathBuf {
    home().join(DIR)
}

fn files() -> Vec<(PathBuf, fs::Metadata)> {
    let Ok(rd) = fs::read_dir(dir()) else { return Vec::new() };
    let mut out: Vec<(PathBuf, fs::Metadata)> = rd
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x.eq_ignore_ascii_case("ics")))
        .filter_map(|p| fs::metadata(&p).ok().filter(|m| m.is_file() && m.len() <= MAX_FILE).map(|m| (p, m)))
        .collect();
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

pub fn stamp() -> u64 {
    let mut h = DefaultHasher::new();
    for (p, m) in files() {
        p.hash(&mut h);
        m.len().hash(&mut h);
        m.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_nanos()).hash(&mut h);
    }
    h.finish()
}

fn unfold(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for line in text.split('\n') {
        let line = line.strip_suffix('\r').unwrap_or(line);
        match (line.strip_prefix(' ').or_else(|| line.strip_prefix('\t')), out.last_mut()) {
            (Some(more), Some(last)) => last.push_str(more),
            _ => out.push(line.to_string()),
        }
    }
    out
}

fn unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars();
    while let Some(c) = it.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match it.next() {
            Some('n' | 'N') => out.push(' '),
            Some(other) => out.push(other),
            None => {}
        }
    }
    out
}

fn num(s: &str) -> Option<i64> {
    s.parse().ok()
}

fn local_secs(v: &str) -> Option<(i64, bool)> {
    let date = v.get(..8)?;
    let days = bramble_tz::days_from_civil(num(&date[..4])?, num(&date[4..6])? as u32, num(&date[6..8])? as u32);
    match v.get(8..) {
        None | Some("") => Some((days * 86_400, true)),
        Some(t) => {
            let t = t.strip_prefix('T')?;
            Some((days * 86_400 + num(t.get(..2)?)? * 3600 + num(t.get(2..4)?)? * 60 + num(t.get(4..6)?)?, false))
        }
    }
}

fn when(params: &str, value: &str, local: &Tz, zones: &mut Vec<(String, Option<Tz>)>) -> Option<(i64, bool)> {
    let value = value.trim();
    let utc = value.ends_with('Z');
    let (secs, all_day) = local_secs(value.trim_end_matches('Z'))?;
    if utc {
        return Some((secs, false));
    }
    let zone = match params.split(';').find_map(|p| p.strip_prefix("TZID=")).map(|z| z.trim_matches('"')) {
        None => None,
        Some(name) => match zones.iter().position(|(n, _)| n == name) {
            Some(i) => zones[i].1.as_ref(),
            None => {
                zones.push((name.to_string(), bramble_tz::load(name)));
                zones.last().and_then(|z| z.1.as_ref())
            }
        },
    };
    Some((zone.unwrap_or(local).to_utc(secs).earliest(), all_day))
}

fn duration(v: &str) -> Option<i64> {
    let (sign, rest) = match v.strip_prefix('-') {
        Some(r) => (-1, r),
        None => (1, v.strip_prefix('+').unwrap_or(v)),
    };
    let rest = rest.strip_prefix('P')?;
    let (mut total, mut n) = (0i64, 0i64);
    for c in rest.chars() {
        match c {
            '0'..='9' => n = n * 10 + c.to_digit(10)? as i64,
            'W' => (total, n) = (total + n * 604_800, 0),
            'D' => (total, n) = (total + n * 86_400, 0),
            'H' => (total, n) = (total + n * 3600, 0),
            'M' => (total, n) = (total + n * 60, 0),
            'S' => (total, n) = (total + n, 0),
            'T' => {}
            _ => return None,
        }
    }
    Some(sign * total)
}

#[derive(Default)]
struct Pending {
    start: Option<(i64, bool)>,
    end: Option<i64>,
    length: Option<i64>,
    title: String,
    cancelled: bool,
}

pub fn parse(text: &str, local: &Tz) -> Vec<Event> {
    let mut out = Vec::new();
    let mut cur: Option<Pending> = None;
    let mut zones: Vec<(String, Option<Tz>)> = Vec::new();
    for line in unfold(text) {
        let Some((name_params, value)) = line.split_once(':') else { continue };
        let (name, params) = name_params.split_once(';').unwrap_or((name_params, ""));
        match (name.to_ascii_uppercase().as_str(), cur.as_mut()) {
            ("BEGIN", None) if value.eq_ignore_ascii_case("VEVENT") => cur = Some(Pending::default()),
            ("END", Some(_)) if value.eq_ignore_ascii_case("VEVENT") => {
                let Some(Pending { start: Some((start, all_day)), end, length, title, cancelled: false }) = cur.take() else { continue };
                let end = end.or(length.map(|d| start + d)).unwrap_or(if all_day { start + 86_400 } else { start });
                out.push(Event { start, end: end.max(start), all_day, title });
            }
            ("DTSTART", Some(c)) => c.start = when(params, value, local, &mut zones),
            ("DTEND", Some(c)) => c.end = when(params, value, local, &mut zones).map(|w| w.0),
            ("DURATION", Some(c)) => c.length = duration(value.trim()),
            ("SUMMARY", Some(c)) => c.title = unescape(value.trim()),
            ("STATUS", Some(c)) => c.cancelled = value.trim().eq_ignore_ascii_case("CANCELLED"),
            _ => {}
        }
    }
    out
}

pub fn read(now: i64, local: &Tz) -> Vec<Event> {
    let today = local.local(now).div_euclid(86_400) * 86_400;
    let from = local.to_utc(today).earliest();
    let to = local.to_utc(today + 2 * 86_400).earliest();
    let mut out: Vec<Event> = files()
        .iter()
        .filter_map(|(p, _)| fs::read(p).ok())
        .flat_map(|b| parse(&String::from_utf8_lossy(&b), local))
        .filter(|e| e.start < to && (e.end > from || e.end == e.start && e.start >= from))
        .collect();
    out.sort_by(|a, b| (a.start, !a.all_day, &a.title).cmp(&(b.start, !b.all_day, &b.title)));
    out.truncate(MAX_EVENTS);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ics() {
        let utc = Tz::utc();
        let text = "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nDTSTART;VALUE=DATE:20261211\r\nDTEND;VALUE=DATE:20261212\r\nSUMMARY:Bin day\\, recycling\r\nEND:VEVENT\r\nBEGIN:VEVENT\r\nDTSTART:20261211T093000Z\r\nDURATION:PT1H30M\r\nSUMMARY:Stand-up with a long\r\n  folded title\r\nEND:VEVENT\r\nBEGIN:VEVENT\r\nDTSTART:20261212T080000\r\nSTATUS:CANCELLED\r\nSUMMARY:Gone\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
        let ev = parse(text, &utc);
        let day = bramble_tz::days_from_civil(2026, 12, 11) * 86_400;
        assert_eq!(ev.len(), 2);
        assert_eq!(ev[0], Event { start: day, end: day + 86_400, all_day: true, title: String::from("Bin day, recycling") });
        assert_eq!(ev[1], Event { start: day + 34_200, end: day + 39_600, all_day: false, title: String::from("Stand-up with a long folded title") });
        assert_eq!(duration("P1W2DT3H"), Some(604_800 + 172_800 + 10_800));
    }
}
