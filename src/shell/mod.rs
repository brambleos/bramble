mod admin;
mod altstack;
mod app;
mod cores;
mod cputime;
pub mod files;
mod group;
mod sock;
mod schedattr;
mod seccomp;
mod lazymap;
mod shebang;
mod streamrecv;
mod shm;
pub mod speed;
mod splice;
mod swapcmd;
mod dev;
mod event;
mod faultcode;
pub mod fast;
mod edge;
mod exe;
mod service;
// The sound command surface and the OSS device files are in every build:
// the Wyse mixes like the Pi does, and its output is the HD Audio driver's.
mod sound;
mod systemsetup;
mod oss;
mod commands;
mod compat;
mod ctl_files;
mod ctl;
mod extra;
mod lsblk;
mod more;
mod mqueue;
mod msgq;
mod net;
mod netfs;
mod parse;
// The sed half is kept and tested but has no command yet (see `sed` in commands.rs).
#[allow(dead_code)]
mod pattern;
mod procps;
mod ps;
mod stat;
mod pfctl;
mod pkg;
mod pkgetc;
mod softwareupdate;
pub mod procfs;
pub mod proc;
pub mod surface;
mod runtime;
mod script;
#[cfg(not(feature = "wyse"))]
mod bluetooth;
mod top;
mod tty;
mod turn;
mod threads;
mod ownproc;
mod users;
#[cfg(any(feature = "pi3", feature = "pi4"))]
mod vcgencmd;
#[cfg(not(feature = "wyse"))]
mod wifi;
// Kiosk mode is one app on the screen, a lock, and the account rules: all
// board-independent, so the Wyse runs the same command the Pi does.
mod kioskctl;
mod gui_jobs;
// A process as a descriptor, and the record that stops a reference to one from
// following its number into a later process. Board-independent.
pub mod pidfd;
mod remote_login;
mod vnc;
#[cfg(not(feature = "wyse"))]
mod hatctl;
mod ending;
// The one place that knows which subsystems this machine does not have yet,
// and what this board calls the volume its files live on; shared by both
// boards (see the module docs).
pub mod unavail;
// The x86 boot hands off to the console here instead of halting.
#[cfg(feature = "wyse")]
pub(crate) mod wyse;
// The read-only display-engine probe and the Phase-1 dry run; Wyse only.
#[cfg(feature = "wyse")]
mod igd;
// The read-only window on the firmware's ACPI tables; Wyse only.
#[cfg(feature = "wyse")]
mod acpi;
// The package thermal command: status here, `limits` reads _PSV/_CRT through
// the same interpreter; Wyse only.
#[cfg(feature = "wyse")]
pub mod thermal;
// The package thermal path reads the firmware's `_PSV`/`_CRT` through the
// same interpreter; only that function is exported.
#[cfg(feature = "wyse")]
pub use acpi::read_thermal_limits;

use alloc::collections::VecDeque;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use crate::accounts::{self, Account};
use crate::{console, print, println, timer, vfs};

pub use commands::Info;
// The re-exports below exist for the window server and the desktop; the
// file-event, futex and seat calls are board-independent.
pub use shm::{futex_post, futex_posts};
pub use files::{drain_notes, events as file_events};
pub use ending::{signal_all, survivors};
#[cfg(not(feature = "wyse"))]
pub use service::{Seat, launchd_running, login, logout, next_wake as service_wake, program, program_ended, start_at_boot, step as step_services, stop_launchd};
#[cfg(feature = "wyse")]
pub use service::{Seat, launchd_running, login, logout, next_wake as service_wake, program, program_ended, start_at_boot, step as step_services, stop_launchd};
pub use ctl_files::step as step_share_jobs;
pub use pkg::restore as restore_packages;

const LINE_MAX: usize = 4096;
const NAME_MAX: usize = 32;
const HISTORY: usize = 200;
pub const HOSTNAME: &str = "bramble";

pub use admin::load_names;
const FAIL_DELAY_US: u64 = 2_000_000;
/// How long the console waits for the volume with the accounts before it offers
/// a login without them, and how often it looks while it waits.
const SETTLE_US: u64 = 30_000_000;
const SETTLE_LOOK_US: u64 = 50_000;
const LOCKOUT_DELAY_US: u64 = 30_000_000;
const LOCKOUT_AFTER: u32 = 5;

pub enum Action {
    None,
    Reboot,
    PowerOff,
}

