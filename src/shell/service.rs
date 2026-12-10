use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

use super::commands::{Ctx, Info};
use super::group::Background;
use super::{Poll, Want};
use crate::accounts::Account;
use crate::sync::{Owned, SpinLock};
use crate::{console, println, timer, vfs};

const SLICE_US: u64 = 2_000;
const SIGUSR1: u32 = 10;
const SIGTERM: u32 = 15;
const LAUNCHD: &str = "launchd";
const LAUNCHD_APP: &str = "/System/Library/CoreServices/launchd.app";
const RESTART_US: u64 = 10_000_000;

struct Service {
    name: String,
    detail: String,
    user: Account,
    cwd: String,
    oldpwd: String,
    env: Vec<(String, String)>,
    history: Vec<String>,
    info: Info,
    bg: Background,
}

struct List(Vec<Service>);

unsafe impl Send for List {}

static LIST: Owned<List> = Owned::new(List(Vec::new()));
static PENDING: Owned<List> = Owned::new(List(Vec::new()));
static STATUS: SpinLock<Vec<(String, u32, String)>> = SpinLock::new(Vec::new());
static WAKE: AtomicU64 = AtomicU64::new(u64::MAX);
static SEEN: AtomicU64 = AtomicU64::new(u64::MAX);
static POSTS: AtomicU64 = AtomicU64::new(0);
static LAUNCHD_PID: AtomicU32 = AtomicU32::new(0);
static STOPPING: AtomicBool = AtomicBool::new(false);
static RESTART: AtomicU64 = AtomicU64::new(u64::MAX);
static BOOT: SpinLock<Option<Info>> = SpinLock::new(None);
static SESSIONS: SpinLock<Vec<(u32, Seat)>> = SpinLock::new(Vec::new());

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Seat {
    Console,
    Ssh,
    Desktop,
}

pub fn next_wake() -> Option<u64> {
    let seen = SEEN.load(Ordering::Acquire);
    if seen != u64::MAX && super::files::events() != seen {
        return Some(0);
    }
    let at = WAKE.load(Ordering::Acquire).min(RESTART.load(Ordering::Acquire));
    if at != u64::MAX && super::shm::futex_posts() != POSTS.load(Ordering::Acquire) {
        return Some(0);
    }
    (at != u64::MAX).then_some(at)
}

pub fn step() {
    super::relink_programs();
    if timer::now() >= RESTART.load(Ordering::Acquire) {
        RESTART.store(u64::MAX, Ordering::Release);
        let info = *BOOT.lock();
        if let Some(info) = info {
            start_launchd(info);
        }
    }
    let Some(mut list) = LIST.take() else { return };
    if let Some(mut more) = PENDING.take() {
        list.0.append(&mut more.0);
    }
    if list.0.is_empty() {
        WAKE.store(u64::MAX, Ordering::Release);
        SEEN.store(u64::MAX, Ordering::Release);
        return;
    }
    let sink = console::to_dmesg();
    let until = timer::deadline_us(SLICE_US);
    let mut i = 0;
    while i < list.0.len() {
        let s = &mut list.0[i];
        let mut quiet = |_: Option<u64>, _: Want| Poll::Idle;
        let mut ctx = Ctx {
            pid: s.bg.pid(),
            user: s.user,
            cwd: &mut s.cwd,
            oldpwd: &mut s.oldpwd,
            env: &mut s.env,
            status: 0,
            history: &mut s.history,
            info: &s.info,
            tick: &mut quiet,
            action: None,
            logout: false,
            interrupted: false,
            overflow: false,
            keep_interrupt: true,
        };
        match s.bg.step(&mut ctx, until) {
            Some(code) => {
                let gone = list.0.remove(i);
                if gone.name == LAUNCHD {
                    LAUNCHD_PID.store(0, Ordering::Release);
                    if !STOPPING.load(Ordering::Acquire) {
                        println!("launchd: ended with status {code}; starting it again in {} s", RESTART_US / 1_000_000);
                        RESTART.store(timer::deadline_us(RESTART_US), Ordering::Release);
                    }
                } else {
                    println!("{}: ended with status {code}", gone.name);
                }
                crate::process::end(gone.bg.pid());
            }
            None => i += 1,
        }
    }
    let wake = list.0.iter().map(|s| s.bg.wake()).min().unwrap_or(u64::MAX);
    WAKE.store(wake, Ordering::Release);
    POSTS.store(super::shm::futex_posts(), Ordering::Release);
    SEEN.store(if list.0.iter().any(|s| s.name.starts_with("terminal ")) { super::files::events() } else { u64::MAX }, Ordering::Release);
    *STATUS.lock() = list.0.iter().map(|s| (s.name.clone(), s.bg.pid(), s.detail.clone())).collect();
    console::restore_sink(sink);
}

