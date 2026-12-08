use alloc::collections::VecDeque;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use super::app::{self as host, State};
use super::commands::{self, Ctx, Info, Out};
use super::{Poll, Want, files};
use crate::accounts::Account;
use crate::app::{self, PERM_WINDOW};
use crate::syscall::{self, Call, EACCES, EFAULT, EINVAL, ENOSYS, TIMESPEC};
use crate::sync::SpinLock;
use crate::task::{Start, Task, Trap};
use crate::{println, timer, vfs};

pub const WIN_OPEN: u64 = 1025;
pub const WIN_PRESENT: u64 = 1026;
pub const WIN_EVENT: u64 = 1027;
pub const WIN_CLOSE: u64 = 1028;
pub const WIN_TITLE: u64 = 1029;
pub const CLIP_SET: u64 = 1030;
pub const CLIP_GET: u64 = 1031;
pub const WIN_OPENED: u64 = 1032;
const RETRY_US: u64 = 2_000;
const REPORT_US: u64 = 100_000;
const OPENS_MAX: usize = 64;

pub const EV_RESIZE: u32 = 1;
pub const EV_CLOSE: u32 = 2;
pub const EV_MOVE: u32 = 3;
pub const EV_DOWN: u32 = 4;
pub const EV_UP: u32 = 5;
pub const EV_WHEEL: u32 = 6;
pub const EV_KEY: u32 = 7;
pub const EV_FOCUS: u32 = 8;
pub const EV_OPEN: u32 = 9;

const EVENT_SIZE: usize = 32;
const EVENTS_MAX: usize = 256;
const WINDOWS_MAX: usize = 8;
const SIDE_MAX: u64 = 8192;
const TITLE_MAX: u64 = 256;
const CLIP_MAX: u64 = 1 << 20;
const LOG_MAX: usize = 32 << 10;
const POLLFD: usize = 8;
const POLLIN: u16 = 1;
const POLLOUT: u16 = 4;
const POLLHUP: u16 = 16;
const POLLNVAL: u16 = 32;

#[derive(Clone, Copy, Default, Debug)]
pub struct Event {
    pub kind: u32,
    pub window: u32,
    pub x: i32,
    pub y: i32,
    pub a: u32,
    pub b: u32,
    pub c: u32,
    pub d: i32,
}

impl Event {
    fn bytes(&self) -> [u8; EVENT_SIZE] {
        let mut out = [0u8; EVENT_SIZE];
        let words = [self.kind, self.window, self.x as u32, self.y as u32, self.a, self.b, self.c, self.d as u32];
        for (o, w) in out.as_chunks_mut::<4>().0.iter_mut().zip(words) {
            *o = w.to_le_bytes();
        }
        out
    }
}

pub struct Opened {
    pub window: u32,
    pub w: u32,
    pub h: u32,
    pub scale: u32,
}

pub trait Windows {
    fn open(&mut self, proc: u32, app: &str, title: &str, w: u32, h: u32, flags: u32) -> Option<Opened>;
    fn present(&mut self, proc: u32, window: u32, px: &[u8], w: u32, h: u32) -> bool;
    fn title(&mut self, proc: u32, window: u32, title: &str) -> bool;
    fn close(&mut self, proc: u32, window: u32) -> bool;
    fn clip_set(&mut self, text: String);
    fn clip_get(&mut self) -> String;
}

pub struct Launch {
    pub path: String,
    pub args: Vec<String>,
    pub user: Account,
}

static LAUNCHES: SpinLock<Vec<Launch>> = SpinLock::new(Vec::new());

pub fn request(path: &str, args: &[String], user: Account) {
    let mut q = LAUNCHES.lock();
    if q.len() < 16 {
        q.push(Launch { path: String::from(path), args: args.to_vec(), user });
    }
}

pub fn take_requests() -> Vec<Launch> {
    core::mem::take(&mut *LAUNCHES.lock())
}

enum Wait {
    None,
    Until(u64),
    Event(u64, Option<u64>),
}

