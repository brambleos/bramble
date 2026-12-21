use alloc::format;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::RefCell;

use super::commands::{self, Ctx, Out};
use super::files::{self, Desc};
use super::{sock, splice};
use crate::exception::{self, KIND_SYNC_EL0};
use crate::syscall::{self, Call, EBADF, EFAULT, EINVAL, ENOSYS, EOPNOTSUPP, TIMESPEC};
use crate::task::{self, MapError, Start, Task};
use crate::vfs::{self, Error};
use crate::sync::SpinLock;
use crate::{app, console, heap, mmu, println, syscall as calls, timer};

const APPS: &str = "/Applications/";
const CORE: &str = "/System/Library/CoreServices/";
pub(super) const SLICE_US: u64 = 10_000;
pub(super) const AWAY_US: u64 = 4_000;
pub(super) const MOVE_US: u64 = 2_000;
pub(super) const HOME_US: u64 = 200;
const WRITE_MAX: u64 = 64 << 10;
const SIGACTION: u64 = 32;
const SIGSET: u64 = 8;
const ROBUST_LIST: u64 = 24;
const MADV_DONTNEED: u64 = 4;
const MADV_FREE: u64 = 8;
const RLIMIT_NOFILE: u64 = 7;
const CLK_TCK: u64 = 100;
const RLIMIT_NLIMITS: u64 = 16;
const F_ADD_SEALS: u64 = 1033;
const F_GET_SEALS: u64 = 1034;
const READ_MAX: u64 = 1 << 20;
const PATH_MAX: usize = 4096;
const GRND_NONBLOCK: u64 = 1;
const GRND_RANDOM: u64 = 2;
const GRND_INSECURE: u64 = 4;
const IOVEC: u64 = 16;
const IOV_MAX: u64 = 1024;
const POLLFD: u64 = 8;
const POLLIN: u16 = 1;
const POLLOUT: u16 = 4;
const POLLERR: u16 = 8;
const POLLHUP: u16 = 16;
const TIMER_ABSTIME: u64 = 1;
const TIOCSWINSZ: u64 = 0x5414;
const TIOCGPTN: u64 = 0x8004_5430;
const TIOCSPTLCK: u64 = 0x4004_5431;
const TIOCGPTPEER: u64 = 0x5441;
const TIOCSCTTY: u64 = 0x540e;
const TIOCNOTTY: u64 = 0x5422;
const TIOCGPGRP: u64 = 0x540f;
const TIOCSPGRP: u64 = 0x5410;
const TIOCGSID: u64 = 0x5429;
const TIOCOUTQ: u64 = 0x5411;
const TCFLSH: u64 = 0x540b;
const TCSBRK: u64 = 0x5409;
const TCXONC: u64 = 0x540a;
const GROUPS_MAX: u64 = 64;
const FIONREAD: u64 = 0x541b;
const FIONBIO: u64 = 0x5421;
const FIONCLEX: u64 = 0x5450;
const FIOCLEX: u64 = 0x5451;
const POLLNVAL: u16 = 32;
const TUNSETIFF: u64 = 0x4004_54ca;
// `TUNSETCONF` sends a setting; `TUNGETCONF` (0x4008_54e1) sends a question and
// takes the answer back in the same buffer, so a daemon can read what `show`
// knows without scraping the console.
const TUNGETCONF: u64 = 0x4008_54e1;
const TUNGETIFF: u64 = 0x8004_54d2;
/// Bramble's own, and the only way a tunnel is given an address, a route or an MTU:
/// the argument is a pointer to one command line of text (see `net/tun.rs`).
const TUNSETCONF: u64 = 0x4008_54e0;
const TIOCGWINSZ: u64 = 0x5413;
const TCGETS: u64 = 0x5401;
const TCSETS: u64 = 0x5402;
const TCSETSW: u64 = 0x5403;
const TCSETSF: u64 = 0x5404;
const F_DUPFD: u64 = 0;
const F_DUPFD_CLOEXEC: u64 = 1030;
const FD_CLOEXEC: u64 = 1;
const O_APPEND: u64 = 0o2000;
const F_GETFD: u64 = 1;
const F_SETFD: u64 = 2;
const F_GETFL: u64 = 3;
const F_SETFL: u64 = 4;
const MAP_SHARED: u64 = 1;
const MAP_SHARED_VALIDATE: u64 = 3;
const MS_SYNC: u64 = 4;
const PROT_EXEC: u64 = 4;
const MAP_PRIVATE: u64 = 2;
const MAP_TYPE: u64 = 0xf;
const MAP_ANON: u64 = 0x20;
const MAP_CHUNK: u64 = 1 << 20;
const PROT_READ: u64 = 1;
const PROT_WRITE: u64 = 2;
const ENODEV: i64 = -19;
const F_GETLK: u64 = 5;
const F_SETLK: u64 = 6;
const F_SETLKW: u64 = 7;
const F_OFD_GETLK: u64 = 36;
const F_OFD_SETLK: u64 = 37;
const F_OFD_SETLKW: u64 = 38;
const FUTEX_WAIT: u64 = 0;
const FUTEX_WAKE: u64 = 1;
const SIGINT: i32 = 2;
const PR_SET_PDEATHSIG: u64 = 1;
const PR_GET_PDEATHSIG: u64 = 2;
const PR_SET_DUMPABLE: u64 = 4;
const PR_GET_DUMPABLE: u64 = 3;
const PR_SET_NAME: u64 = 15;
const PR_GET_NAME: u64 = 16;
const NAME_LEN: u64 = 16;

const SIGILL: i32 = 4;
const SIGTRAP: i32 = 5;
const SIGBUS: i32 = 7;
const SIGFPE: i32 = 8;
const SIGKILL: i32 = 9;
const SIGSEGV: i32 = 11;
const SIGPIPE: i32 = 13;

const ISS_WRITE: u64 = 1 << 6;
const EC_UNKNOWN: u64 = 0x00;
const EC_ILLEGAL_STATE: u64 = 0x0e;
const EC_SYSTEM_REGISTER: u64 = 0x18;
const EC_INSTRUCTION_ABORT: u64 = 0x20;
const EC_PC_ALIGNMENT: u64 = 0x22;
const EC_DATA_ABORT: u64 = 0x24;
const EC_SP_ALIGNMENT: u64 = 0x26;
const EC_FP: u64 = 0x2c;
const EC_SERROR: u64 = 0x2f;
const EC_SOFTWARE_STEP: u64 = 0x32;
const EC_BRK: u64 = 0x3c;
const DFSC_ALIGNMENT: u64 = 0x21;

pub const TOOLS: &str = "/usr/bin";
pub const ZSH: &str = "/usr/bin/zsh";

pub fn zsh() -> bool {
    vfs::with(|fs| fs.resolve(vfs::ROOT, ZSH).ok().and_then(|id| fs.node(id)).is_some_and(|n| !n.is_dir() && n.len > 0)).unwrap_or(false)
}

pub fn find(word: &str) -> Option<String> {
    if word.contains('/') {
        return Some(word.into());
    }
    if word == "sh" && zsh() {
        return Some(ZSH.into());
    }
    let word = if word.ends_with(".app") {
        String::from(word)
    } else {
        let path = format!("{TOOLS}/{word}");
        let file = vfs::with(|fs| fs.resolve(vfs::ROOT, &path).ok().and_then(|id| fs.node(id)).is_some_and(|n| !n.is_dir())).unwrap_or(false);
        if file {
            return Some(path);
        }
        if word.is_empty() || word.starts_with('.') {
            return None;
        }
        format!("{word}.app")
    };
    let ldd = (word == "ldd.app").then(|| String::from(app::LDSO));
    [format!("{}/{word}", vfs::PACKAGES), format!("{APPS}{word}"), format!("{CORE}{word}")].into_iter().chain(ldd).find(|p| vfs::with(|fs| fs.resolve(vfs::ROOT, p).is_ok()).unwrap_or(false))
}

static CAPTURING: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

struct Capturing;

impl Drop for Capturing {
    fn drop(&mut self) {
        CAPTURING.store(false, core::sync::atomic::Ordering::Release);
    }
}

pub(super) struct Loaded {
    pub(super) task: Task,
    pub(super) permissions: u32,
    pub(super) name: String,
    pub(super) exe: String,
}

pub(super) fn load(ctx: &mut Ctx, path: &str, args: &[String]) -> Result<Loaded, i32> {
    load_script(ctx, path, args, 0)
}

fn load_script(ctx: &mut Ctx, path: &str, args: &[String], hops: u32) -> Result<Loaded, i32> {
    let name = path.trim_end_matches('/').rsplit('/').next().unwrap_or(path);
    let file = match commands::read_program(ctx, path) {
        Ok(file) => file,
        Err(e) => {
            println!("sh: {path}: {}", e.text());
            return Err(if matches!(e, Error::NotFound) { 127 } else { 126 });
        }
    };
    if hops < 4
        && let Some((interp, argv)) = super::shebang::split(file.head(), path, args)
        && super::shebang::runnable(&interp)
    {
        return load_script(ctx, &interp, &argv, hops + 1);
    }
    let full = if path.starts_with('/') { String::from(path) } else { format!("{}/{path}", ctx.cwd) };
    let full = vfs::with(|fs| fs.resolve(vfs::ROOT, &full).ok().map(|id| fs.path(id))).flatten().unwrap_or(full);
    if let Err(why) = super::pkg::check(&full, &file) {
        println!("{name}: {why}");
        return Err(126);
    }
    let (uid, gid) = ctx.ids();
    let env = environment(ctx);
    let start = Start { argv: args, env: &env, path, uid, gid, secure: app::set_id(&full) };
    let mut random = [0u8; 16];
    calls::getrandom(&mut random);
    let limit = memory_limit(ctx);
    let parsed = app::open_program(&file, app::PERM_PROGRAM, &full);
    let permissions = parsed.as_ref().map(|a| a.permissions).unwrap_or(0);
    if permissions & app::PERM_WINDOW != 0 && super::unavail::desktop_active() {
        drop(parsed);
        super::proc::request(&full, args.get(1..).unwrap_or(&[]), ctx.user);
        println!("{name}: opening in its own window");
        return Err(0);
    }
    match parsed.and_then(|a| Task::load(&a, &file, &start, random, limit)) {
        Ok(task) => Ok(Loaded { task, permissions, name: String::from(name), exe: app::program_path(&full, args, ctx.cwd) }),
        Err(why) => {
            println!("{name}: {why}");
            Err(126)
        }
    }
}

struct Inherit(Vec<(u32, files::Stdio, bool)>);

unsafe impl Send for Inherit {}

static INHERIT: SpinLock<Inherit> = SpinLock::new(Inherit(Vec::new()));

pub(super) fn lend(pid: u32, fds: files::Stdio) {
    INHERIT.lock().0.push((pid, fds, false));
}

pub(super) fn take_back(pid: u32) {
    let mut list = INHERIT.lock();
    if let Some(at) = list.0.iter().rposition(|e| e.0 == pid) {
        list.0.remove(at);
    }
}

pub(super) fn relend(pid: u32, fds: files::Stdio) {
    if let Some(top) = INHERIT.lock().0.iter_mut().rev().find(|e| e.0 == pid) {
        top.1 = fds;
    }
}

static PIPED: SpinLock<Vec<u32>> = SpinLock::new(Vec::new());

pub(super) fn piped(pid: u32, on: bool) {
    let mut list = PIPED.lock();
    list.retain(|&p| p != pid);
    if on {
        list.push(pid);
    }
}

pub(super) fn piped_stdin(pid: u32) -> Option<Rc<RefCell<Desc>>> {
    if !PIPED.lock().contains(&pid) {
        return None;
    }
    INHERIT.lock().0.iter().rev().find(|e| e.0 == pid).and_then(|e| e.1.first().cloned().flatten())
}

pub(super) fn stdout_piped(pid: u32) -> bool {
    INHERIT.lock().0.iter().rev().find(|e| e.0 == pid).and_then(|e| e.1.get(1).cloned().flatten()).is_some_and(|d| matches!(&*d.borrow(), Desc::Pipe(_) | Desc::File(_) | Desc::Socket(_)))
}

pub(super) fn stdin_lent(pid: u32) -> bool {
    INHERIT.lock().0.iter().rev().find(|e| e.0 == pid).is_some_and(|e| e.2)
}

