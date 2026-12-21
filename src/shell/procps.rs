// pgrep, pkill, killall: processes found, and signalled, by name.
//
// One parser and one selection for pgrep and pkill: the pattern is an extended
// regular expression looked for in the process's name, or with -f in its whole
// command line, and -P -U -u -g -G -t -F narrow the choice. Without a pattern and
// without any of these both print their usage and end with 2: `pkill` by itself,
// or with an empty pattern (an unset variable in a script), signals nothing.
// The command itself is never chosen, and neither are the processes it was
// started from (its shell, the terminal, ...) unless -a or -v asks for them.
//
// killall compares whole names (-m: regular expressions), and looks only at the
// caller's own processes, all of them for root.
//
// Signals go the way of kill(2): `process::may_signal` is the one rule for who may
// signal whom, a window process hears it through the window server, the kernel
// hears nothing.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::fmt::Write as _;

use super::commands::{Ctx, Out, read_file};
use super::pattern::Regex;
use super::{files, procfs};
use crate::accounts;
use crate::println;
use crate::process::{self, Kind, Process};

/// The signals' names by number, 1 first, as signal(7) has them.
const NAMES: [&str; 31] = [
    "HUP", "INT", "QUIT", "ILL", "TRAP", "ABRT", "BUS", "FPE", "KILL", "USR1", "SEGV", "USR2", "PIPE", "ALRM", "TERM", "STKFLT", "CHLD", "CONT",
    "STOP", "TSTP", "TTIN", "TTOU", "URG", "XCPU", "XFSZ", "VTALRM", "PROF", "WINCH", "IO", "PWR", "SYS",
];
const LAST: u32 = 64;
const TERM: u32 = 15;

/// `9`, `KILL`, `SIGKILL`, `kill`: the number.
fn signal_of(word: &str) -> Option<u32> {
    if !word.is_empty() && word.bytes().all(|b| b.is_ascii_digit()) {
        return word.parse().ok().filter(|n| *n <= LAST);
    }
    let upper = word.to_ascii_uppercase();
    let name = match upper.strip_prefix("SIG").unwrap_or(&upper) {
        "IOT" => "ABRT",
        "POLL" => "IO",
        "CLD" => "CHLD",
        n => n,
    };
    NAMES.iter().position(|n| *n == name).map(|i| i as u32 + 1)
}

fn signal_name(sig: u32) -> String {
    sig.checked_sub(1).and_then(|i| NAMES.get(i as usize)).map_or_else(|| sig.to_string(), |n| n.to_string())
}

pub(super) fn tty_of(p: &Process) -> &'static str {
    match p.kind {
        Kind::Shell | Kind::App => "tty1",
        _ => "?",
    }
}

/// The terminal a `-t` word names: `1`, `tty1`, `/dev/tty1`, or `?`, `??` and `-` for none.
pub(super) fn tty_named(word: &str) -> Option<&'static str> {
    match word.strip_prefix("/dev/").unwrap_or(word) {
        "1" | "01" | "001" | "tty1" | "tty01" | "tty001" => Some("tty1"),
        "?" | "??" | "-" => Some("?"),
        _ => None,
    }
}

pub(super) fn gid_of(uid: u32) -> u32 {
    accounts::by_uid(uid).map_or(uid, |a| a.gid)
}

pub(super) fn uid_named(word: &str) -> Option<u32> {
    match accounts::find(word) {
        Some(a) => Some(a.uid),
        None if word == "nobody" => Some(accounts::NOBODY_UID),
        None => word.parse().ok(),
    }
}

/// Every account's group carries the account's name.
pub(super) fn gid_named(word: &str) -> Option<u32> {
    accounts::find(word).map(|a| a.gid).or_else(|| word.parse().ok())
}

/// The command line in one piece, or the name of what was started without one.
pub(super) fn line_of(p: &Process) -> String {
    match p.args.is_empty() {
        true => p.name.clone(),
        false => process::cmdline_str(&p.args),
    }
}

/// `pid` and everything it was started from.
fn lineage(pid: u32, list: &[Process]) -> Vec<u32> {
    let mut chain = Vec::new();
    let mut at = pid;
    while at != 0 && !chain.contains(&at) {
        chain.push(at);
        at = list.iter().find(|p| p.pid == at).map_or(0, |p| p.ppid);
    }
    chain
}

