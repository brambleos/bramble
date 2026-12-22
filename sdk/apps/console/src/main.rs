use std::collections::{BTreeSet, VecDeque};
use std::fs;
use std::io::{ErrorKind, Read, Seek, SeekFrom};

use bramble_draw::date::{self, MONTHS};
use bramble_draw::metrics::M;
use bramble_draw::{Face, Rect, Surface, fill_polygon, font, mix, rgb, theme, with_alpha};
use bramble_gui::sys::{monotonic_us, now_seconds};
use bramble_gui::window::{CMD, Event, Key, Menu, MenuItem, SEAMLESS, SHIFT, Window, clipboard, set_clipboard};

const FONT_DIR: &str = "/System/Library/Fonts/";
const FONTS: [&str; 4] = ["UI-Regular.ttf", "UI-Bold.ttf", "Mono-Regular.ttf", "Mono-Bold.ttf"];
const KERNEL_LOG: &str = "/proc/kmsg";
const LOG_DIRS: [&str; 3] = ["~/Library/Logs", "/var/log", "/tmp"];
const MAX_ROWS: usize = 20_000;
const FIRST_READ: u64 = 1 << 20;
const READ_MAX: u64 = 4 << 20;
const DRAW_MAX: usize = 1200;
const POLL_US: u64 = 500_000;
const SCAN_US: u64 = 2_000_000;
const UTC_LOGS: &str = "/var/log/";
const NOTE_US: u64 = 4_000_000;
const SIDE: f32 = 208.0;
const TOOL: f32 = 52.0;
const HEAD: f32 = 24.0;
const ROW: f32 = 20.0;
const DETAIL: f32 = 92.0;
const STATUS: f32 = 26.0;
const DOT: f32 = 22.0;
const MIN_COL: f32 = 48.0;
const MIN_MSG: f32 = 140.0;
const TEXT: f32 = 12.0;
const SEARCH_W: f32 = 196.0;
const WHITE: u32 = rgb(255, 255, 255);
const INK: u32 = rgb(29, 29, 31);
const RED: u32 = rgb(255, 69, 58);
const AMBER: u32 = rgb(255, 176, 0);
const GREEN: u32 = rgb(52, 199, 89);
const MARK: u32 = rgb(255, 214, 10);
const MENU_LATEST: u32 = 1;
const STASH_MAX: usize = 6;
const LEVEL_WORDS: [&str; 9] = ["error", "warn", "warning", "info", "debug", "fatal", "panic", "notice", "trace"];

#[derive(Clone, Copy, PartialEq)]
enum Level {
    Info,
    Warn,
    Error,
}

#[derive(Clone, Copy, PartialEq)]
enum Group {
    System,
    Files,
    Opened,
}

#[derive(Clone, Copy, PartialEq)]
enum Focus {
    Table,
    Search,
    Path,
}

#[derive(Clone, Copy, PartialEq)]
enum Hit {
    Source(usize),
    Pause,
    Clear,
    Copy,
    Save,
    Search,
    Unsearch,
    Path,
    Latest,
}

#[derive(Clone, Copy, PartialEq)]
enum Drag {
    None,
    Column(usize, i32, f32),
    Select,
}

#[derive(Clone, Copy, PartialEq)]
enum Glyph {
    None,
    Pause,
    Play,
}

#[derive(Clone, PartialEq)]
struct Source {
    title: String,
    path: String,
    group: Group,
    default: String,
}

struct Row {
    id: u64,
    raw: String,
    lower: String,
    time: String,
    process: String,
    proc_at: Option<usize>,
    text_at: usize,
    level: Level,
    stamped: bool,
}

impl Row {
    fn text(&self) -> &str {
        &self.raw[self.text_at..]
    }

    fn line(&self) -> String {
        if self.stamped || self.time.is_empty() { self.raw.clone() } else { format!("{}  {}", self.time, self.raw) }
    }
}

struct Feed {
    tail: Tail,
    rows: VecDeque<Row>,
    next_id: u64,
    open_row: bool,
    errors: usize,
    warnings: usize,
}

enum Got {
    Nothing,
    More(Vec<u8>),
    Reset(Vec<u8>),
}

struct Tail {
    path: String,
    snapshot: bool,
    started: bool,
    offset: u64,
    prev: Vec<u8>,
    partial: Vec<u8>,
    error: Option<String>,
}

impl Tail {
    fn new(path: &str) -> Self {
        Tail { path: path.to_string(), snapshot: path.starts_with("/proc/"), started: false, offset: 0, prev: Vec::new(), partial: Vec::new(), error: None }
    }

    fn read(&mut self) -> Got {
        let got = if self.snapshot { self.read_snapshot() } else { self.read_file() };
        match got {
            Ok(g) => {
                self.error = None;
                g
            }
            Err(e) => {
                self.error = Some(e);
                Got::Nothing
            }
        }
    }

    fn read_file(&mut self) -> Result<Got, String> {
        let mut f = fs::File::open(&self.path).map_err(err_text)?;
        let meta = f.metadata().map_err(err_text)?;
        if meta.is_dir() {
            return Err(String::from("It is a folder, not a log"));
        }
        let len = meta.len();
        if self.started && len == self.offset {
            return Ok(Got::Nothing);
        }
        let reset = !self.started || len < self.offset;
        let start = if reset { len.saturating_sub(FIRST_READ) } else { self.offset };
        f.seek(SeekFrom::Start(start)).map_err(err_text)?;
        let mut data = Vec::new();
        f.take(READ_MAX).read_to_end(&mut data).map_err(err_text)?;
        self.offset = start + data.len() as u64;
        self.started = true;
        if reset && start > 0
            && let Some(k) = data.iter().position(|&b| b == b'\n')
        {
            data.drain(..=k);
        }
        Ok(if reset { Got::Reset(data) } else { Got::More(data) })
    }

    fn read_snapshot(&mut self) -> Result<Got, String> {
        let cur = fs::read(&self.path).map_err(err_text)?;
        if !self.started {
            self.started = true;
            self.prev = cur.clone();
            return Ok(Got::Reset(cur));
        }
        if cur == self.prev {
            return Ok(Got::Nothing);
        }
        let new = if cur.starts_with(&self.prev) {
            cur[self.prev.len()..].to_vec()
        } else {
            match overlap(&self.prev, &cur) {
                Some(end) => cur[end..].to_vec(),
                None => cur.clone(),
            }
        };
        self.prev = cur;
        Ok(Got::More(new))
    }
}

fn overlap(prev: &[u8], cur: &[u8]) -> Option<usize> {
    let n = prev.len().min(256);
    if n == 0 {
        return Some(0);
    }
    let tail = &prev[prev.len() - n..];
    let limit = prev.len().min(cur.len());
    (n..=limit).rev().find(|&end| &cur[end - n..end] == tail)
}

fn err_text(e: std::io::Error) -> String {
    match e.kind() {
        ErrorKind::NotFound => String::from("No such file"),
        ErrorKind::PermissionDenied => String::from("Console is not allowed to read it"),
        _ => e.to_string(),
    }
}

fn clean(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\u{1b}' => match chars.next() {
                Some('[') => {
                    for n in chars.by_ref() {
                        if ('@'..='~').contains(&n) {
                            break;
                        }
                    }
                }
                Some(']') => {
                    while let Some(n) = chars.next() {
                        if n == '\u{7}' {
                            break;
                        }
                        if n == '\u{1b}' {
                            chars.next();
                            break;
                        }
                    }
                }
                _ => {}
            },
            '\t' => out.push_str("    "),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

fn digits(b: &[u8], at: usize, n: usize) -> bool {
    b.len() >= at + n && b[at..at + n].iter().all(u8::is_ascii_digit)
}

fn take_time(s: &str) -> Option<(String, usize)> {
    let b = s.as_bytes();
    if b.first() == Some(&b'[') {
        let end = s.find(']')?;
        let inner = s[1..end].trim();
        if !inner.is_empty() && inner.contains('.') && inner.bytes().all(|c| c.is_ascii_digit() || c == b'.') {
            return Some((inner.to_string(), end + 1));
        }
        let (time, used) = take_time(inner)?;
        return (used == inner.len()).then_some((time, end + 1));
    }
    let mut i = 0;
    if digits(b, 0, 4) && b.get(4) == Some(&b'-') && digits(b, 5, 2) && b.get(7) == Some(&b'-') && digits(b, 8, 2) && matches!(b.get(10), Some(b'T' | b' ')) {
        i = 11;
    } else if b.len() > 8 && MONTHS.iter().any(|m| s.starts_with(m)) && b[3] == b' ' {
        let mut j = if b[4] == b' ' { 5 } else { 4 };
        if !digits(b, j, 1) {
            return None;
        }
        j += if digits(b, j, 2) { 2 } else { 1 };
        if b.get(j) != Some(&b' ') {
            return None;
        }
        i = j + 1;
    }
    if !(digits(b, i, 2) && b.get(i + 2) == Some(&b':') && digits(b, i + 3, 2) && b.get(i + 5) == Some(&b':') && digits(b, i + 6, 2)) {
        return None;
    }
    let mut end = i + 8;
    let mut time = s[i..end].to_string();
    if matches!(b.get(end), Some(b'.' | b',')) {
        let start = end + 1;
        let mut k = start;
        while k < b.len() && b[k].is_ascii_digit() {
            k += 1;
        }
        if k > start {
            time.push('.');
            time.push_str(&s[start..k.min(start + 3)]);
            end = k;
        }
    }
    if b.get(end) == Some(&b'Z') {
        end += 1;
    } else if matches!(b.get(end), Some(b'+' | b'-')) && digits(b, end + 1, 2) {
        end += 3;
        if b.get(end) == Some(&b':') {
            end += 1;
        }
        if digits(b, end, 2) {
            end += 2;
        }
    }
    Some((time, end))
}

