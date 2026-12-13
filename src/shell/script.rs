use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use super::commands::{self, Ctx, OUT_MAX, Out};
use crate::sync::SpinLock;
use crate::{println, vfs};

#[derive(Default)]
struct Params {
    args: Vec<String>,
    errexit: bool,
    asked: bool,
    exit: Option<String>,
}

static PARAMS: SpinLock<BTreeMap<u32, Params>> = SpinLock::new(BTreeMap::new());
static CAPTURES: SpinLock<Vec<(u32, Vec<u8>)>> = SpinLock::new(Vec::new());

pub(super) fn begin_capture(pid: u32) {
    CAPTURES.lock().push((pid, Vec::new()));
}

pub(super) fn end_capture(pid: u32) -> Vec<u8> {
    let mut all = CAPTURES.lock();
    all.iter().rposition(|c| c.0 == pid).map(|at| all.remove(at).1).unwrap_or_default()
}

pub(super) fn capturing(pid: u32) -> bool {
    let all = CAPTURES.lock();
    !all.is_empty() && all.iter().any(|c| c.0 == pid)
}

pub(super) fn keep(pid: u32, data: Vec<u8>) {
    if let Some(c) = CAPTURES.lock().iter_mut().rev().find(|c| c.0 == pid) {
        c.1.extend_from_slice(&data[..data.len().min(OUT_MAX.saturating_sub(c.1.len()))]);
    }
}

fn with<R>(pid: u32, f: impl FnOnce(&mut Params) -> R) -> R {
    f(PARAMS.lock().entry(pid).or_default())
}

pub(super) fn gone(pid: u32) {
    let mut all = PARAMS.lock();
    if !all.is_empty() {
        all.remove(&pid);
    }
    drop(all);
    let mut caps = CAPTURES.lock();
    if !caps.is_empty() {
        caps.retain(|c| c.0 != pid);
    }
}

pub(super) fn on_exit(ctx: &mut Ctx, status: i32) -> i32 {
    let Some(text) = with(ctx.pid, |p| p.exit.take()) else { return status };
    let logout = core::mem::replace(&mut ctx.logout, false);
    ctx.status = status;
    let after = super::parse::run_line(&text, ctx);
    let status = if ctx.logout { after } else { status };
    ctx.logout |= logout;
    status
}

pub(super) fn trap(ctx: &mut Ctx, a: &[String], _: Option<&[u8]>, out: &mut Out) -> i32 {
    let Some(action) = a.first() else {
        if let Some(t) = read(ctx.pid, |p| p.and_then(|p| p.exit.clone())) {
            ctx.emit(out, format!("trap -- '{}' EXIT\n", t.replace('\'', "'\\''")).as_bytes());
        }
        return 0;
    };
    let (action, signals) = if action.parse::<u32>().is_ok() { ("-", a) } else { (action.as_str(), &a[1..]) };
    for sig in signals {
        match sig.trim_start_matches("SIG") {
            "EXIT" | "0" => with(ctx.pid, |p| p.exit = (action != "-").then(|| String::from(action))),
            "HUP" | "INT" | "QUIT" | "TERM" | "PIPE" | "ALRM" | "USR1" | "USR2" | "CHLD" | "1" | "2" | "3" | "13" | "14" | "15" => {}
            other => {
                println!("trap: {other}: unknown signal");
                return 1;
            }
        }
    }
    0
}

pub(super) fn eval(ctx: &mut Ctx, a: &[String], _: Option<&[u8]>, _: &mut Out) -> i32 {
    super::parse::run_line(&a.join(" "), ctx)
}

pub(super) fn command(ctx: &mut Ctx, a: &[String], input: Option<&[u8]>, out: &mut Out) -> i32 {
    match a.first().map(String::as_str) {
        None => 0,
        Some("-v") => {
            let mut status = 0;
            for name in &a[1..] {
                let path = if commands::names().any(|n| n == name) || name == "sh" {
                    Some(name.clone())
                } else {
                    super::app::find(name).filter(|p| vfs::with(|fs| fs.resolve(vfs::ROOT, &commands::join(ctx.cwd, p)).is_ok() || fs.resolve(vfs::ROOT, p).is_ok()).unwrap_or(false))
                };
                match path {
                    Some(p) => {
                        ctx.emit(out, format!("{p}\n").as_bytes());
                    }
                    None => status = 1,
                }
            }
            status
        }
        Some(_) => commands::dispatch(ctx, a, input, out),
    }
}