pub struct Proc {
    pub id: u32,
    pub name: String,
    pub display: String,
    pub path: String,
    pub user: Account,
    pub events: VecDeque<Event>,
    pub opens: VecDeque<String>,
    pub windows: Vec<u32>,
    pub exited: Option<i32>,
    pub busy_ticks: u64,
    pub on_core: Option<usize>,
    pub pid: u32,
    reported: (u64, u64, u64),
    local_ticks: u64,
    slice_end: u64,
    poll_until: Option<u64>,
    task: alloc::boxed::Box<Task>,
    state: State,
    table: files::Table,
    cwd: String,
    oldpwd: String,
    env: Vec<(String, String)>,
    history: Vec<String>,
    info: Info,
    wait: Wait,
    out: Vec<u8>,
    logged: usize,
    unknown: Vec<u64>,
}

impl Drop for Proc {
    fn drop(&mut self) {
        crate::process::end(self.pid);
    }
}

fn idle_tick(_: Option<u64>, _: Want) -> Poll {
    Poll::Idle
}

impl Proc {
    pub fn spawn(id: u32, path: &str, args: &[String], user: Account, info: Info) -> Result<Proc, String> {
        let name = String::from(path.trim_end_matches('/').rsplit('/').next().unwrap_or(path));
        let (mut cwd, mut oldpwd) = (String::from(user.home), String::from(user.home));
        let (mut env, mut history) = (Vec::new(), Vec::new());
        let mut tick = idle_tick;
        let ctx = Ctx {
            pid: 0,
            user,
            cwd: &mut cwd,
            oldpwd: &mut oldpwd,
            env: &mut env,
            status: 0,
            history: &mut history,
            info: &info,
            tick: &mut tick,
            action: None,
            logout: false,
            interrupted: false,
            overflow: false,
            keep_interrupt: true,
        };
        let file = commands::read_program(&ctx, path).map_err(|e| format!("{name}: {}", e.text()))?;
        let full = vfs::with(|fs| fs.resolve(vfs::ROOT, path).ok().map(|id| fs.path(id))).flatten().unwrap_or_else(|| String::from(path));
        super::pkg::check(&full, &file).map_err(|why| format!("{name}: {why}"))?;
        let parsed = app::parse(&file).map_err(|why| format!("{name}: {why}"))?;
        let permissions = parsed.permissions;
        let vars = host::environment(&ctx);
        let mut argv = Vec::with_capacity(args.len() + 1);
        argv.push(String::from(path));
        argv.extend_from_slice(args);
        let start = Start { argv: &argv, env: &vars, path, uid: user.uid, gid: user.gid };
        let mut random = [0u8; 16];
        syscall::getrandom(&mut random);
        let limit = host::memory_limit(&ctx);
        let task = Task::load(&parsed, &file, &start, random, limit).map_err(|why| format!("{name}: {why}"))?;
        let table = files::Table::new(&ctx, permissions);
        let display = app::display_name(&file, &full);
        let pid = crate::process::start(1, user.uid, &name, crate::process::Kind::Window);
        Ok(Proc {
            id,
            name,
            display,
            path: full,
            user,
            events: VecDeque::new(),
            opens: VecDeque::new(),
            windows: Vec::new(),
            exited: None,
            busy_ticks: 0,
            on_core: None,
            pid,
            reported: (0, 0, timer::now()),
            local_ticks: 0,
            slice_end: 0,
            poll_until: None,
            task: alloc::boxed::Box::new(task),
            state: State::default(),
            table,
            cwd,
            oldpwd,
            env,
            history,
            info,
            wait: Wait::None,
            out: Vec::new(),
            logged: 0,
            unknown: Vec::new(),
        })
    }

    pub fn open_file(&mut self, path: &str) {
        if self.opens.len() >= OPENS_MAX {
            self.opens.pop_front();
        }
        self.opens.push_back(String::from(path));
        let window = self.windows.first().copied().unwrap_or(0);
        self.push(Event { kind: EV_OPEN, window, ..Event::default() });
    }

    pub fn push(&mut self, e: Event) {
        if self.events.len() >= EVENTS_MAX {
            if let Some(i) = self.events.iter().position(|o| o.kind == EV_MOVE) {
                self.events.remove(i);
            } else {
                self.events.pop_front();
            }
        }
        if matches!(e.kind, EV_MOVE | EV_RESIZE)
            && let Some(last) = self.events.back_mut()
            && last.kind == e.kind
            && last.window == e.window
        {
            *last = e;
            return;
        }
        self.events.push_back(e);
    }

    pub fn kill(&mut self, status: i32) {
        if self.exited.is_none() {
            self.exited = Some(status);
        }
    }