fn take_process(s: &str) -> Option<(&str, usize)> {
    let colon = match s.find(": ") {
        Some(k) => k,
        None if s.ends_with(':') => s.len() - 1,
        None => return None,
    };
    let head = &s[..colon];
    if head.is_empty() || head.len() > 28 {
        return None;
    }
    let name = match head.find('[') {
        Some(k) if head.ends_with(']') && head[k + 1..head.len() - 1].bytes().all(|c| c.is_ascii_digit()) => &head[..k],
        Some(_) => return None,
        None => head,
    };
    if name.is_empty() || !name.bytes().all(|c| c.is_ascii_alphanumeric() || b"_-./".contains(&c)) {
        return None;
    }
    if LEVEL_WORDS.contains(&name.to_ascii_lowercase().as_str()) {
        return None;
    }
    let mut rest = colon + 1;
    while s.as_bytes().get(rest) == Some(&b' ') {
        rest += 1;
    }
    Some((name, rest))
}

fn flagged(lower: &str, word: &str) -> bool {
    lower.match_indices(word).any(|(at, _)| {
        let before = lower[..at].trim_end();
        let prev = before.rsplit(|c: char| !c.is_ascii_alphanumeric()).next().unwrap_or("");
        before.len() == at || !matches!(prev, "0" | "no" | "zero" | "without")
    })
}

fn level_of(lower: &str) -> Level {
    if ["error", "panic", "fail", "fatal"].iter().any(|w| flagged(lower, w)) {
        Level::Error
    } else if lower.contains("warn") {
        Level::Warn
    } else {
        Level::Info
    }
}

fn local_stamp(s: &str, tz: &bramble_tz::Tz) -> Option<String> {
    let month = MONTHS.iter().position(|m| s.starts_with(m))? as u32 + 1;
    let day: u32 = s.get(4..6)?.trim().parse().ok()?;
    let hms: Vec<i64> = s.get(7..15)?.split(':').map(|p| p.parse().ok()).collect::<Option<_>>()?;
    let [h, m, sec] = hms[..] else { return None };
    let now = now_seconds() as i64;
    let at = |y: i64| bramble_tz::days_from_civil(y, month, day) * 86_400 + h * 3600 + m * 60 + sec;
    let year = date::civil(now as u64).year;
    let t = if at(year) > now + 86_400 { at(year - 1) } else { at(year) };
    let c = date::civil(tz.local(t).max(0) as u64);
    Some(format!("{:02}:{:02}:{:02}", c.hour, c.minute, c.second))
}

fn parse(line: String, default: &str, arrival: &str) -> Row {
    let lower = line.to_ascii_lowercase();
    let level = level_of(&lower);
    let mut at = 0;
    let (time, stamped) = match take_time(&line) {
        Some((t, used)) => {
            at = used;
            (t, true)
        }
        None => (arrival.to_string(), false),
    };
    while line.as_bytes().get(at) == Some(&b' ') {
        at += 1;
    }
    let (process, proc_at, text_at) = match take_process(&line[at..]) {
        Some((name, rest)) => (name.to_string(), Some(at), at + rest),
        None => (default.to_string(), None, at),
    };
    Row { id: 0, raw: line, lower, time, process, proc_at, text_at, level, stamped }
}

fn expand(path: &str, home: &str) -> String {
    let home = home.trim_end_matches('/');
    if path == "~" {
        home.to_string()
    } else if let Some(rest) = path.strip_prefix("~/") {
        format!("{home}/{rest}")
    } else if path.starts_with('/') {
        path.to_string()
    } else {
        format!("{home}/{path}")
    }
}

fn tilde(path: &str, home: &str) -> String {
    let home = home.trim_end_matches('/');
    match path.strip_prefix(home) {
        Some(rest) if !home.is_empty() && rest.starts_with('/') => format!("~{rest}"),
        _ => path.to_string(),
    }
}

fn base_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

fn stem(path: &str) -> String {
    let name = base_name(path);
    name.strip_suffix(".log").unwrap_or(name).to_string()
}

fn count(n: usize) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{} {}", count(n), if n == 1 { one } else { many })
}

fn clip_chars(text: &str, max: usize) -> &str {
    match text.char_indices().nth(max) {
        Some((k, _)) => &text[..k],
        None => text,
    }
}

fn fit(face: Face, size: f32, text: &str, width: i32) -> (usize, bool) {
    if font::measure(face, size, text) <= width {
        return (text.len(), false);
    }
    let ell = font::measure(face, size, "…");
    let mut acc = 0;
    let mut buf = [0u8; 4];
    for (i, c) in text.char_indices() {
        let w = font::measure(face, size, c.encode_utf8(&mut buf));
        if acc + w + ell > width {
            return (i, true);
        }
        acc += w;
    }
    (text.len(), false)
}

fn wrap(text: &str, face: Face, size: f32, width: i32) -> Vec<String> {
    let mut lines = Vec::new();
    let mut line = String::new();
    let mut lw = 0;
    let space = font::measure(face, size, " ");
    let mut buf = [0u8; 4];
    for word in text.split(' ') {
        let ww = font::measure(face, size, word);
        if !line.is_empty() && lw + space + ww <= width {
            line.push(' ');
            line.push_str(word);
            lw += space + ww;
            continue;
        }
        if !line.is_empty() {
            lines.push(std::mem::take(&mut line));
            lw = 0;
        }
        if ww <= width {
            line.push_str(word);
            lw = ww;
            continue;
        }
        for c in word.chars() {
            let cw = font::measure(face, size, c.encode_utf8(&mut buf));
            if lw + cw > width && !line.is_empty() {
                lines.push(std::mem::take(&mut line));
                lw = 0;
            }
            line.push(c);
            lw += cw;
        }
    }
    if !line.is_empty() {
        lines.push(line);
    }
    lines
}

fn marks(hay: &str, q: &str) -> Vec<(usize, usize)> {
    if q.is_empty() {
        return Vec::new();
    }
    hay.match_indices(q).map(|(a, m)| (a, a + m.len())).collect()
}

fn baseline(r: Rect, face: Face, size: f32) -> i32 {
    let (asc, desc) = font::metrics(face, size);
    r.y + (r.h + asc - desc) / 2
}

#[allow(clippy::too_many_arguments)]
fn draw_cell(s: &mut Surface, m: &M, cell: Rect, face: Face, size: f32, text: &str, hits: &[(usize, usize)], color: u32, clip: Rect) {
    let clip = cell.intersect(&clip);
    if clip.is_empty() {
        return;
    }
    let text = clip_chars(text, DRAW_MAX);
    let (end, cut) = fit(face, size, text, cell.w);
    let shown = &text[..end];
    let base = baseline(cell, face, size);
    let hits: Vec<(usize, usize)> = hits.iter().filter(|h| h.0 < end).map(|&(a, b)| (a, b.min(end))).collect();
    for &(a, b) in &hits {
        let x0 = cell.x + font::measure(face, size, &shown[..a]);
        let x1 = cell.x + font::measure(face, size, &shown[..b]);
        s.rounded_in(Rect::new(x0 - m.p(1.0), cell.y + m.p(3.0), x1 - x0 + m.p(2.0), cell.h - m.p(6.0)), m.f(3.0), MARK, clip);
    }
    let mut pen = cell.x as f32;
    let mut at = 0;
    for &(a, b) in &hits {
        if a > at {
            pen = font::draw(s, pen, base, face, size, &shown[at..a], color, clip);
        }
        pen = font::draw(s, pen, base, face, size, &shown[a..b], INK, clip);
        at = b;
    }
    if at < end {
        pen = font::draw(s, pen, base, face, size, &shown[at..], color, clip);
    }
    if cut {
        font::draw(s, pen, base, face, size, "…", color, clip);
    }
}

fn button_w(m: &M, label: &str, glyph: Glyph) -> i32 {
    font::measure(Face::Regular, m.font, label) + m.p(22.0) + if glyph == Glyph::None { 0 } else { m.p(15.0) }
}