pub(super) fn inherited(pid: u32, fd: usize) -> Rc<RefCell<Desc>> {
    INHERIT.lock().0.iter().rev().find(|e| e.0 == pid).and_then(|e| e.1.get(fd).cloned().flatten()).unwrap_or_else(|| files::shared(Desc::Terminal))
}

fn mark_stdin(pid: u32, stdin: Option<&Rc<RefCell<Desc>>>, on: bool) -> bool {
    let mut list = INHERIT.lock();
    let Some(top) = list.0.iter_mut().rev().find(|e| e.0 == pid) else { return false };
    let shared = match (stdin, top.1.first().cloned().flatten()) {
        (Some(a), Some(b)) => Rc::ptr_eq(a, &b),
        _ => false,
    };
    if shared {
        top.2 = on;
    }
    shared
}

pub(super) fn comm(name: &str) -> &str {
    name.strip_suffix(".app").filter(|n| !n.is_empty()).unwrap_or(name)
}

pub(super) struct Spec {
    pub(super) args: Vec<String>,
    pub(super) stdio: files::Stdio,
    pub(super) ok: bool,
}

pub fn run(ctx: &mut Ctx, _path: &str, args: &[String], input: Option<&[u8]>, out: &mut Out) -> i32 {
    let (reader, writer) = match out {
        Out::Buffer(_) => {
            let (r, w) = files::PipeEnd::pair();
            (Some(files::shared(Desc::Pipe(r))), Some(files::shared(Desc::Pipe(w))))
        }
        Out::Console => (None, None),
    };
    let stdin = input.map_or_else(|| inherited(ctx.pid, 0), |d| files::shared(Desc::Pipe(files::PipeEnd::filled(d.to_vec()))));
    let stdio = alloc::vec![Some(stdin), Some(writer.unwrap_or_else(|| inherited(ctx.pid, 1))), Some(inherited(ctx.pid, 2))];
    let (status, data) = launch(ctx, alloc::vec![Spec { args: args.to_vec(), stdio, ok: true }], reader);
    if !data.is_empty() {
        ctx.emit(out, &data);
    }
    status
}

pub(super) fn launch(ctx: &mut Ctx, specs: Vec<Spec>, capture: Option<Rc<RefCell<Desc>>>) -> (i32, Vec<u8>) {
    if CAPTURING.load(core::sync::atomic::Ordering::Acquire) {
        let name = specs.first().and_then(|s| s.args.first()).map_or("", |a| a.rsplit('/').next().unwrap_or(a));
        println!("sh: {name}: an app cannot be started from inside another app yet");
        return (126, Vec::new());
    }
    let count = specs.len();
    let mut stages = Vec::new();
    let mut status = 0;
    for (k, spec) in specs.into_iter().enumerate() {
        let last = k + 1 == count;
        if !spec.ok {
            if last {
                status = 1;
            }
            continue;
        }
        let loaded = commands::with_assignments(ctx, &spec.args, |ctx, args| match args.first().and_then(|a| find(a)) {
            Some(path) => load(ctx, &path, args),
            None => {
                println!("sh: {}: command not found", args.first().map_or("", String::as_str));
                Err(127)
            }
        });
        match loaded {
            Ok(loaded) => {
                let pid = crate::process::start(ctx.pid, ctx.user.uid, comm(&loaded.name), crate::process::Kind::App);
                let argv_refs: Vec<&str> = spec.args.iter().map(|s| s.as_str()).collect();
                crate::process::set_args(pid, &argv_refs);
                stages.push(super::group::Stage { loaded, pid, stdio: spec.stdio, last });
            }
            Err(s) if last => status = s,
            Err(_) => {}
        }
    }
    if stages.is_empty() {
        return (status, Vec::new());
    }
    let stages_stdin = stages[0].stdio.first().cloned().flatten();
    let lent = mark_stdin(ctx.pid, stages[0].stdio.first().cloned().flatten().as_ref(), true);
    let keep = ctx.keep_interrupt;
    let ran_last = stages.last().is_some_and(|s| s.last);
    let (s, data) = super::group::run_stages(ctx, stages, capture);
    ctx.keep_interrupt = keep;
    if lent {
        mark_stdin(ctx.pid, stages_stdin.as_ref(), false);
    }
    if ran_last {
        status = s;
    }
    (status, data)
}

pub(super) fn memory_limit(ctx: &Ctx) -> u64 {
    let total = ctx.info.ram_bytes;
    let (heap_used, _) = heap::usage();
    let (_, pool) = crate::dma::usage();
    let used = (mmu::kernel_size() + pool as u64 + heap_used as u64).saturating_sub(task::cache_bytes());
    let free = total.saturating_sub(used);
    task::LIMIT_CAP.min(crate::swap::process_limit(free)).max(task::MIN_LIMIT)
}

pub(super) fn environment(ctx: &Ctx) -> Vec<String> {
    let mut env: Vec<String> = Vec::new();
    env.push(format!("HOME={}", ctx.user.home));
    env.push(format!("USER={}", ctx.user.name));
    env.push(format!("PWD={}", ctx.cwd));
    let path = ctx.env.iter().find(|(k, _)| k == "PATH").map_or("/bin:/usr/bin", |(_, v)| v.as_str());
    env.push(format!("PATH={path}:/Packages:/Applications"));
    for (k, v) in ctx.env.iter() {
        if !matches!(k.as_str(), "HOME" | "USER" | "PWD" | "PATH" | "TERM" | "LANG") && !k.is_empty() && !k.contains('=') {
            env.push(format!("{k}={v}"));
        }
    }
    env.push(format!("TERM={}", if console::screen_size().is_some() { "xterm-256color" } else { "dumb" }));
    env.push(String::from("LANG=C.UTF-8"));
    if !ctx.env.iter().any(|(k, _)| k == "TZ") {
        env.push(format!("TZ={}", crate::tz::env_value()));
    }
    env.extend(session_environment(&ctx.user, |name| ctx.env.iter().any(|(k, _)| k == name)));
    env
}

pub(super) fn session_environment(user: &crate::accounts::Account, set: impl Fn(&str) -> bool) -> Vec<String> {
    let mut env = Vec::new();
    if !set("XDG_RUNTIME_DIR") {
        env.push(format!("XDG_RUNTIME_DIR={}", super::runtime::dir(user)));
    }
    if super::unavail::desktop_active() && !set("WAYLAND_DISPLAY") {
        env.push(String::from("WAYLAND_DISPLAY=wayland-0"));
    }
    env
}


pub(super) struct Usage {
    pub(super) away: u64,
    pub(super) local: u64,
    pub(super) at: u64,
    spent: u64,
}

impl Usage {
    pub(super) fn new() -> Self {
        Usage { away: 0, local: 0, at: timer::now(), spent: 0 }
    }

    pub(super) fn report(&mut self, pid: u32, task: &Task, core: Option<usize>) {
        let (away, local, span) = self.take(timer::now());
        crate::process::account(pid, away, local, span, task.memory(), core);
    }

    pub(super) fn take(&mut self, now: u64) -> (u64, u64, u64) {
        let taken = (self.away, self.local, now.saturating_sub(self.at));
        *self = Usage { away: 0, local: 0, at: now, spent: self.spent + self.away + self.local };
        taken
    }

    pub(super) fn total(&self) -> u64 {
        self.spent + self.away + self.local
    }

    pub(super) fn unreported(&self) -> u64 {
        self.away + self.local
    }
}

#[derive(Clone)]
pub(super) struct State {
    pub(super) umask: u16,
    pub(super) sigactions: Vec<(u64, [u8; SIGACTION as usize])>,
    pub(super) sigmask: [u8; SIGSET as usize],
    name: [u8; NAME_LEN as usize],
    pub(super) seccomp: super::seccomp::Seccomp,
    pub(super) nice: i32,
    pub(super) admin: super::admin::Local,
    pub(super) alt: super::altstack::Alt,
    pub(super) pdeathsig: u32,
}

impl Default for State {
    fn default() -> Self {
        Self { umask: 0o022, sigactions: Vec::new(), sigmask: [0; SIGSET as usize], name: [0; NAME_LEN as usize], seccomp: Default::default(), nice: 0, admin: super::admin::Local::default(), alt: Default::default(), pdeathsig: 0 }
    }
}

pub(super) fn run_call(ctx: &mut Ctx, task: &mut Task, out: &mut Out, state: &mut State, table: &mut files::Table, call: Call) -> Result<i64, i32> {
    crate::vfs::missed();
    match run_one(ctx, task, out, state, table, call) {
        Ok(v) if (-4095..0).contains(&v) && crate::vfs::missed() && crate::vfs::taken() => Ok(files::BLOCK),
        r => r,
    }
}