pub(super) fn asked_interactive(pid: u32) -> bool {
    read(pid, |p| p.is_some_and(|p| p.asked))
}

fn read<R>(pid: u32, f: impl FnOnce(Option<&Params>) -> R) -> R {
    f(PARAMS.lock().get(&pid))
}

fn parse(argv: &[String]) -> (Option<String>, Params) {
    let (mut i, mut command, mut stdin) = (1, false, false);
    let mut p = Params::default();
    while let Some(a) = argv.get(i) {
        if a == "--" {
            i += 1;
            break;
        }
        if a.starts_with("--") {
            i += 1;
            continue;
        }
        let Some(flags) = a.strip_prefix('-').filter(|f| !f.is_empty()) else { break };
        command |= flags.contains('c');
        stdin |= flags.contains('s');
        p.errexit |= flags.contains('e');
        p.asked |= flags.contains('i');
        i += 1;
    }
    let name = argv.first().cloned().unwrap_or_else(|| String::from("sh"));
    let once = if command {
        let zero = argv.get(i + 1).cloned().unwrap_or(name);
        p.args = core::iter::once(zero).chain(argv.iter().skip(i + 2).cloned()).collect();
        Some(argv.get(i).cloned().unwrap_or_default())
    } else if stdin || argv.get(i).is_none() {
        p.args = core::iter::once(name).chain(argv.iter().skip(i).cloned()).collect();
        None
    } else {
        p.args = argv[i..].to_vec();
        Some(format!(". '{}'", argv[i].replace('\'', "'\\''")))
    };
    (once, p)
}

pub(super) fn invocation(pid: u32, argv: &[String]) -> Option<String> {
    let (once, params) = parse(argv);
    with(pid, |p| *p = params);
    once
}

pub(super) fn sh(ctx: &mut Ctx, argv: &[String], input: Option<&[u8]>, out: &mut Out) -> i32 {
    let (once, params) = parse(argv);
    let Some(text) = once.or_else(|| input.map(|i| String::from_utf8_lossy(i).into_owned())) else {
        println!("sh: give a script, -c COMMANDS, or commands on standard input");
        return 2;
    };
    let saved = with(ctx.pid, |p| core::mem::replace(p, params));
    let (cwd, env, logout) = (ctx.cwd.clone(), ctx.env.clone(), ctx.logout);
    let buffered = matches!(out, Out::Buffer(_));
    if buffered {
        begin_capture(ctx.pid);
    }
    let status = super::parse::run_line(&text, ctx);
    let status = on_exit(ctx, status);
    let captured = if buffered { end_capture(ctx.pid) } else { Vec::new() };
    (*ctx.cwd, *ctx.env, ctx.logout) = (cwd, env, logout);
    with(ctx.pid, |p| *p = saved);
    if !captured.is_empty() {
        ctx.emit(out, &captured);
    }
    status
}

fn head(cwd: &str, path: &str) -> Option<Vec<u8>> {
    let full = if path.starts_with('/') { String::from(path) } else { commands::join(cwd, path) };
    vfs::with(|fs| {
        let id = fs.resolve(vfs::ROOT, &full).ok()?;
        let mut b = [0u8; 128];
        let n = fs.read_at(id, 0, &mut b).ok()?;
        Some(b[..n].to_vec())
    })
    .flatten()
}

fn interpreter(head: &[u8], path: &str, args: &[String]) -> Option<Vec<String>> {
    let (interp, argv) = super::shebang::split(head, path, args)?;
    let env = interp == "/usr/bin/env" && argv.get(1).is_some_and(|a| a == "sh");
    (matches!(interp.as_str(), "/bin/sh" | "/usr/bin/sh") || env).then_some(()).filter(|_| !super::shebang::runnable(&interp))?;
    Some(if env { argv[1..].to_vec() } else { argv })
}

pub(super) fn for_sh(cwd: &str, path: &str) -> bool {
    head(cwd, path).is_some_and(|h| interpreter(&h, path, &[]).is_some())
}