fn running(name: &str) -> Option<(u32, String)> {
    STATUS.lock().iter().find(|(n, ..)| n == name).map(|(_, pid, d)| (*pid, d.clone()))
}

fn add(s: Service) -> bool {
    let (name, pid, detail) = (s.name.clone(), s.bg.pid(), s.detail.clone());
    let added = match LIST.take() {
        Some(mut list) => {
            list.0.push(s);
            true
        }
        None => match PENDING.take() {
            Some(mut list) => {
                list.0.push(s);
                true
            }
            None => false,
        },
    };
    if added {
        STATUS.lock().push((name, pid, detail));
        WAKE.store(0, Ordering::Release);
    }
    added
}

pub(super) fn daemon(ctx: &Ctx, bg: Background) {
    let pid = bg.pid();
    let service = Service {
        name: alloc::format!("{} {pid}", bg.name()),
        detail: String::from("daemon"),
        user: ctx.user,
        cwd: ctx.cwd.clone(),
        oldpwd: ctx.oldpwd.clone(),
        env: ctx.env.clone(),
        history: Vec::new(),
        info: *ctx.info,
        bg,
    };
    if !add(service) {
        crate::process::end(pid);
    }
}

pub fn terminal(table: &mut super::files::Table, user: Account, info: &Info, (cols, rows): (u64, u64), dir: Option<String>) -> i64 {
    use crate::syscall::{EAGAIN, EMFILE, ENOSPC, EPERM};
    if table.permissions & crate::app::PERM_SHELL == 0 {
        return EPERM;
    }
    let Some(master) = super::dev::open_master(false) else { return ENOSPC };
    master.set_lock(false);
    let slave = match super::dev::open_slave(master.number(), false) {
        Ok(s) => s,
        Err(e) => return e,
    };
    let mut size = [0u8; 8];
    size[..2].copy_from_slice(&(rows.clamp(2, 500) as u16).to_le_bytes());
    size[2..4].copy_from_slice(&(cols.clamp(2, 500) as u16).to_le_bytes());
    master.set_winsize(&size);
    let pid = crate::process::start(1, user.uid, "sh", crate::process::Kind::Shell);
    let (mut cwd, mut oldpwd, mut history) = (String::from(user.home), String::from(user.home), Vec::new());
    let mut env: Vec<(String, String)> = Vec::new();
    let mut idle = |_: Option<u64>, _: Want| Poll::Idle;
    let mut ctx = Ctx {
        pid,
        user,
        cwd: &mut cwd,
        oldpwd: &mut oldpwd,
        env: &mut env,
        status: 0,
        history: &mut history,
        info,
        tick: &mut idle,
        action: None,
        logout: false,
        interrupted: false,
        overflow: false,
        keep_interrupt: true,
    };
    let bg = match Background::login(&mut ctx, user, slave, pid, dir.clone()) {
        Ok(bg) => bg,
        Err(slave) => match Background::shell(&mut ctx, user, slave, pid, dir) {
            Some(bg) => bg,
            None => {
                crate::process::end(pid);
                return EAGAIN;
            }
        },
    };
    let path = master.path();
    let service = Service { name: alloc::format!("terminal {pid}"), detail: path, user, cwd, oldpwd, env, history, info: *info, bg };
    if !add(service) {
        crate::process::end(pid);
        return EAGAIN;
    }
    table.install(super::files::Desc::Pty(master), true).map_or(EMFILE, |fd| fd as i64)
}

pub fn start_at_boot(board: &'static str, ram_bytes: u64, boot: u64) {
    let info = Info { board, ram_bytes, boot };
    *BOOT.lock() = Some(info);
    let sink = console::to_log();
    start_launchd(info);
    console::restore_sink(sink);
}

