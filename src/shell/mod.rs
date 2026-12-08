mod app;
mod files;
mod group;
mod sock;
mod commands;
mod extra;
mod lsblk;
mod more;
mod net;
mod parse;
mod pattern;
mod pkg;
pub mod proc;
mod top;
mod tty;
mod users;
mod wifi;

use alloc::collections::VecDeque;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use crate::accounts::{self, Account};
use crate::{console, print, println, timer, vfs};

pub use commands::Info;

const LINE_MAX: usize = 400;
const NAME_MAX: usize = 32;
const HISTORY: usize = 200;
pub const HOSTNAME: &str = "bramble";
const FAIL_DELAY_US: u64 = 2_000_000;
const LOCKOUT_DELAY_US: u64 = 30_000_000;
const LOCKOUT_AFTER: u32 = 5;

pub enum Action {
    None,
    Reboot,
    PowerOff,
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

#[derive(Clone, Copy, PartialEq)]
enum Mode {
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
    last_cr: bool,
    failures: u32,
    wait_until: u64,
    history: Vec<String>,
    browse: usize,
    cwd: String,
    oldpwd: String,
    env: Vec<(String, String)>,
    status: i32,
    info: Info,
    windowed: bool,
    pid: u32,
}

impl Drop for Session {
    fn drop(&mut self) {
        self.leave();
    }
}

impl Session {
    fn leave(&mut self) {
        if self.pid != 0 {
            crate::process::end(self.pid);
            self.pid = 0;
        }
    }

    pub fn windowed(board: &'static str, ram_bytes: u64, boot: u64, account: Account) -> Self {
        let mut s = Self::new(board, ram_bytes, boot);
        s.windowed = true;
        s.logged_in(account);
        s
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
            last_cr: false,
            failures: 0,
            wait_until: 0,
            history: Vec::new(),
            browse: 0,
            cwd: "/".to_string(),
            oldpwd: "/".to_string(),
            env: Vec::new(),
            status: 0,
            info: Info { board, ram_bytes, boot },
            windowed: false,
            pid: 0,
        }
    }

    pub fn start(&mut self) {
        self.greet();
    }

    fn greet(&mut self) {
        self.leave();
        self.mode = Mode::Login;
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
        match self.mode {
            Mode::Login => print!("{HOSTNAME} login: "),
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
                print!("{name}@{HOSTNAME}:{shown}{} ", if root { '#' } else { '$' });
            }
            Mode::Waiting | Mode::Closed => {}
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
            Mode::Waiting | Mode::Closed => {}
        }
    }

    pub fn folder(&self) -> &str {
        &self.cwd
    }

    pub fn home_folder(&self) -> &str {
        self.home()
    }

    pub fn tick(&mut self, now: u64) {
        if self.mode == Mode::Waiting && now >= self.wait_until {
            println!("Login incorrect");
            println!();
            self.mode = Mode::Login;
            self.prompt();
        }
    }

    pub fn next_deadline(&self) -> Option<u64> {
        (self.mode == Mode::Waiting).then_some(self.wait_until)
    }

    pub fn feed(&mut self, b: u8, now: u64, tick: Tick) -> Action {
        if matches!(self.mode, Mode::Waiting | Mode::Closed) {
            return Action::None;
        }
        let after_cr = self.last_cr;
        self.last_cr = b == b'\r';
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
                self.greet();
            }
            0x0C => {
                console::clear();
                self.prompt();
                self.show(&self.line);
            }
            0x15 => self.erase_typed(),
            b'\t' if self.mode == Mode::Shell => self.complete(),
            0x20..=0x7E if self.line.len() < LINE_MAX => {
                self.line.push(b as char);
                let mut tmp = [0u8; 4];
                self.show((b as char).encode_utf8(&mut tmp));
            }
            _ => {}
        }
        Action::None
    }

    fn erase_typed(&mut self) {
        for _ in 0..self.line.len() {
            print!("\x08 \x08");
        }
        self.line.clear();
    }

    fn replace_typed(&mut self, text: &str) {
        self.erase_typed();
        self.line.push_str(&text[..text.len().min(LINE_MAX)]);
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
            commands::names().filter(|c| c.starts_with(word.as_str())).map(|c| c.to_string() + " ").collect()
        } else {
            commands::complete_path(&self.cwd, self.home(), &word)
        };
        let Some(first) = candidates.first() else { return };
        let mut common = first.clone();
        for c in &candidates[1..] {
            let n = common.bytes().zip(c.bytes()).take_while(|(a, b)| a == b).count();
            common.truncate(n);
        }
        if common.len() > word.len() {
            let add = common[word.len()..].to_string();
            let room = LINE_MAX.saturating_sub(self.line.len());
            let add = &add[..add.len().min(room)];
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
        println!();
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
            Mode::Waiting | Mode::Closed => {}
        }
        Action::None
    }

    fn logged_in(&mut self, account: Account) {
        self.failures = 0;
        self.user = Some(account);
        self.mode = Mode::Shell;
        self.leave();
        self.pid = crate::process::start(1, account.uid, "sh", crate::process::Kind::Shell);
        let home = vfs::with(|fs| fs.resolve(vfs::ROOT, account.home).is_ok()).unwrap_or(false);
        self.cwd = if home { account.home.to_string() } else { "/".to_string() };
        self.oldpwd = self.cwd.clone();
        self.status = 0;
        self.env = [
            ("HOME", account.home),
            ("USER", account.name),
            ("LOGNAME", account.name),
            ("SHELL", "/bin/sh"),
            ("PATH", "/bin"),
            ("HOSTNAME", HOSTNAME),
            ("TERM", "linux"),
        ]
        .iter()
        .map(|&(k, v)| (k.to_string(), v.to_string()))
        .collect();
        if self.windowed {
            for (k, v) in self.env.iter_mut() {
                if k == "TERM" {
                    *v = "xterm-256color".to_string();
                }
            }
            println!("Bramble {} on {}. Type help to see the commands.", env!("CARGO_PKG_VERSION"), self.info.board);
        } else {
            println!("Welcome to Bramble {}. Type help to see the commands.", env!("CARGO_PKG_VERSION"));
            if crate::vfs::with(|v| v.can_save()).unwrap_or(false) {
                println!("Your home folder and settings are kept on the SD card.");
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