fn button(s: &mut Surface, m: &M, r: Rect, label: &str, glyph: Glyph, enabled: bool) {
    let t = theme::get();
    let bg = if enabled { t.button } else { mix(t.button, t.window, 110) };
    s.rounded(r, m.f(6.0), bg);
    s.rounded_border(r, m.f(6.0), 1.0, t.button_border);
    let ink = if enabled { t.text } else { mix(bg, t.text, 85) };
    let gw = if glyph == Glyph::None { 0 } else { m.p(15.0) };
    let tw = font::measure(Face::Regular, m.font, label);
    let x = r.x + (r.w - tw - gw) / 2;
    let cy = (r.y + r.h / 2) as f32;
    let gx = x as f32 + m.f(5.0);
    match glyph {
        Glyph::Pause => {
            let (bw, bh) = (m.f(2.6), m.f(10.0));
            for dx in [-m.f(2.6), m.f(2.6)] {
                let bar = Rect::new((gx + dx - bw / 2.0) as i32, (cy - bh / 2.0) as i32, bw.round().max(2.0) as i32, bh as i32);
                s.rounded(bar, m.f(1.0), ink);
            }
        }
        Glyph::Play => {
            let k = m.f(5.0);
            fill_polygon(s, &[(gx - k * 0.7, cy - k), (gx + k, cy), (gx - k * 0.7, cy + k)], ink, s.bounds());
        }
        Glyph::None => {}
    }
    let clip = s.bounds();
    font::draw(s, (x + gw) as f32, baseline(r, Face::Regular, m.font), Face::Regular, m.font, label, ink, clip);
}

fn doc_glyph(s: &mut Surface, m: &M, x: i32, cy: i32, color: u32) {
    let r = Rect::new(x, cy - m.p(7.5), m.p(12.0), m.p(15.0));
    s.rounded_border(r, m.f(2.5), m.f(1.3), color);
    for k in 0..3 {
        let w = if k == 2 { m.p(4.0) } else { m.p(6.0) };
        s.fill(Rect::new(r.x + m.p(3.0), r.y + m.p(4.0) + k * m.p(3.0), w, m.p(1.2).max(1)), color);
    }
}

fn system_glyph(s: &mut Surface, m: &M, x: i32, cy: i32, color: u32) {
    let r = Rect::new(x - m.p(1.0), cy - m.p(7.0), m.p(14.0), m.p(14.0));
    s.rounded_border(r, m.f(3.0), m.f(1.3), color);
    for (k, h) in [5.0, 8.0, 3.5].iter().enumerate() {
        let bh = m.p(*h);
        s.fill(Rect::new(r.x + m.p(3.5) + k as i32 * m.p(2.8), r.bottom() - m.p(3.0) - bh, m.p(1.6).max(1), bh), color);
    }
}

fn magnifier(s: &mut Surface, m: &M, cx: f32, cy: f32, color: u32, back: u32) {
    let r = m.f(4.6);
    s.circle(cx, cy, r, color);
    s.circle(cx, cy, r - m.f(1.4), back);
    s.line(cx + r * 0.7, cy + r * 0.7, cx + r * 1.55, cy + r * 1.55, m.f(1.6), color);
}

fn field(s: &mut Surface, m: &M, r: Rect, focused: bool) {
    let t = theme::get();
    if focused {
        s.rounded(r.grow(m.p(3.0)), m.f(9.0), with_alpha(theme::accent(), 110));
    }
    s.rounded(r, m.f(7.0), t.field);
    s.rounded_border(r, m.f(7.0), 1.0, if focused { theme::accent() } else { t.button_border });
}

#[allow(clippy::too_many_arguments)]
fn field_text(s: &mut Surface, m: &M, r: Rect, x: i32, right: i32, text: &str, hint: &str, focused: bool) {
    let t = theme::get();
    let clip = Rect::new(x, r.y, right - x, r.h).intersect(&s.bounds());
    let base = baseline(r, Face::Regular, m.font);
    let caret = |s: &mut Surface, at: i32| s.fill(Rect::new(at, r.y + m.p(6.0), m.p(1.5).max(1), r.h - m.p(12.0)), theme::accent());
    if text.is_empty() {
        font::draw(s, x as f32, base, Face::Regular, m.font, hint, t.faint, clip);
        if focused {
            caret(s, x);
        }
        return;
    }
    let width = right - x - m.p(3.0);
    let tw = font::measure(Face::Regular, m.font, text);
    let start = if tw <= width { x } else { x + width - tw };
    let end = font::draw(s, start as f32, base, Face::Regular, m.font, text, t.text, clip);
    if focused {
        caret(s, end.round() as i32 + m.p(1.0));
    }
}

struct Layout {
    m: M,
    side: Rect,
    tool: Rect,
    head: Rect,
    table: Rect,
    detail: Rect,
    status: Rect,
    path: Rect,
    search: Rect,
    row: i32,
    x: [i32; 4],
}

struct App {
    home: String,
    sources: Vec<Source>,
    current: usize,
    tail: Tail,
    rows: VecDeque<Row>,
    next_id: u64,
    open_row: bool,
    stash: Vec<Feed>,
    shown: Vec<u64>,
    errors: usize,
    warnings: usize,
    query: String,
    path: String,
    sel: BTreeSet<u64>,
    anchor: Option<u64>,
    cursor: Option<u64>,
    scroll: i32,
    follow: bool,
    unseen: usize,
    paused: bool,
    focus: Focus,
    focused: bool,
    cols: [f32; 2],
    drag: Drag,
    hits: Vec<(Rect, Hit)>,
    view: (i32, i32),
    note: Option<(String, u64)>,
    zone: bramble_tz::Cache,
    next_poll: u64,
    next_scan: u64,
    logged: String,
}

fn load_fonts() -> bool {
    let mut sources: Vec<&'static [u8]> = Vec::new();
    for name in FONTS {
        match fs::read(format!("{FONT_DIR}{name}")) {
            Ok(b) => sources.push(Box::leak(b.into_boxed_slice())),
            Err(_) => return false,
        }
    }
    font::install(&sources);
    true
}

impl App {
    fn new() -> Self {
        let home = std::env::var("HOME").unwrap_or_else(|_| String::from("/"));
        let system = Source { title: String::from("System Log"), path: String::from(KERNEL_LOG), group: Group::System, default: String::from("kernel") };
        let mut app = App {
            home,
            sources: vec![system],
            current: 0,
            tail: Tail::new(KERNEL_LOG),
            rows: VecDeque::new(),
            next_id: 1,
            open_row: false,
            stash: Vec::new(),
            shown: Vec::new(),
            errors: 0,
            warnings: 0,
            query: String::new(),
            path: String::new(),
            sel: BTreeSet::new(),
            anchor: None,
            cursor: None,
            scroll: 0,
            follow: true,
            unseen: 0,
            paused: false,
            focus: Focus::Table,
            focused: true,
            cols: [100.0, 120.0],
            drag: Drag::None,
            hits: Vec::new(),
            view: (1, 1),
            note: None,
            zone: bramble_tz::Cache::new(),
            next_poll: 0,
            next_scan: 0,
            logged: String::new(),
        };
        app.read_desktop();
        app.scan();
        app.select(0);
        if app.tail.error.is_some() && app.sources.len() > 1 {
            app.select(1);
        }
        app
    }

    fn read_desktop(&mut self) -> bool {
        let Ok(text) = fs::read_to_string("/proc/bramble/desktop") else { return false };
        let mut changed = false;
        for line in text.lines() {
            let Some((k, v)) = line.split_once('=') else { continue };
            match k {
                "dark" => changed |= theme::set_dark(v == "1"),
                "style" => changed |= theme::set_style(theme::Style::of((v.trim() == "1") as u8)),
                "accent" => {
                    let c = u32::from_str_radix(v, 16).unwrap_or(0x007AFF) | 0xFF00_0000;
                    changed |= theme::accent() != c;
                    theme::set_accent(c);
                }
                _ => {}
            }
        }
        changed | self.zone.refresh()
    }

    fn local(&self) -> date::Civil {
        date::civil(self.zone.tz().local(now_seconds() as i64).max(0) as u64)
    }

    fn clock(&self) -> String {
        let c = self.local();
        format!("{:02}:{:02}:{:02}", c.hour, c.minute, c.second)
    }