static REQUESTED: core::sync::atomic::AtomicU8 = core::sync::atomic::AtomicU8::new(0);

pub fn process_gone(pid: u32) {
    files::drop_locks(pid as u64, None);
    script::gone(pid);
}

pub fn request_action(a: &Action) {
    let v = match a {
        Action::None => 0,
        Action::Reboot => 1,
        Action::PowerOff => 2,
    };
    REQUESTED.store(v, core::sync::atomic::Ordering::Release);
}

pub fn take_action() -> Option<Action> {
    match REQUESTED.swap(0, core::sync::atomic::Ordering::AcqRel) {
        1 => Some(Action::Reboot),
        2 => Some(Action::PowerOff),
        _ => None,
    }
}

pub enum Poll {
    Idle,
    Interrupt,
    Hangup,
    Byte(u8),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Want {
    Quiet,
    Signal,
    Byte,
}

pub type Tick<'a> = &'a mut dyn FnMut(Option<u64>, Want) -> Poll;

pub fn queue_key(queue: &mut VecDeque<u8>, b: u8, max: usize) {
    if b == 3 && queue.len() >= max {
        queue.clear();
    }
    if queue.len() < max {
        queue.push_back(b);
    }
}

pub fn from_queue(queue: &mut VecDeque<u8>, want: Want) -> Option<Poll> {
    match want {
        Want::Byte => queue.pop_front().map(|b| if b == 3 { Poll::Interrupt } else { Poll::Byte(b) }),
        Want::Signal => queue.iter().position(|&b| b == 3).map(|at| {
            queue.drain(..=at);
            Poll::Interrupt
        }),
        Want::Quiet => None,
    }
}

pub fn command_names() -> Vec<&'static str> {
    commands::names().collect()
}

static LINKED_AT: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(u64::MAX);

fn relink_programs() {
    if LINKED_AT.load(core::sync::atomic::Ordering::Acquire) != vfs::generation() {
        link_programs();
    }
}

pub fn link_programs() {
    LINKED_AT.store(vfs::generation(), core::sync::atomic::Ordering::Release);
    let mut found: Vec<(String, String)> = Vec::new();
    vfs::with(|fs| {
        for dir in [vfs::PACKAGES, "/Applications"] {
            let Ok(d) = fs.resolve(vfs::ROOT, dir) else { continue };
            for c in fs.children(d).unwrap_or_default() {
                let Some(n) = fs.node(c).filter(|n| !n.is_dir()) else { continue };
                if let Some(name) = n.name.strip_suffix(".app").filter(|s| !s.is_empty() && !s.starts_with('.')) {
                    found.push((String::from(name), alloc::format!("{dir}/{}", n.name)));
                }
            }
        }
    });
    let window = |head: &[u8]| crate::app::manifest_value(head, "permissions").is_some_and(|p| p.split(',').any(|w| w.trim() == "window"));
    found.retain(|(_, path)| crate::app::manifest_head(path).is_some_and(|h| !crate::app::is_tree(&h) && !window(&h)));
    let shells: &[&str] = if app::zsh() { &["sh", "zsh"] } else { &[] };
    vfs::with(|fs| {
        let Ok(bin) = fs.resolve(vfs::ROOT, "/bin") else { return };
        for c in fs.children(bin).unwrap_or_default() {
            let shell = fs.node(c).is_some_and(|n| shells.contains(&n.name.as_str()));
            if shell || fs.readlink(c).is_ok_and(|t| t.ends_with(".app")) {
                let _ = fs.remove(c, false);
            }
        }
        for name in shells {
            let _ = fs.symlink(bin, name, app::ZSH, 0, 0);
        }
        for (name, path) in &found {
            if fs.lookup(bin, name).is_err() {
                let _ = fs.symlink(bin, name, path, 0, 0);
            }
        }
    });
}

#[derive(Clone, Copy, Default)]
struct Utf8 {
    buf: [u8; 4],
    len: usize,
}

impl Utf8 {
    fn push(&mut self, b: u8) -> Option<char> {
        match b {
            0xC2..=0xF4 => {
                self.buf[0] = b;
                self.len = 1;
                None
            }
            0x80..=0xBF if self.len > 0 => {
                self.buf[self.len] = b;
                self.len += 1;
                let want = match self.buf[0] {
                    0xC2..=0xDF => 2,
                    0xE0..=0xEF => 3,
                    _ => 4,
                };
                if self.len < want {
                    return None;
                }
                let n = core::mem::take(&mut self.len);
                core::str::from_utf8(&self.buf[..n]).ok().and_then(|t| t.chars().next()).filter(|c| !c.is_control())
            }
            _ => {
                self.len = 0;
                None
            }
        }
    }
}

