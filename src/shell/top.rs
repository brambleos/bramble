use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::fmt::Write as _;

use super::commands::{human, memory, opts, strftime, up_text, usage_error, Ctx, Out};
use super::{Poll, Want};
use crate::process::{self, Kind, Process};
use crate::{accounts, clock, console, print, println, timer};

const FIRST_US: u64 = 200_000;
const ESC_US: u64 = 30_000;
const MIN_DELAY_US: u64 = 50_000;
const SECOND: u64 = 1_000_000;

struct Row {
    p: Process,
    cpu: u64,
}

struct Sample {
    rows: Vec<Row>,
    cores: Vec<u64>,
    kernel0: u64,
    user: u64,
    system: u64,
}

struct Sampler {
    cpu: BTreeMap<u32, u64>,
    cores: Vec<u64>,
    at: u64,
}

impl Sampler {
    fn new() -> Self {
        let list = process::list();
        Self { cpu: list.iter().map(|p| (p.pid, p.cpu)).collect(), cores: process::busy_cores(), at: timer::now() }
    }

    fn take(&mut self) -> Sample {
        let now = timer::now();
        let span = now.saturating_sub(self.at).max(1);
        let per_mille = |d: u64| (d.saturating_mul(1000) / span).min(1000);
        let busy = process::busy_cores();
        let cores: Vec<u64> = busy.iter().enumerate().map(|(i, &b)| per_mille(b.saturating_sub(self.cores.get(i).copied().unwrap_or(b)))).collect();
        let (mut user, mut system) = (0u64, 0u64);
        let mut kernel0 = 0;
        let rows: Vec<Row> = process::list()
            .into_iter()
            .map(|p| {
                let d = p.cpu.saturating_sub(self.cpu.get(&p.pid).copied().unwrap_or(0));
                if p.kind == Kind::Kernel {
                    system += d;
                    kernel0 = per_mille(d);
                } else {
                    user += d;
                }
                Row { cpu: per_mille(d), p }
            })
            .collect();
        let total = span * cores.len().max(1) as u64;
        let user = (user.saturating_mul(1000) / total).min(1000);
        let system = (system.saturating_mul(1000) / total).min(1000 - user);
        self.cpu = rows.iter().map(|r| (r.p.pid, r.p.cpu)).collect();
        self.cores = busy;
        self.at = now;
        Sample { rows, cores, kernel0, user, system }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Sort {
    Cpu,
    Mem,
    Time,
    Pid,
}

impl Sort {
    fn next(self) -> Sort {
        match self {
            Sort::Cpu => Sort::Mem,
            Sort::Mem => Sort::Time,
            Sort::Time => Sort::Pid,
            Sort::Pid => Sort::Cpu,
        }
    }

    fn apply(self, rows: &mut [Row]) {
        match self {
            Sort::Cpu => rows.sort_by(|a, b| b.cpu.cmp(&a.cpu).then(b.p.cpu.cmp(&a.p.cpu)).then(a.p.pid.cmp(&b.p.pid))),
            Sort::Mem => rows.sort_by(|a, b| b.p.mem.cmp(&a.p.mem).then(a.p.pid.cmp(&b.p.pid))),
            Sort::Time => rows.sort_by(|a, b| b.p.cpu.cmp(&a.p.cpu).then(a.p.pid.cmp(&b.p.pid))),
            Sort::Pid => rows.sort_by_key(|r| r.p.pid),
        }
    }
}

enum Key {
    Char(u8),
    Up,
    Down,
    PageUp,
    PageDown,
    Home,
    End,
    F(u8),
}

enum Wait {
    Timeout,
    Quit,
    Key(Key),
}

fn wait_key(ctx: &mut Ctx, until: u64) -> Wait {
    loop {
        match (ctx.tick)(Some(until), Want::Byte) {
            Poll::Byte(0x1b) => return escape(ctx),
            Poll::Byte(b) => return Wait::Key(Key::Char(b)),
            Poll::Interrupt | Poll::Hangup => return Wait::Quit,
            Poll::Idle if timer::now() >= until => return Wait::Timeout,
            Poll::Idle => {}
        }
    }
}

fn escape(ctx: &mut Ctx) -> Wait {
    let until = timer::deadline_us(ESC_US);
    let mut seq = Vec::new();
    while seq.len() < 6 {
        match (ctx.tick)(Some(until), Want::Byte) {
            Poll::Byte(b) => {
                seq.push(b);
                if seq.len() > 1 && (b.is_ascii_alphabetic() || b == b'~') {
                    break;
                }
            }
            Poll::Interrupt | Poll::Hangup => return Wait::Quit,
            Poll::Idle if timer::now() >= until => break,
            Poll::Idle => {}
        }
    }
    let key = match seq.as_slice() {
        b"[A" | b"OA" => Key::Up,
        b"[B" | b"OB" => Key::Down,
        b"[5~" => Key::PageUp,
        b"[6~" => Key::PageDown,
        b"[H" | b"OH" | b"[1~" => Key::Home,
        b"[F" | b"OF" | b"[4~" => Key::End,
        b"OP" | b"[11~" => Key::F(1),
        b"[17~" => Key::F(6),
        b"[21~" => Key::F(10),
        [] => Key::Char(0x1b),
        _ => Key::Char(0),
    };
    Wait::Key(key)
}

fn names() -> Vec<(u32, &'static str)> {
    let mut v: Vec<(u32, &'static str)> = accounts::list().iter().map(|a| (a.uid, a.name)).collect();
    if !v.iter().any(|(u, _)| *u == accounts::NOBODY_UID) {
        v.push((accounts::NOBODY_UID, "nobody"));
    }
    v
}

fn user_of(uid: u32, names: &[(u32, &'static str)]) -> String {
    names.iter().find(|(u, _)| *u == uid).map_or_else(|| uid.to_string(), |(_, n)| n.to_string())
}

fn uid_named(name: &str) -> Option<u32> {
    names().iter().find(|(_, n)| *n == name).map(|(u, _)| *u).or_else(|| name.parse().ok())
}

fn time_plus(ticks: u64) -> String {
    let cs = timer::ticks_to_us(ticks) / 10_000;
    format!("{}:{:02}.{:02}", cs / 6000, cs / 100 % 60, cs % 100)
}

fn hms(ticks: u64) -> String {
    let s = timer::ticks_to_us(ticks) / SECOND;
    format!("{:02}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
}

fn tenths(per_mille: u64) -> String {
    format!("{}.{}", per_mille / 10, per_mille % 10)
}

fn load_text() -> String {
    let l = process::load();
    format!("{}.{:02}, {}.{:02}, {}.{:02}", l[0] / 100, l[0] % 100, l[1] / 100, l[1] % 100, l[2] / 100, l[2] % 100)
}

pub fn users() -> usize {
    let mut uids: Vec<u32> = process::list().iter().filter(|p| p.kind == Kind::Shell).map(|p| p.uid).collect();
    uids.sort_unstable();
    uids.dedup();
    uids.len()
}

pub fn uptime_line(ctx: &Ctx) -> String {
    let secs = timer::ticks_to_us(timer::now().saturating_sub(ctx.info.boot)) / SECOND;
    let n = users();
    format!(" {} up {},  {n} user{},  load average: {}", strftime("%T", clock::now()), up_text(secs, false), if n == 1 { "" } else { "s" }, load_text())
}

fn tty_of(p: &Process) -> &'static str {
    match p.kind {
        Kind::Shell | Kind::App => "tty1",
        _ => "?",
    }
}

fn descends(p: &Process, from: u32, all: &[Process]) -> bool {
    let mut at = p.pid;
    for _ in 0..all.len() + 1 {
        if at == from {
            return true;
        }
        match all.iter().find(|q| q.pid == at) {
            Some(q) if q.ppid != 0 => at = q.ppid,
            _ => return false,
        }
    }
    false
}

pub fn ps(ctx: &mut Ctx, a: &[String], _: Option<&[u8]>, out: &mut Out) -> i32 {
    let (mut all, mut full, mut bsd_user) = (false, false, false);
    for w in a {
        match w.strip_prefix('-') {
            Some(flags) if !flags.is_empty() => {
                for c in flags.chars() {
                    match c {
                        'e' | 'A' => all = true,
                        'f' => full = true,
                        _ => {
                            usage_error("ps", &format!("unknown option -- '{c}'"));
                            return 1;
                        }
                    }
                }
            }
            _ => {
                for c in w.chars() {
                    match c {
                        'a' | 'x' => all = true,
                        'u' => bsd_user = true,
                        _ => {
                            usage_error("ps", &format!("unknown option '{c}'"));
                            return 1;
                        }
                    }
                }
            }
        }
    }
    let list = process::list();
    let names = names();
    let now = timer::now();
    let (total, ..) = memory(ctx);
    let mut text = String::new();
    let shown: Vec<&Process> = list.iter().filter(|p| all || (ctx.pid != 0 && descends(p, ctx.pid, &list))).collect();
    if bsd_user {
        let _ = writeln!(text, "USER         PID %CPU %MEM    VSZ   RSS TTY      STAT START   TIME COMMAND");
        for p in shown {
            let life = now.saturating_sub(p.started).max(1);
            let kib = p.mem >> 10;
            let _ = writeln!(
                text,
                "{:<10}{:>5} {:>4} {:>4} {:>6} {:>5} {:<8} {:<4} {:>5} {:>6} {}",
                user_of(p.uid, &names),
                p.pid,
                tenths((p.cpu * 1000 / life).min(1000)),
                tenths((p.mem * 1000).checked_div(total).unwrap_or(0)),
                kib,
                kib,
                tty_of(p),
                p.state(),
                strftime("%H:%M", clock::now().saturating_sub(timer::ticks_to_us(now.saturating_sub(p.started)) / SECOND)),
                {
                    let s = timer::ticks_to_us(p.cpu) / SECOND;
                    format!("{}:{:02}", s / 60, s % 60)
                },
                p.name
            );
        }
    } else if full {
        let _ = writeln!(text, "UID          PID    PPID  C STIME TTY          TIME CMD");
        for p in shown {
            let life = now.saturating_sub(p.started).max(1);
            let _ = writeln!(
                text,
                "{:<8} {:>7} {:>7} {:>2} {:<5} {:<8} {:>8} {}",
                user_of(p.uid, &names),
                p.pid,
                p.ppid,
                (p.cpu * 100 / life).min(99),
                strftime("%H:%M", clock::now().saturating_sub(timer::ticks_to_us(now.saturating_sub(p.started)) / SECOND)),
                tty_of(p),
                hms(p.cpu),
                p.name
            );
        }
    } else {
        let _ = writeln!(text, "    PID TTY          TIME CMD");
        for p in shown {
            let _ = writeln!(text, "{:>7} {:<8} {:>8} {}", p.pid, tty_of(p), hms(p.cpu), p.name);
        }
    }
    ctx.emit(out, text.as_bytes());
    0
}

fn delay_us(text: &str) -> Option<u64> {
    let (whole, frac) = text.split_once('.').unwrap_or((text, ""));
    if whole.is_empty() && frac.is_empty() || !whole.bytes().chain(frac.bytes()).all(|b| b.is_ascii_digit()) {
        return None;
    }
    let mut us = if whole.is_empty() { 0 } else { whole.parse::<u64>().ok()?.checked_mul(SECOND)? };
    let mut scale = SECOND / 10;
    for b in frac.bytes().take(6) {
        us += (b - b'0') as u64 * scale;
        scale /= 10;
    }
    Some(us.max(MIN_DELAY_US))
}

struct Screen {
    ansi: bool,
    first: bool,
}

impl Screen {
    fn new() -> Self {
        let ansi = console::ansi();
        if ansi {
            print!("\x1b[?1049h\x1b[?25l");
        }
        Self { ansi, first: true }
    }

    fn show(&mut self, lines: &[String]) {
        let mut text = String::new();
        if self.ansi {
            text.push_str("\x1b[H");
            for (i, l) in lines.iter().enumerate() {
                text.push_str(l);
                text.push_str("\x1b[K");
                if i + 1 < lines.len() {
                    text.push('\n');
                }
            }
            text.push_str("\x1b[J");
        } else {
            console::clear();
            for l in lines {
                text.push_str(l);
                text.push('\n');
            }
        }
        print!("{text}");
        self.first = false;
    }
}

impl Drop for Screen {
    fn drop(&mut self) {
        if self.ansi {
            print!("\x1b[0m\x1b[?25h\x1b[?1049l");
        }
    }
}

fn size() -> (usize, usize) {
    console::screen_size().map_or((80, 24), |(c, r)| (c.max(40), r.max(10)))
}

fn clip(line: &str, cols: usize) -> String {
    line.chars().take(cols).collect()
}

struct TopView {
    sort: Sort,
    per_core: bool,
    uid: Option<u32>,
}

fn top_lines(ctx: &Ctx, s: &mut Sample, v: &TopView, rows: Option<usize>, cols: usize) -> Vec<String> {
    let names = names();
    let (total, used, free, files) = memory(ctx);
    let mut out = Vec::new();
    out.push(format!("top -{}", uptime_line(ctx)));
    let count = |c: char| s.rows.iter().filter(|r| r.p.state() == c).count();
    out.push(format!(
        "Tasks: {:>3} total, {:>3} running, {:>3} sleeping, {:>3} stopped, {:>3} zombie",
        s.rows.len(),
        count('R'),
        count('S'),
        count('T'),
        count('Z')
    ));
    if v.per_core {
        for (i, c) in s.cores.iter().enumerate() {
            out.push(format!("%Cpu{:<3}: {:>5} busy, {:>5} id", i, tenths(*c), tenths(1000 - c)));
        }
    } else {
        out.push(format!(
            "%Cpu(s): {:>4} us, {:>4} sy,  0.0 ni, {:>4} id,  0.0 wa,  0.0 hi,  0.0 si,  0.0 st",
            tenths(s.user),
            tenths(s.system),
            tenths(1000 - s.user - s.system)
        ));
    }
    let mib = |b: u64| format!("{}.{}", b >> 20, ((b & 0xFFFFF) * 10) >> 20);
    out.push(format!("MiB Mem : {:>8} total, {:>8} free, {:>8} used, {:>8} buff/cache", mib(total), mib(free), mib(used), mib(files)));
    let (swap_total, swap_free) = crate::swap::totals();
    out.push(format!("MiB Swap: {:>8} total, {:>8} free, {:>8} used. {:>8} avail Mem", mib(swap_total), mib(swap_free), mib(swap_total - swap_free), mib(free)));
    out.push(String::new());
    out.push(format!("{:>7} {:<9}{:>3} {:>3} {:>7} {:>7} {:>6} S {:>5} {:>5} {:>9} COMMAND", "PID", "USER", "PR", "NI", "VIRT", "RES", "SHR", "%CPU", "%MEM", "TIME+"));
    v.sort.apply(&mut s.rows);
    let room = rows.map(|r| r.saturating_sub(out.len()));
    for r in s.rows.iter().filter(|r| v.uid.is_none_or(|u| r.p.uid == u)).take(room.unwrap_or(usize::MAX)) {
        let kib = r.p.mem >> 10;
        out.push(format!(
            "{:>7} {:<9}{:>3} {:>3} {:>7} {:>7} {:>6} {} {:>5} {:>5} {:>9} {}",
            r.p.pid,
            clip(&user_of(r.p.uid, &names), 8),
            20,
            0,
            kib,
            kib,
            0,
            r.p.state(),
            tenths(r.cpu),
            tenths((r.p.mem * 1000).checked_div(total).unwrap_or(0)),
            time_plus(r.p.cpu),
            r.p.name
        ));
    }
    if rows.is_some() {
        for l in out.iter_mut() {
            *l = clip(l, cols);
        }
    }
    out
}

pub fn top(ctx: &mut Ctx, a: &[String], _: Option<&[u8]>, out: &mut Out) -> i32 {
    let Some(o) = opts("top", a, "b1", "ndu") else { return 1 };
    if let Some(extra) = o.ops.first() {
        usage_error("top", &format!("unknown argument '{extra}'"));
        return 1;
    }
    let delay = match o.get('d') {
        None => 3 * SECOND,
        Some(d) => match delay_us(d) {
            Some(us) => us,
            None => {
                println!("top: bad delay interval '{d}'");
                return 1;
            }
        },
    };
    let count = match o.get('n').map(str::parse::<u64>) {
        None => None,
        Some(Ok(n)) if n > 0 => Some(n),
        Some(_) => {
            println!("top: bad iterations argument '{}'", o.get('n').unwrap_or(""));
            return 1;
        }
    };
    let uid = match o.get('u') {
        None => None,
        Some(u) => match uid_named(u) {
            Some(id) => Some(id),
            None => {
                println!("top: Invalid user");
                return 1;
            }
        },
    };
    let mut view = TopView { sort: Sort::Cpu, per_core: o.has('1'), uid };
    let mut sampler = Sampler::new();
    let batch = o.has('b') || matches!(out, Out::Buffer(_));
    if batch {
        ctx.sleep_until(timer::deadline_us(FIRST_US.min(delay)));
        let mut shown = 0;
        loop {
            let mut s = sampler.take();
            let mut text = top_lines(ctx, &mut s, &view, None, usize::MAX).join("\n");
            text.push_str("\n\n");
            if !ctx.emit(out, text.as_bytes()) {
                break;
            }
            shown += 1;
            if count.is_some_and(|n| shown >= n) {
                break;
            }
            ctx.sleep_until(timer::deadline_us(delay));
            if ctx.interrupted {
                break;
            }
        }
        return ctx.end(0);
    }
    let mut screen = Screen::new();
    let mut until = timer::deadline_us(FIRST_US.min(delay));
    let mut shown = 0;
    let mut s = None;
    loop {
        match wait_key(ctx, until) {
            Wait::Quit => break,
            Wait::Key(Key::Char(b'q' | b'Q')) => break,
            Wait::Key(Key::Char(b'P')) => view.sort = Sort::Cpu,
            Wait::Key(Key::Char(b'M')) => view.sort = Sort::Mem,
            Wait::Key(Key::Char(b'T')) => view.sort = Sort::Time,
            Wait::Key(Key::Char(b'N')) => view.sort = Sort::Pid,
            Wait::Key(Key::Char(b'1')) => view.per_core = !view.per_core,
            Wait::Key(Key::Char(b' ')) => until = timer::now(),
            Wait::Key(_) => {}
            Wait::Timeout => {
                s = Some(sampler.take());
                shown += 1;
                until = timer::deadline_us(delay);
            }
        }
        if let Some(sample) = s.as_mut() {
            let (cols, rows) = size();
            screen.show(&top_lines(ctx, sample, &view, Some(rows), cols));
            if count.is_some_and(|n| shown >= n) {
                break;
            }
        }
    }
    drop(screen);
    0
}

const GREEN: &str = "\x1b[32m";
const RED: &str = "\x1b[31m";
const BLUE: &str = "\x1b[34m";
const CYAN: &str = "\x1b[36m";
const BOLD: &str = "\x1b[1m";
const DIM: &str = "\x1b[90m";
const RESET: &str = "\x1b[0m";
const HEADER: &str = "\x1b[30;42m";
const SELECTED: &str = "\x1b[30;46m";
const KEY: &str = "\x1b[0m";
const LABEL: &str = "\x1b[30;46m";

struct Paint {
    on: bool,
}

impl Paint {
    fn c(&self, code: &'static str) -> &'static str {
        if self.on { code } else { "" }
    }
}

fn meter(p: &Paint, label: &str, width: usize, parts: &[(u64, &'static str)], text: &str) -> String {
    let inner = width.saturating_sub(label.len() + 2).max(1);
    let fill_room = inner.saturating_sub(text.len());
    let mut bar = String::new();
    let mut used = 0;
    for &(per_mille, colour) in parts {
        let n = ((per_mille as usize * inner).div_ceil(1000)).min(fill_room.saturating_sub(used));
        if n > 0 {
            bar.push_str(p.c(colour));
            bar.extend(core::iter::repeat_n('|', n));
            used += n;
        }
    }
    let pad = inner.saturating_sub(used + text.len());
    format!(
        "{}{label}{}[{bar}{}{}{DIMTEXT}{text}{}]",
        p.c(CYAN),
        p.c(BOLD),
        p.c(RESET),
        " ".repeat(pad),
        p.c(RESET),
        DIMTEXT = p.c(DIM)
    )
}

fn visible(s: &str) -> usize {
    let mut n = 0;
    let mut esc = false;
    for c in s.chars() {
        if esc {
            if c.is_ascii_alphabetic() {
                esc = false;
            }
        } else if c == '\x1b' {
            esc = true;
        } else {
            n += 1;
        }
    }
    n
}

fn pad_to(s: &str, width: usize) -> String {
    let mut out = String::from(s);
    out.extend(core::iter::repeat_n(' ', width.saturating_sub(visible(s))));
    out
}

struct HtopView {
    sort: Sort,
    selected: usize,
    top: usize,
    uid: Option<u32>,
}

fn htop_lines(ctx: &Ctx, s: &mut Sample, v: &mut HtopView, p: &Paint, cols: usize, rows: usize) -> Vec<String> {
    let names = names();
    let (total, used, _, files) = memory(ctx);
    let half = cols / 2;
    let n = s.cores.len().max(1);
    let per_side = if n > 1 { n.div_ceil(2) } else { 1 };
    let mut left = Vec::new();
    let mut right = Vec::new();
    for (i, &c) in s.cores.iter().enumerate() {
        let kernel = if i == 0 { s.kernel0.min(c) } else { 0 };
        let m = meter(p, &format!("{i:>4}"), half - 1, &[(c - kernel, GREEN), (kernel, RED)], &format!("{}%", tenths(c)));
        if n > 1 && i >= per_side { right.push(m) } else { left.push(m) }
    }
    let pm = |b: u64| (b * 1000).checked_div(total).unwrap_or(0).min(1000);
    let mem_text = format!("{}/{}", human(used), human(total));
    left.push(meter(p, " Mem", half - 1, &[(pm(used), GREEN), (pm(files), BLUE)], &mem_text));
    left.push(meter(p, " Swp", half - 1, &[], "0K/0K"));
    let running = s.rows.iter().filter(|r| r.p.state() == 'R').count();
    let secs = timer::ticks_to_us(timer::now().saturating_sub(ctx.info.boot)) / SECOND;
    let l = process::load();
    let info = [
        format!("{}Tasks: {}{}{}, {}{}{} running", p.c(CYAN), p.c(BOLD), s.rows.len(), p.c(RESET), p.c(GREEN), running, p.c(RESET)),
        format!("{}Load average: {}{}.{:02} {}.{:02} {}.{:02}{}", p.c(CYAN), p.c(BOLD), l[0] / 100, l[0] % 100, l[1] / 100, l[1] % 100, l[2] / 100, l[2] % 100, p.c(RESET)),
        format!("{}Uptime: {}{:02}:{:02}:{:02}{}", p.c(CYAN), p.c(BOLD), secs / 3600, secs / 60 % 60, secs % 60, p.c(RESET)),
    ];
    right.extend(info);
    let mut out = Vec::new();
    for i in 0..left.len().max(right.len()) {
        let l = left.get(i).map_or_else(|| " ".repeat(half), |l| pad_to(l, half));
        out.push(format!("{l}{}", right.get(i).map_or("", String::as_str)));
    }
    out.push(String::new());
    let header = format!("{:>7} {:<9}{:>3} {:>3} {:>6} {:>6} {:>6} S {:>5} {:>5} {:>9}  Command", "PID", "USER", "PRI", "NI", "VIRT", "RES", "SHR", "CPU%", "MEM%", "TIME+");
    out.push(format!("{}{}{}", p.c(HEADER), pad_to(&clip(&header, cols), cols), p.c(RESET)));
    v.sort.apply(&mut s.rows);
    let shown: Vec<&Row> = s.rows.iter().filter(|r| v.uid.is_none_or(|u| r.p.uid == u)).collect();
    let room = rows.saturating_sub(out.len() + 1).max(1);
    v.selected = v.selected.min(shown.len().saturating_sub(1));
    if v.selected < v.top {
        v.top = v.selected;
    } else if v.selected >= v.top + room {
        v.top = v.selected + 1 - room;
    }
    for (i, r) in shown.iter().enumerate().skip(v.top).take(room) {
        let kib = |b: u64| {
            let k = b >> 10;
            if k >= 100_000 { format!("{}M", k >> 10) } else { k.to_string() }
        };
        let state = r.p.state();
        let line = format!(
            "{:>7} {:<9}{:>3} {:>3} {:>6} {:>6} {:>6} {} {:>5} {:>5} {:>9}  {}",
            r.p.pid,
            clip(&user_of(r.p.uid, &names), 8),
            20,
            0,
            kib(r.p.mem),
            kib(r.p.mem),
            0,
            state,
            tenths(r.cpu),
            tenths(pm(r.p.mem)),
            time_plus(r.p.cpu),
            r.p.name
        );
        let line = clip(&line, cols);
        if i == v.selected {
            out.push(format!("{}{}{}", p.c(SELECTED), pad_to(&line, cols), p.c(RESET)));
        } else if r.p.kind == Kind::Kernel {
            out.push(format!("{}{line}{}", p.c(RED), p.c(RESET)));
        } else if state == 'R' {
            out.push(format!("{}{line}{}", p.c(GREEN), p.c(RESET)));
        } else {
            out.push(line);
        }
    }
    while out.len() + 1 < rows {
        out.push(String::new());
    }
    let sort = match v.sort {
        Sort::Cpu => "CPU%",
        Sort::Mem => "MEM%",
        Sort::Time => "TIME",
        Sort::Pid => "PID",
    };
    let keys = [("F6", "SortBy"), ("P", "CPU%"), ("M", "MEM%"), ("T", "Time"), ("F10", "Quit")];
    let mut footer = String::new();
    for (k, label) in keys {
        let _ = write!(footer, "{}{k}{}{label:<7}", p.c(KEY), p.c(LABEL));
    }
    let _ = write!(footer, "{} sorted by {sort}", p.c(RESET));
    out.push(footer);
    out
}

pub fn htop(ctx: &mut Ctx, a: &[String], _: Option<&[u8]>, out: &mut Out) -> i32 {
    let Some(o) = opts("htop", a, "C", "du") else { return 1 };
    if let Some(extra) = o.ops.first() {
        usage_error("htop", &format!("unknown argument '{extra}'"));
        return 1;
    }
    if matches!(out, Out::Buffer(_)) {
        println!("htop: this program needs a terminal; use top -b to print the process list");
        return 1;
    }
    let delay = match o.get('d').map(str::parse::<u64>) {
        None => 15 * SECOND / 10,
        Some(Ok(t)) if t > 0 => (t * SECOND / 10).max(MIN_DELAY_US),
        Some(_) => {
            println!("htop: invalid delay value '{}'", o.get('d').unwrap_or(""));
            return 1;
        }
    };
    let uid = match o.get('u') {
        None => None,
        Some(u) => match uid_named(u) {
            Some(id) => Some(id),
            None => {
                println!("htop: invalid user '{u}'");
                return 1;
            }
        },
    };
    let mut screen = Screen::new();
    let paint = Paint { on: screen.ansi && !o.has('C') };
    let mut view = HtopView { sort: Sort::Cpu, selected: 0, top: 0, uid };
    let mut sampler = Sampler::new();
    let mut until = timer::deadline_us(FIRST_US.min(delay));
    let mut s = None;
    loop {
        let (cols, rows) = size();
        let page = rows.saturating_sub(10).max(1);
        match wait_key(ctx, until) {
            Wait::Quit => break,
            Wait::Key(Key::Char(b'q' | b'Q') | Key::F(10)) => break,
            Wait::Key(Key::Char(b'P')) => view.sort = Sort::Cpu,
            Wait::Key(Key::Char(b'M')) => view.sort = Sort::Mem,
            Wait::Key(Key::Char(b'T')) => view.sort = Sort::Time,
            Wait::Key(Key::Char(b'N')) => view.sort = Sort::Pid,
            Wait::Key(Key::F(6) | Key::Char(b'>' | b'.')) => view.sort = view.sort.next(),
            Wait::Key(Key::Up | Key::Char(b'k')) => view.selected = view.selected.saturating_sub(1),
            Wait::Key(Key::Down | Key::Char(b'j')) => view.selected += 1,
            Wait::Key(Key::PageUp) => view.selected = view.selected.saturating_sub(page),
            Wait::Key(Key::PageDown) => view.selected += page,
            Wait::Key(Key::Home) => view.selected = 0,
            Wait::Key(Key::End) => view.selected = usize::MAX / 2,
            Wait::Key(_) => {}
            Wait::Timeout => {
                s = Some(sampler.take());
                until = timer::deadline_us(delay);
            }
        }
        if let Some(sample) = s.as_mut() {
            let lines = htop_lines(ctx, sample, &mut view, &paint, cols, rows);
            screen.show(&lines);
        }
    }
    drop(screen);
    0
}