    pub fn wake_at(&self) -> Option<u64> {
        match self.wait {
            _ if self.exited.is_some() => None,
            Wait::None => Some(0),
            Wait::Until(t) => Some(t),
            Wait::Event(..) if !self.events.is_empty() => Some(0),
            Wait::Event(_, deadline) => deadline,
        }
    }

    fn ready(&mut self) -> bool {
        if self.exited.is_some() || self.on_core.is_some() {
            return false;
        }
        let now = timer::now();
        match self.wait {
            Wait::None => {}
            Wait::Until(t) if now < t => return false,
            Wait::Until(_) => self.wait = Wait::None,
            Wait::Event(ptr, deadline) => {
                if let Some(e) = self.events.pop_front() {
                    let ok = self.task.write(ptr, &e.bytes());
                    self.task.regs().x[0] = if ok { 1 } else { EFAULT as u64 };
                } else if deadline.is_some_and(|d| now >= d) {
                    self.task.regs().x[0] = 0;
                } else {
                    return false;
                }
                self.wait = Wait::None;
            }
        }
        true
    }

    fn after(&mut self, trap: Trap, host: &mut dyn Windows) -> bool {
        if self.exited.is_some() {
            self.flush_log();
            return false;
        }
        match trap {
            Trap::Irq => timer::now() < self.slice_end,
            Trap::Svc => {
                let number = self.task.regs().x[8];
                match self.call(number, host) {
                    Some(value) => self.task.regs().x[0] = value as u64,
                    None => {
                        self.flush_log();
                        return false;
                    }
                }
                if self.exited.is_some() || timer::now() >= self.slice_end {
                    self.flush_log();
                    return false;
                }
                true
            }
            Trap::Fault(kind) => {
                let (what, signal) = host::fault(&mut self.task, kind);
                println!("{} crashed: {what} at pc {:#x}", self.name, self.task.regs().pc);
                self.exited = Some(128 + signal);
                false
            }
        }
    }

    pub fn step(&mut self, slice_us: u64, host: &mut dyn Windows) {
        if !self.ready() {
            return;
        }
        self.slice_end = timer::deadline_us(slice_us);
        loop {
            timer::wake_at(self.slice_end);
            let before = timer::now();
            let trap = self.task.resume();
            let ran = timer::now().saturating_sub(before);
            self.busy_ticks += ran;
            self.local_ticks += ran;
            let more = self.after(trap, host);
            self.report();
            if !more {
                return;
            }
        }
    }

    fn report(&mut self) {
        let now = timer::now();
        let (busy, local, at) = self.reported;
        if now.saturating_sub(at) < timer::us_to_ticks(REPORT_US) {
            return;
        }
        let ran = self.busy_ticks - busy;
        let here = self.local_ticks - local;
        crate::process::account(self.pid, ran - here, here, now - at, self.task.memory(), self.on_core);
        self.reported = (self.busy_ticks, self.local_ticks, now);
    }

    pub fn start_slice(&mut self, slice_us: u64) -> bool {
        if !self.ready() {
            return false;
        }
        self.slice_end = timer::deadline_us(slice_us);
        true
    }

    pub fn post(&mut self) -> bool {
        if self.on_core.is_some() {
            return true;
        }
        self.on_core = crate::smp::post(&mut self.task, self.slice_end);
        self.on_core.is_some()
    }

    pub fn collect(&mut self, host: &mut dyn Windows) -> Option<bool> {
        let (trap, busy) = crate::smp::poll(self.on_core?)?;
        self.on_core = None;
        self.busy_ticks += busy;
        let more = self.after(trap, host);
        self.report();
        Some(more)
    }

    fn flush_log(&mut self) {
        while let Some(n) = self.out.iter().position(|&b| b == b'\n') {
            let line: Vec<u8> = self.out.drain(..=n).collect();
            if self.logged < LOG_MAX {
                self.logged += line.len();
                println!("{}: {}", self.name, String::from_utf8_lossy(&line[..line.len() - 1]));
            }
        }
        if self.out.len() > 4096 {
            self.out.clear();
        }
    }