    fn scan(&mut self) -> bool {
        let mut files: Vec<Source> = Vec::new();
        for dir in LOG_DIRS {
            let dir = expand(dir, &self.home);
            let Ok(list) = fs::read_dir(&dir) else { continue };
            for e in list.flatten() {
                let name = e.file_name().to_string_lossy().into_owned();
                if !name.ends_with(".log") || name.starts_with('.') || e.metadata().is_ok_and(|m| m.is_dir()) {
                    continue;
                }
                let path = format!("{}/{name}", dir.trim_end_matches('/'));
                files.push(Source { title: name, path: path.clone(), group: Group::Files, default: stem(&path) });
            }
        }
        files.sort_by(|a, b| a.title.to_lowercase().cmp(&b.title.to_lowercase()).then(a.path.cmp(&b.path)));
        let current = self.sources[self.current].clone();
        let mut next = vec![self.sources[0].clone()];
        next.extend(files);
        for s in self.sources.iter().filter(|s| s.group == Group::Opened) {
            if !next.iter().any(|n| n.path == s.path) {
                next.push(s.clone());
            }
        }
        if !next.iter().any(|n| n.path == current.path) {
            next.push(Source { group: Group::Opened, ..current.clone() });
        }
        if next == self.sources {
            return false;
        }
        self.sources = next;
        self.current = self.sources.iter().position(|s| s.path == current.path).unwrap_or(0);
        true
    }

    fn put_away(&mut self) {
        let feed = Feed {
            tail: std::mem::replace(&mut self.tail, Tail::new("")),
            rows: std::mem::take(&mut self.rows),
            next_id: self.next_id,
            open_row: self.open_row,
            errors: self.errors,
            warnings: self.warnings,
        };
        if feed.tail.path.is_empty() || !feed.tail.started {
            return;
        }
        self.stash.retain(|f| f.tail.path != feed.tail.path);
        self.stash.push(feed);
        if self.stash.len() > STASH_MAX {
            self.stash.remove(0);
        }
    }

    fn take_back(&mut self, path: &str) -> bool {
        let Some(k) = self.stash.iter().position(|f| f.tail.path == path) else { return false };
        let f = self.stash.remove(k);
        self.tail = f.tail;
        self.rows = f.rows;
        self.next_id = f.next_id;
        self.open_row = f.open_row;
        self.errors = f.errors;
        self.warnings = f.warnings;
        true
    }

    fn select(&mut self, i: usize) {
        self.put_away();
        self.current = i.min(self.sources.len() - 1);
        let path = self.sources[self.current].path.clone();
        if !self.take_back(&path) {
            self.tail = Tail::new(&path);
            self.reset_rows();
        }
        self.sel.clear();
        self.anchor = None;
        self.cursor = None;
        self.refilter();
        self.scroll = 0;
        self.poll();
        self.next_poll = monotonic_us() + POLL_US;
        let src = &self.sources[self.current];
        match &self.tail.error {
            Some(e) => println!("console: showing {} ({e})", src.title),
            None => println!("console: showing {} ({})", src.title, plural(self.rows.len(), "message", "messages")),
        }
    }

    fn reset_rows(&mut self) {
        self.rows.clear();
        self.shown.clear();
        self.sel.clear();
        self.anchor = None;
        self.cursor = None;
        self.open_row = false;
        self.errors = 0;
        self.warnings = 0;
    }

    fn row(&self, id: u64) -> Option<&Row> {
        let base = self.rows.front()?.id;
        self.rows.get(id.checked_sub(base)? as usize)
    }

    fn matches(&self, row: &Row) -> bool {
        self.query.is_empty() || row.lower.contains(&self.query) || (row.proc_at.is_none() && row.process.to_ascii_lowercase().contains(&self.query))
    }

    fn refilter(&mut self) {
        self.shown = self.rows.iter().filter(|r| self.matches(r)).map(|r| r.id).collect();
        let shown = &self.shown;
        self.sel.retain(|id| shown.binary_search(id).is_ok());
        if self.anchor.is_some_and(|a| !self.sel.contains(&a)) {
            self.anchor = self.sel.first().copied();
        }
        if self.cursor.is_some_and(|c| !self.sel.contains(&c)) {
            self.cursor = self.sel.last().copied();
        }
        self.follow = true;
    }

    fn set_query(&mut self, q: String) {
        let q = q.to_ascii_lowercase();
        if q != self.query {
            self.query = q;
            self.refilter();
        }
    }

    fn tally(&mut self, level: Level, by: isize) {
        match level {
            Level::Error => self.errors = self.errors.saturating_add_signed(by),
            Level::Warn => self.warnings = self.warnings.saturating_add_signed(by),
            Level::Info => {}
        }
    }

    fn poll(&mut self) -> bool {
        match self.tail.read() {
            Got::Nothing => false,
            Got::Reset(data) => {
                self.reset_rows();
                self.tail.partial.clear();
                self.ingest(&data, false);
                true
            }
            Got::More(data) => {
                self.ingest(&data, true);
                !data.is_empty()
            }
        }
    }

    fn ingest(&mut self, data: &[u8], live: bool) {
        if self.open_row {
            self.open_row = false;
            if let Some(r) = self.rows.pop_back() {
                self.next_id = r.id;
                self.tally(r.level, -1);
                if self.shown.last() == Some(&r.id) {
                    self.shown.pop();
                    self.unseen = self.unseen.saturating_sub(1);
                }
            }
        }
        let mut partial = std::mem::take(&mut self.tail.partial);
        partial.extend_from_slice(data);
        let arrival = if live { self.clock() } else { String::new() };
        let mut start = 0;
        while let Some(k) = partial[start..].iter().position(|&b| b == b'\n') {
            self.push_line(&partial[start..start + k], &arrival);
            start += k + 1;
        }
        partial.drain(..start);
        if !partial.is_empty() {
            self.open_row = self.push_line(&partial, &arrival);
        }
        self.tail.partial = partial;
        self.trim();
    }

    fn push_line(&mut self, bytes: &[u8], arrival: &str) -> bool {
        let line = clean(bytes);
        if line.trim().is_empty() {
            return false;
        }
        let default = self.sources[self.current].default.clone();
        let mut row = parse(line, &default, arrival);
        if row.stamped
            && self.sources[self.current].path.starts_with(UTC_LOGS)
            && let Some(t) = local_stamp(&row.raw, self.zone.tz())
        {
            row.time = t;
        }
        row.id = self.next_id;
        self.next_id += 1;
        self.tally(row.level, 1);
        if self.matches(&row) {
            self.shown.push(row.id);
            if !self.follow && !arrival.is_empty() {
                self.unseen += 1;
            }
        }
        self.rows.push_back(row);
        true
    }

    fn trim(&mut self) {
        if self.rows.len() <= MAX_ROWS {
            return;
        }
        while self.rows.len() > MAX_ROWS {
            if let Some(r) = self.rows.pop_front() {
                self.tally(r.level, -1);
            }
        }
        let base = self.rows.front().map_or(self.next_id, |r| r.id);
        let gone = self.shown.partition_point(|&id| id < base);
        self.shown.drain(..gone);
        self.scroll = (self.scroll - gone as i32 * self.view.0).max(0);
        self.sel.retain(|&id| id >= base);
        if self.anchor.is_some_and(|a| a < base) {
            self.anchor = None;
        }
        if self.cursor.is_some_and(|a| a < base) {
            self.cursor = None;
        }
    }

    fn clear(&mut self) {
        let n = self.rows.len();
        self.reset_rows();
        self.follow = true;
        self.scroll = 0;
        println!("console: cleared {}", plural(n, "message", "messages"));
    }

    fn reload(&mut self) {
        let i = self.current;
        self.tail = Tail::new("");
        self.reset_rows();
        self.select(i);
    }

    fn toggle_pause(&mut self) {
        self.paused = !self.paused;
        if self.paused {
            println!("console: paused");
        } else {
            println!("console: resumed");
            self.poll();
            self.next_poll = monotonic_us() + POLL_US;
        }
    }

    fn say(&mut self, text: String) {
        self.note = Some((text, monotonic_us() + NOTE_US));
    }

    fn selected_text(&self) -> (usize, String) {
        let lines: Vec<String> = self.sel.iter().filter_map(|&id| self.row(id)).map(Row::line).collect();
        (lines.len(), lines.join("\n"))
    }

    fn copy(&mut self) {
        let (n, text) = self.selected_text();
        if n == 0 {
            let field = match self.focus {
                Focus::Search => self.query.clone(),
                Focus::Path => self.path.clone(),
                Focus::Table => String::new(),
            };
            if !field.is_empty() {
                set_clipboard(&field);
            } else {
                self.say(String::from("Select messages to copy them"));
            }
            return;
        }
        set_clipboard(&text);
        println!("console: copied {}", plural(n, "message", "messages"));
        self.say(format!("Copied {}", plural(n, "message", "messages")));
    }

    fn select_all(&mut self) {
        self.sel = self.shown.iter().copied().collect();
        self.anchor = self.shown.first().copied();
        self.cursor = self.shown.last().copied();
    }

