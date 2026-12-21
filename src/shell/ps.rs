// ps: the process list.
//
// `ps`, `ps aux` and `ps -ef` have the layout they always had here (and on Linux).
// Everything else (-o, -O, -j, -l, -v and the choice of columns) is one table of
// columns with the names, the order and the widths the Mac's ps has, so a script
// that picks its columns by number or by name finds them.
//
// `command` and `args` are the whole command line; `comm`, `ucomm`, plain `ps`,
// `ps -e` and -c show the name alone. Columns for what this system does not keep
// (paging counts, limits, kernel addresses) hold a 0 or a dash.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::cmp::Reverse;
use core::fmt::Write as _;

use super::commands::{Ctx, Out, memory, strftime};
use super::procps::{Word, Words, gid_named, gid_of, line_of, tty_named, tty_of, uid_named, values};
use super::top::{hms, names, tenths, time_plus, user_of};
use crate::process::{self, Process};
use crate::{clock, console, println, timer};

const SECOND: u64 = 1_000_000;

/// Where a column gets its text from.
#[derive(Clone, Copy, PartialEq)]
enum From {
    Pid,
    Ppid,
    Pgid,
    Sess,
    Uid,
    User,
    Gid,
    State,
    Cpu,
    CpuInt,
    Mem,
    Kib,
    Time,
    Etime,
    Lstart,
    Start,
    Stime,
    Tty,
    Line,
    Name,
    Tag,
    Alive,
    Fixed(&'static str),
}

/// Keyword, header, least width, whether the numbers stand to the right.
type Column = (&'static str, &'static str, usize, bool, From);

const COLUMNS: &[Column] = &[
    ("%cpu", "%CPU", 5, true, From::Cpu),
    ("%mem", "%MEM", 4, true, From::Mem),
    ("args", "ARGS", 0, false, From::Line),
    ("comm", "COMM", 0, false, From::Name),
    ("command", "COMMAND", 0, false, From::Line),
    ("cpu", "CPU", 3, true, From::CpuInt),
    ("cputime", "TIME", 9, true, From::Time),
    ("etime", "ELAPSED", 11, true, From::Etime),
    ("f", "F", 8, true, From::Fixed("0")),
    ("flags", "F", 8, true, From::Fixed("0")),
    ("gid", "GID", 5, true, From::Gid),
    ("jobc", "JOBC", 4, true, From::Fixed("0")),
    ("lim", "LIM", 5, true, From::Fixed("-")),
    ("logname", "LOGIN", 0, false, From::User),
    ("lstart", "STARTED", 28, false, From::Lstart),
    ("ni", "NI", 2, true, From::Fixed("0")),
    ("nice", "NI", 2, true, From::Fixed("0")),
    ("paddr", "PADDR", 16, true, From::Fixed("0")),
    ("pagein", "PAGEIN", 6, true, From::Fixed("0")),
    ("pcpu", "%CPU", 5, true, From::Cpu),
    ("pgid", "PGID", 5, true, From::Pgid),
    ("pid", "PID", 5, true, From::Pid),
    ("pmem", "%MEM", 4, true, From::Mem),
    ("ppid", "PPID", 5, true, From::Ppid),
    ("pri", "PRI", 3, true, From::Fixed("20")),
    ("re", "RE", 3, true, From::Alive),
    ("rgid", "RGID", 5, true, From::Gid),
    ("rss", "RSS", 6, true, From::Kib),
    ("ruid", "RUID", 5, true, From::Uid),
    ("ruser", "RUSER", 0, false, From::User),
    ("sess", "SESS", 6, true, From::Sess),
    ("sl", "SL", 3, true, From::Fixed("0")),
    ("start", "STARTED", 7, false, From::Start),
    ("stat", "STAT", 4, false, From::State),
    ("state", "STAT", 4, false, From::State),
    ("svgid", "SVGID", 5, true, From::Gid),
    ("svuid", "SVUID", 5, true, From::Uid),
    ("time", "TIME", 9, true, From::Time),
    ("tsiz", "TSIZ", 8, true, From::Fixed("0")),
    ("tt", "TT", 4, true, From::Tty),
    ("tty", "TTY", 8, false, From::Tty),
    ("ucomm", "UCOMM", 0, false, From::Name),
    ("uid", "UID", 5, true, From::Uid),
    ("user", "USER", 0, false, From::User),
    ("vsize", "VSZ", 8, true, From::Kib),
    ("vsz", "VSZ", 8, true, From::Kib),
    ("wchan", "WCHAN", 6, false, From::Fixed("-")),
];

/// The columns of the ready-made layouts that a keyword writes another way there.
const LONG_STATE: Column = ("stat", "S", 4, false, From::State);
const LONG_SIZE: Column = ("vsz", "SZ", 8, true, From::Kib);
const LONG_ADDR: Column = ("paddr", "ADDR", 16, true, From::Fixed("0"));
const FULL_C: Column = ("cpu", "C", 3, true, From::CpuInt);
const FULL_STIME: Column = ("start", "STIME", 7, false, From::Stime);
const CMD: Column = ("tag", "CMD", 0, false, From::Tag);

fn column(name: &str) -> Option<Column> {
    COLUMNS.iter().find(|c| c.0 == name).copied()
}

fn columns(list: &str) -> Vec<Column> {
    list.split(' ')
        .map(|n| match n {
            "S" => LONG_STATE,
            "SZ" => LONG_SIZE,
            "ADDR" => LONG_ADDR,
            "C" => FULL_C,
            "STIME" => FULL_STIME,
            "CMD" => CMD,
            n => column(n).expect("a column of a ready-made layout"),
        })
        .collect()
}

/// A column as it was asked for, with the header it was given.
struct Shown {
    column: Column,
    header: String,
}

#[derive(Clone, Copy, PartialEq)]
enum Layout {
    Plain,
    Aux,
    Full,
    Table(&'static str),
}

const JOBS: &str = "user pid ppid pgid sess jobc stat tt time command";
const LONG: &str = "uid pid ppid flags cpu pri ni SZ rss wchan S ADDR tty time CMD";
const MEMORY: &str = "pid stat time sl re pagein vsz rss lim tsiz %cpu %mem command";

fn usage() -> i32 {
    println!("usage: ps [-AaCcefjlmrvwx] [-O fmt | -o fmt] [-G gid[,gid...]]");
    println!("          [-g grp[,grp...]] [-u [uid,uid...]]");
    println!("          [-p pid[,pid...]] [-t tty[,tty...]] [-U user[,user...]]");
    println!("       ps [-L]");
    1
}

fn keywords() -> String {
    let mut text = String::new();
    let mut wide = 0;
    for (i, c) in COLUMNS.iter().enumerate() {
        if i > 0 {
            let split = wide + 1 + c.0.len() > 78;
            text.push(if split { '\n' } else { ' ' });
            wide = if split { 0 } else { wide + 1 };
        }
        text.push_str(c.0);
        wide += c.0.len();
    }
    text
}

/// `pid,user=WHO comm=`: names with commas or blanks between them, each with the header it is to have.
fn add_columns(into: &mut Vec<Shown>, list: &str) -> bool {
    let before = into.len();
    for word in list.split([',', ' ', '\t', '\n']).filter(|w| !w.is_empty()) {
        let (name, header) = word.split_once('=').map_or((word, None), |(n, h)| (n, Some(h)));
        match column(name) {
            Some(c) => into.push(Shown { column: c, header: header.unwrap_or(c.1).to_string() }),
            None => println!("ps: {word}: keyword not found"),
        }
    }
    if into.len() == before {
        println!("ps: no valid keywords; valid keywords:");
        println!("{}", keywords());
        return false;
    }
    true
}

#[derive(Default)]
struct Choice {
    /// Everybody's processes; those without a terminal too; every single one.
    everybody: bool,
    anywhere: bool,
    all: bool,
    pids: Vec<u32>,
    uids: Vec<u32>,
    gids: Vec<u32>,
    groups: Vec<u32>,
    ttys: Vec<&'static str>,
}

impl Choice {
    fn given(&self) -> bool {
        [&self.pids, &self.uids, &self.gids, &self.groups].iter().any(|l| !l.is_empty()) || !self.ttys.is_empty()
    }