    fn call(&mut self, number: u64, host: &mut dyn Windows) -> Option<i64> {
        let [a0, a1, a2, a3, a4, ..] = self.task.regs().x;
        match number {
            WIN_OPEN => return Some(self.open(host, a0, a1, a2, a3, a4)),
            WIN_PRESENT => return Some(self.present(host, a0, a1, a2, a3, a4)),
            WIN_EVENT => return self.next_event(a0, a1 as i64),
            WIN_CLOSE => {
                let ok = self.windows.contains(&(a0 as u32)) && host.close(self.id, a0 as u32);
                self.windows.retain(|&w| w != a0 as u32);
                return Some(if ok { 0 } else { EINVAL });
            }
            WIN_TITLE => {
                if !self.windows.contains(&(a0 as u32)) || a2 > TITLE_MAX {
                    return Some(EINVAL);
                }
                let Some(raw) = self.task.read(a1, a2) else { return Some(EFAULT) };
                let title = String::from_utf8_lossy(&raw).into_owned();
                return Some(if host.title(self.id, a0 as u32, &title) { 0 } else { EINVAL });
            }
            CLIP_SET => {
                if a1 > CLIP_MAX {
                    return Some(EINVAL);
                }
                let Some(raw) = self.task.read(a0, a1) else { return Some(EFAULT) };
                host.clip_set(String::from_utf8_lossy(&raw).into_owned());
                return Some(0);
            }
            WIN_OPENED => {
                let Some(path) = self.opens.front() else { return Some(0) };
                if path.len() > a1 as usize {
                    return Some(EINVAL);
                }
                if !self.task.write(a0, path.as_bytes()) {
                    return Some(EFAULT);
                }
                let n = path.len() as i64;
                self.opens.pop_front();
                return Some(n);
            }
            CLIP_GET => {
                let text = host.clip_get();
                let n = text.len().min(a1 as usize);
                if n > 0 && !self.task.write(a0, &text.as_bytes()[..n]) {
                    return Some(EFAULT);
                }
                return Some(text.len() as i64);
            }
            _ => {}
        }
        let Some(call) = syscall::call(number) else {
            if !self.unknown.contains(&number) {
                self.unknown.push(number);
                println!("{}: unknown system call {number}", self.name);
            }
            return Some(ENOSYS);
        };
        match call {
            Call::Exit => {
                self.exited = Some(a0 as u8 as i32);
                return Some(0);
            }
            Call::Nanosleep => return self.sleep(a0),
            Call::ClockNanosleep => {
                if syscall::clock(a0).is_none() {
                    return Some(EINVAL);
                }
                return self.sleep(a2);
            }
            Call::Ppoll => return self.ppoll(a0, a1, a2),
            Call::Futex => {
                return Some(match a1 & 0x7f {
                    0 => syscall::EAGAIN,
                    1 => 0,
                    _ => EINVAL,
                });
            }
            Call::BrambleRun => return Some(ENOSYS),
            Call::Read | Call::Readv if self.table.is_terminal(a0) => return Some(0),
            _ => {}
        }
        let Proc { task, state, table, cwd, oldpwd, env, history, info, user, out, pid, .. } = self;
        let mut tick = idle_tick;
        let mut ctx = Ctx {
            pid: *pid,
            user: *user,
            cwd,
            oldpwd,
            env,
            status: 0,
            history,
            info,
            tick: &mut tick,
            action: None,
            logout: false,
            interrupted: false,
            overflow: false,
            keep_interrupt: true,
        };
        let mut buffer = Out::Buffer(core::mem::take(out));
        let result = host::run_call(&mut ctx, task, &mut buffer, state, table, call);
        if let Out::Buffer(b) = buffer {
            *out = b;
        }
        match result {
            Ok(v) if v == files::BLOCK => {
                self.task.regs().pc -= 4;
                self.wait = Wait::Until(timer::deadline_us(RETRY_US));
                None
            }
            Ok(v) => Some(v),
            Err(status) => {
                self.exited = Some(status);
                Some(0)
            }
        }
    }

    fn sleep(&mut self, req: u64) -> Option<i64> {
        let Some(spec) = self.task.read(req, TIMESPEC) else { return Some(EFAULT) };
        let Some(us) = syscall::duration_us(&spec) else { return Some(EINVAL) };
        self.task.regs().x[0] = 0;
        self.wait = Wait::Until(timer::deadline_us(us));
        None
    }