    fn save(&mut self) {
        let lines: Vec<String> = self.shown.iter().filter_map(|&id| self.row(id)).map(Row::line).collect();
        if lines.is_empty() {
            self.say(String::from("There are no messages to save"));
            return;
        }
        let desktop = format!("{}/Desktop", self.home.trim_end_matches('/'));
        let dir = if fs::metadata(&desktop).is_ok_and(|m| m.is_dir()) { desktop } else { self.home.trim_end_matches('/').to_string() };
        let c = self.local();
        let title = stem(&self.sources[self.current].title);
        let base = format!("{title} {:04}-{:02}-{:02} at {:02}.{:02}.{:02}", c.year, c.month, c.day, c.hour, c.minute, c.second);
        let mut path = format!("{dir}/{base}.log");
        let mut k = 2;
        while fs::metadata(&path).is_ok() {
            path = format!("{dir}/{base} {k}.log");
            k += 1;
        }
        let mut text = lines.join("\n");
        text.push('\n');
        match fs::write(&path, text) {
            Ok(()) => {
                println!("console: saved {} to {path}", plural(lines.len(), "message", "messages"));
                let shown = tilde(&path, &self.home);
                self.say(format!("Saved {} to {shown}", plural(lines.len(), "message", "messages")));
            }
            Err(e) => {
                println!("console: could not save {path}: {e}");
                self.say(format!("Could not save: {}", err_text(e)));
            }
        }
    }

    fn open_path(&mut self) {
        let raw = self.path.trim().to_string();
        if raw.is_empty() {
            return;
        }
        let path = expand(&raw, &self.home);
        if let Err(e) = fs::File::open(&path) {
            let why = err_text(e);
            println!("console: cannot open {path}: {why}");
            self.say(format!("Can't open {raw}: {why}"));
            return;
        }
        if fs::metadata(&path).is_ok_and(|m| m.is_dir()) {
            self.say(format!("{raw} is a folder, not a log"));
            return;
        }
        let i = match self.sources.iter().position(|s| s.path == path) {
            Some(i) => i,
            None => {
                self.sources.push(Source { title: base_name(&path).to_string(), path: path.clone(), group: Group::Opened, default: stem(&path) });
                self.sources.len() - 1
            }
        };
        self.path.clear();
        self.focus = Focus::Table;
        self.select(i);
    }

    fn due(&self) -> u64 {
        let mut at = self.next_scan;
        if !self.paused {
            at = at.min(self.next_poll);
        }
        if let Some((_, until)) = &self.note {
            at = at.min(*until);
        }
        at
    }

    fn wait_ms(&self) -> i64 {
        let now = monotonic_us();
        (self.due().saturating_sub(now) / 1000).clamp(10, 1000) as i64
    }

    fn tick(&mut self) -> bool {
        let now = monotonic_us();
        let mut changed = false;
        if now >= self.next_scan {
            self.next_scan = now + SCAN_US;
            changed |= self.read_desktop();
            changed |= self.scan();
        }
        if !self.paused && now >= self.next_poll {
            self.next_poll = now + POLL_US;
            changed |= self.poll();
        }
        if self.note.as_ref().is_some_and(|(_, until)| now >= *until) {
            self.note = None;
            changed = true;
        }
        changed
    }

    fn layout(&self, w: i32, h: i32, m: M) -> Layout {
        let side_w = m.p(SIDE).min(w * 2 / 5);
        let right_w = (w - side_w).max(1);
        let tool = Rect::new(side_w, 0, right_w, m.p(TOOL));
        let head = Rect::new(side_w, tool.bottom(), right_w, m.p(HEAD));
        let status = Rect::new(side_w, h - m.p(STATUS), right_w, m.p(STATUS));
        let room = status.y - head.bottom();
        let row = m.p(ROW).max(1);
        let detail_h = if room > m.p(DETAIL) * 3 { m.p(DETAIL) } else { 0 };
        let table_h = ((room - detail_h).max(0) / row) * row;
        let detail_h = if detail_h > 0 { room - table_h } else { 0 };
        let table = Rect::new(side_w, head.bottom(), right_w, if detail_h > 0 { table_h } else { room.max(0) });
        let detail = Rect::new(side_w, table.bottom(), right_w, detail_h);
        let x1 = side_w + m.p(DOT);
        let x2 = x1 + m.p(self.cols[0]);
        let x3 = x2 + m.p(self.cols[1]);
        let search = Rect::new(tool.right() - m.p(14.0) - m.p(SEARCH_W), tool.y + (tool.h - m.p(26.0)) / 2, m.p(SEARCH_W), m.p(26.0));
        let path = Rect::new(m.p(12.0), h - m.p(40.0), side_w - m.p(24.0), m.p(26.0));
        Layout { m, side: Rect::new(0, 0, side_w, h), tool, head, table, detail, status, path, search, row, x: [side_w, x1, x2, x3] }
    }

    fn max_scroll(&self) -> i32 {
        (self.shown.len() as i32 * self.view.0 - self.view.1).max(0)
    }

    fn scroll_by(&mut self, d: i32) {
        self.scroll = (self.scroll + d).clamp(0, self.max_scroll());
        self.follow = self.scroll >= self.max_scroll();
    }

    fn jump_latest(&mut self) {
        self.follow = true;
        self.scroll = self.max_scroll();
    }

    fn index_of(&self, id: u64) -> Option<usize> {
        self.shown.binary_search(&id).ok()
    }

    fn row_at(&self, l: &Layout, y: i32) -> Option<usize> {
        if y < l.table.y {
            return None;
        }
        let i = ((y - l.table.y + self.scroll) / l.row) as usize;
        (i < self.shown.len()).then_some(i)
    }

    fn select_range(&mut self, to: usize) {
        let from = self.anchor.and_then(|a| self.index_of(a)).unwrap_or(to);
        let (a, b) = (from.min(to), from.max(to));
        self.sel = self.shown[a..=b].iter().copied().collect();
        self.cursor = Some(self.shown[to]);
    }

    fn click_row(&mut self, i: usize, mods: u32) {
        let id = self.shown[i];
        if mods & SHIFT != 0 && self.anchor.is_some() {
            self.select_range(i);
        } else if mods & CMD != 0 {
            if !self.sel.remove(&id) {
                self.sel.insert(id);
            }
            self.anchor = Some(id);
            self.cursor = Some(id);
        } else {
            self.sel.clear();
            self.sel.insert(id);
            self.anchor = Some(id);
            self.cursor = Some(id);
        }
    }

    fn reveal(&mut self, i: usize) {
        let (rh, vh) = self.view;
        let top = i as i32 * rh;
        if top < self.scroll {
            self.scroll = top;
        } else if top + rh > self.scroll + vh {
            self.scroll = top + rh - vh;
        }
        self.scroll = self.scroll.clamp(0, self.max_scroll());
        self.follow = self.scroll >= self.max_scroll();
    }

    fn step(&mut self, by: i64, extend: bool) {
        let n = self.shown.len();
        if n == 0 {
            return;
        }
        let cur = self.cursor.and_then(|c| self.index_of(c));
        let next = match cur {
            Some(c) => (c as i64 + by).clamp(0, n as i64 - 1) as usize,
            None if by < 0 => n - 1,
            None => 0,
        };
        if extend && self.anchor.is_some() {
            self.select_range(next);
        } else {
            let id = self.shown[next];
            self.sel.clear();
            self.sel.insert(id);
            self.anchor = Some(id);
            self.cursor = Some(id);
        }
        self.reveal(next);
    }

    fn type_char(&mut self, c: char) {
        match self.focus {
            Focus::Path => self.path.push(c),
            Focus::Search | Focus::Table => {
                self.focus = Focus::Search;
                let mut q = self.query.clone();
                q.push(c);
                self.set_query(q);
            }
        }
    }

    fn command(&mut self, c: char) -> bool {
        match c {
            'f' => self.focus = Focus::Search,
            'o' => self.focus = Focus::Path,
            'k' => self.clear(),
            'p' => self.toggle_pause(),
            'r' => self.reload(),
            's' => self.save(),
            'c' => self.copy(),
            'a' => match self.focus {
                Focus::Table => self.select_all(),
                _ => return false,
            },
            'v' => {
                let text = clipboard();
                let first = text.lines().next().unwrap_or("").to_string();
                match self.focus {
                    Focus::Path => self.path.push_str(&first),
                    _ => {
                        self.focus = Focus::Search;
                        let q = format!("{}{first}", self.query);
                        self.set_query(q);
                    }
                }
            }
            _ => return false,
        }
        true
    }