fn fit(text: &str, room: usize) -> &str {
    &text[..text.floor_char_boundary(room)]
}

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    /// No prompt yet: the startup volume, which has the accounts, is still to come.
    Settling,
    Login,
    Password,
    Shell,
    Waiting,
    Closed,
}

pub struct Session {
    mode: Mode,
    line: String,
    name: String,
    user: Option<Account>,
    escape: u8,
    utf8: Utf8,
    last_cr: bool,
    failures: u32,
    wait_until: u64,
    /// When [`Mode::Settling`] stops waiting for the startup volume.
    settle_by: u64,
    history: Vec<String>,
    browse: usize,
    cwd: String,
    oldpwd: String,
    env: Vec<(String, String)>,
    status: i32,
    info: Info,
    windowed: bool,
    remote: bool,
    local: bool,
    quiet: bool,
    ending: bool,
    pid: u32,
    seat: Option<(u32, Seat)>,
}

impl Drop for Session {
    fn drop(&mut self) {
        self.leave();
    }
}

impl Session {
    fn leave(&mut self) {
        if self.pid != 0 && !self.remote {
            crate::process::end(self.pid);
            self.pid = 0;
            if let Some(user) = self.user {
                service::logout(user.uid, Seat::Console);
            }
        }
        if let Some((uid, seat)) = self.seat.take() {
            service::logout(uid, seat);
        }
    }

    pub fn terminal(info: &Info, account: Account, pid: u32) -> Self {
        let mut s = Self::new(info.board, info.ram_bytes, info.boot);
        s.windowed = true;
        s.remote = true;
        s.local = true;
        s.pid = pid;
        s.logged_in(account);
        s
    }

    pub fn remote(info: &Info, account: Account, env: &[(String, String)], interactive: bool, pid: u32, login: bool) -> Self {
        let mut s = Self::new(info.board, info.ram_bytes, info.boot);
        s.windowed = true;
        s.remote = true;
        s.quiet = !interactive;
        s.pid = pid;
        s.logged_in(account);
        if login {
            s.seat = Some((account.uid, Seat::Ssh));
            service::login(account.uid, Seat::Ssh);
        }
        for (k, v) in env {
            if !matches!(k.as_str(), "HOME" | "USER" | "LOGNAME" | "SHELL" | "PATH" | "HOSTNAME") && !k.is_empty() {
                commands::set_env(&mut s.env, k, v);
            }
        }
        s
    }

    pub fn run_once(&mut self, line: &str, tick: Tick) -> (Action, i32) {
        self.ending = true;
        let action = self.execute(line, tick);
        (action, self.status)
    }

    pub fn finish(&mut self, tick: Tick) {
        let line = if self.quiet && self.mode == Mode::Shell { core::mem::take(&mut self.line) } else { String::new() };
        self.ending = true;
        self.execute(&line, tick);
    }

    pub fn status(&self) -> i32 {
        self.status
    }

    pub fn start_in(&mut self, dir: &str) {
        let is_dir = vfs::with(|fs| fs.resolve(vfs::ROOT, dir).ok().and_then(|id| fs.node(id)).is_some_and(|n| n.is_dir())).unwrap_or(false);
        if is_dir && dir.starts_with('/') {
            self.cwd = dir.to_string();
            self.oldpwd = self.cwd.clone();
        }
    }

    pub fn closed(&self) -> bool {
        self.mode == Mode::Closed
    }


    pub fn new(board: &'static str, ram_bytes: u64, boot: u64) -> Self {
        Self {
            mode: Mode::Login,
            line: String::new(),
            name: String::new(),
            user: None,
            escape: 0,
            utf8: Utf8::default(),
            last_cr: false,
            failures: 0,
            wait_until: 0,
            settle_by: 0,
            history: Vec::new(),
            browse: 0,
            cwd: "/".to_string(),
            oldpwd: "/".to_string(),
            env: Vec::new(),
            status: 0,
            info: Info { board, ram_bytes, boot },
            windowed: false,
            remote: false,
            local: false,
            quiet: false,
            ending: false,
            pid: 0,
            seat: None,
        }
    }