fn run_one(ctx: &mut Ctx, task: &mut Task, out: &mut Out, state: &mut State, table: &mut files::Table, call: Call) -> Result<i64, i32> {
    files::drain_notes();
    let [a0, a1, a2, a3, a4, a5, ..] = task.regs().x;
    let path_of = super::compat::path_of;
    match call {
        Call::Exit | Call::ExitGroup => Err(ctx.end(a0 as u8 as i32)),
        Call::Nanosleep => nanosleep(ctx, task, a0, 0),
        Call::ClockGettime => Ok(clock_gettime(task, a0, a1)),
        Call::ClockGetres => Ok(match syscall::resolution(a0) {
            Some(res) if a1 == 0 || task.write(a1, &res) => 0,
            Some(_) => EFAULT,
            None => EINVAL,
        }),
        Call::SetTidAddress => {
            task.set_tid_address(a0);
            Ok(1)
        }
        Call::GetTid | Call::GetPid => Ok(1),
        // The time this process has spent. What the process browser shows and
        // what a program asking here gets come from the same entry, so the two
        // cannot disagree; the rest of the record is zero because this kernel
        // does not count page faults, block input or context switches per
        // process. The `wait4` path answers the same way for a shell's child.
        Call::Getrusage => {
            let who = a0 as i64 as i32;
            if !(-1..=1).contains(&who) {
                return Ok(EINVAL);
            }
            // RUSAGE_CHILDREN (-1) is zero: a process that has waited for its
            // children is not given their time, which is what the shell's own
            // answer for a child of its own does too.
            let ticks = if who == -1 { 0 } else { crate::process::cpu_of(ctx.pid).unwrap_or(0) };
            let us = timer::ticks_to_us(ticks);
            let mut usage = [0u8; 144];
            usage[..8].copy_from_slice(&(us / 1_000_000).to_le_bytes());
            usage[8..16].copy_from_slice(&(us % 1_000_000).to_le_bytes());
            Ok(if task.write(a1, &usage) { 0 } else { EFAULT })
        }
        // A process as a descriptor, so a reference to one outlives its number.
        Call::PidfdOpen => Ok(super::pidfd::open(table, a0 as i64, a1)),
        Call::PidfdSendSignal => Ok(super::pidfd::send_signal(table, ctx.pid, a0, a1, a2, a3)),
        Call::GetPpid => Ok(0),
        // The hat call answers ENOSYS on a machine with no hat; the sound
        // calls are served wherever the mixer is built, which is every board.
        #[cfg(feature = "wyse")]
        Call::Hat => Ok(ENOSYS),
        Call::Sound(n) => Ok(crate::sound::syscall(&mut table.sound, task, n, [a0, a1, a2, a3])),
        #[cfg(not(feature = "wyse"))]
        Call::Hat => Ok(crate::hat::core0(table.uid(), [a0, a1, a2, a3])),
        Call::WinServer(n) => {
            let began = timer::now();
            let r = crate::winserver::syscall(task, table.permissions, n, [a0, a1, a2, a3, a4, a5]);
            if n == 1051 {
                let k = a0.min(7) as usize;
                WS_TIME[k].fetch_add(1, core::sync::atomic::Ordering::Relaxed);
                WS_TIME[8 + k].fetch_add(timer::now() - began, core::sync::atomic::Ordering::Relaxed);
            }
            Ok(r)
        }
        Call::GetUid => Ok(table.ruid as i64),
        Call::GetEuid => Ok(table.uid() as i64),
        Call::GetGid => Ok(table.rgid as i64),
        Call::GetEgid => Ok(table.gid() as i64),
        Call::Setuid => Ok(table.setuid(a0 as u32)),
        Call::Setgid => Ok(table.setgid(a0 as u32)),
        Call::Setreuid => Ok(table.setreuid(id(a0), id(a1))),
        Call::Setregid => Ok(table.setregid(id(a0), id(a1))),
        Call::Setresuid => Ok(table.set_uids(id(a0), id(a1), id(a2))),
        Call::Setresgid => Ok(table.set_gids(id(a0), id(a1), id(a2))),
        Call::Getresuid => Ok(ids_out(task, [a0, a1, a2], [table.ruid, table.uid(), table.suid])),
        Call::Getresgid => Ok(ids_out(task, [a0, a1, a2], [table.rgid, table.gid(), table.sgid])),
        Call::Setfsuid => Ok(table.uid() as i64),
        Call::Setfsgid => Ok(table.gid() as i64),
        Call::Getgroups => Ok(getgroups(task, table, a0, a1)),
        Call::Setgroups => Ok(setgroups(task, table, a0, a1)),
        Call::Pselect6 => pselect6(ctx, task, table, [a0, a1, a2, a3, a4]),
        Call::Uname => write_out(task, a0, &calls::utsname()),
        Call::Umask => {
            let old = state.umask;
            state.umask = a0 as u16 & 0o777;
            Ok(old as i64)
        }
        Call::Prctl if super::seccomp::prctl_option(a0) => Ok(super::seccomp::prctl(task, (super::admin::caller(ctx).1, &mut state.seccomp), &state.admin, table, [a0, a1, a2, a3, a4])),
        Call::Prctl => prctl(task, state, a0, a1),
        Call::Getrandom => getrandom(task, a0, a1, a2),
        Call::SchedYield => Ok(0),
        Call::SchedGetaffinity | Call::SchedSetaffinity => Ok(super::cores::own(task, call, a0, a1, a2, crate::smp::usable())),
        Call::Prlimit64 => Ok(rlimit(task, table, a1, a2, a3)),
        Call::Getrlimit => Ok(rlimit(task, table, a0, 0, a1)),
        Call::Setrlimit => Ok(rlimit(task, table, a0, a1, 0)),
        Call::Membarrier => Ok(if a0 == 0 && a1 == 0 { 0 } else { EINVAL }),
        Call::Rseq | Call::Clone3 => Ok(ENOSYS),
        Call::Compat(n) => Ok(super::compat::call(task, table, n, [a0, a1, a2, a3, a4, a5])),
        Call::MemfdCreate => Ok(super::shm::memfd_create(task, table, a0, a1 as u32 as u64)),
        Call::Fallocate => Ok(files::fallocate(table, a0, a1, a2, a3)),
        Call::Msync => Ok(if !a0.is_multiple_of(task::PAGE) || a2 & !7 != 0 || a2 & 5 == 5 {
            EINVAL
        } else if !task.mapped(a0, a1) {
            syscall::ENOMEM
        } else if task.msync(a0, a1, a2 & MS_SYNC != 0) {
            0
        } else {
            syscall::EIO
        }),
        Call::Shmget => Ok(super::shm::shmget(table, a0, a1, a2)),
        Call::Shmat => Ok(super::shm::shmat(task, table, a0, a1, a2)),
        Call::Shmdt => Ok(super::shm::shmdt(task, a0)),
        Call::Shmctl => Ok(super::shm::shmctl(task, table, a0, a1, a2)),
        Call::Msgget => Ok(super::msgq::msgget(table, a0, a1)),
        Call::Msgsnd => Ok(super::msgq::msgsnd(task, table, a0, a1, a2, a3)),
        Call::Msgrcv => Ok(super::msgq::msgrcv(task, table, a0, a1, a2, a3 as i64, a4)),
        Call::Msgctl => Ok(super::msgq::msgctl(task, table, a0, a1, a2)),
        Call::Semget => Ok(super::shm::semget(table, a0, a1, a2)),
        Call::Semop => Ok(super::shm::semop(task, table, a0, a1, a2, None)),
        Call::Semtimedop => Ok(super::shm::semop(task, table, a0, a1, a2, Some(a3))),
        Call::Semctl => Ok(super::shm::semctl(task, table, a0, a1, a2, a3)),
        Call::Sysinfo => {
            let (used, total) = heap::usage();
            let total = total as u64;
            write_out(task, a0, &calls::sysinfo(total.saturating_sub(used as u64), total, crate::process::list().len().min(u16::MAX as usize) as u16))
        }
        Call::RtSigaction => sigaction(task, state, a0, a1, a2),
        Call::RtSigprocmask => rt_sigprocmask(task, state, a0, a1, a2, a3),
        Call::Sigaltstack => Ok(state.alt.call(task, a0, a1)),
        Call::SetRobustList => {
            if a1 != ROBUST_LIST {
                return Ok(EINVAL);
            }
            task.set_robust(a0);
            Ok(0)
        }
        Call::GetRobustList if a0 as u32 == 0 => {
            let head = task.robust();
            Ok(robust_out(task, head, a1, a2))
        }
        Call::GetRobustList => Ok(syscall::EPERM),
        Call::Brk => Ok(task.brk(a0) as i64),
        Call::Mmap if a3 & MAP_ANON == 0 => Ok(map_file(task, table, [a0, a1, a2, a3, a4, a5])),
        Call::Mmap => match task.mmap(a0, a1, a2, a3) {
            Ok(at) => Ok(at as i64),
            Err(e) => Ok(code(e)),
        },
        Call::Munmap => Ok(match task.munmap(a0, a1) {
            Ok(()) => 0,
            Err(e) => code(e),
        }),
        Call::Mprotect => Ok(match task.mprotect(a0, a1, a2) {
            Ok(()) => 0,
            Err(e) => code(e),
        }),
        Call::Mremap => Ok(match task.mremap(a0, a1, a2, a3, a4) {
            Ok(at) => at as i64,
            Err(e) => code(e),
        }),
        Call::Madvise => Ok(match a2 {
            MADV_DONTNEED | MADV_FREE => task.discard(a0, a1).map_or_else(code, |()| 0),
            _ => 0,
        }),
        Call::Write => Ok(match files::resume_sync(task, table, a0) {
            Some(r) => r,
            None => {
                let n = files::write(ctx, task, out, table, a0, a1, a2);
                files::after_write(task, table, a0, n, false)
            }
        }),
        Call::Openat => {
            let Some(path) = path_of(task, a1) else { return Ok(EFAULT) };
            if let Some(r) = files::open_own(task, table, dirfd(a0), &path, a2) {
                return Ok(r);
            }
            Ok(files::open(table, dirfd(a0), &path, a2, a3 & !(state.umask as u64)))
        }
        Call::Pread64 => Ok(files::pread(task, table, a0, a1, a2, a3)),
        Call::Pwrite64 => Ok(match files::resume_sync(task, table, a0) {
            Some(r) => r,
            None => {
                let n = files::pwrite(task, table, a0, a1, a2, a3);
                files::after_write(task, table, a0, n, false)
            }
        }),
        Call::Lseek => Ok(files::lseek(table, a0, a1 as i32 as i64, a2)),
        Call::Fstat => Ok(files::stat(table, task, a0, a1)),
        Call::Newfstatat => {
            let Some(path) = path_of(task, a1) else { return Ok(EFAULT) };
            Ok(files::stat_path(table, task, dirfd(a0), &path, a3, a2))
        }
        Call::Statx => {
            let Some(path) = path_of(task, a1) else { return Ok(EFAULT) };
            Ok(files::statx(task, table, dirfd(a0), &path, a2, a4))
        }
        // Bramble's filesystems keep no extended attributes, and `EOPNOTSUPP` is how a filesystem
        // without them says so; `ENOSYS` would claim the call itself is missing from the kernel.
        Call::Xattr => Ok(EOPNOTSUPP),
        Call::Getdents64 => Ok(files::getdents(task, table, a0, a1, a2)),
        Call::Mknodat => {
            let Some(path) = path_of(task, a1) else { return Ok(EFAULT) };
            Ok(files::mknod(table, dirfd(a0), &path, (a2 & files::S_IFMT) | (a2 & 0o7777 & !(state.umask as u64))))
        }
        Call::Fadvise64 => Ok(if table.is_open(a0) { 0 } else { EBADF }),
        Call::Flock => Ok(files::flock(table, a0, ctx.pid, a1)),
        Call::CopyFileRange => Ok(files::copy_range(task, table, a0, a1, a2, a3, a4, a5)),
        Call::InotifyInit1 => Ok(super::event::inotify_init(table, a0)),
        Call::InotifyAddWatch => {
            let Some(path) = path_of(task, a1) else { return Ok(EFAULT) };
            Ok(super::event::inotify_add(table, a0, &path, a2))
        }
        Call::InotifyRmWatch => Ok(super::event::inotify_rm(table, a0, a1)),
        Call::Truncate => {
            let Some(path) = path_of(task, a0) else { return Ok(EFAULT) };
            Ok(files::truncate_path(table, &path, a1))
        }
        Call::Preadv | Call::Preadv2 => Ok(splice::preadv(ctx, task, table, a0, a1, a2, a3, if matches!(call, Call::Preadv2) { a5 } else { 0 }, matches!(call, Call::Preadv2))),
        Call::Pwritev | Call::Pwritev2 => Ok(match files::resume_sync(task, table, a0) {
            Some(r) => r,
            None => {
                let flags = if matches!(call, Call::Pwritev2) { a5 } else { 0 };
                let n = splice::pwritev(ctx, task, out, table, a0, a1, a2, a3, flags, matches!(call, Call::Pwritev2));
                files::after_write(task, table, a0, n, splice::wants_sync(flags))
            }
        }),
        Call::Sendfile => Ok(splice::sendfile(ctx, out, task, table, a0, a1, a2, a3)),
        Call::Splice => Ok(splice::splice(ctx, out, task, table, a0, a1, a2, a3, a4, a5)),
        Call::Tee => Ok(splice::tee(table, a0, a1, a2, a3)),
        Call::Vmsplice => Ok(splice::vmsplice(task, table, a0, a1, a2, a3)),
        Call::Getpriority => Ok(if a0 > 2 { EINVAL } else { 20 - state.nice as i64 }),
        Call::Setpriority => Ok(setpriority(state, table, a0, a2)),
        Call::Mkdirat => {
            let Some(path) = path_of(task, a1) else { return Ok(EFAULT) };
            Ok(files::mkdir(table, dirfd(a0), &path, a2 & !(state.umask as u64)))
        }
        Call::Unlinkat => {
            let Some(path) = path_of(task, a1) else { return Ok(EFAULT) };
            Ok(files::unlink(table, dirfd(a0), &path, a2))
        }
        Call::Renameat => {
            let Some(old) = path_of(task, a1) else { return Ok(EFAULT) };
            let Some(new) = path_of(task, a3) else { return Ok(EFAULT) };
            Ok(files::card_wait(task, || files::rename(table, dirfd(a0), &old, dirfd(a2), &new, 0)).unwrap_or(files::BLOCK))
        }
        Call::Renameat2 => {
            let Some(old) = path_of(task, a1) else { return Ok(EFAULT) };
            let Some(new) = path_of(task, a3) else { return Ok(EFAULT) };
            let flags = task.regs().x[4];
            Ok(files::card_wait(task, || files::rename(table, dirfd(a0), &old, dirfd(a2), &new, flags)).unwrap_or(files::BLOCK))
        }
        Call::Getcwd => Ok(files::getcwd(table, task, a0, a1)),
        Call::Chdir => {
            let Some(path) = path_of(task, a0) else { return Ok(EFAULT) };
            Ok(files::chdir(table, &path))
        }
        Call::Fchdir => Ok(files::fchdir(table, a0)),
        Call::Faccessat => {
            let Some(path) = path_of(task, a1) else { return Ok(EFAULT) };
            Ok(files::access(table, dirfd(a0), &path, a2))
        }
        Call::Fchmod => Ok(files::fchmod(table, a0, a1)),
        Call::Fchmodat => {
            let Some(path) = path_of(task, a1) else { return Ok(EFAULT) };
            Ok(files::chmod(table, dirfd(a0), &path, a2))
        }
        Call::Fchown => Ok(files::fchown(table, a0, a1, a2)),
        Call::Fchownat => {
            let Some(path) = path_of(task, a1) else { return Ok(EFAULT) };
            Ok(files::chown(table, dirfd(a0), &path, a2, a3, task.regs().x[4]))
        }
        Call::Utimensat => {
            // A null path pointer is not an error here: it is futimens(), whose file is the dirfd.
            let path = if a1 == 0 {
                None
            } else {
                match path_of(task, a1) {
                    Some(p) => Some(p),
                    None => return Ok(EFAULT),
                }
            };
            Ok(files::utimensat(table, task, dirfd(a0), path.as_deref(), a2, a3))
        }
        Call::Statfs => {
            let Some(path) = path_of(task, a0) else { return Ok(EFAULT) };
            Ok(files::statfs_path(table, task, &path, a1))
        }
        Call::Fstatfs => Ok(files::statfs_fd(table, task, a0, a1)),
        Call::Readlinkat => {
            let Some(path) = path_of(task, a1) else { return Ok(EFAULT) };
            Ok(files::readlink(table, task, dirfd(a0), &path, a2, a3))
        }
        Call::Symlinkat => {
            let Some(target) = path_of(task, a0) else { return Ok(EFAULT) };
            let Some(path) = path_of(task, a2) else { return Ok(EFAULT) };
            Ok(files::symlink(table, &target, dirfd(a1), &path))
        }
        Call::Linkat => {
            let Some(old) = path_of(task, a1) else { return Ok(EFAULT) };
            let Some(new) = path_of(task, a3) else { return Ok(EFAULT) };
            Ok(files::link(table, dirfd(a0), &old, dirfd(a2), &new, task.regs().x[4]))
        }
        Call::Ftruncate => Ok(files::truncate(table, a0, a1)),
        Call::Fsync | Call::Fdatasync => Ok(files::fsync_wait(task, table, a0)),
        Call::Sync => Ok(match files::sync_parked(task) {
            r if r == files::BLOCK => r,
            _ => 0,
        }),
        Call::Syncfs => Ok(if table.is_open(a0) { files::sync_parked(task) } else { EBADF }),
        Call::SyncFileRange => Ok(files::sync_range(task, table, a0, a1 as i64, a2 as i64, a3)),
        Call::Times => Ok(times(task, a0)),
        Call::CloseRange => Ok(files::close_range(table, a0 as u32 as u64, a1 as u32 as u64, a2, |_| {})),
        Call::Read => Ok(files::read(ctx, task, table, a0, a1, a2)),
        Call::Readv => readv(ctx, task, table, a0, a1, a2),
        Call::Writev => match files::resume_sync(task, table, a0) {
            Some(r) => Ok(r),
            None => writev(ctx, task, out, table, a0, a1, a2).map(|n| files::after_write(task, table, a0, n, false)),
        },
        Call::Close => {
            if let Some(f) = table.get(a0) {
                files::drop_locks(ctx.pid as u64, Some(f.id));
            }
            retrying(table, |t, r| files::close_wait(t, a0, r))
        }
        Call::Dup => Ok(table.dup(a0)),
        Call::Dup3 => Ok(table.dup3(a0, a1, a2 & files::O_CLOEXEC != 0)),
        Call::Fcntl => fcntl(task, table, ctx.pid, a0, a1, a2),
        Call::Ppoll => ppoll(ctx, task, table, a0, a1, a2),
        Call::Eventfd2 => Ok(super::event::eventfd(table, a0, a1)),
        Call::TimerfdCreate => Ok(super::event::timerfd(table, a0, a1)),
        Call::Signalfd4 => Ok(super::event::signalfd(task, table, a0, a1, a2, a3)),
        Call::TimerfdSettime => Ok(super::event::timer_set(task, table, a0, a1, a2, a3)),
        Call::TimerfdGettime => Ok(super::event::timer_get(task, table, a0, a1)),
        Call::EpollCreate1 => Ok(super::event::epoll_create(table, a0)),
        Call::EpollCtl => Ok(super::event::epoll_ctl(task, table, a0, a1, a2, a3)),
        Call::EpollPwait => {
            let why = if a4 != 0 { 1 } else if table.retry_until.is_some() { 2 } else if RAN_LOCAL.load(core::sync::atomic::Ordering::Relaxed) { 3 } else { 4 };
            EPOLL_WHY[0].fetch_add(1, core::sync::atomic::Ordering::Relaxed);
            EPOLL_WHY[why].fetch_add(1, core::sync::atomic::Ordering::Relaxed);
            origin(true);
            let ms = a3 as i32;
            super::event::epoll_wait(ctx, task, table, a0, a1, a2 as i32 as i64 as u64, (ms >= 0).then(|| ms as u64 * 1000))
        }
        Call::EpollPwait2 => {
            let timeout = if a3 == 0 {
                None
            } else {
                let Some(spec) = task.read(a3, TIMESPEC) else { return Ok(EFAULT) };
                let Some(us) = syscall::duration_us(&spec) else { return Ok(EINVAL) };
                Some(us)
            };
            super::event::epoll_wait(ctx, task, table, a0, a1, a2 as i32 as i64 as u64, timeout)
        }
        Call::Ioctl => ioctl(ctx, task, table, a0, a1 as u32 as u64, a2),
        Call::BrambleRun if table.permissions & crate::app::PERM_SHELL == 0 || state.seccomp.on() => Ok(syscall::EPERM),
        Call::BrambleRun => run_command(ctx, task, table, a0, a1, a2, a3, a4),
        // Every board answers this, and with the same permission checks: it is
        // how launchd starts an agent that opens a window, so a machine that did
        // not answer it could not run a login item either.
        Call::BrambleOpenApp => Ok(super::gui_jobs::open(task, table, [a0, a1, a2, a3, a4])),
        Call::ClockNanosleep => {
            let Some(now) = syscall::clock(a0) else { return Ok(EINVAL) };
            let since = if a1 & TIMER_ABSTIME != 0 { syscall::duration_us(&now).unwrap_or(0) } else { 0 };
            nanosleep(ctx, task, a2, since)
        }
        Call::Futex => {
            let fifth = task.regs().x[4];
            futex(ctx, task, a0, a1, a2, a3, fifth)
        }
        Call::Socket => Ok(sock::socket(table, a0, a1, a2)),
        Call::Socketpair => Ok(sock::socketpair(task, table, a0, a1, a3)),
        Call::Bind => Ok(sock::bind(task, table, a0, a1, a2, state.umask as u32)),
        Call::Listen => Ok(sock::listen(table, a0, a1)),
        Call::Accept => retrying(table, |t, r| sock::accept(task, t, a0, a1, a2, 0, r)),
        Call::Accept4 => retrying(table, |t, r| sock::accept(task, t, a0, a1, a2, a3, r)),
        Call::Connect => retrying(table, |t, r| sock::connect(task, t, a0, a1, a2, r)),
        Call::Getsockname => Ok(sock::name(task, table, a0, a1, a2, false)),
        Call::Getpeername => Ok(sock::name(task, table, a0, a1, a2, true)),
        Call::Sendto => retrying(table, |t, r| sock::sendto(task, t, a0, a1, a2, a3, a4, a5, r)),
        Call::Recvfrom => retrying(table, |t, r| sock::recvfrom(task, t, a0, a1, a2, a3, a4, a5, r)),
        Call::Sendmsg => retrying(table, |t, r| sock::sendmsg(task, t, a0, a1, a2, r)),
        Call::Recvmsg => retrying(table, |t, r| sock::recvmsg(task, t, a0, a1, a2, r)),
        Call::Setsockopt => Ok(sock::setsockopt(task, table, a0, a1, a2, a3, a4)),
        Call::Getsockopt => Ok(sock::getsockopt(task, table, a0, a1, a2, a3, a4)),
        Call::Shutdown => Ok(sock::shutdown(table, a0, a1)),
        Call::Mount => Ok(super::admin::mount(task, table, &state.admin, [a0, a1, a2, a3, a4])),
        Call::Umount2 => Ok(super::admin::umount(task, table, &state.admin, a0, a1)),
        Call::Chroot => Ok(super::admin::chroot(task, table, &state.admin, a0)),
        Call::Sethostname => Ok(super::admin::set_name(task, table, &state.admin, a0, a1, false)),
        Call::Setdomainname => Ok(super::admin::set_name(task, table, &state.admin, a0, a1, true)),
        Call::Reboot => super::admin::reboot(ctx, task, table, &state.admin, [a0, a1, a2, a3]),
        Call::Settimeofday => Ok(super::admin::settimeofday(task, table, &state.admin, a0, a1)),
        Call::ClockSettime => Ok(super::admin::clock_settime(task, table, &state.admin, a0, a1)),
        Call::Adjtimex => Ok(super::admin::adjtime(task, table, &state.admin, 0, a0)),
        Call::ClockAdjtime => Ok(super::admin::adjtime(task, table, &state.admin, a0, a1)),
        Call::MqOpen => Ok(super::mqueue::open(task, table, super::admin::mq_admin(&state.admin, table), [a0, a1, a2, a3], state.umask)),
        Call::MqUnlink => Ok(super::mqueue::unlink(task, table.uid(), a0)),
        Call::MqTimedsend => {
            let from = super::admin::caller(ctx).0;
            retrying(table, |t, r| super::mqueue::send(task, t, [a0, a1, a2, a3, a4], from, r))
        }
        Call::MqTimedreceive => retrying(table, |t, r| super::mqueue::receive(task, t, [a0, a1, a2, a3, a4], r)),
        Call::MqNotify => Ok(super::mqueue::notify(task, table, a0, a1, super::admin::caller(ctx).0)),
        Call::MqGetsetattr => Ok(super::mqueue::getsetattr(task, table, a0, a1, a2)),
        Call::Getcpu => Ok(super::admin::getcpu(task, a0, a1)),
        Call::SchedSetparam | Call::SchedSetscheduler | Call::SchedGetscheduler | Call::SchedGetparam | Call::SchedRrGetInterval => {
            Ok(super::admin::sched(ctx, task, table, &mut state.admin, call, [a0, a1, a2]))
        }
        Call::SchedSetattr | Call::SchedGetattr if a0 != 0 && a0 as u32 != super::admin::caller(ctx).1 && a0 as u32 != crate::process::current() => Ok(syscall::ESRCH),
        Call::SchedSetattr => {
            let admin = super::admin::nice_admin(&state.admin, table);
            Ok(super::schedattr::set(task, state, table, admin, a1, a2))
        }
        Call::SchedGetattr => Ok(super::schedattr::get(task, state, a1, a2, a3)),
        Call::SchedGetPriorityMax => Ok(super::admin::priority_bound(a0, true)),
        Call::SchedGetPriorityMin => Ok(super::admin::priority_bound(a0, false)),
        Call::Mlock => Ok(super::admin::mlock(task, table, &mut state.admin, a0, a1, 0)),
        Call::Mlock2 => Ok(super::admin::mlock(task, table, &mut state.admin, a0, a1, a2)),
        Call::Munlock => Ok(super::admin::munlock(task, &mut state.admin, a0, a1)),
        Call::Mlockall => Ok(super::admin::mlockall(task, table, &mut state.admin, a0)),
        Call::Munlockall => Ok(super::admin::munlockall(task, &mut state.admin)),
        Call::Swapon => Ok(super::swapcmd::swapon_call(task, table, &state.admin, a0, a1)),
        Call::Swapoff => Ok(super::swapcmd::swapoff_call(task, table, &state.admin, a0)),
        Call::Personality => Ok(super::admin::personality(&mut state.admin, a0)),
        Call::Capget => Ok(super::admin::capget(ctx, task, table, &state.admin, a0, a1)),
        Call::Capset => Ok(super::admin::capset(ctx, task, table, &mut state.admin, a0, a1)),
        Call::RestartSyscall => Ok(syscall::EINTR),
        Call::Clone
        | Call::Execve
        | Call::Wait4
        | Call::Kill
        | Call::Tkill
        | Call::Tgkill
        | Call::Pipe2
        | Call::Setpgid
        | Call::Getpgid
        | Call::Getsid
        | Call::Setsid
        | Call::RtSigreturn
        | Call::Setitimer
        | Call::Getitimer
        | Call::TimerCreate
        | Call::TimerSettime
        | Call::TimerGettime
        | Call::TimerGetoverrun
        | Call::TimerDelete
        | Call::RtSigtimedwait
        | Call::RtSigsuspend
        | Call::Waitid
        | Call::RtSigpending
        | Call::Ptrace
        | Call::ProcessVmReadv
        | Call::ProcessVmWritev
        | Call::Seccomp
        | Call::IoUring => Ok(ENOSYS),
    }
}