/// Sends one signal. `Ok(false)`: nothing was wrong and nothing had to be sent.
fn send(from: &str, ctx: &Ctx, p: &Process, sig: u32) -> Result<bool, &'static str> {
    let uid = ctx.ids().0;
    process::may_signal(uid, uid, p).map_err(|_| "Operation not permitted")?;
    if sig == 0 || p.zombie {
        return Ok(false);
    }
    if p.kind == Kind::Window {
        return match procfs::signal(from, uid, uid, p.pid as i64, sig as i64) {
            0 => Ok(false), // the window server looks by itself
            crate::syscall::EINVAL => Err("Invalid argument"),
            crate::syscall::ESRCH => Err("No such process"),
            _ => Err("Operation not permitted"),
        };
    }
    match process::post(p.pid, sig, ctx.pid, uid) {
        true => Ok(true),
        false => Err("No such process"),
    }
}

/// The words after a command, taken apart: letters, alone or together, the value of a letter
/// behind it or in the next word, `--` for the end.
pub(super) struct Words<'a> {
    a: &'a [String],
    next: usize,
    /// What is left of the word of letters being read.
    rest: &'a str,
}

pub(super) enum Word<'a> {
    Letter(char),
    Plain(&'a str),
    End,
}

impl<'a> Words<'a> {
    pub(super) fn new(a: &'a [String]) -> Self {
        Self { a, next: 0, rest: "" }
    }

    /// The next letter, or the next word that is not an option.
    pub(super) fn word(&mut self) -> Word<'a> {
        if self.rest.is_empty() {
            let Some(w) = self.a.get(self.next) else { return Word::End };
            self.next += 1;
            match w.strip_prefix('-') {
                Some("-") => return Word::End,
                Some(letters) if !letters.is_empty() => self.rest = letters,
                _ => return Word::Plain(w),
            }
        }
        let c = self.rest.chars().next().unwrap_or('-');
        self.rest = &self.rest[c.len_utf8()..];
        Word::Letter(c)
    }

    pub(super) fn value(&mut self) -> Option<&'a str> {
        if !self.rest.is_empty() {
            return Some(core::mem::take(&mut self.rest));
        }
        let v = self.a.get(self.next)?;
        self.next += 1;
        Some(v)
    }

    /// What is left of this word of letters, without taking it.
    pub(super) fn rest(&self) -> &'a str {
        self.rest
    }

    /// The word after this one, without taking it.
    pub(super) fn peek(&self) -> Option<&'a str> {
        self.a.get(self.next).map(String::as_str)
    }

    /// Every word not yet looked at.
    pub(super) fn left(&self) -> &'a [String] {
        &self.a[self.next..]
    }
}

#[derive(Default)]
struct Choice {
    ancestors: bool,
    whole_line: bool,
    fold: bool,
    list: bool,
    newest: bool,
    oldest: bool,
    quiet: bool,
    invert: bool,
    exact: bool,
    delim: Option<String>,
    uids: Vec<u32>,
    gids: Vec<u32>,
    parents: Vec<u32>,
    groups: Vec<u32>,
    ttys: Vec<&'static str>,
    pids: Vec<u32>,
    patterns: Vec<Regex>,
}

fn usage(what: &str) -> i32 {
    match what {
        "pgrep" => println!("usage: pgrep [-afilnoqvx] [-d delim] [-F pidfile] [-G gid]"),
        _ => println!("usage: pkill [-signal] [-afilnovx] [-F pidfile] [-G gid]"),
    }
    println!("             [-P ppid] [-U uid] [-g pgrp] [-t tty] [-u euid]");
    println!("             pattern ...");
    2
}

/// `a,b,c`, every part turned into a value by `one`; the part that is none is the error.
pub(super) fn values<T>(into: &mut Vec<T>, text: &str, one: impl Fn(&str) -> Option<T>) -> Result<(), String> {
    for part in text.split(',') {
        into.push(one(part.trim()).ok_or_else(|| part.to_string())?);
    }
    Ok(())
}

