pub const PATH: &str = "/proc/bramble/kmsg";
pub const BUDGET: u32 = 200;
pub const WINDOW_US: u64 = 10_000_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub at_us: u64,
    pub text: String,
}

#[derive(Default)]
pub struct Follow {
    next: Option<u64>,
    last: Option<String>,
    last_at: u64,
    repeats: u32,
    window: u64,
    used: u32,
    dropped: u32,
}

pub fn stamp_us(line: &str) -> Option<(u64, &str)> {
    let rest = line.strip_prefix('[')?;
    let end = rest.find(']')?;
    let (secs, micros) = rest[..end].trim().split_once('.')?;
    let us = secs.parse::<u64>().ok()?.checked_mul(1_000_000)?.checked_add(micros.parse::<u64>().ok()?)?;
    Some((us, rest[end + 1..].strip_prefix(' ').unwrap_or(&rest[end + 1..])))
}

pub fn now_us(text: &str) -> Option<u64> {
    let first = text.lines().next()?;
    let (secs, micros) = first.strip_prefix("now\t")?.trim().split_once('.')?;
    Some(secs.parse::<u64>().ok()? * 1_000_000 + micros.parse::<u64>().ok()?)
}

fn records(text: &str) -> impl Iterator<Item = (u64, &str)> {
    text.lines().filter_map(|l| {
        let (seq, rest) = l.split_once('\t')?;
        Some((seq.parse().ok()?, rest))
    })
}

impl Follow {
    pub fn step(&mut self, text: &str) -> Vec<Entry> {
        let mut out = self.take(text);
        if let Some(now) = now_us(text) {
            out.extend(self.idle(now));
        }
        out
    }

    pub fn take(&mut self, text: &str) -> Vec<Entry> {
        let mut out = Vec::new();
        let mut newest = None;
        let limit = self.next.is_some();
        for (seq, line) in records(text) {
            newest = Some(seq + 1);
            if let Some(next) = self.next {
                if seq < next {
                    continue;
                }
                if seq > next {
                    self.repeated(&mut out);
                    let at = stamp_us(line).map_or(self.last_at, |(t, _)| t);
                    out.push(Entry { at_us: at, text: format!("{} kernel message(s) were overwritten before they reached the log", seq - next) });
                }
            }
            self.next = Some(seq + 1);
            let Some((at, body)) = stamp_us(line) else { continue };
            if body.trim().is_empty() {
                continue;
            }
            self.one(&mut out, at, line, body, limit);
        }
        match newest {
            Some(n) if self.next.is_none_or(|next| n > next) => self.next = Some(n),
            None if self.next.is_none() => self.next = Some(0),
            _ => {}
        }
        out
    }

    pub fn idle(&mut self, now_us: u64) -> Vec<Entry> {
        let mut out = Vec::new();
        if (self.repeats > 0 || self.dropped > 0) && now_us >= self.window + WINDOW_US {
            self.repeated(&mut out);
            self.left_out(&mut out);
            self.last = None;
        }
        out
    }

    fn one(&mut self, out: &mut Vec<Entry>, at: u64, line: &str, body: &str, limit: bool) {
        if self.last.as_deref() == Some(body) {
            if limit && self.used >= BUDGET {
                self.dropped += 1;
            } else {
                self.repeats += 1;
            }
            self.last_at = at;
            return;
        }
        self.repeated(out);
        if at >= self.window + WINDOW_US || at < self.window {
            self.left_out(out);
            self.window = at;
            self.used = 0;
        }
        self.last = Some(body.to_string());
        self.last_at = at;
        if limit && self.used >= BUDGET {
            self.dropped += 1;
            return;
        }
        self.used += u32::from(limit);
        out.push(Entry { at_us: at, text: line.to_string() });
    }

    fn repeated(&mut self, out: &mut Vec<Entry>) {
        if self.repeats > 0 {
            out.push(Entry { at_us: self.last_at, text: format!("last kernel message repeated {} time(s)", self.repeats) });
            self.repeats = 0;
        }
    }

    fn left_out(&mut self, out: &mut Vec<Entry>) {
        if self.dropped > 0 {
            out.push(Entry { at_us: self.last_at, text: format!("{} kernel message(s) left out: more than {BUDGET} in {} s", self.dropped, WINDOW_US / 1_000_000) });
            self.dropped = 0;
        }
    }
}