static MAPS: [core::sync::atomic::AtomicU64; 16] = [const { core::sync::atomic::AtomicU64::new(0) }; 16];

fn map_part(i: usize, since: u64) -> u64 {
    let now = timer::now();
    MAPS[2 * i].fetch_add(1, core::sync::atomic::Ordering::Relaxed);
    MAPS[2 * i + 1].fetch_add(now.saturating_sub(since), core::sync::atomic::Ordering::Relaxed);
    now
}

pub fn map_parts() -> [u64; 16] {
    core::array::from_fn(|i| {
        let v = MAPS[i].load(core::sync::atomic::Ordering::Relaxed);
        if i % 2 == 1 { timer::ticks_to_us(v) } else { v }
    })
}

fn map_file(task: &mut Task, table: &files::Table, args: [u64; 6]) -> i64 {
    let t = timer::now();
    let r = map_file_inner(task, table, args);
    let [_, _, prot, flags, _, _] = args;
    map_part(if matches!(flags & MAP_TYPE, MAP_SHARED | MAP_SHARED_VALIDATE) { 0 } else if prot & PROT_EXEC != 0 { 1 } else { 2 }, t);
    r
}

fn map_file_inner(task: &mut Task, table: &files::Table, [at, len, prot, flags, fd, offset]: [u64; 6]) -> i64 {
    let Some(desc) = table.desc(fd) else { return EBADF };
    if matches!(&*desc.borrow(), files::Desc::Device(super::dev::Device::Zero)) {
        return task.mmap(at, len, prot, flags | MAP_ANON).map_or_else(code, |b| b as i64);
    }
    // The 3D GPU descriptor only exists where the GPU does; on the Wyse
    // no process can hold one, so the arm is out.
    #[cfg(not(feature = "wyse"))]
    if let files::Desc::Device(super::dev::Device::Gpu(client)) = &*desc.borrow() {
        if flags & MAP_TYPE != MAP_SHARED || prot & PROT_EXEC != 0 {
            return EINVAL;
        }
        return match crate::v3d::map(*client, offset, len) {
            Ok((pages, size, keep)) => task
                .map_object(at, len, prot, flags, (task::Object::device(pages, size, alloc::boxed::Box::new(keep)), 0, true))
                .map_or_else(code, |b| b as i64),
            Err(e) => e,
        };
    }
    if let files::Desc::Shm(m) = &*desc.borrow() {
        if !offset.is_multiple_of(task::PAGE) || len == 0 {
            return EINVAL;
        }
        return super::shm::map(task, m, [at, len, prot, flags, offset]).map_or_else(code, |b| b as i64);
    }
    let Some(file) = table.get(fd) else { return ENODEV };
    let shared = matches!(flags & MAP_TYPE, MAP_SHARED | MAP_SHARED_VALIDATE);
    if offset % crate::task::PAGE != 0 || len == 0 || (!shared && flags & MAP_TYPE != MAP_PRIVATE) {
        return EINVAL;
    }
    if !file.readable || (shared && prot & PROT_WRITE != 0 && !file.writable) {
        return syscall::EACCES;
    }
    if shared && prot & PROT_EXEC == 0 {
        let Some(node) = vfs::with(|fs| fs.node(file.id)).flatten() else { return ENODEV };
        if node.is_dir() {
            return ENODEV;
        }
        let Some(object) = task::file_object(vfs::inode(file.id), node.len) else { return syscall::ENOMEM };
        return task.map_object(at, len, prot, flags, (object, offset, file.writable)).map_or_else(code, |b| b as i64);
    }
    let t = timer::now();
    let path = vfs::with(|fs| fs.path(file.id)).unwrap_or_default();
    map_part(5, t);
    if prot & PROT_EXEC != 0 {
        match files::card_wait(task, || library(table, file.id, &path)) {
            None => return files::BLOCK,
            Some(Err(e)) => return e,
            Some(Ok(())) => map_part(3, t),
        };
    }
    if let Some(v) = super::lazymap::map(task, file.id, &path, [at, len, prot, flags, offset]) {
        return v;
    }
    map_part(4, timer::now());
    let base = match task.mmap(at, len, PROT_READ | PROT_WRITE, (flags & !MAP_TYPE) | MAP_PRIVATE | MAP_ANON) {
        Ok(b) => b,
        Err(e) => return code(e),
    };
    let fail = |task: &mut Task, e: i64| {
        let _ = task.munmap(base, len);
        e
    };
    let mut buf = Vec::new();
    if buf.try_reserve(len.min(MAP_CHUNK) as usize).is_err() {
        return fail(task, syscall::ENOMEM);
    }
    buf.resize(len.min(MAP_CHUNK) as usize, 0);
    let mut done = 0u64;
    while done < len {
        let want = (len - done).min(MAP_CHUNK) as usize;
        match crate::vfs::with(|fs| fs.read_at(file.id, offset + done, &mut buf[..want])).unwrap_or(Err(crate::vfs::Error::NotFound)) {
            Ok(0) => break,
            Ok(n) if task.write(base + done, &buf[..n]) => done += n as u64,
            Ok(_) => return fail(task, EFAULT),
            Err(e) => return fail(task, files::code(e)),
        }
    }
    if prot != PROT_READ | PROT_WRITE
        && let Err(e) = task.mprotect(base, len, prot)
    {
        return fail(task, code(e));
    }
    if let Some(path) = vfs::with(|fs| fs.path(file.id)) {
        task.name_copy(base, len, &path, offset);
    }
    base as i64
}