fn start_launchd(info: Info) {
    if !matches!(vfs::with(|fs| fs.resolve(vfs::ROOT, LAUNCHD_APP).is_ok()), Some(true)) {
        let sink = console::to_dmesg();
        println!("launchd: {LAUNCHD_APP} is missing, so no launch daemons will run");
        console::restore_sink(sink);
        return;
    }
    let args = [String::from(LAUNCHD)];
    let Some(service) = as_root(info, LAUNCHD_APP, LAUNCHD, &args, crate::app::PERM_SYSTEM) else { return };
    let pid = service.bg.pid();
    STOPPING.store(false, Ordering::Release);
    LAUNCHD_PID.store(pid, Ordering::Release);
    if !add(service) {
        LAUNCHD_PID.store(0, Ordering::Release);
        crate::process::end(pid);
        println!("launchd: busy, not started");
    }
}

fn as_root(info: Info, path: &str, name: &str, args: &[String], extra: u32) -> Option<Service> {
    let root = crate::accounts::by_uid(0)?;
    let (mut cwd, mut oldpwd, mut history) = (String::from("/"), String::from("/"), Vec::new());
    let mut env: Vec<(String, String)> = [("HOME", "/root"), ("USER", "root"), ("LOGNAME", "root"), ("PATH", "/bin:/usr/bin"), ("TERM", "dumb")].iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
    let mut idle = |_: Option<u64>, _: Want| Poll::Idle;
    let mut ctx = Ctx {
        pid: 1,
        user: root,
        cwd: &mut cwd,
        oldpwd: &mut oldpwd,
        env: &mut env,
        status: 0,
        history: &mut history,
        info: &info,
        tick: &mut idle,
        action: None,
        logout: false,
        interrupted: false,
        overflow: false,
        keep_interrupt: true,
    };
    let loaded = super::app::load(&mut ctx, path, args).ok()?;
    let pid = crate::process::start(1, 0, name, crate::process::Kind::App);
    let bg = Background::new(&mut ctx, loaded.task, name, loaded.permissions | extra, pid);
    Some(Service { name: String::from(name), detail: String::from(path), user: root, cwd, oldpwd, env, history, info, bg })
}

pub fn helper(info: Info, path: &str, name: &str, args: &[String]) -> Result<(), String> {
    let service = as_root(info, path, name, args, 0).ok_or_else(|| alloc::format!("{path} could not be started"))?;
    let pid = service.bg.pid();
    if !add(service) {
        crate::process::end(pid);
        return Err(String::from("the system is busy; try again in a moment"));
    }
    Ok(())
}

pub fn helper_running(name: &str) -> bool {
    running(name).is_some()
}

pub fn stop_launchd() -> bool {
    RESTART.store(u64::MAX, Ordering::Release);
    let pid = LAUNCHD_PID.load(Ordering::Acquire);
    if pid == 0 || running(LAUNCHD).is_none() {
        return false;
    }
    STOPPING.store(true, Ordering::Release);
    signal(pid, SIGTERM);
    true
}

pub fn launchd_running() -> bool {
    running(LAUNCHD).is_some()
}

fn signal(pid: u32, sig: u32) {
    if pid != 0 && crate::process::post(pid, sig, 1, 0) {
        super::files::wake();
        WAKE.store(0, Ordering::Release);
    }
}

pub fn login(uid: u32, seat: Seat) {
    SESSIONS.lock().push((uid, seat));
    signal(LAUNCHD_PID.load(Ordering::Acquire), SIGUSR1);
}

pub fn logout(uid: u32, seat: Seat) {
    let mut list = SESSIONS.lock();
    if let Some(at) = list.iter().position(|&s| s == (uid, seat)) {
        list.swap_remove(at);
    }
    drop(list);
    signal(LAUNCHD_PID.load(Ordering::Acquire), SIGUSR1);
}

pub fn on_desktop(uid: u32) -> bool {
    SESSIONS.lock().contains(&(uid, Seat::Desktop))
}

pub fn sessions() -> String {
    let list = SESSIONS.lock().clone();
    let mut uids: Vec<u32> = list.iter().map(|s| s.0).collect();
    uids.sort_unstable();
    uids.dedup();
    let mut text = String::new();
    for uid in uids {
        let count = |want: Option<Seat>| list.iter().filter(|s| s.0 == uid && want.is_none_or(|w| s.1 == w)).count();
        text.push_str(&alloc::format!("{uid} {} {} {}\n", count(None), count(Some(Seat::Desktop)), count(Some(Seat::Ssh))));
    }
    text
}