    fn key(&mut self, key: Key, mods: u32) -> bool {
        if mods & CMD != 0 {
            return match key {
                Key::Char(c) => self.command(c.to_ascii_lowercase()),
                Key::Down | Key::End => {
                    self.jump_latest();
                    true
                }
                _ => false,
            };
        }
        let page = (self.view.1 / self.view.0.max(1)).max(1) as i64;
        match (self.focus, key) {
            (Focus::Search, Key::Back) => {
                let mut q = self.query.clone();
                q.pop();
                self.set_query(q);
            }
            (Focus::Search, Key::Esc) => {
                self.set_query(String::new());
                self.focus = Focus::Table;
            }
            (Focus::Search, Key::Enter | Key::Tab) => self.focus = Focus::Table,
            (Focus::Path, Key::Back) => {
                self.path.pop();
            }
            (Focus::Path, Key::Esc) => {
                self.path.clear();
                self.focus = Focus::Table;
            }
            (Focus::Path, Key::Enter) => self.open_path(),
            (Focus::Path, Key::Tab) => self.focus = Focus::Search,
            (_, Key::Char(c)) if !c.is_control() => self.type_char(c),
            (Focus::Table, Key::Up) => self.step(-1, mods & SHIFT != 0),
            (Focus::Table, Key::Down) => self.step(1, mods & SHIFT != 0),
            (Focus::Table, Key::PageUp) => self.scroll_by(-(page as i32) * self.view.0),
            (Focus::Table, Key::PageDown) => self.scroll_by(page as i32 * self.view.0),
            (Focus::Table, Key::Home) => {
                self.scroll = 0;
                self.follow = self.max_scroll() == 0;
            }
            (Focus::Table, Key::End) => self.jump_latest(),
            (Focus::Table, Key::Esc) => {
                if self.sel.is_empty() && !self.query.is_empty() {
                    self.set_query(String::new());
                }
                self.sel.clear();
            }
            (Focus::Table, Key::Tab) => self.focus = Focus::Search,
            _ => return false,
        }
        true
    }

    fn down(&mut self, l: &Layout, x: i32, y: i32, mods: u32) -> bool {
        let m = &l.m;
        if l.head.contains(x, y) {
            for k in 0..2 {
                if (x - l.x[k + 2]).abs() <= m.p(5.0) {
                    self.drag = Drag::Column(k, x, self.cols[k]);
                    return false;
                }
            }
            return false;
        }
        if l.table.contains(x, y) {
            self.focus = Focus::Table;
            match self.row_at(l, y) {
                Some(i) => {
                    self.click_row(i, mods);
                    self.drag = Drag::Select;
                }
                None => self.sel.clear(),
            }
            return true;
        }
        let Some(hit) = self.hits.iter().find(|(r, _)| r.contains(x, y)).map(|(_, h)| *h) else {
            let was = self.focus;
            self.focus = Focus::Table;
            return was != Focus::Table;
        };
        match hit {
            Hit::Source(i) => {
                self.focus = Focus::Table;
                if i != self.current {
                    self.select(i);
                }
            }
            Hit::Pause => self.toggle_pause(),
            Hit::Clear => self.clear(),
            Hit::Copy => self.copy(),
            Hit::Save => self.save(),
            Hit::Search => self.focus = Focus::Search,
            Hit::Unsearch => {
                self.set_query(String::new());
                self.focus = Focus::Search;
            }
            Hit::Path => self.focus = Focus::Path,
            Hit::Latest => self.jump_latest(),
        }
        true
    }

    fn moved(&mut self, l: &Layout, x: i32, y: i32) -> bool {
        match self.drag {
            Drag::Column(k, sx, w0) => {
                let m = &l.m;
                let avail = (l.table.w - m.p(DOT)) as f32 / m.s;
                let max = (avail - self.cols[1 - k] - MIN_MSG).max(MIN_COL);
                let w = (w0 + (x - sx) as f32 / m.s).clamp(MIN_COL, max);
                if (w - self.cols[k]).abs() < 0.01 {
                    return false;
                }
                self.cols[k] = w;
                true
            }
            Drag::Select => {
                if self.shown.is_empty() {
                    return false;
                }
                if y < l.table.y {
                    self.scroll_by(-l.row);
                } else if y >= l.table.bottom() {
                    self.scroll_by(l.row);
                }
                let yy = y.clamp(l.table.y, l.table.bottom() - 1);
                let i = self.row_at(l, yy).unwrap_or(self.shown.len() - 1);
                self.select_range(i);
                true
            }
            Drag::None => false,
        }
    }

    fn draw(&mut self, s: &mut Surface, l: &Layout) {
        let t = theme::get();
        s.fill(s.bounds(), t.content);
        self.view = (l.row, l.table.h);
        let mut hits = Vec::new();
        self.draw_sidebar(s, l, &mut hits);
        self.draw_toolbar(s, l, &mut hits);
        self.draw_table(s, l);
        self.draw_detail(s, l);
        self.draw_status(s, l, &mut hits);
        self.hits = hits;
        self.log_layout(l);
    }

    fn log_layout(&mut self, l: &Layout) {
        let at = |h: Hit, hits: &[(Rect, Hit)]| hits.iter().find(|(_, x)| *x == h).map_or(String::from("-"), |(r, _)| format!("{},{}", r.x + r.w / 2, r.y + r.h / 2));
        let mut text = format!(
            "pause {} clear {} copy {} save {} search {} path {} table {},{},{},{} row {} divider {},{}",
            at(Hit::Pause, &self.hits),
            at(Hit::Clear, &self.hits),
            at(Hit::Copy, &self.hits),
            at(Hit::Save, &self.hits),
            at(Hit::Search, &self.hits),
            at(Hit::Path, &self.hits),
            l.table.x,
            l.table.y,
            l.table.w,
            l.table.h,
            l.row,
            l.x[2],
            l.head.y + l.head.h / 2
        );
        for (r, h) in &self.hits {
            if let Hit::Source(i) = h {
                text.push_str(&format!(" | {} {},{}", self.sources[*i].title, r.x + r.w / 2, r.y + r.h / 2));
            }
        }
        if text != self.logged {
            println!("console: layout {text}");
            self.logged = text;
        }
    }

    fn draw_sidebar(&self, s: &mut Surface, l: &Layout, hits: &mut Vec<(Rect, Hit)>) {
        let t = theme::get();
        let m = &l.m;
        let r = l.side;
        s.fill(r, if self.focused { t.sidebar } else { t.sidebar_off });
        s.fill(Rect::new(r.right() - 1, 0, 1, r.h), t.divider);
        let clip = Rect::new(0, 0, r.w - 1, l.path.y - m.p(10.0));
        let mut y = m.p(12.0);
        for group in [Group::System, Group::Files, Group::Opened] {
            let items: Vec<usize> = (0..self.sources.len()).filter(|&i| self.sources[i].group == group).collect();
            if items.is_empty() && group != Group::Files {
                continue;
            }
            let heading = match group {
                Group::System => "System",
                Group::Files => "Log Files",
                Group::Opened => "Opened",
            };
            font::draw(s, m.p(18.0) as f32, y + m.p(12.0), Face::Bold, m.small, heading, t.dim, clip);
            y += m.p(20.0);
            if items.is_empty() {
                font::draw(s, m.p(18.0) as f32, y + m.p(14.0), Face::Regular, m.small, "No .log files yet", t.faint, clip);
                y += m.p(24.0);
            }
            for i in items {
                let src = &self.sources[i];
                let item = Rect::new(m.p(10.0), y, r.w - m.p(20.0), m.p(26.0));
                let on = i == self.current;
                if on {
                    s.rounded_in(item, m.f(6.0), if self.focused { theme::accent() } else { t.selection_off }, clip);
                }
                let strong = on && self.focused;
                let ink = if strong { WHITE } else { t.text };
                let icon = if strong { WHITE } else if group == Group::System { theme::accent() } else { t.dim };
                let cy = item.y + item.h / 2;
                if group == Group::System {
                    system_glyph(s, m, item.x + m.p(9.0), cy, icon);
                } else {
                    doc_glyph(s, m, item.x + m.p(9.0), cy, icon);
                }
                let tx = item.x + m.p(30.0);
                let cell = Rect::new(tx, item.y, item.right() - tx - m.p(8.0), item.h).intersect(&clip);
                draw_cell(s, m, cell, Face::Regular, m.font, &src.title, &[], ink, clip);
                if item.bottom() <= clip.bottom() {
                    hits.push((item, Hit::Source(i)));
                }
                y += item.h + m.p(2.0);
            }
            y += m.p(8.0);
        }
        let focused = self.focus == Focus::Path && self.focused;
        let p = l.path;
        font::draw(s, (p.x + m.p(6.0)) as f32, p.y - m.p(8.0), Face::Bold, m.small, "Open", t.dim, s.bounds());
        field(s, m, p, focused);
        doc_glyph(s, m, p.x + m.p(8.0), p.y + p.h / 2, t.dim);
        field_text(s, m, p, p.x + m.p(27.0), p.right() - m.p(8.0), &self.path, "Path to a log…", focused);
        hits.push((p, Hit::Path));
    }