fn library(table: &files::Table, id: usize, path: &str) -> Result<(), i64> {
    if !app::library_allowed(path, &table.exe) {
        println!("{path}: refused, libraries load only from /lib, /usr/lib and the program's own folder");
        return Err(syscall::EACCES);
    }
    let mut read = |at: u64, len: usize| {
        let mut buf = alloc::vec![0u8; len];
        vfs::with(|fs| fs.read_at(id, at, &mut buf)).and_then(Result::ok).filter(|&n| n == len).map(|_| buf)
    };
    let textrel = vfs::names::verdict(id).unwrap_or_else(|| {
        let t = timer::now();
        vfs::names::begin_verdict(id);
        let v = app::text_relocations(&mut read);
        if !task::pagein::waiting() && vfs::names::keep_verdict(id, v) {
            map_part(7, t);
        }
        map_part(6, t);
        v
    });
    if textrel {
        println!("{path}: refused, it has text relocations, which would make its code writable; rebuild it with -fPIC");
        return Err(syscall::EACCES);
    }
    Ok(())
}

pub(super) fn setpriority(state: &mut State, table: &files::Table, which: u64, prio: u64) -> i64 {
    if which > 2 {
        return EINVAL;
    }
    let nice = (prio as i32).clamp(-20, 19);
    if nice < state.nice && table.uid() != 0 {
        return syscall::EACCES;
    }
    state.nice = nice;
    0
}

fn readv(ctx: &mut Ctx, task: &mut Task, table: &mut files::Table, fd: u64, iov: u64, count: u64) -> Result<i64, i32> {
    if count > IOV_MAX {
        return Ok(EINVAL);
    }
    let Some(raw) = task.read(iov, count * IOVEC) else { return Ok(EFAULT) };
    let mut total = 0u64;
    for chunk in raw.chunks(IOVEC as usize) {
        let base = u64::from_le_bytes(chunk[..8].try_into().unwrap());
        let len = u64::from_le_bytes(chunk[8..].try_into().unwrap());
        if len == 0 {
            continue;
        }
        let n = files::read(ctx, task, table, fd, base, len);
        if n <= 0 {
            return Ok(if total == 0 { n } else { total as i64 });
        }
        total += n as u64;
        if (n as u64) < len {
            break;
        }
    }
    Ok(total as i64)
}

fn writev(ctx: &mut Ctx, task: &mut Task, out: &mut Out, table: &mut files::Table, fd: u64, iov: u64, count: u64) -> Result<i64, i32> {
    if !table.is_open(fd) {
        return Ok(EBADF);
    }
    if count > IOV_MAX {
        return Ok(EINVAL);
    }
    let Some(raw) = task.read(iov, count * IOVEC) else { return Ok(EFAULT) };
    let mut total = 0i64;
    for chunk in raw.chunks(IOVEC as usize) {
        let base = u64::from_le_bytes(chunk[..8].try_into().unwrap());
        let full = u64::from_le_bytes(chunk[8..].try_into().unwrap());
        // An entry longer than WRITE_MAX is written in WRITE_MAX pieces until it
        // is done. It used to be cut to WRITE_MAX and the next entry written
        // straight after, so the file got the first 64 KiB of each entry and the
        // caller was told the count of a stream that was not there (localedef's
        // 340 KiB locale files came out at 64 KiB). A short piece ends the call,
        // as on a pipe or a full disk. Cost: none for entries up to 64 KiB.
        let mut done = 0u64;
        while done < full {
            let len = (full - done).min(WRITE_MAX);
            let n = files::write(ctx, task, out, table, fd, base + done, len);
            if n < 0 {
                return Ok(if total == 0 { n } else { total });
            }
            total += n;
            done += n as u64;
            if ctx.interrupted {
                return Err(ctx.end(128 + SIGPIPE));
            }
            if (n as u64) < len {
                return Ok(total);
            }
        }
    }
    Ok(total)
}

pub(super) fn fcntl(task: &mut Task, table: &mut files::Table, pid: u32, fd: u64, cmd: u64, arg: u64) -> Result<i64, i32> {
    let Some(desc) = table.desc(fd) else { return Ok(EBADF) };
    let owner = if matches!(cmd, F_OFD_GETLK | F_OFD_SETLK | F_OFD_SETLKW) { files::ofd_owner(&desc) } else { pid as u64 };
    Ok(match cmd {
        F_GETLK | F_OFD_GETLK => files::record_lock(table, task, fd, owner, pid, files::LockOp::Get, arg),
        F_SETLK | F_OFD_SETLK => files::record_lock(table, task, fd, owner, pid, files::LockOp::Set, arg),
        F_SETLKW | F_OFD_SETLKW => files::record_lock(table, task, fd, owner, pid, files::LockOp::Wait, arg),
        F_DUPFD | F_DUPFD_CLOEXEC => table.dup_from(fd, arg, cmd == F_DUPFD_CLOEXEC),
        F_ADD_SEALS => super::shm::seals(table, fd, Some(arg as u32)),
        F_GET_SEALS => super::shm::seals(table, fd, None),
        F_GETFD => table.cloexec(fd).map_or(EBADF, |c| c as i64),
        F_SETFD => {
            table.set_cloexec(fd, arg & FD_CLOEXEC != 0);
            0
        }
        F_GETFL => match &*desc.borrow() {
            files::Desc::File(f) => (if !f.writable { 0 } else if f.readable { 2 } else { 1 }) | if f.append { O_APPEND as i64 } else { 0 } | if f.nonblock { files::O_NONBLOCK as i64 } else { 0 },
            files::Desc::Pipe(end) => (if end.nonblock { files::O_NONBLOCK as i64 } else { 0 }) | if end.is_write() { 1 } else { 0 },
            files::Desc::Socket(s) => s.flags(),
            files::Desc::Pty(p) => 2 | if p.nonblock { files::O_NONBLOCK as i64 } else { 0 },
            files::Desc::Tun(t) => 2 | if t.nonblock { files::O_NONBLOCK as i64 } else { 0 },
            files::Desc::Device(_) | files::Desc::Terminal => 2,
            files::Desc::Proc(_) => 0,
            files::Desc::Event(e) => e.access() | if e.nonblock { files::O_NONBLOCK as i64 } else { 0 },
            files::Desc::Shm(m) => (if m.writable { if m.readable { 2 } else { 1 } } else { 0 }) | if m.append { O_APPEND as i64 } else { 0 },
            files::Desc::Sound(s) => 1 | if s.nonblock() { files::O_NONBLOCK as i64 } else { 0 },
            // A process descriptor is only ever open for reading, and there is
            // nothing to set on it.
            files::Desc::Pidfd(_) => 0,
        },
        F_SETFL => {
            match &mut *desc.borrow_mut() {
                files::Desc::File(f) => {
                    f.append = arg & O_APPEND != 0;
                    f.nonblock = arg & files::O_NONBLOCK != 0;
                }
                files::Desc::Shm(m) => m.append = arg & O_APPEND != 0,
                files::Desc::Event(e) => e.nonblock = arg & files::O_NONBLOCK != 0,
                files::Desc::Pipe(end) => end.nonblock = arg & files::O_NONBLOCK != 0,
                files::Desc::Socket(s) => s.nonblock = arg & files::O_NONBLOCK != 0,
                files::Desc::Pty(p) => p.nonblock = arg & files::O_NONBLOCK != 0,
                files::Desc::Sound(s) => s.set_nonblock(arg & files::O_NONBLOCK != 0),
                files::Desc::Tun(end) => end.nonblock = arg & files::O_NONBLOCK != 0,
                _ => {}
            }
            0
        }
        _ => EINVAL,
    })
}