fn pid_in(ctx: &Ctx, path: &str) -> Option<u32> {
    let data = read_file(ctx, path).ok()?;
    core::str::from_utf8(&data).ok()?.split_whitespace().next()?.parse().ok()
}

fn parse(what: &str, ctx: &Ctx, a: &[String]) -> Result<Choice, i32> {
    let mut c = Choice::default();
    let mut words = Words::new(a);
    let mut plain: Vec<&str> = Vec::new();
    loop {
        let letter = match words.word() {
            Word::End => break,
            Word::Plain(w) => {
                plain.push(w);
                break; // options stand before the patterns
            }
            Word::Letter(l) => l,
        };
        match letter {
            'a' => c.ancestors = true,
            'f' => c.whole_line = true,
            'i' => c.fold = true,
            'l' => c.list = true,
            'n' => c.newest = true,
            'o' => c.oldest = true,
            'v' => c.invert = true,
            'x' => c.exact = true,
            'q' if what == "pgrep" => c.quiet = true,
            'F' | 'G' | 'P' | 'U' | 'd' | 'g' | 't' | 'u' if letter != 'd' || what == "pgrep" => {
                let Some(v) = words.value() else {
                    println!("{what}: option requires an argument -- {letter}");
                    return Err(usage(what));
                };
                let refuse = |kind: &str, w: String| {
                    println!("{what}: {kind} `{w}'");
                    2
                };
                match letter {
                    'd' => c.delim = Some(v.to_string()),
                    'F' => match pid_in(ctx, v) {
                        Some(pid) => c.pids.push(pid),
                        None => return Err(refuse("No process number in", v.to_string())),
                    },
                    'P' => values(&mut c.parents, v, |w| w.parse().ok()).map_err(|_| usage(what))?,
                    'g' => {
                        values(&mut c.groups, v, |w| w.parse().ok()).map_err(|_| usage(what))?;
                        // 0: the group this command is in.
                        let own = process::list().iter().find(|p| p.pid == ctx.pid).map_or(0, |p| p.pgid);
                        c.groups.iter_mut().filter(|g| **g == 0).for_each(|g| *g = own);
                    }
                    'G' => values(&mut c.gids, v, gid_named).map_err(|w| refuse("Unknown group", w))?,
                    't' => values(&mut c.ttys, v, tty_named).map_err(|w| refuse("No such tty:", w))?,
                    _ => values(&mut c.uids, v, uid_named).map_err(|w| refuse("Unknown user", w))?,
                }
            }
            other => {
                println!("{what}: illegal option -- {other}");
                return Err(usage(what));
            }
        }
    }
    plain.extend(words.left().iter().map(String::as_str));
    if c.newest && c.oldest {
        println!("{what}: Options -n and -o are mutually exclusive");
        return Err(3);
    }
    let narrowed = [&c.uids, &c.gids, &c.parents, &c.groups, &c.pids].iter().any(|l| !l.is_empty()) || !c.ttys.is_empty();
    if plain.is_empty() && !narrowed && !(what == "pgrep" && (c.newest || c.oldest)) {
        return Err(usage(what));
    }
    for p in plain {
        let made = match (p.is_empty(), c.exact) {
            (true, _) => Err("empty (sub)expression"),
            // By itself first: `a)|(b` is no expression, whatever is put around it.
            (_, true) => Regex::new(p, c.fold, false, true).and_then(|_| Regex::new(&format!("^({p})$"), c.fold, false, true)),
            _ => Regex::new(p, c.fold, false, true),
        };
        match made {
            Ok(r) => c.patterns.push(r),
            Err(e) => {
                println!("{what}: Cannot compile regular expression `{p}' ({e})");
                return Err(2);
            }
        }
    }
    Ok(c)
}

impl Choice {
    fn fits(&self, p: &Process) -> bool {
        let one_of = |list: &[u32], v: u32| list.is_empty() || list.contains(&v);
        one_of(&self.uids, p.uid)
            && one_of(&self.parents, p.ppid)
            && one_of(&self.groups, p.pgid)
            && one_of(&self.pids, p.pid)
            && (self.gids.is_empty() || self.gids.contains(&gid_of(p.uid)))
            && (self.ttys.is_empty() || self.ttys.contains(&tty_of(p)))
            && (self.patterns.is_empty() || {
                let text = if self.whole_line { line_of(p) } else { p.name.clone() };
                self.patterns.iter().any(|r| r.find(text.as_bytes()).is_some())
            })
    }