    pub fn start(&mut self) {
        self.greet();
    }

    fn greet(&mut self) {
        self.leave();
        self.mode = if accounts::settled() { Mode::Login } else { Mode::Settling };
        let now = timer::now();
        self.settle_by = now + timer::us_to_ticks(SETTLE_US);
        self.wait_until = now;
        self.user = None;
        self.clear_line();
        println!();
        println!("Bramble {} on {}", env!("CARGO_PKG_VERSION"), self.info.board);
        if accounts::count() == 0 {
            println!("This system has no accounts. On the build computer run make adduser NAME=yourname.");
        }
        println!();
        self.prompt();
    }

    fn home(&self) -> &str {
        self.user.map_or("/", |u| u.home)
    }

    fn prompt(&self) {
        if self.quiet {
            return;
        }
        match self.mode {
            Mode::Login => print!("{} login: ", crate::syscall::hostname()),
            Mode::Password => print!("Password: "),
            Mode::Shell => {
                let (name, root) = self.user.map_or(("?", false), |u| (u.name, u.uid == 0));
                let home = self.home();
                let shown = match self.cwd.strip_prefix(home) {
                    Some(rest) if home != "/" && (rest.is_empty() || rest.starts_with('/')) => {
                        alloc::format!("~{rest}")
                    }
                    _ => self.cwd.clone(),
                };
                print!("{name}@{}:{shown}{} ", crate::syscall::hostname(), if root { '#' } else { '$' });
            }
            Mode::Settling | Mode::Waiting | Mode::Closed => {}
        }
    }

    fn clear_line(&mut self) {
        self.line.clear();
        self.browse = 0;
    }

    fn show(&self, text: &str) {
        match self.mode {
            Mode::Login | Mode::Shell => print!("{text}"),
            Mode::Password => {
                for _ in text.chars() {
                    print!("*");
                }
            }
            Mode::Settling | Mode::Waiting | Mode::Closed => {}
        }
    }

    pub fn tick(&mut self, now: u64) {
        if self.mode == Mode::Settling && now >= self.wait_until {
            if !accounts::settled() && now >= self.settle_by {
                println!("The startup disk did not answer, so your own accounts and files are not here.");
                println!();
                accounts::settle();
            }
            if accounts::settled() {
                self.mode = Mode::Login;
                self.prompt();
            } else {
                self.wait_until = now + timer::us_to_ticks(SETTLE_LOOK_US);
            }
        }
        if self.mode == Mode::Waiting && now >= self.wait_until {
            println!("Login incorrect");
            println!();
            self.mode = Mode::Login;
            self.prompt();
        }
    }

    pub fn next_deadline(&self) -> Option<u64> {
        matches!(self.mode, Mode::Settling | Mode::Waiting).then_some(self.wait_until)
    }

    pub fn feed(&mut self, b: u8, now: u64, tick: Tick) -> Action {
        if matches!(self.mode, Mode::Settling | Mode::Waiting | Mode::Closed) {
            return Action::None;
        }
        let after_cr = self.last_cr;
        self.last_cr = b == b'\r';
        if self.quiet && self.mode == Mode::Shell {
            match b {
                b'\n' if after_cr => {}
                b'\r' | b'\n' => return self.enter(now, tick),
                _ => {
                    if let Some(c) = if b < 0x80 { Some(b as char) } else { self.utf8.push(b) }
                        && self.line.len() + c.len_utf8() <= LINE_MAX
                    {
                        self.line.push(c);
                    }
                }
            }
            return Action::None;
        }
        match self.escape {
            1 if b == b'[' || b == b'O' => {
                self.escape = 2;
                return Action::None;
            }
            1 => self.escape = 0,
            2 => {
                if (0x40..=0x7E).contains(&b) {
                    self.escape = 0;
                    match b {
                        b'A' => self.recall(true),
                        b'B' => self.recall(false),
                        _ => {}
                    }
                }
                return Action::None;
            }
            _ => {}
        }
        let decoded = self.utf8.push(b);
        match b {
            0x1B => self.escape = 1,
            b'\n' if after_cr => {}
            b'\r' | b'\n' => return self.enter(now, tick),
            0x7F | 0x08 => {
                if self.line.pop().is_some() && self.mode != Mode::Waiting {
                    print!("\x08 \x08");
                }
            }
            0x03 => {
                println!("^C");
                self.clear_line();
                if self.mode == Mode::Password {
                    self.mode = Mode::Login;
                }
                self.prompt();
            }
            0x04 if self.mode == Mode::Shell && self.line.is_empty() => {
                println!("logout");
                if self.remote {
                    self.mode = Mode::Closed;
                    self.user = None;
                } else {
                    self.greet();
                }
            }
            0x0C => {
                console::clear();
                self.prompt();
                self.show(&self.line);
            }
            0x15 => self.erase_typed(),
            b'\t' if self.mode == Mode::Shell => self.complete(),
            0x20..=0x7E if self.line.len() < LINE_MAX => self.type_char(b as char),
            0x80..=0xFF => {
                if let Some(c) = decoded
                    && self.line.len() + c.len_utf8() <= LINE_MAX
                {
                    self.type_char(c);
                }
            }
            _ => {}
        }
        Action::None
    }