static PPOLL_WHY: [core::sync::atomic::AtomicU64; 19] = [const { core::sync::atomic::AtomicU64::new(0) }; 19];
static EPOLL_WHY: [core::sync::atomic::AtomicU64; 5] = [const { core::sync::atomic::AtomicU64::new(0) }; 5];
static WS_TIME: [core::sync::atomic::AtomicU64; 16] = [const { core::sync::atomic::AtomicU64::new(0) }; 16];

pub fn epoll_whys() -> [u64; 5] {
    EPOLL_WHY.each_ref().map(|c| c.load(core::sync::atomic::Ordering::Relaxed))
}

pub fn ws_times() -> [u64; 16] {
    WS_TIME.each_ref().map(|c| c.load(core::sync::atomic::Ordering::Relaxed))
}
pub(super) static RAN_LOCAL: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
pub(super) static ORIGIN: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);
static POLL_ORIGIN: [core::sync::atomic::AtomicU64; 16] = [const { core::sync::atomic::AtomicU64::new(0) }; 16];

pub fn poll_origins() -> [u64; 16] {
    POLL_ORIGIN.each_ref().map(|c| c.load(core::sync::atomic::Ordering::Relaxed))
}

static POLL_WASTED: [core::sync::atomic::AtomicU64; 16] = [const { core::sync::atomic::AtomicU64::new(0) }; 16];

pub fn poll_wasted() -> [u64; 16] {
    POLL_WASTED.each_ref().map(|c| c.load(core::sync::atomic::Ordering::Relaxed))
}

pub(super) fn wasted(nr: u64, why: usize) {
    let base = match syscall::call(nr) {
        Some(Call::Ppoll) => 0,
        Some(Call::EpollPwait) => 8,
        _ => return,
    };
    POLL_WASTED[base + why.min(7)].fetch_add(1, core::sync::atomic::Ordering::Relaxed);
}

fn origin(epoll: bool) {
    let o = if RAN_LOCAL.load(core::sync::atomic::Ordering::Relaxed) { 7 } else { ORIGIN.load(core::sync::atomic::Ordering::Relaxed).min(7) };
    POLL_ORIGIN[o + if epoll { 8 } else { 0 }].fetch_add(1, core::sync::atomic::Ordering::Relaxed);
}

pub fn ppoll_whys() -> [u64; 19] {
    PPOLL_WHY.each_ref().map(|c| c.load(core::sync::atomic::Ordering::Relaxed))
}

fn ppoll(ctx: &mut Ctx, task: &mut Task, table: &mut files::Table, fds: u64, count: u64, timeout: u64) -> Result<i64, i32> {
    if count > table.nofile[0].max(64) {
        return Ok(EINVAL);
    }
    let Some(raw) = task.read(fds, count * POLLFD) else { return Ok(EFAULT) };
    PPOLL_WHY[0].fetch_add(1, core::sync::atomic::Ordering::Relaxed);
    origin(false);
    if table.retry_until.is_some() {
        PPOLL_WHY[1].fetch_add(1, core::sync::atomic::Ordering::Relaxed);
    }
    let worst = raw.chunks(POLLFD as usize).filter_map(|c| table.desc(i32::from_le_bytes(c[..4].try_into().unwrap()) as u64)).map(|d| d.borrow().kind_of()).max().unwrap_or(2);
    PPOLL_WHY[worst].fetch_add(1, core::sync::atomic::Ordering::Relaxed);
    if worst == 2 {
        let sub = if task.regs().x[3] != 0 { 14 } else if count > 64 { 15 } else if table.retry_until.is_some() { 16 } else if RAN_LOCAL.load(core::sync::atomic::Ordering::Relaxed) { 17 } else { 18 };
        PPOLL_WHY[sub].fetch_add(1, core::sync::atomic::Ordering::Relaxed);
    }
    let until = match table.retry_until.take() {
        Some(t) => Some(t),
        None if timeout == 0 => None,
        None => {
            let Some(spec) = task.read(timeout, TIMESPEC) else { return Ok(EFAULT) };
            let Some(us) = syscall::duration_us(&spec) else { return Ok(EINVAL) };
            Some(timer::deadline_us(us))
        }
    };
    loop {
        let wants_input = raw.chunks(POLLFD as usize).any(|c| {
            let fd = i32::from_le_bytes(c[..4].try_into().unwrap());
            fd >= 0 && u16::from_le_bytes(c[4..6].try_into().unwrap()) & POLLIN != 0 && table.is_terminal(fd as u64)
        });
        let waiting = if wants_input {
            let r = table.tty.borrow_mut().readable(ctx);
            match r {
                Some(r) => r,
                None => return Err(ctx.end(128 + SIGINT)),
            }
        } else {
            false
        };
        let mut ready = 0u64;
        let mut out = Vec::new();
        let mut stirs = Some(files::Stirs::start());
        for chunk in raw.chunks(POLLFD as usize) {
            let fd = i32::from_le_bytes(chunk[..4].try_into().unwrap());
            let events = u16::from_le_bytes(chunk[4..6].try_into().unwrap());
            let mut revents = 0u16;
            if fd >= 0 {
                match table.desc(fd as u64) {
                    None => revents |= POLLNVAL,
                    Some(desc) => match &*desc.borrow() {
                        files::Desc::Terminal => {
                            if waiting && events & POLLIN != 0 {
                                revents |= POLLIN;
                            }
                            revents |= events & POLLOUT;
                        }
                        files::Desc::Pipe(end) => {
                            let (readable, writable, closed) = end.poll();
                            if readable && events & POLLIN != 0 {
                                revents |= POLLIN;
                            }
                            if writable && events & POLLOUT != 0 {
                                revents |= POLLOUT;
                            }
                            if closed {
                                revents |= if end.is_write() { POLLERR } else { POLLHUP };
                            }
                        }
                        files::Desc::Socket(s) => revents |= mask(s.poll(), events),
                        files::Desc::Pty(p) => revents |= mask(p.poll(), events),
                        files::Desc::Event(e) => {
                            let (r, w) = e.poll();
                            revents |= mask((r, w, false), events);
                        }
                        // A process descriptor is readable once the process it
                        // names has ended, and nothing else. The arm is not
                        // guarded on that, or the match would not cover it.
                        files::Desc::Pidfd(h) => if h.ready() { revents |= events & POLLIN },
                        files::Desc::Sound(s) => revents |= mask(s.poll(), events),
                        files::Desc::Tun(t) => {
                            let (r, w, e) = crate::net::tun::poll_state(t.token);
                            revents |= mask((r, w, e), events);
                        }
                        files::Desc::File(_) | files::Desc::Device(_) | files::Desc::Proc(_) | files::Desc::Shm(_) => revents |= events & (POLLIN | POLLOUT),
                    },
                }
            }
            if revents != 0 {
                ready += 1;
            }
            out.extend_from_slice(&revents.to_le_bytes());
        }
        if ready > 0 || ctx.poll() {
            if ctx.interrupted {
                return Err(ctx.end(128 + SIGINT));
            }
            let Some(raw) = task.read(fds, count * POLLFD) else { return Ok(EFAULT) };
            let mut patched = Vec::new();
            for (chunk, revents) in raw.chunks(POLLFD as usize).zip(out.chunks(2)) {
                patched.extend_from_slice(&chunk[..6]);
                patched.extend_from_slice(revents);
            }
            return Ok(if task.write(fds, &patched) { ready as i64 } else { EFAULT });
        }
        if let Some(end) = until
            && timer::now() >= end
        {
            return Ok(0);
        }
        if super::event::scheduled_wait(table) {
            for chunk in raw.chunks(POLLFD as usize) {
                let fd = i32::from_le_bytes(chunk[..4].try_into().unwrap());
                if fd >= 0
                    && let Some(desc) = table.desc(fd as u64)
                {
                    files::Stirs::add(&mut stirs, &desc.borrow());
                }
            }
            table.retry_until = until;
            table.stirs = stirs;
            return Ok(files::BLOCK);
        }
        match until {
            Some(end) => timer::wake_at(timer::deadline_us(SLICE_US).min(end)),
            None => timer::wake_at(timer::deadline_us(SLICE_US)),
        }
    }
}

const COMMAND_MAX: u64 = 4096;

#[allow(clippy::too_many_arguments)]
fn run_command(ctx: &mut Ctx, task: &mut Task, table: &mut files::Table, line: u64, len: u64, buf: u64, cap: u64, status_at: u64) -> Result<i64, i32> {
    if len > COMMAND_MAX {
        return Ok(EINVAL);
    }
    let Some(raw) = task.read(line, len) else { return Ok(EFAULT) };
    let Ok(text) = core::str::from_utf8(&raw) else { return Ok(EINVAL) };
    let saved_cwd = core::mem::replace(ctx.cwd, table.cwd.clone());
    let keep = core::mem::replace(&mut ctx.keep_interrupt, false);
    let (status_before, action_before, logout_before) = (ctx.status, ctx.action.take(), ctx.logout);
    if CAPTURING.swap(true, core::sync::atomic::Ordering::AcqRel) {
        return Ok(syscall::EBUSY);
    }
    let capturing = Capturing;
    let sink = console::capture();
    let status = super::parse::run_line(text, ctx);
    drop(capturing);
    if ctx.action.is_some() || ctx.logout {
        println!("{text}: restart, shut down and log out work in the shell, not here");
    }
    let output = console::end_capture(sink);
    ctx.action = action_before;
    ctx.logout = logout_before;
    ctx.status = status_before;
    ctx.interrupted = false;
    ctx.keep_interrupt = keep;
    *ctx.cwd = saved_cwd;
    let take = output.len().min(cap as usize);
    if !task.write(buf, &output[..take]) {
        return Ok(EFAULT);
    }
    if status_at != 0 && !task.write(status_at, &status.to_le_bytes()) {
        return Ok(EFAULT);
    }
    Ok(output.len() as i64)
}

/// `ioctl` on `/dev/net/tun`: the public `TUNSETIFF` and `TUNGETIFF` of the Linux
/// interface (an `ifreq` of 40 bytes, `IFF_TUN` with `IFF_NO_PI` and nothing else),
/// and one Bramble command line of text for the settings Linux asks netlink about.
/// The reply of a refused `TUNSETCONF` goes to the kernel log, where the program
/// that sent it can be found beside the reason.
fn tun_ioctl(ctx: &mut Ctx, task: &mut Task, desc: &mut files::Desc, request: u64, arg: u64) -> Result<i64, i32> {
    const IFF_TUN: u16 = 0x0001;
    const IFF_NO_PI: u16 = 0x1000;
    let files::Desc::Tun(t) = desc else { return Ok(syscall::ENOTTY) };
    match request {
        TUNSETIFF => {
            let Some(iff) = task.read(arg, 40) else { return Ok(EFAULT) };
            let mut end = 0;
            while end < 16 && iff[end] != 0 {
                end += 1;
            }
            let Ok(name) = core::str::from_utf8(&iff[..end]) else { return Ok(syscall::EINVAL) };
            let flags = u16::from_le_bytes([iff[16], iff[17]]);
            if flags & IFF_TUN == 0 || flags & IFF_NO_PI == 0 || flags & !(IFF_TUN | IFF_NO_PI | 0x4000) != 0 {
                return Ok(syscall::EINVAL);
            }
            if let Some(held) = &t.name {
                return if held == name { Ok(0) } else { Ok(syscall::EBUSY) };
            }
            match crate::net::tun::attach(name, ctx.pid as u64) {
                Ok(token) => {
                    t.token = token;
                    t.name = Some(alloc::string::String::from(name));
                    Ok(0)
                }
                Err(e) => Ok(i64::from(e)),
            }
        }
        TUNGETIFF => {
            let Some((name, flags)) = crate::net::tun::iface(t.token) else { return Ok(syscall::ENOTTY) };
            let mut out = [0u8; 40];
            out[..name.len()].copy_from_slice(name.as_bytes());
            out[16..18].copy_from_slice(&flags.to_le_bytes());
            Ok(if task.write(arg, &out) { 0 } else { EFAULT })
        }
        TUNSETCONF => {
            if t.token == 0 {
                return Ok(syscall::ENOTTY);
            }
            let Some(raw) = task.read(arg, 512) else { return Ok(EFAULT) };
            let n = raw.iter().position(|&b| b == 0).unwrap_or(raw.len());
            let Ok(line) = core::str::from_utf8(&raw[..n]) else { return Ok(syscall::EINVAL) };
            match crate::net::tun::configure(t.token, line) {
                Ok(answer) => {
                    crate::console::log_line(&alloc::format!("tun: {}: {}", t.name.clone().unwrap_or_default(), answer));
                    Ok(0)
                }
                Err(why) => {
                    crate::console::log_line(&alloc::format!("tun: {}: {}", t.name.clone().unwrap_or_default(), why));
                    Ok(syscall::EINVAL)
                }
            }
        }
        TUNGETCONF => {
            if t.token == 0 {
                return Ok(syscall::ENOTTY);
            }
            let Some(raw) = task.read(arg, 512) else { return Ok(EFAULT) };
            let n = raw.iter().position(|&b| b == 0).unwrap_or(raw.len());
            let Ok(line) = core::str::from_utf8(&raw[..n]) else { return Ok(syscall::EINVAL) };
            match crate::net::tun::configure(t.token, line) {
                Ok(answer) => {
                    let mut out = [0u8; 512];
                    let bytes = answer.as_bytes();
                    let n = bytes.len().min(511);
                    out[..n].copy_from_slice(&bytes[..n]);
                    Ok(if task.write(arg, &out) { 0 } else { EFAULT })
                }
                Err(why) => {
                    crate::console::log_line(&alloc::format!("tun: {}: {}", t.name.clone().unwrap_or_default(), why));
                    Ok(syscall::EINVAL)
                }
            }
        }
        _ => Ok(syscall::ENOTTY),
    }
}