    /// The processes asked for, lowest number first.
    fn chosen(&self, me: u32) -> Vec<Process> {
        let mut all = process::list();
        all.sort_by_key(|p| p.pid);
        let mut family = lineage(me, &all);
        if self.ancestors || self.invert {
            family.truncate(1);
        }
        all.retain(|p| !family.contains(&p.pid) && !p.zombie);
        let mut hit: Vec<bool> = all.iter().map(|p| self.fits(p)).collect();
        if self.newest || self.oldest {
            let hits = all.iter().enumerate().filter(|(i, _)| hit[*i]);
            let age = |(_, p): &(usize, &Process)| (p.started, p.born);
            let one = if self.newest { hits.max_by_key(age) } else { hits.min_by_key(age) }.map(|(i, _)| i);
            hit.iter_mut().enumerate().for_each(|(i, h)| *h = Some(i) == one);
        }
        all.into_iter().zip(hit).filter(|(_, h)| *h != self.invert).map(|(p, _)| p).collect()
    }
}

pub fn pgrep(ctx: &mut Ctx, a: &[String], _: Option<&[u8]>, out: &mut Out) -> i32 {
    let c = match parse("pgrep", ctx, a) {
        Ok(c) => c,
        Err(rc) => return rc,
    };
    let hits = c.chosen(ctx.pid);
    if hits.is_empty() {
        return 1;
    }
    if c.quiet {
        return 0;
    }
    let rows: Vec<String> = hits
        .iter()
        .map(|p| match (c.list, c.whole_line) {
            (false, _) => p.pid.to_string(),
            (true, false) => format!("{} {}", p.pid, p.name),
            (true, true) => format!("{} {}", p.pid, line_of(p)),
        })
        .collect();
    let mut text = rows.join(c.delim.as_deref().unwrap_or("\n"));
    text.push('\n');
    ctx.emit(out, text.as_bytes());
    ctx.end(0)
}

pub fn pkill(ctx: &mut Ctx, a: &[String], _: Option<&[u8]>, out: &mut Out) -> i32 {
    // The signal is the first word or nowhere: `-f` further on is a letter.
    let named = a.first().and_then(|w| w.strip_prefix('-')).and_then(signal_of);
    let (sig, rest) = match named {
        Some(n) => (n, &a[1..]),
        None => (TERM, a),
    };
    let c = match parse("pkill", ctx, rest) {
        Ok(c) => c,
        Err(rc) => return rc,
    };
    let mut hits = c.chosen(ctx.pid);
    hits.retain(|p| p.kind != Kind::Kernel && p.pid > 1);
    let (mut reached, mut sent, mut text) = (false, false, String::new());
    for p in &hits {
        match send("pkill", ctx, p, sig) {
            Ok(woke) => {
                (reached, sent) = (true, sent | woke);
                if c.list {
                    let _ = writeln!(text, "kill -{sig} {}", p.pid);
                }
            }
            Err(why) => println!("pkill: signalling pid {}: {why}", p.pid),
        }
    }
    if sent {
        files::wake();
    }
    ctx.emit(out, text.as_bytes());
    i32::from(!reached)
}

fn killall_usage() -> i32 {
    println!("usage: killall [-delmqsvz] [-help] [-u user] [-t tty] [-c name] [-SIGNAL] [name ...]");
    println!("At least one option or argument to specify processes must be given.");
    1
}