    fn draw_toolbar(&self, s: &mut Surface, l: &Layout, hits: &mut Vec<(Rect, Hit)>) {
        let t = theme::get();
        let m = &l.m;
        let tool = l.tool;
        s.fill(tool, if self.focused { t.toolbar } else { t.toolbar_off });
        let sr = l.search;
        let searching = self.focus == Focus::Search && self.focused;
        field(s, m, sr, searching);
        magnifier(s, m, (sr.x + m.p(13.0)) as f32, (sr.y + sr.h / 2) as f32 - m.f(1.0), t.dim, t.field);
        let mut right = sr.right() - m.p(8.0);
        if !self.query.is_empty() {
            let cx = (sr.right() - m.p(13.0)) as f32;
            let cy = (sr.y + sr.h / 2) as f32;
            s.circle(cx, cy, m.f(6.5), t.faint);
            let k = m.f(2.6);
            s.line(cx - k, cy - k, cx + k, cy + k, m.f(1.4), t.field);
            s.line(cx + k, cy - k, cx - k, cy + k, m.f(1.4), t.field);
            let clear = Rect::new(sr.right() - m.p(24.0), sr.y, m.p(24.0), sr.h);
            hits.push((clear, Hit::Unsearch));
            right = clear.x;
        }
        field_text(s, m, sr, sr.x + m.p(25.0), right, &self.query, "Search", searching);
        hits.push((sr, Hit::Search));
        let bh = m.p(26.0);
        let by = tool.y + (tool.h - bh) / 2;
        let pause = if self.paused { ("Resume", Glyph::Play) } else { ("Pause", Glyph::Pause) };
        let buttons = [
            ("Save", Glyph::None, Hit::Save, !self.shown.is_empty()),
            ("Copy", Glyph::None, Hit::Copy, !self.sel.is_empty()),
            ("Clear", Glyph::None, Hit::Clear, !self.rows.is_empty()),
            (pause.0, pause.1, Hit::Pause, true),
        ];
        let mut x = sr.x - m.p(14.0);
        for (label, glyph, hit, enabled) in buttons {
            let w = button_w(m, label, glyph).max(m.p(58.0));
            let r = Rect::new(x - w, by, w, bh);
            button(s, m, r, label, glyph, enabled);
            hits.push((r, hit));
            x = r.x - m.p(8.0);
        }
        let src = &self.sources[self.current];
        let tx = tool.x + m.p(16.0);
        let width = x - tx - m.p(8.0);
        if width > m.p(30.0) {
            let clip = Rect::new(tx, tool.y, width, tool.h);
            draw_cell(s, m, Rect::new(tx, tool.y + m.p(7.0), width, m.p(20.0)), Face::Bold, m.f(13.5), &src.title, &[], t.text, clip);
            let sub = tilde(&src.path, &self.home);
            draw_cell(s, m, Rect::new(tx, tool.y + m.p(25.0), width, m.p(18.0)), Face::Regular, m.small, &sub, &[], t.dim, clip);
        }
    }

    fn draw_table(&mut self, s: &mut Surface, l: &Layout) {
        let t = theme::get();
        let m = &l.m;
        let head = l.head;
        s.fill(head, t.content);
        s.fill(Rect::new(head.x, head.y, head.w, 1), t.line);
        s.fill(Rect::new(head.x, head.bottom() - 1, head.w, 1), t.line);
        for (k, label) in ["Time", "Process", "Message"].iter().enumerate() {
            let x = l.x[k + 1];
            let w = if k == 2 { head.right() - x } else { l.x[k + 2] - x };
            draw_cell(s, m, Rect::new(x + m.p(8.0), head.y, w - m.p(14.0), head.h), Face::Bold, m.small, label, &[], t.dim, head);
            if k > 0 {
                s.fill(Rect::new(x - 1, head.y + m.p(5.0), 1, head.h - m.p(10.0)), t.divider);
            }
        }
        let table = l.table;
        if table.h <= 0 {
            return;
        }
        let rh = l.row;
        let n = self.shown.len();
        let max = (n as i32 * rh - table.h).max(0);
        if self.follow {
            self.scroll = max;
            self.unseen = 0;
        }
        self.scroll = self.scroll.clamp(0, max);
        let first = (self.scroll / rh) as usize;
        let off = self.scroll % rh;
        let size = m.f(TEXT);
        let strong_sel = self.focused && self.focus == Focus::Table;
        let q = self.query.clone();
        let visible = (table.h / rh + 2) as usize;
        for k in 0..visible {
            let i = first + k;
            let y = table.y - off + k as i32 * rh;
            if y >= table.bottom() {
                break;
            }
            let band = Rect::new(table.x, y, table.w, rh).intersect(&table);
            let Some(row) = self.shown.get(i).and_then(|&id| self.row(id)) else {
                s.fill(band, if i % 2 == 1 { t.stripe } else { t.content });
                continue;
            };
            let selected = self.sel.contains(&row.id);
            let bg = if selected {
                if strong_sel { theme::accent() } else { t.selection_off }
            } else if i % 2 == 1 {
                t.stripe
            } else {
                t.content
            };
            s.fill(band, bg);
            let white = selected && strong_sel;
            let tint = match row.level {
                Level::Error => Some((RED, if t.dark { rgb(255, 118, 108) } else { rgb(205, 30, 28) })),
                Level::Warn => Some((AMBER, if t.dark { rgb(255, 196, 80) } else { rgb(168, 98, 0) })),
                Level::Info => None,
            };
            if let Some((dot, _)) = tint {
                let cx = (l.x[0] + m.p(DOT) / 2 + m.p(2.0)) as f32;
                let cy = (y + rh / 2) as f32;
                if white {
                    s.circle_in(cx, cy, m.f(4.6), WHITE, table);
                }
                s.circle_in(cx, cy, m.f(3.6), dot, table);
            }
            let msg_color = if white { WHITE } else { tint.map_or(t.text, |(_, c)| c) };
            let time_color = if white { WHITE } else { t.dim };
            let proc_color = if white { WHITE } else { t.text };
            let cell = |k: usize| {
                let x = l.x[k + 1] + m.p(8.0);
                let right = if k == 2 { table.right() - m.p(10.0) } else { l.x[k + 2] - m.p(6.0) };
                Rect::new(x, y, right - x, rh)
            };
            draw_cell(s, m, cell(0), Face::Regular, size, &row.time, &[], time_color, table);
            let proc_marks = match row.proc_at {
                Some(at) => marks(&row.lower[at..at + row.process.len()], &q),
                None => marks(&row.process.to_ascii_lowercase(), &q),
            };
            draw_cell(s, m, cell(1), Face::Regular, size, &row.process, &proc_marks, proc_color, table);
            let msg_marks = marks(clip_chars(&row.lower[row.text_at..], DRAW_MAX), &q);
            draw_cell(s, m, cell(2), Face::Regular, size, row.text(), &msg_marks, msg_color, table);
        }
        if n == 0 {
            self.draw_empty(s, l);
        }
    }

    fn draw_empty(&self, s: &mut Surface, l: &Layout) {
        let t = theme::get();
        let m = &l.m;
        let table = l.table;
        let src = &self.sources[self.current];
        let (title, body) = if let Some(e) = &self.tail.error {
            if src.group == Group::System {
                (String::from("The system log is not available"), format!("Bramble keeps the kernel log in memory but does not publish it to apps yet. Console shows it as soon as {KERNEL_LOG} can be read."))
            } else {
                (format!("Can't read {}", src.title), format!("{e}."))
            }
        } else if !self.rows.is_empty() {
            (String::from("No matches"), format!("No messages contain “{}”.", self.query))
        } else if self.paused {
            (String::from("Paused"), String::from("Resume to see new messages as they are written."))
        } else {
            (String::from("No messages yet"), String::from("New lines appear here as they are written."))
        };
        let width = (table.w - m.p(80.0)).min(m.p(420.0));
        let lines = wrap(&body, Face::Regular, m.font, width);
        let lh = m.p(18.0);
        let total = m.p(24.0) + lines.len() as i32 * lh;
        let mut y = table.y + (table.h - total) / 2;
        let cx = table.x + table.w / 2;
        let clip = table;
        let tw = font::measure(Face::Bold, m.f(15.0), &title);
        font::draw(s, (cx - tw / 2) as f32, y + m.p(16.0), Face::Bold, m.f(15.0), &title, t.dim, clip);
        y += m.p(24.0);
        for line in lines {
            let w = font::measure(Face::Regular, m.font, &line);
            font::draw(s, (cx - w / 2) as f32, y + m.p(13.0), Face::Regular, m.font, &line, t.faint, clip);
            y += lh;
        }
    }