fn ioctl(ctx: &mut Ctx, task: &mut Task, table: &mut files::Table, fd: u64, request: u64, arg: u64) -> Result<i64, i32> {
    let Some(desc) = table.desc(fd) else { return Ok(EBADF) };
    // The 3D GPU is out of the wyse build, so no ioctl can reach it.
    #[cfg(not(feature = "wyse"))]
    {
        let gpu = match *desc.borrow() {
            files::Desc::Device(super::dev::Device::Gpu(client)) => Some(client),
            _ => None,
        };
        if let Some(client) = gpu
            && !matches!(request, FIOCLEX | FIONCLEX)
        {
            let mut retry = table.retry_until.take();
            let v = crate::v3d::ioctl(client, task, &mut retry, request, arg);
            table.retry_until = if v.is_none() { retry } else { None };
            return Ok(v.unwrap_or(files::BLOCK));
        }
    }
    match request {
        FIONBIO => {
            let Some(v) = task.read(arg, 4) else { return Ok(EFAULT) };
            let on = u32::from_le_bytes([v[0], v[1], v[2], v[3]]) != 0;
            match &mut *desc.borrow_mut() {
                files::Desc::Pipe(end) => end.nonblock = on,
                files::Desc::Socket(s) => s.nonblock = on,
                files::Desc::Pty(p) => p.nonblock = on,
                files::Desc::Tun(t) => t.nonblock = on,
                files::Desc::Sound(s) => s.set_nonblock(on),
                _ => {}
            }
            return Ok(0);
        }
        FIOCLEX | FIONCLEX => return Ok(if table.set_cloexec(fd, request == FIOCLEX) { 0 } else { EBADF }),
        FIONREAD => {
            let n = match &*desc.borrow() {
                files::Desc::Pipe(end) => end.queued(),
                files::Desc::Socket(s) => s.queued(),
                files::Desc::Pty(p) => p.queued(),
                files::Desc::Event(e) => e.queued(),
                _ => 0,
            } as u32;
            return write_out(task, arg, &n.to_le_bytes());
        }
        _ if matches!(*desc.borrow(), files::Desc::Tun(_)) => return tun_ioctl(ctx, task, &mut desc.borrow_mut(), request, arg),
        _ if matches!(*desc.borrow(), files::Desc::Pty(_)) => {
            let mut opened = None;
            let r = match &*desc.borrow() {
                files::Desc::Pty(p) => pty_ioctl(task, p, request, arg, &mut opened),
                _ => Ok(syscall::ENOTTY),
            };
            if let Some((peer, cloexec)) = opened {
                return Ok(table.install(files::Desc::Pty(peer), cloexec).map_or(syscall::EMFILE, |fd| fd as i64));
            }
            return r;
        }
        _ if matches!(*desc.borrow(), files::Desc::Sound(_)) => {
            let files::Desc::Sound(s) = &mut *desc.borrow_mut() else { return Ok(syscall::ENOTTY) };
            return Ok(super::oss::ioctl(task, s, request, arg));
        }
        _ if !matches!(*desc.borrow(), files::Desc::Terminal) => return Ok(syscall::ENOTTY),
        _ => {}
    }
    match request {
        TIOCGWINSZ => {
            let (cols, rows) = console::screen_size().unwrap_or((80, 24));
            let mut out = [0u8; 8];
            out[..2].copy_from_slice(&(rows as u16).to_le_bytes());
            out[2..4].copy_from_slice(&(cols as u16).to_le_bytes());
            write_out(task, arg, &out)
        }
        TCGETS => {
            let t = table.tty.borrow().termios();
            write_out(task, arg, &t)
        }
        TCSETS | TCSETSW | TCSETSF => {
            let Some(data) = task.read(arg, super::tty::TERMIOS as u64) else { return Ok(EFAULT) };
            table.tty.borrow_mut().set_termios(ctx, &data, request == TCSETSF);
            Ok(0)
        }
        _ => Ok(syscall::ENOTTY),
    }
}

fn pty_ioctl(task: &mut Task, p: &super::dev::PtyEnd, request: u64, arg: u64, opened: &mut Option<(super::dev::PtyEnd, bool)>) -> Result<i64, i32> {
    match request {
        TCGETS => write_out(task, arg, &p.termios()),
        TCSETS | TCSETSW | TCSETSF => {
            let Some(data) = task.read(arg, super::tty::TERMIOS as u64) else { return Ok(EFAULT) };
            p.set_termios(&data, request == TCSETSF);
            Ok(0)
        }
        TIOCGWINSZ => write_out(task, arg, &p.winsize()),
        TIOCSWINSZ => {
            let Some(w) = task.read(arg, 8) else { return Ok(EFAULT) };
            p.set_winsize(&w);
            Ok(0)
        }
        TIOCGPTN if p.is_master() => write_out(task, arg, &(p.number() as u32).to_le_bytes()),
        TIOCSPTLCK if p.is_master() => {
            let Some(v) = task.read(arg, 4) else { return Ok(EFAULT) };
            p.set_lock(u32::from_le_bytes([v[0], v[1], v[2], v[3]]) != 0);
            Ok(0)
        }
        TIOCGPTPEER if p.is_master() => match p.peer(arg & files::O_NONBLOCK != 0) {
            Ok(peer) => {
                *opened = Some((peer, arg & files::O_CLOEXEC != 0));
                Ok(0)
            }
            Err(e) => Ok(e),
        },
        TCFLSH => {
            p.flush(arg);
            Ok(0)
        }
        TCSBRK | TCXONC => Ok(0),
        TIOCOUTQ => write_out(task, arg, &0u32.to_le_bytes()),
        TIOCGPGRP => {
            let (fg, _) = p.control();
            write_out(task, arg, &fg.to_le_bytes())
        }
        TIOCGSID => match p.control() {
            (_, 0) => Ok(syscall::ENOTTY),
            (_, sid) => write_out(task, arg, &sid.to_le_bytes()),
        },
        TIOCSPGRP => {
            let Some(v) = task.read(arg, 4) else { return Ok(EFAULT) };
            p.set_control(Some(u32::from_le_bytes([v[0], v[1], v[2], v[3]])), None);
            Ok(0)
        }
        TIOCSCTTY | TIOCNOTTY => Ok(0),
        _ => Ok(syscall::ENOTTY),
    }
}

fn mask((readable, writable, hup): (bool, bool, bool), events: u16) -> u16 {
    (if readable { events & POLLIN } else { 0 }) | (if writable { events & POLLOUT } else { 0 }) | if hup { POLLHUP } else { 0 }
}

fn id(v: u64) -> Option<u32> {
    (v as u32 != u32::MAX).then_some(v as u32)
}

fn ids_out(task: &mut Task, at: [u64; 3], ids: [u32; 3]) -> i64 {
    for (a, v) in at.iter().zip(ids) {
        if !task.write(*a, &v.to_le_bytes()) {
            return EFAULT;
        }
    }
    0
}

fn getgroups(task: &mut Task, table: &files::Table, size: u64, at: u64) -> i64 {
    let n = table.groups.len() as u64;
    if size == 0 {
        return n as i64;
    }
    if size < n {
        return EINVAL;
    }
    let bytes: Vec<u8> = table.groups.iter().flat_map(|g| g.to_le_bytes()).collect();
    if task.write(at, &bytes) { n as i64 } else { EFAULT }
}

fn setgroups(task: &mut Task, table: &mut files::Table, size: u64, at: u64) -> i64 {
    if size > GROUPS_MAX {
        return EINVAL;
    }
    let Some(raw) = task.read(at, size * 4) else { return EFAULT };
    table.set_groups(raw.chunks(4).map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect())
}

fn select_ready(ctx: &mut Ctx, table: &files::Table, fd: u64, want_read: bool) -> Option<(bool, bool, bool)> {
    let desc = table.desc(fd)?;
    let d = desc.borrow();
    Some(match &*d {
        files::Desc::Terminal => {
            let r = want_read && table.tty.borrow_mut().readable(ctx).unwrap_or(true);
            (r, true, false)
        }
        files::Desc::Pipe(end) => {
            let (r, w, closed) = end.poll();
            (r || (closed && !end.is_write()), w || (closed && end.is_write()), false)
        }
        files::Desc::Socket(s) => {
            let (r, w, hup) = s.poll();
            (r || hup, w, false)
        }
        files::Desc::Pty(p) => {
            let (r, w, hup) = p.poll();
            (r || hup, w, false)
        }
        files::Desc::Pidfd(h) => (h.ready(), false, false),
        files::Desc::Event(e) => {
            let (r, w) = e.poll();
            (r, w, false)
        }
        files::Desc::Sound(s) => s.poll(),
        files::Desc::Tun(t) => {
            let (r, w, e) = crate::net::tun::poll_state(t.token);
            (r || e, w, e)
        }
        files::Desc::File(_) | files::Desc::Device(_) | files::Desc::Proc(_) | files::Desc::Shm(_) => (true, true, false),
    })
}

fn pselect6(ctx: &mut Ctx, task: &mut Task, table: &mut files::Table, [nfds, rset, wset, eset, timeout]: [u64; 5]) -> Result<i64, i32> {
    if nfds > files::FD_MAX * 16 {
        return Ok(EINVAL);
    }
    let bytes = nfds.div_ceil(64) * 8;
    let load = |task: &Task, at: u64| -> Option<Vec<u8>> { if at == 0 { Some(alloc::vec![0; bytes as usize]) } else { task.read(at, bytes) } };
    let (Some(r), Some(w), Some(e)) = (load(task, rset), load(task, wset), load(task, eset)) else { return Ok(EFAULT) };
    let until = match table.retry_until.take() {
        Some(t) => Some(t),
        None if timeout == 0 => None,
        None => {
            let Some(spec) = task.read(timeout, TIMESPEC) else { return Ok(EFAULT) };
            let Some(us) = syscall::duration_us(&spec) else { return Ok(EINVAL) };
            Some(timer::deadline_us(us))
        }
    };
    let has = |set: &[u8], fd: u64| set[(fd / 8) as usize] & (1 << (fd % 8)) != 0;
    loop {
        let mut out_r = alloc::vec![0u8; bytes as usize];
        let mut out_w = alloc::vec![0u8; bytes as usize];
        let out_e = alloc::vec![0u8; bytes as usize];
        let mut ready = 0i64;
        for fd in 0..nfds {
            let (wr, ww, we) = (has(&r, fd), has(&w, fd), has(&e, fd));
            if !(wr || ww || we) {
                continue;
            }
            let Some((cr, cw, _)) = select_ready(ctx, table, fd, wr) else { return Ok(EBADF) };
            if wr && cr {
                out_r[(fd / 8) as usize] |= 1 << (fd % 8);
                ready += 1;
            }
            if ww && cw {
                out_w[(fd / 8) as usize] |= 1 << (fd % 8);
                ready += 1;
            }
        }
        if ctx.interrupted {
            return Err(ctx.end(128 + SIGINT));
        }
        if ready > 0 || until.is_some_and(|end| timer::now() >= end) {
            for (at, set) in [(rset, &out_r), (wset, &out_w), (eset, &out_e)] {
                if at != 0 && !task.write(at, set) {
                    return Ok(EFAULT);
                }
            }
            return Ok(ready);
        }
        if super::event::scheduled_wait(table) {
            table.retry_until = until;
            return Ok(files::BLOCK);
        }
        if ctx.poll() {
            return Err(ctx.end(128 + SIGINT));
        }
        match until {
            Some(end) => timer::wake_at(timer::deadline_us(SLICE_US).min(end)),
            None => timer::wake_at(timer::deadline_us(SLICE_US)),
        }
    }
}

