use std::time::{SystemTime, UNIX_EPOCH};

use bramble_tz::{Local, Tz};

pub const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Civil {
    pub year: i64,
    pub month: u32,
    pub day: u32,
    pub hour: u32,
    pub minute: u32,
    pub second: u32,
    pub weekday: u32,
}

pub fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

pub fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m as i64 + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

pub fn civil(t: i64) -> Civil {
    let days = t.div_euclid(86400);
    let secs = t.rem_euclid(86400) as u32;
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = yoe + era * 400 + if month <= 2 { 1 } else { 0 };
    Civil { year, month, day, hour: secs / 3600, minute: secs / 60 % 60, second: secs % 60, weekday: (days + 4).rem_euclid(7) as u32 }
}

pub fn stamp(t: i64) -> String {
    let c = civil(t);
    format!("{} {:>2} {:02}:{:02}:{:02}", MONTHS[c.month as usize - 1], c.day, c.hour, c.minute, c.second)
}

pub fn iso(t: i64) -> String {
    let c = civil(t);
    format!("{}-{:02}-{:02} {:02}:{:02}:{:02}", c.year, c.month, c.day, c.hour, c.minute, c.second)
}

pub fn local_line(line: &str, now: i64, tz: &Tz) -> Option<String> {
    let t = parse_stamp(line, now)?;
    Some(format!("{}{}", stamp(tz.local(t)), line.get(15..)?))
}

pub fn parse_stamp(text: &str, now: i64) -> Option<i64> {
    let month = MONTHS.iter().position(|m| text.get(..3) == Some(m))? as u32 + 1;
    let day: u32 = text.get(4..6)?.trim().parse().ok()?;
    let hour: i64 = text.get(7..9)?.parse().ok()?;
    let minute: i64 = text.get(10..12)?.parse().ok()?;
    let second: i64 = text.get(13..15)?.parse().ok()?;
    let year = civil(now).year;
    let at = |y: i64| days_from_civil(y, month, day) * 86400 + hour * 3600 + minute * 60 + second;
    let t = at(year);
    Some(if t > now + 86400 { at(year - 1) } else { t })
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Calendar {
    pub minute: Option<u32>,
    pub hour: Option<u32>,
    pub day: Option<u32>,
    pub weekday: Option<u32>,
    pub month: Option<u32>,
}

impl Calendar {
    fn day_matches(&self, c: &Civil) -> bool {
        self.month.is_none_or(|m| m == c.month) && self.day.is_none_or(|d| d == c.day) && self.weekday.is_none_or(|w| w % 7 == c.weekday)
    }

    pub fn next_after(&self, t: i64, tz: &Tz) -> Option<i64> {
        let start = t.div_euclid(60) * 60 + 60;
        let first_day = tz.local(start).div_euclid(86400);
        for d in -1..=(366 * 8) {
            let day0 = (first_day + d) * 86400;
            let c = civil(day0);
            if !self.day_matches(&c) {
                continue;
            }
            for h in 0..24u32 {
                if self.hour.is_some_and(|x| x != h) {
                    continue;
                }
                for m in 0..60u32 {
                    if self.minute.is_some_and(|x| x != m) {
                        continue;
                    }
                    let at = match tz.to_utc(day0 + h as i64 * 3600 + m as i64 * 60) {
                        Local::One(at) => at,
                        Local::Two(first, again) => {
                            if first >= start || self.hour.is_some() {
                                first
                            } else {
                                again
                            }
                        }
                        Local::Gap(change) => {
                            if self.hour.is_some() {
                                change
                            } else {
                                continue;
                            }
                        }
                    };
                    if at >= start {
                        return Some(at);
                    }
                }
            }
        }
        None
    }

    pub fn describe(&self) -> String {
        let part = |name: &str, v: Option<u32>| v.map(|v| format!("{name} => {v}"));
        let parts: Vec<String> = [part("Month", self.month), part("Day", self.day), part("Weekday", self.weekday), part("Hour", self.hour), part("Minute", self.minute)].into_iter().flatten().collect();
        if parts.is_empty() { String::from("every minute") } else { parts.join(", ") }
    }
}