    fn draw_detail(&self, s: &mut Surface, l: &Layout) {
        let d = l.detail;
        if d.h <= 0 {
            return;
        }
        let t = theme::get();
        let m = &l.m;
        s.fill(d, t.window);
        s.fill(Rect::new(d.x, d.y, d.w, 1), t.divider);
        let pad = m.p(16.0);
        let rows: Vec<&Row> = self.sel.iter().filter_map(|&id| self.row(id)).collect();
        if rows.len() != 1 {
            let text = if rows.is_empty() { String::from("No message selected") } else { format!("{} selected", plural(rows.len(), "message", "messages")) };
            let w = font::measure(Face::Regular, m.font, &text);
            font::draw(s, (d.x + (d.w - w) / 2) as f32, d.y + d.h / 2 + m.p(5.0), Face::Regular, m.font, &text, t.faint, d);
            return;
        }
        let row = rows[0];
        let mut x = d.x + pad;
        let hy = d.y + m.p(20.0);
        if row.level != Level::Info {
            let (dot, word) = if row.level == Level::Error { (RED, "Error") } else { (AMBER, "Warning") };
            s.circle((x + m.p(4.0)) as f32, (hy - m.p(4.0)) as f32, m.f(4.0), dot);
            x += m.p(12.0);
            x = font::draw(s, x as f32, hy, Face::Bold, m.small, word, t.text, d) as i32 + m.p(10.0);
        }
        x = font::draw(s, x as f32, hy, Face::Bold, m.small, &row.process, t.text, d) as i32 + m.p(10.0);
        if !row.time.is_empty() {
            font::draw(s, x as f32, hy, Face::Regular, m.small, &row.time, t.dim, d);
        }
        let size = m.f(12.5);
        let width = d.w - 2 * pad;
        let lines = wrap(clip_chars(row.text(), 4000), Face::Regular, size, width);
        let lh = m.p(17.0);
        let room = ((d.bottom() - hy - m.p(6.0)) / lh).max(1) as usize;
        let mut y = hy + m.p(20.0);
        for (k, line) in lines.iter().enumerate().take(room) {
            let text = if k + 1 == room && lines.len() > room { format!("{}…", line.trim_end()) } else { line.clone() };
            font::draw(s, (d.x + pad) as f32, y, Face::Regular, size, &text, t.text, d);
            y += lh;
        }
    }

    fn draw_status(&self, s: &mut Surface, l: &Layout, hits: &mut Vec<(Rect, Hit)>) {
        let t = theme::get();
        let m = &l.m;
        let st = l.status;
        s.fill(st, t.window);
        s.fill(Rect::new(st.x, st.y, st.w, 1), t.line);
        let pad = m.p(14.0);
        let mut right = st.right() - pad;
        let base = baseline(st, Face::Regular, m.small);
        let cy = (st.y + st.h / 2) as f32;
        if self.tail.error.is_none() {
            if self.paused {
                let w = font::measure(Face::Regular, m.small, "Paused");
                font::draw(s, (right - w) as f32, base, Face::Regular, m.small, "Paused", t.dim, st);
                let gx = right - w - m.p(10.0);
                for dx in [-m.p(2.0), m.p(2.0)] {
                    s.fill(Rect::new(gx + dx - m.p(1.0), (cy - m.f(4.5)) as i32, m.p(2.0).max(1), m.p(9.0)), t.dim);
                }
                right = gx - m.p(12.0);
            } else if self.follow || self.max_scroll() == 0 {
                let w = font::measure(Face::Regular, m.small, "Following");
                font::draw(s, (right - w) as f32, base, Face::Regular, m.small, "Following", t.dim, st);
                s.circle((right - w - m.p(9.0)) as f32, cy, m.f(3.5), GREEN);
                right -= w + m.p(24.0);
            } else {
                let label = match self.unseen {
                    0 => String::from("Jump to Latest"),
                    n => format!("{} below", plural(n, "new message", "new messages")),
                };
                let label = label.as_str();
                let w = font::measure(Face::Regular, m.small, label) + m.p(30.0);
                let r = Rect::new(right - w, st.y + m.p(4.0), w, st.h - m.p(8.0));
                s.rounded(r, m.f(5.0), t.button);
                s.rounded_border(r, m.f(5.0), 1.0, t.button_border);
                font::draw(s, (r.x + m.p(8.0)) as f32, base, Face::Regular, m.small, label, t.text, st);
                ui_chevron_down(s, m, (r.right() - m.p(11.0)) as f32, cy, t.text);
                hits.push((r, Hit::Latest));
                right = r.x - m.p(12.0);
            }
        }
        let text = match &self.note {
            Some((n, _)) => n.clone(),
            None if self.tail.error.is_some() => String::from("Not available"),
            None => {
                let total = self.rows.len();
                let mut out = if self.query.is_empty() { plural(total, "message", "messages") } else { format!("{} of {} match", count(self.shown.len()), plural(total, "message", "messages")) };
                if self.errors > 0 {
                    out.push_str(&format!(" · {}", plural(self.errors, "error", "errors")));
                }
                if self.warnings > 0 {
                    out.push_str(&format!(" · {}", plural(self.warnings, "warning", "warnings")));
                }
                if self.sel.len() > 1 {
                    out.push_str(&format!(" · {} selected", count(self.sel.len())));
                }
                out
            }
        };
        let color = if self.note.is_some() { t.text } else { t.dim };
        draw_cell(s, m, Rect::new(st.x + pad, st.y, right - st.x - pad, st.h), Face::Regular, m.small, &text, &[], color, st);
    }
}

fn ui_chevron_down(s: &mut Surface, m: &M, cx: f32, cy: f32, color: u32) {
    let k = m.f(3.0);
    s.line(cx - k, cy - k * 0.5, cx, cy + k * 0.5, m.f(1.3), color);
    s.line(cx, cy + k * 0.5, cx + k, cy - k * 0.5, m.f(1.3), color);
}

fn menus(paused: bool) -> Vec<Menu> {
    vec![
        Menu::new("File", vec![MenuItem::key("Open…", 'o'), MenuItem::key("Save…", 's'), MenuItem::separator(), MenuItem::key("Reload", 'r')]),
        Menu::new("Edit", vec![MenuItem::key("Copy", 'c'), MenuItem::key("Select All", 'a'), MenuItem::separator(), MenuItem::key("Find", 'f')]),
        Menu::new(
            "View",
            vec![
                MenuItem::key(if paused { "Resume" } else { "Pause" }, 'p'),
                MenuItem::key("Clear", 'k'),
                MenuItem::separator(),
                MenuItem::new("Jump to Latest", MENU_LATEST),
            ],
        ),
    ]
}

fn draw(win: &mut Window, app: &mut App) {
    if win.screen.w <= 1 || win.screen.h <= 1 {
        return;
    }
    let m = M::scaled(win.scale);
    let l = app.layout(win.screen.w, win.screen.h, m);
    let mut s = Surface { w: win.screen.w, h: win.screen.h, px: std::mem::take(&mut win.screen.px) };
    app.draw(&mut s, &l);
    win.screen.px = s.px;
    win.present();
}

enum Step {
    Quit,
    Redraw(bool),
}

fn handle(win: &Window, app: &mut App, e: Event) -> Step {
    let m = M::scaled(win.scale);
    let l = app.layout(win.screen.w, win.screen.h, m);
    let redraw = match e {
        Event::Close => return Step::Quit,
        Event::Resize { .. } => true,
        Event::Focus(on) => {
            app.focused = on;
            if on {
                app.next_scan = 0;
            }
            true
        }
        Event::Down { x, y, mods, .. } => app.down(&l, x, y, mods),
        Event::Move { x, y, held: true } => app.moved(&l, x, y),
        Event::Up { .. } => {
            app.drag = Drag::None;
            false
        }
        Event::Wheel { x, y, dy } => {
            if l.table.contains(x, y) {
                app.scroll_by(-dy * 3 * l.row);
                true
            } else {
                false
            }
        }
        Event::Menu(MENU_LATEST) => {
            app.jump_latest();
            true
        }
        Event::Menu(_) => match e.shortcut() {
            Event::Key { key: Key::Char('w' | 'q'), mods } if mods & CMD != 0 => return Step::Quit,
            Event::Key { key, mods } => app.key(key, mods),
            _ => false,
        },
        Event::Key { key: Key::Char('w' | 'q'), mods } if mods & CMD != 0 => return Step::Quit,
        Event::Key { key, mods } => app.key(key, mods),
        _ => false,
    };
    Step::Redraw(redraw)
}

fn main() {
    if !load_fonts() {
        eprintln!("console: cannot load the system fonts");
        std::process::exit(1);
    }
    let mut win = match Window::open("Console", 900, 560) {
        Ok(w) => w,
        Err(e) => {
            eprintln!("console: cannot open a window ({e})");
            std::process::exit(1);
        }
    };
    win.set_style(SEAMLESS);
    let mut app = App::new();
    let mut paused = app.paused;
    win.set_menus(&menus(paused));
    println!("console: opened in window {}", win.id);
    draw(&mut win, &mut app);
    'run: while win.open {
        let mut redraw = false;
        let mut next = win.next(app.wait_ms());
        let mut n = 0;
        while let Some(e) = next {
            match handle(&win, &mut app, e) {
                Step::Quit => break 'run,
                Step::Redraw(r) => redraw |= r,
            }
            n += 1;
            next = if n < 64 { win.next(0) } else { None };
        }
        redraw |= app.tick();
        if app.paused != paused {
            paused = app.paused;
            win.set_menus(&menus(paused));
        }
        if redraw {
            draw(&mut win, &mut app);
        }
    }
    win.close();
}