pub fn killall(ctx: &mut Ctx, a: &[String], _: Option<&[u8]>, out: &mut Out) -> i32 {
    let (mut sig, mut verbose, mut dry, mut quiet, mut by_pattern) = (TERM, 0, false, false, false);
    let (mut user, mut tty, mut limit): (Option<u32>, Option<&str>, Option<&str>) = (None, None, None);
    let mut names: Vec<&str> = Vec::new();
    let mut words = Words::new(a);
    loop {
        // A signal stands anywhere among the options, as a word of its own.
        if words.rest().is_empty()
            && let Some(w) = words.peek().and_then(|w| w.strip_prefix('-'))
        {
            if w == "help" {
                killall_usage();
                return 0;
            }
            if let Some(n) = signal_of(w) {
                sig = n;
                let _ = words.value();
                continue;
            }
        }
        match words.word() {
            Word::End => break,
            Word::Plain(w) => {
                names.push(w);
                break;
            }
            Word::Letter('d') => (dry, verbose) = (true, 2),
            Word::Letter('s') => (dry, verbose) = (true, verbose.max(1)),
            Word::Letter('v') => verbose = verbose.max(1),
            Word::Letter('q') => quiet = true,
            Word::Letter('m') => by_pattern = true,
            // Real and effective user are one here, and a zombie hears nothing.
            Word::Letter('e' | 'z') => {}
            Word::Letter('l') => {
                let text: String = NAMES.chunks(16).map(|row| row.join(" ") + "\n").collect();
                ctx.emit(out, text.as_bytes());
                return 0;
            }
            Word::Letter(l @ ('u' | 't' | 'c')) => {
                let Some(v) = words.value() else {
                    println!("killall: option requires an argument -- {l}");
                    return killall_usage();
                };
                let known = match l {
                    'u' => {
                        user = uid_named(v);
                        user.is_some()
                    }
                    't' => {
                        tty = tty_named(v);
                        tty.is_some()
                    }
                    _ => {
                        limit = Some(v);
                        true
                    }
                };
                if !known {
                    println!("killall: {}", if l == 'u' { format!("user {v} does not exist") } else { format!("{v}: no such terminal") });
                    return 1;
                }
            }
            Word::Letter(other) => {
                println!("killall: illegal option -- {other}");
                return killall_usage();
            }
        }
    }
    names.extend(words.left().iter().map(String::as_str));
    let narrowed = user.is_some() || tty.is_some() || limit.is_some();
    if names.is_empty() && !narrowed || names.iter().any(|n| n.is_empty()) {
        return killall_usage();
    }
    let mut patterns = Vec::new();
    for n in names.iter().filter(|_| by_pattern) {
        match Regex::new(n, false, false, true) {
            Ok(r) => patterns.push(r),
            Err(e) => {
                println!("killall: {n}: {e}");
                return 1;
            }
        }
    }
    let uid = ctx.ids().0;
    let mut hits = process::list();
    hits.sort_by_key(|p| p.pid);
    let mut text = String::new();
    if verbose > 1 {
        let _ = writeln!(text, "uid:{uid}\nnprocs {}", hits.len());
    }
    hits.retain(|p| {
        p.pid != ctx.pid
            && p.pid > 1
            && p.kind != Kind::Kernel
            && !p.zombie
            && (uid == 0 || p.uid == uid)
            && user.is_none_or(|u| p.uid == u)
            && tty.is_none_or(|t| tty_of(p) == t)
            && limit.is_none_or(|n| p.name == n)
            && (names.is_empty() || if by_pattern { patterns.iter().any(|r| r.find(p.name.as_bytes()).is_some()) } else { names.contains(&p.name.as_str()) })
    });
    let (mut reached, mut sent, mut refused) = (false, false, false);
    for p in &hits {
        match verbose {
            0 => {}
            1 => _ = writeln!(text, "kill -{} {}", signal_name(sig), p.pid),
            _ => _ = writeln!(text, "sig:{sig}, cmd:{}, pid:{}", p.name, p.pid),
        }
        if dry {
            reached = true;
            continue;
        }
        match send("killall", ctx, p, sig) {
            Ok(woke) => (reached, sent) = (true, sent | woke),
            Err(why) => {
                refused = true;
                println!("killall: warning: kill -{} {}: {why}", signal_name(sig), p.pid);
            }
        }
    }
    if sent {
        files::wake();
    }
    ctx.emit(out, text.as_bytes());
    if hits.is_empty() && !quiet {
        println!("No matching processes {}were found", if uid == 0 { "" } else { "belonging to you " });
    }
    i32::from(!reached || refused)
}