    /// A process is listed when any of the lists has it.
    fn listed(&self, p: &Process) -> bool {
        self.pids.contains(&p.pid)
            || self.uids.contains(&p.uid)
            || self.groups.contains(&p.pgid)
            || !self.gids.is_empty() && self.gids.contains(&gid_of(p.uid))
            || self.ttys.contains(&tty_of(p))
    }
}

/// Whether `p` is `from` or was started from it.
fn descends(p: &Process, from: u32, all: &[Process]) -> bool {
    let mut at = p.pid;
    for _ in 0..=all.len() {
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

/// The moment the list is of, and what every line needs of the machine.
struct Moment {
    now: u64,
    wall: u64,
    memory: u64,
    names: Vec<(u32, &'static str)>,
    short: bool,
}

impl Moment {
    /// The ticks since the process was started, never 0.
    fn life(&self, p: &Process) -> u64 {
        self.now.saturating_sub(p.started).max(1)
    }

    fn age(&self, p: &Process) -> u64 {
        timer::ticks_to_us(self.life(p)) / SECOND
    }

    fn born(&self, p: &Process) -> u64 {
        self.wall.saturating_sub(self.age(p))
    }

    /// Thousandths of one core over the life of the process.
    fn load(&self, p: &Process) -> u64 {
        (p.cpu as u128 * 1000 / self.life(p) as u128) as u64
    }

    fn share(&self, p: &Process) -> u64 {
        (p.mem * 1000).checked_div(self.memory).unwrap_or(0)
    }

    fn line(&self, p: &Process) -> String {
        if self.short { p.name.clone() } else { line_of(p) }
    }

    fn text(&self, from: From, p: &Process) -> String {
        match from {
            From::Pid => p.pid.to_string(),
            From::Ppid => p.ppid.to_string(),
            From::Pgid => p.pgid.to_string(),
            From::Sess => p.sid.to_string(),
            From::Uid => p.uid.to_string(),
            From::User => user_of(p.uid, &self.names),
            From::Gid => gid_of(p.uid).to_string(),
            From::State => p.state().to_string(),
            From::Cpu => tenths(self.load(p)),
            From::CpuInt => (self.load(p) / 10).to_string(),
            From::Mem => tenths(self.share(p)),
            From::Kib => (p.mem >> 10).to_string(),
            From::Time => time_plus(p.cpu),
            From::Etime => elapsed(self.age(p)),
            From::Lstart => strftime("%a %b %e %H:%M:%S %Y", self.born(p)),
            From::Start => started(self.born(p), self.wall),
            From::Stime => match self.age(p) < 86_400 {
                true => strftime("%H:%M", self.born(p)),
                false => strftime("%d%b%y", self.born(p)),
            },
            From::Tty => tty_of(p).to_string(),
            From::Line | From::Tag => self.line(p),
            From::Name => p.name.clone(),
            From::Alive => self.age(p).min(127).to_string(),
            From::Fixed(s) => s.to_string(),
        }
    }
}

/// `2-04:02:55`, `04:02:55`, `02:55`.
fn elapsed(sec: u64) -> String {
    let (d, h, m, s) = (sec / 86_400, sec / 3_600 % 24, sec / 60 % 60, sec % 60);
    match (d, h) {
        (0, 0) => format!("{m:02}:{s:02}"),
        (0, _) => format!("{h:02}:{m:02}:{s:02}"),
        _ => format!("{d:02}-{h:02}:{m:02}:{s:02}"),
    }
}

/// `5:25PM` today, `Sun05PM` in the last week, `13Dec26` before that.
fn started(born: u64, now: u64) -> String {
    let age = now.saturating_sub(born);
    let form = match age {
        _ if age < 86_400 => "%I:%M%p",
        _ if age < 7 * 86_400 => "%a%I%p",
        _ => "%d%b%y",
    };
    let text = strftime(form, born);
    match text.strip_prefix('0') {
        Some(t) if age < 86_400 => t.to_string(),
        _ => text,
    }
}

fn pad(text: &mut String, what: &str, width: usize, right: bool) {
    let gap = width.saturating_sub(what.chars().count());
    if right {
        text.extend(core::iter::repeat_n(' ', gap));
    }
    text.push_str(what);
    if !right {
        text.extend(core::iter::repeat_n(' ', gap));
    }
}

fn table(cols: &[Shown], list: &[&Process], at: &Moment) -> String {
    let rows: Vec<Vec<String>> = list.iter().map(|p| cols.iter().map(|c| at.text(c.column.4, p)).collect()).collect();
    let widths: Vec<usize> = cols
        .iter()
        .enumerate()
        .map(|(i, c)| rows.iter().map(|r| r[i].chars().count()).max().unwrap_or(0).max(c.header.chars().count()).max(c.column.2))
        .collect();
    let mut text = String::new();
    let mut line = |cells: &mut dyn Iterator<Item = &str>| {
        let from = text.len();
        for (i, cell) in cells.enumerate() {
            if i > 0 {
                text.push(' ');
            }
            // What stands last on the line needs no blanks behind it.
            let width = if i + 1 == cols.len() && !cols[i].column.3 { 0 } else { widths[i] };
            pad(&mut text, cell, width, cols[i].column.3);
        }
        let end = text.trim_end_matches(' ').len().max(from);
        text.truncate(end);
        text.push('\n');
    };
    if cols.iter().any(|c| !c.header.is_empty()) {
        line(&mut cols.iter().map(|c| c.header.as_str()));
    }
    for r in &rows {
        line(&mut r.iter().map(String::as_str));
    }
    text
}

fn aux(list: &[&Process], at: &Moment) -> String {
    let mut text = String::from("USER         PID %CPU %MEM    VSZ   RSS TTY      STAT START   TIME COMMAND\n");
    for p in list {
        let (kib, s) = (p.mem >> 10, timer::ticks_to_us(p.cpu) / SECOND);
        let _ = writeln!(
            text,
            "{:<10}{:>5} {:>4} {:>4} {:>6} {:>5} {:<8} {:<4} {:>5} {:>6} {}",
            user_of(p.uid, &at.names),
            p.pid,
            tenths(at.load(p)),
            tenths(at.share(p)),
            kib,
            kib,
            tty_of(p),
            p.state(),
            strftime("%H:%M", at.born(p)),
            format!("{}:{:02}", s / 60, s % 60),
            at.line(p)
        );
    }
    text
}

fn full(list: &[&Process], at: &Moment) -> String {
    let mut text = String::from("UID          PID    PPID  C STIME TTY          TIME CMD\n");
    for p in list {
        let _ = writeln!(
            text,
            "{:<8} {:>7} {:>7} {:>2} {:<5} {:<8} {:>8} {}",
            user_of(p.uid, &at.names),
            p.pid,
            p.ppid,
            (at.load(p) / 10).min(99),
            strftime("%H:%M", at.born(p)),
            tty_of(p),
            hms(p.cpu),
            at.line(p)
        );
    }
    text
}

fn plain(list: &[&Process], at: &Moment, whole: bool) -> String {
    let mut text = String::from("    PID TTY          TIME CMD\n");
    for p in list {
        let _ = writeln!(text, "{:>7} {:<8} {:>8} {}", p.pid, tty_of(p), hms(p.cpu), if whole { at.line(p) } else { p.name.clone() });
    }
    text
}

pub fn ps(ctx: &mut Ctx, a: &[String], _: Option<&[u8]>, out: &mut Out) -> i32 {
    let mut want = Choice::default();
    let (mut layout, mut whole, mut short, mut wide, mut by_cpu, mut by_memory) = (Layout::Plain, false, false, false, false, false);
    let (mut cols, mut more): (Vec<Shown>, Vec<Shown>) = (Vec::new(), Vec::new());
    let mut words = Words::new(a);
    loop {
        let letter = match words.word() {
            Word::End => break,
            Word::Letter(l) => l,
            // `aux`, `ax`, `u`: letters without a dash; a number is a process.
            Word::Plain(w) if w.bytes().all(|b| b.is_ascii_digit()) && !w.is_empty() => {
                want.pids.push(w.parse().unwrap_or(0));
                continue;
            }
            Word::Plain(w) => {
                for l in w.chars() {
                    match l {
                        'a' => want.everybody = true,
                        'x' => (want.anywhere, whole) = (true, true),
                        'e' | 'A' => want.all = true,
                        'u' => layout = Layout::Aux,
                        'f' => layout = Layout::Full,
                        'j' => layout = Layout::Table(JOBS),
                        'l' => layout = Layout::Table(LONG),
                        'v' => layout = Layout::Table(MEMORY),
                        'r' => by_cpu = true,
                        'm' => by_memory = true,
                        'c' => short = true,
                        'w' => wide = true,
                        _ => {
                            println!("ps: illegal argument: {w}");
                            return usage();
                        }
                    }
                }
                continue;
            }
        };
        match letter {
            'A' | 'e' => want.all = true,
            'a' => want.everybody = true,
            'x' => (want.anywhere, whole) = (true, true),
            'f' => layout = Layout::Full,
            'j' => layout = Layout::Table(JOBS),
            'l' => layout = Layout::Table(LONG),
            'v' => layout = Layout::Table(MEMORY),
            'c' => short = true,
            'w' => wide = true,
            'r' => by_cpu = true,
            'm' => by_memory = true,
            'C' | 'S' => {}
            'L' => {
                ctx.emit(out, (keywords() + "\n").as_bytes());
                return 0;
            }
            // `-aux` and `-u` alone mean the layout; `-u ann`, `-uann` a list of users.
            'u' if words.rest().bytes().all(|b| b"axwrmc".contains(&b)) && (!words.rest().is_empty() || words.peek().is_none_or(|w| w.starts_with('-'))) => {
                layout = Layout::Aux;
            }
            'o' | 'O' | 'p' | 'u' | 'U' | 'G' | 'g' | 't' => {
                let Some(v) = words.value() else {
                    println!("ps: option requires an argument -- {letter}");
                    return usage();
                };
                let number = |w: &str| w.parse().ok();
                let said = match letter {
                    'o' => match add_columns(&mut cols, v) {
                        true => Ok(()),
                        false => return 1,
                    },
                    'O' => match add_columns(&mut more, v) {
                        true => Ok(()),
                        false => return 1,
                    },
                    'p' => values(&mut want.pids, v, number).map_err(|w| format!("Invalid process id: {w}")),
                    'g' => values(&mut want.groups, v, number).map_err(|w| format!("Invalid process group id: {w}")),
                    'G' => values(&mut want.gids, v, gid_named).map_err(|w| format!("No group named '{w}'")),
                    't' => values(&mut want.ttys, v, tty_named).map_err(|w| format!("{w}: No such file or directory")),
                    _ => values(&mut want.uids, v, uid_named).map_err(|w| format!("No user named '{w}'")),
                };
                if let Err(why) = said {
                    println!("ps: {why}");
                    return 1;
                }
            }
            other => {
                println!("ps: illegal option -- {other}");
                return usage();
            }
        }
    }
    let all = process::list();
    let at = Moment { now: timer::now(), wall: clock::now(), memory: memory(ctx).0, names: names(), short };
    let uid = ctx.ids().0;
    let session = all.iter().find(|p| p.pid == ctx.pid).map_or(0, |p| p.sid);
    let mut list: Vec<&Process> = all
        .iter()
        .filter(|p| match (want.all || want.everybody && want.anywhere, want.given()) {
            (true, _) => true,
            (_, true) => want.listed(p),
            _ if want.everybody => tty_of(p) != "?",
            _ if want.anywhere => p.uid == uid,
            // What was started in this terminal, or by this shell where no session is known.
            _ if session != 0 => p.sid == session && p.uid == uid && tty_of(p) != "?",
            _ => ctx.pid != 0 && descends(p, ctx.pid, &all),
        })
        .collect();
    if by_memory {
        list.sort_by_key(|p| (Reverse(p.mem), p.pid));
    }
    if by_cpu {
        list.sort_by_key(|p| (Reverse(at.load(p)), p.pid));
    }
    let ready = |names: &str| columns(names).into_iter().map(|c| Shown { column: c, header: c.1.to_string() }).collect::<Vec<_>>();
    let mut text = if !cols.is_empty() {
        cols.extend(more);
        table(&cols, &list, &at)
    } else if !more.is_empty() {
        let mut cols = ready("pid");
        cols.extend(more);
        cols.extend(ready("tt stat time command"));
        table(&cols, &list, &at)
    } else {
        match layout {
            Layout::Plain => plain(&list, &at, whole),
            Layout::Aux => aux(&list, &at),
            Layout::Full => full(&list, &at),
            Layout::Table(names) => table(&ready(names), &list, &at),
        }
    };
    // On a screen a line ends at its edge; a file or a pipe gets all of it, and so does -w.
    if !wide && matches!(out, Out::Console) && !super::app::stdout_piped(ctx.pid) && let Some((width, _)) = console::screen_size() {
        let cut: Vec<String> = text.lines().map(|l| l.chars().take(width.max(40)).collect()).collect();
        text = cut.join("\n") + "\n";
    }
    ctx.emit(out, text.as_bytes());
    ctx.end(i32::from(list.is_empty()))
}