    fn type_char(&mut self, c: char) {
        self.line.push(c);
        let mut tmp = [0u8; 4];
        self.show(c.encode_utf8(&mut tmp));
    }

    fn erase_typed(&mut self) {
        for _ in 0..self.line.chars().count() {
            print!("\x08 \x08");
        }
        self.line.clear();
    }

    fn replace_typed(&mut self, text: &str) {
        self.erase_typed();
        self.line.push_str(fit(text, LINE_MAX));
        self.show(&self.line);
    }

    fn recall(&mut self, older: bool) {
        if self.mode != Mode::Shell {
            return;
        }
        let browse = if older { (self.browse + 1).min(self.history.len()) } else { self.browse.saturating_sub(1) };
        if browse == self.browse {
            return;
        }
        self.browse = browse;
        let text = if browse == 0 { String::new() } else { self.history[self.history.len() - browse].clone() };
        self.replace_typed(&text);
    }

    fn remember(&mut self) {
        let text = self.line.trim();
        if text.is_empty() || self.history.last().is_some_and(|l| l == text) {
            return;
        }
        if self.history.len() == HISTORY {
            self.history.remove(0);
        }
        self.history.push(text.to_string());
    }

    fn complete(&mut self) {
        let start = self.line.rfind(' ').map_or(0, |i| i + 1);
        let word = self.line[start..].to_string();
        let candidates: Vec<String> = if start == 0 && !word.contains('/') {
            let tools = vfs::with(|fs| fs.resolve(vfs::ROOT, app::TOOLS).ok().map(|d| commands::sorted_children(fs, d))).flatten().unwrap_or_default();
            let mut all: Vec<String> = commands::names().map(String::from).chain(tools.into_iter().map(|(_, n)| n)).filter(|c| c.starts_with(word.as_str())).map(|c| c + " ").collect();
            all.sort();
            all.dedup();
            all
        } else {
            commands::complete_path(&self.cwd, self.home(), &word)
        };
        let Some(first) = candidates.first() else { return };
        let mut common = first.clone();
        for c in &candidates[1..] {
            let n = common.chars().zip(c.chars()).take_while(|(a, b)| a == b).map(|(a, _)| a.len_utf8()).sum();
            common.truncate(n);
        }
        if common.len() > word.len() {
            let add = common[word.len()..].to_string();
            let add = fit(&add, LINE_MAX.saturating_sub(self.line.len()));
            self.line.push_str(add);
            print!("{add}");
            return;
        }
        if candidates.len() > 1 {
            println!();
            for c in &candidates {
                let shown = c.trim_end().rsplit('/').find(|s| !s.is_empty()).unwrap_or(c);
                print!("{shown}{}  ", if c.ends_with('/') { "/" } else { "" });
            }
            println!();
            self.prompt();
            print!("{}", self.line);
        }
    }