    fn ppoll(&mut self, fds: u64, count: u64, timeout: u64) -> Option<i64> {
        if count > 64 {
            return Some(EINVAL);
        }
        let Some(mut raw) = self.task.read(fds, count * POLLFD as u64) else { return Some(EFAULT) };
        let mut ready = 0;
        for c in raw.as_chunks_mut::<POLLFD>().0.iter_mut() {
            let fd = i32::from_le_bytes([c[0], c[1], c[2], c[3]]);
            let events = u16::from_le_bytes([c[4], c[5]]);
            let revents = if fd < 0 {
                0
            } else if !self.table.is_open(fd as u64) {
                POLLNVAL
            } else if fd == 0 && self.table.is_terminal(0) {
                0
            } else {
                match self.table.desc(fd as u64).as_deref().map(|d| match &*d.borrow() {
                    files::Desc::Socket(s) => Some(s.poll()),
                    files::Desc::Pipe(p) => Some(p.poll()),
                    _ => None,
                }) {
                    Some(Some((r, w, hup))) => (if r { events & POLLIN } else { 0 }) | (if w { events & POLLOUT } else { 0 }) | if hup { POLLHUP } else { 0 },
                    _ => events & (POLLIN | POLLOUT),
                }
            };
            c[6..8].copy_from_slice(&revents.to_le_bytes());
            ready += (revents != 0) as i64;
        }
        if !self.task.write(fds, &raw) {
            return Some(EFAULT);
        }
        if ready > 0 {
            self.poll_until = None;
            return Some(ready);
        }
        let until = match self.poll_until.take() {
            Some(t) => t,
            None if timeout == 0 => u64::MAX,
            None => {
                let Some(spec) = self.task.read(timeout, TIMESPEC) else { return Some(EFAULT) };
                let Some(us) = syscall::duration_us(&spec) else { return Some(EINVAL) };
                timer::deadline_us(us)
            }
        };
        if timer::now() >= until {
            return Some(0);
        }
        self.poll_until = Some(until);
        self.task.regs().pc -= 4;
        self.wait = Wait::Until(until.min(timer::deadline_us(RETRY_US)));
        None
    }

    fn next_event(&mut self, ptr: u64, timeout_ms: i64) -> Option<i64> {
        if let Some(e) = self.events.pop_front() {
            return Some(if self.task.write(ptr, &e.bytes()) { 1 } else { EFAULT });
        }
        if timeout_ms == 0 {
            return Some(0);
        }
        if self.task.read(ptr, EVENT_SIZE as u64).is_none() {
            return Some(EFAULT);
        }
        let deadline = (timeout_ms > 0).then(|| timer::deadline_us(timeout_ms as u64 * 1000));
        self.wait = Wait::Event(ptr, deadline);
        None
    }

    fn open(&mut self, host: &mut dyn Windows, title: u64, len: u64, w: u64, h: u64, flags: u64) -> i64 {
        if self.table.permissions & PERM_WINDOW == 0 {
            return EACCES;
        }
        if self.windows.len() >= WINDOWS_MAX || len > TITLE_MAX || w == 0 || h == 0 || w > SIDE_MAX || h > SIDE_MAX {
            return EINVAL;
        }
        let Some(raw) = self.task.read(title, len) else { return EFAULT };
        let title = String::from_utf8_lossy(&raw).into_owned();
        let Some(o) = host.open(self.id, &self.display, &title, w as u32, h as u32, flags as u32) else { return EINVAL };
        self.windows.push(o.window);
        self.push(Event { kind: EV_RESIZE, window: o.window, a: o.w, b: o.h, c: o.scale, ..Event::default() });
        o.window as i64
    }

    fn present(&mut self, host: &mut dyn Windows, window: u64, ptr: u64, w: u64, h: u64, stride: u64) -> i64 {
        if !self.windows.contains(&(window as u32)) || w == 0 || h == 0 || w > SIDE_MAX || h > SIDE_MAX || stride < w {
            return EINVAL;
        }
        let len = (stride * (h - 1) + w) * 4;
        let Some(px) = self.task.read(ptr, len) else { return EFAULT };
        let packed: Vec<u8> = if stride == w {
            px
        } else {
            let mut v = Vec::with_capacity((w * h * 4) as usize);
            for row in 0..h {
                let at = (row * stride * 4) as usize;
                v.extend_from_slice(&px[at..at + (w * 4) as usize]);
            }
            v
        };
        if host.present(self.id, window as u32, &packed, w as u32, h as u32) { 0 } else { EINVAL }
    }
}