pub(super) fn run_file(ctx: &mut Ctx, path: &str, args: &[String], input: Option<&[u8]>, out: &mut Out) -> i32 {
    let file = match commands::read_program(ctx, path) {
        Ok(f) => f,
        Err(e) => {
            println!("sh: {path}: {}", e.text());
            return if matches!(e, vfs::Error::NotFound) { 127 } else { 126 };
        }
    };
    match interpreter(file.head(), path, args) {
        Some(argv) => sh(ctx, &argv, input, out),
        None => 126,
    }
}

pub(super) fn param(pid: u32, n: usize) -> Option<String> {
    read(pid, |p| p.and_then(|p| p.args.get(n).cloned()))
}

pub(super) fn count(pid: u32) -> usize {
    read(pid, |p| p.map_or(0, |p| p.args.len().saturating_sub(1)))
}

pub(super) fn all(pid: u32) -> Vec<String> {
    read(pid, |p| p.map(|p| p.args.iter().skip(1).cloned().collect()).unwrap_or_default())
}

pub(super) fn errexit(pid: u32) -> bool {
    read(pid, |p| p.is_some_and(|p| p.errexit))
}

pub(super) fn source(ctx: &mut Ctx, a: &[String], _: Option<&[u8]>, _: &mut Out) -> i32 {
    let Some(path) = a.first() else {
        println!("source: a file name is needed");
        return 2;
    };
    let text = match commands::read_file(ctx, path) {
        Ok(t) => String::from_utf8_lossy(&t).into_owned(),
        Err(e) => {
            println!("sh: {path}: {}", e.text());
            return 1;
        }
    };
    let saved = (a.len() > 1).then(|| {
        let zero = param(ctx.pid, 0).unwrap_or_else(|| String::from("sh"));
        with(ctx.pid, |p| core::mem::replace(&mut p.args, core::iter::once(zero).chain(a[1..].iter().cloned()).collect()))
    });
    let status = super::parse::run_line(&text, ctx);
    if let Some(args) = saved {
        with(ctx.pid, |p| p.args = args);
    }
    status
}

pub(super) fn shift(ctx: &mut Ctx, a: &[String], _: Option<&[u8]>, _: &mut Out) -> i32 {
    let Some(n) = a.first().map_or(Some(1), |n| n.parse::<usize>().ok()) else {
        println!("shift: {}: numeric argument required", a[0]);
        return 2;
    };
    with(ctx.pid, |p| {
        if n + 1 > p.args.len().max(1) {
            println!("shift: can't shift that many");
            return 1;
        }
        if !p.args.is_empty() {
            p.args.drain(1..1 + n);
        }
        0
    })
}

pub(super) fn set(ctx: &mut Ctx, a: &[String], _: Option<&[u8]>, out: &mut Out) -> i32 {
    if a.is_empty() {
        let mut text = String::new();
        for (k, v) in ctx.env.iter() {
            text.push_str(&format!("{k}='{}'\n", v.replace('\'', "'\\''")));
        }
        ctx.emit(out, text.as_bytes());
        return 0;
    }
    let mut i = 0;
    while let Some(w) = a.get(i) {
        if w == "--" {
            i += 1;
            break;
        }
        let (on, flags) = match (w.strip_prefix('-'), w.strip_prefix('+')) {
            (Some(f), _) if !f.is_empty() => (true, f),
            (_, Some(f)) if !f.is_empty() => (false, f),
            _ => break,
        };
        if flags == "o" {
            let opt = a.get(i + 1).map(String::as_str).unwrap_or("");
            if opt == "errexit" {
                with(ctx.pid, |p| p.errexit = on);
            }
            i += 2;
            continue;
        }
        if flags.contains('e') {
            with(ctx.pid, |p| p.errexit = on);
        }
        i += 1;
    }
    if i > 0 && a.get(i - 1).is_some_and(|w| w == "--") || i < a.len() {
        let zero = param(ctx.pid, 0).unwrap_or_else(|| String::from("sh"));
        with(ctx.pid, |p| p.args = core::iter::once(zero).chain(a[i..].iter().cloned()).collect());
    }
    0
}