fn futex(ctx: &mut Ctx, task: &Task, at: u64, op: u64, value: u64, timeout: u64, _: u64) -> Result<i64, i32> {
    match op & 0x7f {
        FUTEX_WAIT => {
            let Some(raw) = task.read(at, 4) else { return Ok(EFAULT) };
            if u32::from_le_bytes(raw[..4].try_into().unwrap()) as u64 != value {
                return Ok(syscall::EAGAIN);
            }
            if timeout == 0 {
                return Ok(EINVAL);
            }
            let Some(spec) = task.read(timeout, TIMESPEC) else { return Ok(EFAULT) };
            let Some(us) = syscall::duration_us(&spec) else { return Ok(EINVAL) };
            let end = timer::deadline_us(us);
            while timer::now() < end {
                if ctx.poll() {
                    return Err(ctx.end(128 + SIGINT));
                }
                timer::wake_at(timer::deadline_us(SLICE_US).min(end));
            }
            Ok(syscall::ETIMEDOUT)
        }
        FUTEX_WAKE => Ok(0),
        _ => Ok(EINVAL),
    }
}

fn times(task: &mut Task, at: u64) -> i64 {
    let clock = |us: u64| (us / (1_000_000 / CLK_TCK)) as i64;
    let me = crate::process::current();
    let cpu = crate::process::list().iter().find(|p| p.pid == me).map_or(0, |p| p.cpu);
    let mut out = [0u8; 32];
    out[..8].copy_from_slice(&clock(timer::ticks_to_us(cpu)).to_le_bytes());
    if at != 0 && !task.write(at, &out) {
        return EFAULT;
    }
    clock(timer::ticks_to_us(timer::now()))
}

pub(super) fn robust_out(task: &mut Task, head: u64, at: u64, size: u64) -> i64 {
    if task.write(size, &ROBUST_LIST.to_le_bytes()) && task.write(at, &head.to_le_bytes()) { 0 } else { EFAULT }
}

fn rlimit(task: &mut Task, table: &mut files::Table, resource: u64, new: u64, old: u64) -> i64 {
    let now = match resource {
        RLIMIT_NOFILE => table.nofile,
        _ if calls::is_stack_limit(resource) => [task.stack_size(); 2],
        _ if resource < RLIMIT_NLIMITS => table.limits[resource as usize],
        _ => return EINVAL,
    };
    let want = if new == 0 {
        None
    } else {
        let Some(raw) = task.read(new, 16) else { return EFAULT };
        let cur = u64::from_le_bytes(raw[..8].try_into().unwrap());
        let max = u64::from_le_bytes(raw[8..].try_into().unwrap());
        if cur > max {
            return EINVAL;
        }
        Some([cur, max])
    };
    let mut out = [0u8; 16];
    out[..8].copy_from_slice(&now[0].to_le_bytes());
    out[8..].copy_from_slice(&now[1].to_le_bytes());
    if old != 0 && !task.write(old, &out) {
        return EFAULT;
    }
    if let Some([cur, max]) = want {
        if calls::is_stack_limit(resource) {
            return 0;
        }
        if (resource == RLIMIT_NOFILE && max > files::FD_HARD) || (max > now[1] && table.uid() != 0) {
            return syscall::EPERM;
        }
        if resource == RLIMIT_NOFILE {
            table.nofile = [cur, max];
        } else {
            table.limits[resource as usize] = [cur, max];
            table.limit(task);
        }
    }
    0
}

pub(super) fn code(e: MapError) -> i64 {
    match e {
        MapError::Access => syscall::EACCES,
        MapError::Invalid => syscall::EINVAL,
        MapError::Exists => syscall::EEXIST,
        MapError::NoMemory => syscall::ENOMEM,
        MapError::Fault => EFAULT,
    }
}

fn write_out(task: &mut Task, ptr: u64, data: &[u8]) -> Result<i64, i32> {
    if ptr == 0 {
        return Ok(EFAULT);
    }
    Ok(if task.write(ptr, data) { 0 } else { EFAULT })
}

fn prctl(task: &mut Task, state: &mut State, option: u64, arg: u64) -> Result<i64, i32> {
    match option {
        PR_SET_PDEATHSIG if arg > 64 => Ok(EINVAL),
        PR_SET_PDEATHSIG => {
            state.pdeathsig = arg as u32;
            Ok(0)
        }
        PR_GET_PDEATHSIG => write_out(task, arg, &state.pdeathsig.to_le_bytes()),
        PR_SET_DUMPABLE => Ok(0),
        PR_GET_DUMPABLE => Ok(1),
        PR_SET_NAME => {
            let Some(data) = task.read(arg, NAME_LEN) else { return Ok(EFAULT) };
            state.name = data.try_into().unwrap_or([0; NAME_LEN as usize]);
            state.name[NAME_LEN as usize - 1] = 0;
            Ok(0)
        }
        PR_GET_NAME => {
            let name = state.name;
            write_out(task, arg, &name)
        }
        _ => Ok(EINVAL),
    }
}

fn getrandom(task: &mut Task, buf: u64, len: u64, flags: u64) -> Result<i64, i32> {
    if flags & !(GRND_NONBLOCK | GRND_RANDOM | GRND_INSECURE) != 0 {
        return Ok(EINVAL);
    }
    if len == 0 {
        return Ok(0);
    }
    let len = len.min(READ_MAX);
    let mut data = Vec::new();
    if data.try_reserve(len as usize).is_err() {
        return Ok(syscall::ENOMEM);
    }
    data.resize(len as usize, 0);
    calls::getrandom(&mut data);
    Ok(if task.write(buf, &data) { len as i64 } else { EFAULT })
}

fn sigaction(task: &mut Task, state: &mut State, sig: u64, act: u64, old: u64) -> Result<i64, i32> {
    if old != 0 {
        let value = state.sigactions.iter().find(|(s, _)| *s == sig).map_or([0; SIGACTION as usize], |(_, a)| *a);
        if !task.write(old, &value) {
            return Ok(EFAULT);
        }
    }
    if act != 0 {
        let Some(data) = task.read(act, SIGACTION) else { return Ok(EFAULT) };
        let entry = data.try_into().unwrap_or([0; SIGACTION as usize]);
        match state.sigactions.iter_mut().find(|(s, _)| *s == sig) {
            Some((_, saved)) => *saved = entry,
            None => state.sigactions.push((sig, entry)),
        }
    }
    Ok(0)
}

fn rt_sigprocmask(task: &mut Task, state: &mut State, how: u64, set: u64, old: u64, size: u64) -> Result<i64, i32> {
    if size != SIGSET || how > 2 {
        return Ok(EINVAL);
    }
    if old != 0 && !task.write(old, &state.sigmask) {
        return Ok(EFAULT);
    }
    if set != 0 {
        let Some(data) = task.read(set, SIGSET) else { return Ok(EFAULT) };
        state.sigmask = match how {
            0 => core::array::from_fn(|i| state.sigmask[i] | data[i]),
            1 => core::array::from_fn(|i| state.sigmask[i] & !data[i]),
            _ => data.try_into().unwrap_or([0; SIGSET as usize]),
        };
    }
    Ok(0)
}

fn retrying(table: &mut files::Table, f: impl FnOnce(&mut files::Table, &mut Option<u64>) -> i64) -> Result<i64, i32> {
    let mut retry = table.retry_until.take();
    let v = f(table, &mut retry);
    table.retry_until = if v == files::BLOCK { retry } else { None };
    Ok(v)
}

pub(super) fn refuse(name: &str, number: u64, unknown: &mut Vec<u64>) -> i64 {
    if !unknown.contains(&number) {
        unknown.push(number);
        println!("{name}: unknown system call {number}");
    }
    ENOSYS
}

fn dirfd(value: u64) -> i64 {
    value as u32 as i32 as i64
}

pub(super) fn path_of(task: &Task, ptr: u64) -> Option<String> {
    if ptr == 0 {
        return None;
    }
    let mut raw = Vec::new();
    let mut at = ptr;
    loop {
        let room = (4096 - at % 4096).min((PATH_MAX + 2 - raw.len()) as u64);
        let chunk = task.read(at, room)?;
        if let Some(end) = chunk.iter().position(|&b| b == 0) {
            raw.extend_from_slice(&chunk[..end]);
            break;
        }
        raw.extend_from_slice(&chunk);
        if raw.len() > PATH_MAX + 1 {
            return None;
        }
        at += room;
    }
    if raw.len() > PATH_MAX + 1 {
        return None;
    }
    String::from_utf8(raw).ok()
}

fn nanosleep(ctx: &mut Ctx, task: &Task, req: u64, since: u64) -> Result<i64, i32> {
    let Some(timespec) = task.read(req, TIMESPEC) else { return Ok(EFAULT) };
    let Some(us) = syscall::duration_us(&timespec) else { return Ok(EINVAL) };
    ctx.sleep_until(timer::deadline_us(us.saturating_sub(since)));
    if ctx.interrupted { Err(ctx.end(0)) } else { Ok(0) }
}

fn clock_gettime(task: &mut Task, id: u64, tp: u64) -> i64 {
    match syscall::clock(id) {
        Some(timespec) if task.write(tp, &timespec) => 0,
        Some(_) => EFAULT,
        None => EINVAL,
    }
}

pub(super) fn fault(task: &mut Task, kind: u64) -> (String, i32) {
    if task.starved() {
        return (format!("out of memory at {:#x}", task.regs().far), SIGKILL);
    }
    if kind != KIND_SYNC_EL0 {
        return (format!("{} exception", exception::kind_name(kind)), SIGBUS);
    }
    let (esr, far) = (task.regs().esr, task.regs().far);
    let rw = if esr & ISS_WRITE != 0 { "writing" } else { "reading" };
    match esr >> 26 {
        EC_DATA_ABORT if esr & 0x3f == DFSC_ALIGNMENT => (format!("misaligned access {rw} {far:#x}"), SIGBUS),
        EC_DATA_ABORT if task.in_guard(far) => (format!("stack overflow ({rw} {far:#x})"), SIGSEGV),
        EC_DATA_ABORT => (format!("data abort {rw} {far:#x}"), SIGSEGV),
        EC_INSTRUCTION_ABORT => (format!("instruction abort fetching {far:#x}"), SIGSEGV),
        EC_UNKNOWN => (String::from("undefined instruction"), SIGILL),
        EC_ILLEGAL_STATE => (String::from("illegal execution state"), SIGILL),
        EC_SYSTEM_REGISTER => (String::from("system register access"), SIGILL),
        EC_PC_ALIGNMENT => (String::from("misaligned pc"), SIGBUS),
        EC_SP_ALIGNMENT => (String::from("misaligned stack pointer"), SIGBUS),
        EC_FP => (String::from("floating-point exception"), SIGFPE),
        EC_SERROR => (String::from("SError"), SIGBUS),
        EC_SOFTWARE_STEP => (String::from("single step"), SIGTRAP),
        EC_BRK => (String::from("breakpoint"), SIGTRAP),
        // A supervisor-call syndrome reaching the fatal report was never
        // dispatched: a SYSCALL is not a fault, so the record belongs to
        // a death the kernel could not attribute (the trap that killed
        // this task died on the way in, and the syndrome on the frame is
        // the last one the entry wrote). Name it instead of pretending
        // an illegal instruction.
        0x15 => (String::from("supervisor call on a fatal path (stale syndrome; the killing trap did not land)"), SIGILL),
        0x16 => (String::from("interrupt trap on a fatal path (stale syndrome)"), SIGILL),
        ec => (format!("exception class {ec:#x}"), SIGILL),
    }
}