    fn enter(&mut self, now: u64, tick: Tick) -> Action {
        if !self.quiet {
            println!();
        }
        match self.mode {
            Mode::Login => {
                let name = self.line.trim().to_string();
                self.clear_line();
                if name.is_empty() || name.len() > NAME_MAX {
                    self.prompt();
                    return Action::None;
                }
                self.name = name;
                self.mode = Mode::Password;
                self.prompt();
            }
            Mode::Password => {
                let account = accounts::login(&self.name, self.line.as_bytes());
                unsafe { self.line.as_bytes_mut().fill(0) };
                self.clear_line();
                self.name.clear();
                match account {
                    Some(account) => self.logged_in(account),
                    None => {
                        self.failures += 1;
                        let delay = if self.failures >= LOCKOUT_AFTER { LOCKOUT_DELAY_US } else { FAIL_DELAY_US };
                        self.wait_until = now + timer::us_to_ticks(delay);
                        self.mode = Mode::Waiting;
                    }
                }
            }
            Mode::Shell if parse::incomplete(&self.line) && self.line.len() < LINE_MAX => {
                self.line.push('\n');
                if !self.quiet {
                    print!("> ");
                }
            }
            Mode::Shell => {
                self.remember();
                let line = core::mem::take(&mut self.line);
                self.clear_line();
                let action = self.execute(&line, tick);
                if self.mode == Mode::Shell && matches!(action, Action::None) {
                    self.prompt();
                }
                return action;
            }
            Mode::Settling | Mode::Waiting | Mode::Closed => {}
        }
        Action::None
    }

    fn logged_in(&mut self, account: Account) {
        self.failures = 0;
        self.user = Some(account);
        self.mode = Mode::Shell;
        if !self.remote {
            self.leave();
            self.pid = crate::process::start(1, account.uid, "sh", crate::process::Kind::Shell);
            crate::process::set_args(self.pid, &["-sh"]);
            service::login(account.uid, Seat::Console);
        }
        let home = vfs::with(|fs| fs.resolve(vfs::ROOT, account.home).is_ok()).unwrap_or(false);
        self.cwd = if home { account.home.to_string() } else { "/".to_string() };
        self.oldpwd = self.cwd.clone();
        self.status = 0;
        let host = crate::syscall::hostname();
        let shell = accounts::shell(account.uid);
        self.env = [
            ("HOME", account.home),
            ("USER", account.name),
            ("LOGNAME", account.name),
            ("SHELL", shell.as_str()),
            ("PATH", "/bin:/usr/bin"),
            ("HOSTNAME", host.as_str()),
            ("TERM", "linux"),
        ]
        .iter()
        .map(|&(k, v)| (k.to_string(), v.to_string()))
        .collect();
        if self.quiet {
            return;
        }
        if self.windowed {
            for (k, v) in self.env.iter_mut() {
                if k == "TERM" {
                    *v = "xterm-256color".to_string();
                }
            }
            println!("Bramble {} on {}. Type help to see the commands.", env!("CARGO_PKG_VERSION"), self.info.board);
            if self.remote && !self.local && account.has_default_password() {
                println!("This account still has the default password; change it with passwd.");
            }
        } else {
            println!("Welcome to Bramble {}. Type help to see the commands.", env!("CARGO_PKG_VERSION"));
            // The Wyse keeps its store on its own disk, not on an SD card.
            if crate::vfs::with(|v| v.can_save()).unwrap_or(false) {
                let media = if cfg!(feature = "wyse") { "disk" } else { "SD card" };
                println!("Your home folder and settings are kept on the {media}.");
            } else if cfg!(feature = "wyse") {
                println!("No store was found on the disk, so files in your home folder are lost on reboot.");
            } else {
                println!("No SD card was found, so files in your home folder are lost on reboot.");
            }
            if account.has_default_password() {
                println!("This account still has the default password; change it with passwd.");
            }
            println!();
        }
        self.prompt();
    }

    fn execute(&mut self, line: &str, tick: Tick) -> Action {
        let Some(user) = self.user else { return Action::None };
        let mut ctx = commands::Ctx {
            pid: self.pid,
            user,
            cwd: &mut self.cwd,
            oldpwd: &mut self.oldpwd,
            env: &mut self.env,
            status: self.status,
            history: &mut self.history,
            info: &self.info,
            tick,
            action: None,
            logout: false,
            interrupted: false,
            overflow: false,
            keep_interrupt: false,
        };
        let status = parse::run_line(line, &mut ctx);
        let status = if ctx.logout || self.ending { script::on_exit(&mut ctx, status) } else { status };
        let (action, logout) = (ctx.action.take(), ctx.logout);
        self.status = status;
        let valid = vfs::with(|fs| fs.resolve(vfs::ROOT, &self.cwd).is_ok_and(|id| fs.node(id).is_some_and(|n| n.is_dir())));
        if valid != Some(true) {
            self.cwd = "/".to_string();
        }
        if logout {
            if self.windowed {
                self.mode = Mode::Closed;
                self.user = None;
                self.leave();
            } else {
                self.greet();
            }
        }
        action.unwrap_or(Action::None)
    }
}
