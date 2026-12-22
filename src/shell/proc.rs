use alloc::collections::VecDeque;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use super::app::{self as host, State};
use super::commands::{self, Ctx, Info, Out};
use super::group::{QUEUED_MAX, SIGRTMIN, bit, ignored_by_default};
use super::{Poll, Want, files};
use crate::accounts::Account;
use crate::app::{self, PERM_SEALED, PERM_WINDOW};
use crate::syscall::{self, Call, EACCES, EFAULT, EINVAL, ENOSYS, TIMESPEC};
use crate::sync::SpinLock;
use crate::task::{Start, Task, Trap};
use crate::{println, timer, vfs};

mod seccomp;

/// The one program that opens windows for others (`Proc::hosts`).
const BRIDGE: &str = "/System/Library/CoreServices/wayland.app";
pub const WIN_OPEN: u64 = 1025;
pub const WIN_PRESENT: u64 = 1026;
pub const WIN_EVENT: u64 = 1027;
pub const WIN_CLOSE: u64 = 1028;
pub const WIN_TITLE: u64 = 1029;
pub const CLIP_SET: u64 = 1030;
pub const CLIP_GET: u64 = 1031;
pub const WIN_OPENED: u64 = 1032;
pub const WIN_MENUS: u64 = 1033;
pub const WIN_DRAG: u64 = 1034;
pub const WIN_ACCEPT: u64 = 1035;
pub const TERM_SHELL: u64 = 1036;
pub const WIN_STYLE: u64 = 1037;
pub const DESK_OPEN: u64 = 1038;
pub const DESK_CTL: u64 = 1039;
pub const DEC_TAKE: u64 = 1040;
pub const DEC_GIVE: u64 = 1041;
pub const WIN_SURFACE: u64 = 1047;
pub const WIN_SWAP: u64 = 1048;
pub const DEC_PICTURE: u32 = 1;
pub const DEC_PROBE: u32 = 2;
pub const DEC_NATURAL: u32 = 3;
const GIVE_PIXELS: u64 = 0;
const GIVE_SIZE: u64 = 1;
const GIVE_ERROR: u64 = 2;
const NATURAL_SIDE: u32 = 2048;
const ERROR_MAX: u64 = 512;
const DECODER_LIMIT: u64 = 192 << 20;
const RETRY_US: u64 = 2_000;
const REPORT_US: u64 = 100_000;
const OPENS_MAX: usize = 64;

pub const EV_RESIZE: u32 = 1;
pub const EV_CLOSE: u32 = 2;
pub const EV_MOVE: u32 = 3;
const EV_WHEEL: u32 = 6;
pub const EV_OPEN: u32 = 9;
pub const EV_DROP: u32 = 11;
/// What an app is told when its window becomes visible or stops being visible; see the
/// window server's `desktop::shown`. An event whose kind is outside this list is
/// refused where it is queued, so the range that checks it reaches this one.
pub const EV_SHOWN: u32 = 12;
const DRAG_MAX: u64 = 16 << 10;
const DRAG_PATHS: usize = 256;

const EVENT_SIZE: usize = 32;
const EVENTS_MAX: usize = 256;
const WINDOWS_MAX: usize = 32;
const WIN_SIZE: u64 = 0x400;
const WIN_TITLE_APP: u64 = 1;
const SIDE_MAX: u64 = 8192;
const TITLE_MAX: u64 = 256;
const THREADS_MAX: usize = 512;
const ARGS_MAX: usize = 4096;
const ARG_BYTES: usize = 256 << 10;
const PAGE: u64 = 4096;
const ENOEXEC: i64 = -8;
const E2BIG: i64 = -7;
const CLONE_VM: u64 = 0x100;
const CLONE_SIGHAND: u64 = 0x800;
const CLONE_THREAD: u64 = 0x10000;
const CLONE_SETTLS: u64 = 0x80000;
const CLONE_PARENT_SETTID: u64 = 0x100000;
const CLONE_CHILD_CLEARTID: u64 = 0x200000;
const CLONE_CHILD_SETTID: u64 = 0x1000000;
const FUTEX_WAIT: u64 = 0;
const FUTEX_WAKE: u64 = 1;
const FUTEX_REQUEUE: u64 = 3;
const FUTEX_CMP_REQUEUE: u64 = 4;
const FUTEX_WAIT_BITSET: u64 = 9;
const FUTEX_WAKE_BITSET: u64 = 10;
const FUTEX_CLOCK_REALTIME: u64 = 256;
const ETIMEDOUT: i64 = -110;
const SIGKILL: u32 = 9;
const SIGSEGV: u32 = 11;
const SIGCHLD: u32 = 17;
const SIGSTOP: u32 = 19;
const NSIG: u64 = 64;
const SIG_DFL: u64 = 0;
const SIG_IGN: u64 = 1;
const SA_RESTART: u64 = 0x1000_0000;
const SI_USER: i32 = 0;
const SI_TKILL: i32 = -6;
const WNOHANG: u64 = 1;
const WSTOPPED: u64 = 2;
const WEXITED: u64 = 4;
const WCONTINUED: u64 = 8;
const WNOWAIT: u64 = 0x0100_0000;
const WAIT_FLAGS: u64 = 0x4000_0000 | 0x8000_0000;
const P_ALL: u64 = 0;
const P_PID: u64 = 1;
const P_PGID: u64 = 2;
const RUSAGE: usize = 144;
const MENUS_MAX: u64 = 16 << 10;
const MENU_COUNT: usize = 8;
const MENU_ITEMS: usize = 40;
const CLIP_MAX: u64 = 1 << 20;
const LOG_MAX: usize = 32 << 10;
const HOLD_US: u64 = 2_000_000;
const SHOWN_US: u64 = 100_000;
const HOLD_MAX: usize = 64 << 10;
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
    fn open(&mut self, proc: u32, app: &str, title: &str, w: u32, h: u32, flags: u32, owner: u32) -> Option<Opened>;
    fn present(&mut self, proc: u32, window: u32, size: (u32, u32), damage: (u32, u32, u32, u32), rows: &mut dyn FnMut(u32, u32, &mut [u32]) -> bool) -> bool;
    fn title(&mut self, proc: u32, window: u32, title: &str) -> bool;
    fn close(&mut self, proc: u32, window: u32) -> bool;
    fn clip_set(&mut self, text: String);
    fn clip_get(&mut self) -> String;
    fn menus_changed(&mut self, _proc: u32) {}
    fn barrier(&self) -> Option<u64> {
        None
    }
    fn style(&mut self, _proc: u32, _window: u32, _flags: u32) -> bool {
        false
    }
    fn open_url(&mut self, _proc: u32, _url: &str) -> bool {
        false
    }
    fn surface(&mut self, _proc: u32, _window: u32, _shared: super::surface::Shared) -> bool {
        false
    }
    fn swap(&mut self, _proc: u32, _window: u32, _index: u32, _size: (u32, u32), _damage: (u32, u32, u32, u32)) -> Option<u32> {
        None
    }
    fn resize(&mut self, _proc: u32, _window: u32, _w: u32, _h: u32) -> bool {
        false
    }
    fn rename(&mut self, _proc: u32, _window: u32, _app: &str) -> bool {
        false
    }
}

pub struct MenuItem {
    pub label: String,
    pub keys: String,
    pub id: u32,
    pub enabled: bool,
    pub check: bool,
}

pub struct Menu {
    pub title: String,
    pub items: Vec<MenuItem>,
}

fn clipped(s: &str, n: usize) -> String {
    s.chars().filter(|c| !c.is_control()).take(n).collect()
}

pub fn parse_menus(text: &str) -> Vec<Menu> {
    let mut out: Vec<Menu> = Vec::new();
    let mut taking = false;
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix('\t') {
            let Some(menu) = out.last_mut().filter(|m| taking && m.items.len() < MENU_ITEMS) else { continue };
            let mut f = rest.split('\t');
            let label = f.next().unwrap_or("");
            if label == "-" {
                menu.items.push(MenuItem { label: String::new(), keys: String::new(), id: 0, enabled: false, check: false });
                continue;
            }
            let keys = f.next().unwrap_or("");
            let Some(id) = f.next().and_then(|v| v.parse().ok()) else { continue };
            let flags = f.next().unwrap_or("");
            if !label.is_empty() {
                menu.items.push(MenuItem { label: clipped(label, 64), keys: clipped(keys, 12), id, enabled: !flags.contains('d'), check: flags.contains('c') });
            }
        } else {
            taking = !line.is_empty() && out.len() < MENU_COUNT;
            if taking {
                out.push(Menu { title: clipped(line, 32), items: Vec::new() });
            }
        }
    }
    out
}

pub struct Launch {
    pub path: String,
    pub args: Vec<String>,
    pub user: Account,
    pub pid: u32,
}

static LAUNCHES: SpinLock<Vec<Launch>> = SpinLock::new(Vec::new());

pub fn request(path: &str, args: &[String], user: Account) {
    let mut q = LAUNCHES.lock();
    if q.len() < 16 {
        q.push(Launch { path: String::from(path), args: args.to_vec(), user, pid: 0 });
    }
}

pub fn request_as(pid: u32, path: &str, args: &[String], user: Account) {
    let mut q = LAUNCHES.lock();
    if q.len() < 16 {
        q.push(Launch { path: String::from(path), args: args.to_vec(), user, pid });
    } else {
        drop(q);
        crate::process::end(pid);
    }
}

pub fn take_requests() -> Vec<Launch> {
    core::mem::take(&mut *LAUNCHES.lock())
}

enum Wait {
    None,
    Until(u64),
    /// A call that has to wait for one of the things its keys name, tried again when one of them
    /// changes or the time comes.
    Stir(files::Stirs, u64),
    Sleep(u64),
    Suspend,
    Event(u64, Option<u64>),
    Job(u64, u64),
    Futex(u64, Option<u64>, u64),
    Child(i64),
    Shown(u64, u64),
}

impl Wait {
    fn interruptible(&self) -> bool {
        !matches!(self, Wait::Event(..) | Wait::Job(..) | Wait::Shown(..))
    }
}

struct Thread {
    tid: u32,
    task: alloc::boxed::Box<Task>,
    wait: Wait,
    on_core: Option<usize>,
    slice_end: u64,
    want: bool,
    gone: bool,
    /// The process this slot belongs to: 0 for the app itself, else the number of the
    /// child it belongs to, which is the `tid` of that child's first thread. What the
    /// process owns is not here, but in `Proc::homes`.
    of: u32,
    sigmask: [u8; 8],
    suspend: Option<[u8; 8]>,
    poll_until: Option<u64>,
    retry: Option<u64>,
    seccomp: super::seccomp::Seccomp,
}

/// What a process of an app owns and a thread only borrows. One process is loaded at a
/// time, in `Proc::table`, `Proc::state.sigactions` and `Proc::parent`, and `Proc::home`
/// says which; every other process of the app waits here, so that a child's thread finds
/// the child's own files and handlers rather than the app's.
struct Home {
    /// 0 for the app itself, else the child's number.
    pid: u32,
    parent: u32,
    /// What the process is called, which its own `execve` changes: a crash line, a `ps`
    /// line and a log prefix all have to say which program they mean.
    name: String,
    table: alloc::boxed::Box<files::Table>,
    actions: Vec<(u64, [u8; 32])>,
}

pub enum Decoded {
    Pixels(u32, u32, Vec<u32>, (u32, u32)),
    Size,
    Failed(String),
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
    // When the call this thread is waiting in gives up, handed back to it on the next try.
    retry: Option<u64>,
    task: alloc::boxed::Box<Task>,
    state: State,
    /// The file table of the loaded process. A box, so that loading another process is a
    /// swap of pointers and never a move of a table full of descriptors.
    table: alloc::boxed::Box<files::Table>,
    cwd: String,
    oldpwd: String,
    env: Vec<(String, String)>,
    history: Vec<String>,
    info: Info,
    wait: Wait,
    out: Vec<u8>,
    logged: usize,
    hold: Option<(u64, u64)>,
    unknown: Vec<u64>,
    decoder: bool,
    pub job: Option<Vec<u8>>,
    pub decoded: Option<Decoded>,
    pub menus: Vec<Menu>,
    pub drops: bool,
    pub dragging: Option<(u32, Vec<String>)>,
    watch: Vec<i32>,
    watch_seen: u64,
    spec: (u32, u32, u32),
    tid: u32,
    want: bool,
    gone: bool,
    others: Vec<Thread>,
    made: u32,
    /// The process the loaded slot belongs to, in the same numbers as `Thread::of`.
    of: u32,
    /// Which process `table`, `state.sigactions` and `parent` belong to.
    home: u32,
    homes: Vec<Home>,
    zombies: Vec<(u32, i32, u32)>,
    parent: u32,
    suspend: Option<[u8; 8]>,
    signals: Vec<(u32, u32, [u8; super::group::SIGINFO])>,
}

impl Drop for Proc {
    fn drop(&mut self) {
        let mut cores: Vec<usize> = self.on_core.into_iter().chain(self.others.iter().filter_map(|t| t.on_core)).collect();
        while !cores.is_empty() {
            cores.retain(|&c| crate::smp::poll(c).is_none());
            core::hint::spin_loop();
        }
        // Every child still in the process table goes with the app, whether it had ended
        // and was not waited for or was still running when the app was closed.
        let left: Vec<u32> = self
            .homes
            .iter()
            .filter(|h| h.pid != 0)
            .map(|h| h.pid)
            .chain(self.others.iter().filter(|t| t.of != 0).map(|t| t.of))
            .chain(self.zombies.iter().map(|(p, _, _)| *p))
            .collect();
        for pid in left {
            crate::process::end(pid);
        }
        crate::process::end(self.pid);
    }
}

fn idle_tick(_: Option<u64>, _: Want) -> Poll {
    Poll::Idle
}

fn read_cstr(task: &Task, mut at: u64, max: usize) -> Option<String> {
    let mut raw = Vec::new();
    loop {
        let room = (PAGE - at % PAGE).min(256);
        let chunk = task.read(at, room)?;
        if let Some(end) = chunk.iter().position(|&b| b == 0) {
            raw.extend_from_slice(&chunk[..end]);
            break;
        }
        raw.extend_from_slice(&chunk);
        if raw.len() > max {
            return None;
        }
        at += room;
    }
    String::from_utf8(raw).ok()
}

impl Proc {
    pub fn spawn(id: u32, path: &str, args: &[String], user: Account, info: Info) -> Result<Proc, String> {
        Self::start(id, path, args, user, info, false, 0)
    }

    pub fn spawn_as(id: u32, pid: u32, path: &str, args: &[String], user: Account, info: Info) -> Result<Proc, String> {
        Self::start(id, path, args, user, info, false, pid)
    }

    pub fn decoder(id: u32, path: &str, user: Account, info: Info) -> Result<Proc, String> {
        Self::start(id, path, &[], user, info, true, 0)
    }

    fn start(id: u32, path: &str, args: &[String], user: Account, info: Info, decoder: bool, given: u32) -> Result<Proc, String> {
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
        let parsed = app::parse_program(&file).map_err(|why| format!("{name}: {why}"))?;
        let permissions = if decoder { PERM_SEALED } else { parsed.permissions };
        let vars = host::environment(&ctx);
        let mut argv = Vec::with_capacity(args.len() + 1);
        argv.push(String::from(path));
        argv.extend_from_slice(args);
        let start = Start { argv: &argv, env: &vars, path, uid: user.uid, gid: user.gid, secure: app::set_id(&full) };
        let mut random = [0u8; 16];
        syscall::getrandom(&mut random);
        let limit = if decoder { host::memory_limit(&ctx).min(DECODER_LIMIT) } else { host::memory_limit(&ctx) };
        let task = Task::load(&parsed, &file, &start, random, limit).map_err(|why| format!("{name}: {why}"))?;
        let mut table = files::Table::new(&ctx, permissions);
        // A call that has to wait gives the thread back (`files::BLOCK`). Without this mark
        // epoll_wait and pselect6 wait inside the call, on the core that draws the desktop,
        // and `idle_tick` runs nothing meanwhile: one idle program stopped the whole machine.
        table.group = true;
        table.exe = full.clone();
        let display = file.display_name(&full);
        let pid = if given != 0 { given } else { crate::process::start(1, user.uid, &name, crate::process::Kind::Window) };
        let argv_refs: Vec<&str> = argv.iter().map(|s| s.as_str()).collect();
        crate::process::set_args(pid, &argv_refs);
        if full.starts_with("/System/") {
            crate::swap::protect(pid);
            task.page_out_last();
        }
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
            retry: None,
            task: alloc::boxed::Box::new(task),
            state: State::default(),
            table: alloc::boxed::Box::new(table),
            cwd,
            oldpwd,
            env,
            history,
            info,
            wait: Wait::None,
            out: Vec::new(),
            logged: 0,
            hold: None,
            unknown: Vec::new(),
            decoder,
            zombies: Vec::new(),
            parent: 0,
            suspend: None,
            signals: Vec::new(),
            job: None,
            decoded: None,
            menus: Vec::new(),
            drops: false,
            dragging: None,
            watch: Vec::new(),
            watch_seen: 0,
            tid: 1,
            want: false,
            gone: false,
            others: Vec::new(),
            made: 0,
            of: 0,
            home: 0,
            homes: Vec::new(),
            spec: (0, 0, 0),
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

    pub fn drop_in(&mut self, window: u32, x: i32, y: i32, paths: &[String]) {
        for p in paths {
            if self.opens.len() >= OPENS_MAX {
                self.opens.pop_front();
            }
            self.opens.push_back(p.clone());
        }
        self.push(Event { kind: EV_DROP, window, x, y, a: paths.len() as u32, ..Event::default() });
    }

    /// Whether the program has not read that this window is to close.
    pub fn ignores_close(&self, window: u32) -> bool {
        self.events.len() >= EVENTS_MAX || self.events.iter().any(|e| e.kind == EV_CLOSE && e.window == window)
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
        if e.kind == EV_WHEEL
            && let Some(last) = self.events.back_mut()
            && last.kind == EV_WHEEL
            && last.window == e.window
            && (last.d < 0) == (e.d < 0)
        {
            let d = last.d.saturating_add(e.d);
            *last = Event { d, ..e };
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
        if self.exited.is_some() {
            return None;
        }
        let due = |tid: u32, wait: &Wait, mask: [u8; 8]| self.due(tid, mask).is_some() && wait.interruptible();
        let step = |tid: u32, of: u32, wait: &Wait, mask: [u8; 8], gone: bool| {
            if !gone && due(tid, wait, mask) {
                Some(0)
            } else {
                self.resting(of, wait, gone)
            }
        };
        let mut at = step(self.tid, self.of, &self.wait, self.state.sigmask, self.gone);
        for t in self.others.iter() {
            let next = step(t.tid, t.of, &t.wait, t.sigmask, t.gone);
            at = match (at, next) {
                (Some(x), Some(y)) => Some(x.min(y)),
                (x, y) => x.or(y),
            };
        }
        at
    }

    /// When a slot stops resting: `None` for as long as it rests, `Some(0)` for now.
    /// A slot that waits for a child is not ready while that process still has a child
    /// alive and none of them a zombie, so the answer is `None` and core 0 is left to
    /// rest until the child's own timer or its own work brings it back.
    fn resting(&self, of: u32, wait: &Wait, gone: bool) -> Option<u64> {
        match wait {
            _ if gone => None,
            Wait::None => Some(0),
            Wait::Until(t) | Wait::Sleep(t) => Some(*t),
            Wait::Stir(stirs, _) if stirs.moved() => Some(0),
            Wait::Stir(_, t) => Some(*t),
            Wait::Suspend => None,
            Wait::Event(..) if !self.events.is_empty() => Some(0),
            Wait::Event(..) if !self.watch.is_empty() && files::events() != self.watch_seen => Some(0),
            Wait::Event(_, deadline) => *deadline,
            Wait::Job(..) => self.job.as_ref().map(|_| 0),
            Wait::Futex(key, _, seen) if super::shm::futex_moved(*key, *seen) => Some(0),
            Wait::Futex(_, deadline, _) => *deadline,
            Wait::Child(want) => {
                let me = self.number(of);
                (self.zombie_at(me, *want).is_some() || !self.children_at(me, *want)).then_some(0)
            }
            Wait::Shown(seq, _) if super::surface::taken(*seq) => Some(0),
            Wait::Shown(_, deadline) => Some(*deadline),
        }
    }

    fn due(&self, tid: u32, mask: [u8; 8]) -> Option<usize> {
        let blocked = u64::from_le_bytes(mask) & !(bit(SIGKILL) | bit(SIGSTOP));
        self.signals.iter().position(|(t, sig, _)| *t == tid && blocked & bit(*sig) == 0)
    }

    /// The number of the process the loaded slot belongs to: what `getpid` answers.
    fn me(&self) -> u32 {
        self.number(self.of)
    }

    /// The thread's line in the accounting: the app's first thread stands under the app's number.
    fn row(&self) -> u32 {
        if self.of == 0 && self.tid == 1 { self.pid } else { self.tid }
    }

    /// The number of the process a slot's `of` names.
    fn number(&self, of: u32) -> u32 {
        if of == 0 { self.pid } else { of }
    }

    /// Who the process a slot's `of` names reports to. One that is not loaded is asked
    /// of its home, which is there as long as any slot names it (`reap` keeps them).
    fn parent_of(&self, of: u32) -> u32 {
        if self.home == of {
            self.parent
        } else {
            self.homes.iter().find(|h| h.pid == of).map_or(1, |h| h.parent)
        }
    }

    fn alive(&self, pid: u32) -> bool {
        (!self.gone && self.number(self.of) == pid) || self.others.iter().any(|t| !t.gone && self.number(t.of) == pid)
    }

    /// The slot a signal for `pid` should go to: one that does not block it if the
    /// process has such a thread, and any of its threads if every one of them blocks it.
    fn signal_process(&mut self, pid: u32, sig: u32, info: [u8; super::group::SIGINFO]) {
        let open = |mask: [u8; 8]| u64::from_le_bytes(mask) & bit(sig) == 0;
        let (to, any) = {
            let mut to: Option<u32> = None;
            let mut any: Option<u32> = None;
            let slots = core::iter::once((self.tid, self.of, self.state.sigmask, self.gone))
                .chain(self.others.iter().map(|t| (t.tid, t.of, t.sigmask, t.gone)));
            for (tid, of, mask, dead) in slots {
                if dead || self.number(of) != pid {
                    continue;
                }
                any = Some(tid);
                if open(mask) {
                    to = Some(tid);
                    break;
                }
            }
            (to, any)
        };
        if let Some(t) = to.or(any) {
            self.raise(t, sig, info);
        }
    }

    fn slot_of(&self, pid: u32) -> Option<u32> {
        if self.number(self.of) == pid && !self.gone {
            return Some(self.tid);
        }
        self.others.iter().find(|t| !t.gone && self.number(t.of) == pid).map(|t| t.tid)
    }

    fn raise(&mut self, tid: u32, sig: u32, info: [u8; super::group::SIGINFO]) {
        if self.signals.len() >= QUEUED_MAX || (sig < SIGRTMIN && self.signals.iter().any(|(t, s, _)| *t == tid && *s == sig)) {
            return;
        }
        self.signals.push((tid, sig, info));
    }

    fn action(&self, sig: u32) -> [u8; 32] {
        self.state.sigactions.iter().find(|(s, _)| *s == sig as u64).map_or([0; 32], |(_, a)| *a)
    }

    fn take_signal(&mut self) -> bool {
        while self.wait.interruptible() {
            let Some(k) = self.due(self.tid, self.state.sigmask) else { return true };
            let (_, sig, info) = self.signals.remove(k);
            let act = self.action(sig);
            let handler = u64::from_le_bytes(act[..8].try_into().unwrap());
            if sig == SIGKILL || handler == SIG_DFL {
                if sig != SIGKILL && ignored_by_default(sig) {
                    continue;
                }
                self.end_slot(sig as i32 & 0x7f, 128 + sig as i32);
                return false;
            }
            if handler == SIG_IGN {
                continue;
            }
            let restart = u64::from_le_bytes(act[8..16].try_into().unwrap()) & SA_RESTART != 0;
            let waiting = matches!(syscall::call(self.task.regs().x[8]), Some(Call::Ppoll | Call::Pselect6 | Call::EpollPwait | Call::EpollPwait2));
            let resume = match self.wait {
                Wait::Child(want) => restart || self.zombie(want).is_some(),
                Wait::Until(_) | Wait::Stir(..) => restart && !waiting,
                _ => false,
            };
            let held = matches!(self.wait, Wait::Until(_) | Wait::Stir(..)).then(|| self.task.held_write()).flatten();
            match self.wait {
                Wait::Until(_) | Wait::Stir(..) if held.is_some() => {
                    self.task.drop_sync();
                    self.poll_until = None;
                    self.retry = None;
                    self.task.regs().pc += super::group::SYS_INSN;
                    super::fast::put_result(&mut self.task, held.unwrap_or(0) as u64);
                }
                Wait::Child(..) | Wait::Until(_) | Wait::Stir(..) if resume => {}
                Wait::Child(..) | Wait::Until(_) | Wait::Stir(..) => {
                    self.poll_until = None;
                    self.retry = None;
                    self.task.regs().pc += super::group::SYS_INSN;
                    let value = self.task.drop_sync().unwrap_or(syscall::EINTR) as u64;
                    super::fast::put_result(&mut self.task, value);
                }
                Wait::Sleep(_) | Wait::Futex(..) | Wait::Suspend => super::fast::put_result(&mut self.task, syscall::EINTR as u64),
                _ => {}
            }
            self.wait = Wait::None;
            let saved = self.suspend.take().unwrap_or(self.state.sigmask);
            if super::group::push_frame(&mut self.task, &mut self.state, sig, &info, saved).is_none() {
                self.end_slot(SIGSEGV as i32, 128 + SIGSEGV as i32);
                return false;
            }
            return true;
        }
        true
    }

    /// The end of the process the loaded slot belongs to. For the app itself that is the
    /// end of everything; for a child it is the end of that child and of every thread of
    /// it, with the exit status kept for the parent to take.
    fn end_slot(&mut self, status: i32, code: i32) {
        if self.of == 0 {
            self.exited = Some(code);
            return;
        }
        let (me, parent, uid) = (self.me(), self.parent, self.table.uid());
        if parent != 0 && self.alive(parent) {
            self.zombies.push((me, status, parent));
            crate::process::zombie(me);
            let info = super::group::child_info(me, uid, status);
            self.signal_process(parent, SIGCHLD, info);
        } else {
            // Nobody left to tell. A child whose parent slot is already gone leaves no
            // zombie, because there is no one to reap it, exactly as it does in Linux.
            println!("{} ended and no one was left to wait for it", self.name);
            crate::process::end(me);
        }
        for t in self.others.iter_mut().filter(|t| t.of == self.of) {
            t.gone = true;
            t.want = false;
        }
        self.gone = true;
        self.want = false;
        // The children it leaves behind go to init, as they do in Linux, and the zombies
        // of them that this one was to wait for have nobody left.
        for h in self.homes.iter_mut().filter(|h| h.parent == me) {
            h.parent = 1;
        }
        let orphan: Vec<u32> = self.zombies.iter().filter(|(_, _, p)| *p == me).map(|(p, _, _)| *p).collect();
        self.zombies.retain(|(_, _, p)| *p != me);
        for pid in orphan {
            crate::process::end(pid);
        }
    }

    /// Whether this is the Wayland bridge, whose windows belong to many programs.
    pub fn hosts(&self) -> bool {
        self.path == BRIDGE
    }

    pub fn away(&self) -> bool {
        self.on_core.is_some() || self.others.iter().any(|t| t.on_core.is_some())
    }

    pub fn cores(&self) -> u64 {
        self.on_core.into_iter().chain(self.others.iter().filter_map(|t| t.on_core)).fold(0, |mask, c| mask | 1 << c)
    }

    fn swap(&mut self, i: usize) {
        let t = &mut self.others[i];
        core::mem::swap(&mut self.task, &mut t.task);
        core::mem::swap(&mut self.wait, &mut t.wait);
        core::mem::swap(&mut self.on_core, &mut t.on_core);
        core::mem::swap(&mut self.slice_end, &mut t.slice_end);
        core::mem::swap(&mut self.tid, &mut t.tid);
        core::mem::swap(&mut self.want, &mut t.want);
        core::mem::swap(&mut self.gone, &mut t.gone);
        core::mem::swap(&mut self.of, &mut t.of);
        core::mem::swap(&mut self.suspend, &mut t.suspend);
        core::mem::swap(&mut self.poll_until, &mut t.poll_until);
        core::mem::swap(&mut self.retry, &mut t.retry);
        core::mem::swap(&mut self.state.sigmask, &mut t.sigmask);
        core::mem::swap(&mut self.state.seccomp, &mut t.seccomp);
        self.settle();
    }

    /// Loads what the process of the loaded slot owns, and puts what was loaded back in
    /// `homes` under the number it belongs to. Swapping the same slot twice therefore
    /// comes back where it started, which is what `each` relies on. Every process with a
    /// slot has a home, because `reap` drops a home only when no slot names it any more.
    fn settle(&mut self) {
        if self.home == self.of {
            return;
        }
        let Some(k) = self.homes.iter().position(|h| h.pid == self.of) else {
            // Every process with a slot has a home, and `reap` drops one only when no slot
            // names it, so getting here means a slot is about to run on someone else's
            // files and signal handlers. Say so loudly rather than let it pass quietly.
            println!("proc: slot {} of process {} has no home of its own", self.tid, self.of);
            return;
        };
        let mut home = self.homes.remove(k);
        core::mem::swap(&mut self.table, &mut home.table);
        core::mem::swap(&mut self.state.sigactions, &mut home.actions);
        core::mem::swap(&mut self.parent, &mut home.parent);
        core::mem::swap(&mut self.name, &mut home.name);
        home.pid = self.home;
        self.home = self.of;
        self.homes.push(home);
    }

    fn each(&mut self, f: &mut dyn FnMut(&mut Proc)) {
        f(self);
        let mut i = 0;
        while i < self.others.len() {
            self.swap(i);
            f(self);
            self.swap(i);
            i += 1;
        }
    }

    /// Drops the slots that are gone and can be dropped, switches the loaded slot for a
    /// living one when it is gone, and drops the homes of processes with no slot left.
    /// A gone slot whose task is on another core stays: that core still has the pointer
    /// to it, and `collect` is the only thing that may free it.
    fn reap(&mut self) {
        if self.gone && self.on_core.is_none() && let Some(i) = self.others.iter().position(|t| !t.gone && t.on_core.is_none()) {
            self.swap(i);
        }
        self.others.retain(|t| !t.gone || t.on_core.is_some());
        let live: Vec<u32> = core::iter::once(self.tid).filter(|_| !self.gone).chain(self.others.iter().map(|t| t.tid)).collect();
        self.signals.retain(|(t, ..)| live.contains(t));
        let named: Vec<u32> = core::iter::once(self.of).chain(self.others.iter().map(|t| t.of)).collect();
        let gone: Vec<u32> = self.homes.iter().filter(|h| !named.contains(&h.pid)).map(|h| h.pid).collect();
        self.homes.retain(|h| named.contains(&h.pid));
        for pid in gone {
            // The last trace of a child is gone, unless a zombie of it is still kept for
            // the parent to wait for. Nothing looks a child up in the table by hand.
            if pid != 0 && !self.zombies.iter().any(|(p, _, _)| *p == pid) {
                crate::process::end(pid);
            }
        }
    }

    fn clone_thread(&mut self, flags: u64, stack: u64, ptid: u64, tls: u64, ctid: u64) -> i64 {
        if flags & CLONE_THREAD == 0 {
            return self.clone_fork(flags, stack, ptid, tls, ctid);
        }
        let need = CLONE_THREAD | CLONE_VM | CLONE_SIGHAND;
        if flags & need != need || stack == 0 {
            return ENOSYS;
        }
        if self.others.len() + 1 >= THREADS_MAX || !self.table.may_fork() {
            return syscall::EAGAIN;
        }
        let mut child = self.task.thread(stack);
        let tid = crate::process::next_id();
        let id = tid.to_le_bytes();
        if flags & CLONE_SETTLS != 0 {
            child.set_tls(tls);
        }
        if flags & CLONE_PARENT_SETTID != 0 && !self.task.write(ptid, &id) {
            return EFAULT;
        }
        if flags & CLONE_CHILD_SETTID != 0 && !child.write(ctid, &id) {
            return EFAULT;
        }
        if flags & CLONE_CHILD_CLEARTID != 0 {
            child.set_tid_address(ctid);
        }
        let (sigmask, seccomp) = (self.state.sigmask, self.state.seccomp.clone());
        self.others.push(Thread { tid, task: alloc::boxed::Box::new(child), wait: Wait::None, on_core: None, slice_end: 0, want: false, gone: false, of: self.of, sigmask, suspend: None, poll_until: None, retry: None, seccomp });
        self.made += 1;
        if self.made == 1 {
            println!("desktop: {} started a second thread", self.name);
        }
        tid as i64
    }

    // A fork-style clone. Windowed apps used to answer every one of these with ENOSYS, so no
    // app opened from the desktop could ever spawn a tool. The child is a process of its own:
    // a `Home` with its own copy of the file table and of the signal handlers, which is what
    // fork promises, and a slot in the process list so that `ps` and `/proc` know it. CLONE_VFORK
    // needs no park here because the C library synchronises on a pipe it hands the child.
    fn clone_fork(&mut self, flags: u64, stack: u64, ptid: u64, tls: u64, ctid: u64) -> i64 {
        if self.others.len() + 1 >= THREADS_MAX || !self.table.may_fork() {
            return syscall::EAGAIN;
        }
        let mut child = match self.task.fork(stack) {
            Ok(t) => t,
            Err(_) => return syscall::ENOMEM,
        };
        let name = self.name.clone();
        let pid = crate::process::start(self.me(), self.table.uid(), &name, crate::process::Kind::App);
        crate::process::copy_args(self.me(), pid);
        if flags & CLONE_SETTLS != 0 {
            child.set_tls(tls);
        }
        let id = pid.to_le_bytes();
        if flags & CLONE_PARENT_SETTID != 0 && !self.task.write(ptid, &id) {
            return EFAULT;
        }
        if flags & CLONE_CHILD_SETTID != 0 && !child.write(ctid, &id) {
            return EFAULT;
        }
        if flags & CLONE_CHILD_CLEARTID != 0 {
            child.set_tid_address(ctid);
        }
        let (sigmask, seccomp) = (self.state.sigmask, self.state.seccomp.clone());
        super::seccomp::inherit(pid, &seccomp);
        let mut table = self.table.fork();
        table.group = true;
        self.homes.push(Home { pid, parent: self.me(), name: name.clone(), table: alloc::boxed::Box::new(table), actions: self.state.sigactions.clone() });
        self.others.push(Thread { tid: pid, task: alloc::boxed::Box::new(child), wait: Wait::None, on_core: None, slice_end: 0, want: false, gone: false, of: pid, sigmask, suspend: None, poll_until: None, retry: None, seccomp });
        self.made += 1;
        pid as i64
    }

    fn strings(&self, at: u64, total: &mut usize) -> Result<Vec<String>, i64> {
        let mut out = Vec::new();
        if at == 0 {
            return Ok(out);
        }
        for k in 0..=ARGS_MAX {
            if k == ARGS_MAX {
                return Err(E2BIG);
            }
            let raw = self.task.read(at + 8 * k as u64, 8).ok_or(EFAULT)?;
            let p = u64::from_le_bytes(raw[..8].try_into().unwrap());
            if p == 0 {
                break;
            }
            let s = read_cstr(&self.task, p, ARG_BYTES.saturating_sub(*total)).ok_or(EFAULT)?;
            *total += s.len() + 1;
            if *total > ARG_BYTES {
                return Err(E2BIG);
            }
            out.push(s);
        }
        Ok(out)
    }

    // The path the shell group takes for execve: resolve a bare name against the package table,
    // refuse windowed apps and anything outside the sandbox, load the new program into this slot
    // and hand the file table to it. This is what posix_spawn's child runs right after the fork,
    // so a windowed app that spawns a tool really does spawn one.
    fn execve(&mut self, path_at: u64, argv_at: u64, envp_at: u64) -> Option<i64> {
        let Some(path) = host::path_of(&self.task, path_at) else { return Some(EFAULT) };
        let mut total = 0usize;
        let argv = match self.strings(argv_at, &mut total) {
            Ok(v) => v,
            Err(e) => return Some(e),
        };
        let env = match self.strings(envp_at, &mut total) {
            Ok(v) => v,
            Err(e) => return Some(e),
        };
        let (fresh, permissions, name, exe, argv) = {
            let caller = self.name.clone();
            let Proc { table, cwd, oldpwd, env: table_env, history, info, user, pid, .. } = self;
            let mut tick = idle_tick;
            let ctx = Ctx {
                pid: *pid,
                user: *user,
                cwd,
                oldpwd,
                env: table_env,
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
            // The built-in shell's special case has no place here: the child of a windowed
            // program is not the shell. The rest of the resolution is the one the terminal
            // engine and this engine share.
            let shell = |_: &str, _: &[String]| None;
            let res = match super::exe::resolve(&ctx, table, &path, &argv, &shell) {
                super::exe::Outcome::Shell { .. } => unreachable!(),
                // The terminal engine says these out loud; this engine used to be silent about
                // every one of them, which is why a refusal here used to be invisible.
                super::exe::Outcome::Rejected(super::exe::Rejection::NoAccess { path: p, from }) => {
                    match from {
                        Some(f) => println!("exec: {p} (resolved from {f}) is outside what {caller} may see"),
                        None => println!("exec: {p} is outside what {caller} may see"),
                    }
                    return Some(EACCES);
                }
                super::exe::Outcome::Rejected(super::exe::Rejection::NoExec(e)) => return Some(e),
                super::exe::Outcome::Rejected(super::exe::Rejection::Unreadable { errno, path: p, detail }) => {
                    if let Some(why) = detail {
                        println!("exec: {p}: cannot read the program ({why})");
                    }
                    return Some(errno);
                }
                super::exe::Outcome::Rejected(super::exe::Rejection::Pkg { real, why }) => {
                    println!("exec: {real}: {why}");
                    return Some(EACCES);
                }
                super::exe::Outcome::Rejected(super::exe::Rejection::NoInterpreter) => return Some(ENOEXEC),
                super::exe::Outcome::Resolved(res) => res,
            };
            let file = res.file;
            let real = res.real;
            let argv = res.argv;
            let path = res.path;
            let parsed = match app::open_program(&file, app::PERM_HOME, &real) {
                Ok(a) => a,
                Err(_) => return Some(ENOEXEC),
            };
            if parsed.permissions & PERM_WINDOW != 0 {
                return Some(EACCES);
            }
            let (uid, gid) = (table.uid(), table.gid());
            let mut random = [0u8; 16];
            syscall::getrandom(&mut random);
            let secure = app::set_id(&real) || uid != table.ruid || gid != table.rgid;
            let start = Start { argv: &argv, env: &env, path: &path, uid, gid, secure };
            let fresh = match Task::load(&parsed, &file, &start, random, host::memory_limit(&ctx)) {
                Ok(t) => t,
                Err(_) => return Some(syscall::ENOMEM),
            };
            if real.starts_with("/System/") {
                fresh.page_out_last();
            }
            (fresh, parsed.permissions, String::from(real.rsplit('/').next().unwrap_or(&real)), app::program_path(&real, &argv, &table.cwd), argv)
        };
        *self.task = fresh;
        self.table.exec(permissions);
        self.table.exe = exe;
        self.table.limit(&self.task);
        self.state.sigactions.retain(|(_, a)| u64::from_le_bytes(a[..8].try_into().unwrap()) == SIG_IGN);
        crate::process::rename(self.me(), &name);
        let argv_refs: Vec<&str> = argv.iter().map(|s| s.as_str()).collect();
        crate::process::set_args(self.me(), &argv_refs);
        // The process that calls is the loaded one, so its name is here and not in its home.
        self.name = name;
        // Every other thread of the process goes, and the one that called execve takes the
        // number the first thread had, which is the number the process is known by.
        if self.others.iter().any(|t| !t.gone && t.of == self.of) {
            for t in self.others.iter_mut().filter(|t| t.of == self.of) {
                t.gone = true;
                t.want = false;
            }
            self.tid = if self.of == 0 { 1 } else { self.of };
        }
        None
    }

    fn pipe2(&mut self, at: u64, flags: u64) -> Option<i64> {
        if flags & !(files::O_CLOEXEC | files::O_NONBLOCK) != 0 {
            return Some(EINVAL);
        }
        let (r, w) = match self.table.pipe(flags & files::O_NONBLOCK != 0, flags & files::O_CLOEXEC != 0) {
            Ok(v) => v,
            Err(e) => return Some(e),
        };
        let mut b = [0u8; 8];
        b[..4].copy_from_slice(&(r as i32).to_le_bytes());
        b[4..].copy_from_slice(&(w as i32).to_le_bytes());
        if !self.task.write(at, &b) {
            self.table.clear(r);
            self.table.clear(w);
            return Some(EFAULT);
        }
        Some(0)
    }

    fn zombie(&self, want: i64) -> Option<usize> {
        self.zombie_at(self.me(), want)
    }

    fn zombie_at(&self, me: u32, want: i64) -> Option<usize> {
        self.zombies.iter().position(|(p, _, parent)| *parent == me && (want == -1 || want == 0 || *p as i64 == want))
    }

    fn children(&self, want: i64) -> bool {
        self.children_at(self.me(), want)
    }

    /// Whether the process `me` has a child left that could still become a zombie of the
    /// kind `wait` asks for. A child counts while it has a living thread, so one whose
    /// last thread has not been reaped yet is not a child any more and its zombie is.
    fn children_at(&self, me: u32, want: i64) -> bool {
        let slots = core::iter::once((self.of, !self.gone)).chain(self.others.iter().map(|t| (t.of, !t.gone)));
        slots.filter(|(of, _)| self.number(*of) != me).any(|(of, live)| {
            let pid = self.number(of);
            live && (want <= 0 || pid as i64 == want) && self.parent_of(of) == me
        })
    }

    fn wait4(&mut self, pid: u64, status_at: u64, options: u64) -> Option<i64> {
        let want = pid as i32 as i64;
        if let Some(k) = self.zombie(want) {
            let (p, status, _) = self.zombies.remove(k);
            crate::process::end(p);
            if status_at != 0 && !self.task.write(status_at, &(status as u32).to_le_bytes()) {
                return Some(EFAULT);
            }
            return Some(p as i64);
        }
        let pending = self.children(want);
        if options & WNOHANG != 0 {
            return Some(if pending { 0 } else { syscall::ECHILD });
        }
        if !pending {
            // The one way this answer can be wrong: the process list still carries the child
            // the caller named, which means a slot of it is somewhere without a home to say
            // who its parent is. Say so, or a parent that trusts ECHILD never looks again.
            let parent = crate::process::one(want as u32).map(|p| p.ppid).unwrap_or(0);
            if want > 0 && parent == self.me() {
                println!("wait: {} is told it has no child {} while the process list still has it as a child of {}", self.me(), want, parent);
            }
            return Some(syscall::ECHILD);
        }
        self.wait = Wait::Child(want);
        self.task.regs().pc -= super::group::SYS_INSN;
        None
    }

    fn waitid(&mut self, kind: u64, id: u64, info: u64, options: u64, rusage: u64) -> Option<i64> {
        if options & !(WNOHANG | WSTOPPED | WEXITED | WCONTINUED | WNOWAIT | WAIT_FLAGS) != 0 || options & (WSTOPPED | WEXITED | WCONTINUED) == 0 {
            return Some(EINVAL);
        }
        let want = match kind {
            P_ALL => -1,
            P_PID if id as i32 > 0 => id as i32 as i64,
            P_PGID if id as i32 == 0 || id as u32 == self.me() => -1,
            P_PGID if id as i32 > 0 => return Some(syscall::ECHILD),
            _ => return Some(EINVAL),
        };
        let found = match self.zombie(want).filter(|_| options & WEXITED != 0) {
            Some(k) => k,
            None if !self.children(want) && self.zombie(want).is_none() => return Some(syscall::ECHILD),
            None if options & WEXITED == 0 || options & WNOHANG != 0 => {
                return Some(if info == 0 || self.task.write(info, &[0u8; super::group::SIGINFO]) { 0 } else { EFAULT });
            }
            None => {
                self.wait = Wait::Child(want);
                self.task.regs().pc -= super::group::SYS_INSN;
                return None;
            }
        };
        let (child, status, _) = self.zombies[found];
        if info != 0 && !self.task.write(info, &super::group::child_info(child, self.table.uid(), status)) {
            return Some(EFAULT);
        }
        if rusage != 0 && !self.task.write(rusage, &[0u8; RUSAGE]) {
            return Some(EFAULT);
        }
        if options & WNOWAIT == 0 {
            self.zombies.remove(found);
            crate::process::end(child);
        }
        Some(0)
    }

    fn sigsuspend(&mut self, set: u64, size: u64) -> Option<i64> {
        if size != 8 {
            return Some(EINVAL);
        }
        let Some(raw) = self.task.read(set, 8) else { return Some(EFAULT) };
        let mask = u64::from_le_bytes(raw[..8].try_into().unwrap()) & !(bit(SIGKILL) | bit(SIGSTOP));
        if self.suspend.is_none() {
            self.suspend = Some(self.state.sigmask);
        }
        self.state.sigmask = mask.to_le_bytes();
        super::fast::put_result(&mut self.task, syscall::EINTR as u64);
        self.wait = Wait::Suspend;
        None
    }

    fn send(&mut self, pid: i64, sig: u64) -> i64 {
        if sig > NSIG {
            return EINVAL;
        }
        let mut pids: Vec<u32> = Vec::new();
        match pid {
            0 => {
                for of in core::iter::once(self.of).chain(self.others.iter().map(|t| t.of)) {
                    let p = self.number(of);
                    if !pids.contains(&p) {
                        pids.push(p);
                    }
                }
            }
            p if p > 0 && p <= u32::MAX as i64 => pids.push(p as u32),
            _ => {}
        }
        pids.retain(|p| self.slot_of(*p).is_some());
        if pids.is_empty() {
            // A child that has ended and was not waited for yet is still there for `kill`.
            if pid > 0 && self.zombies.iter().any(|(p, _, parent)| *p as i64 == pid && *parent == self.me()) {
                return 0;
            }
            return super::procfs::signal(&self.display, self.table.uid(), self.table.ruid, pid, sig as i64);
        }
        if sig == SIGKILL as u64 && !self.decoder && pids.contains(&self.pid) {
            println!("desktop: {} force quitting {}", self.display, self.name);
        }
        if sig != 0 {
            let info = super::group::sent_info(sig as u32, SI_USER, self.me(), self.table.uid());
            for p in &pids {
                self.signal_process(*p, sig as u32, info);
            }
        }
        0
    }

    fn tkill(&mut self, tgid: Option<u64>, tid: u64, sig: u64) -> i64 {
        if sig > NSIG || tid as i32 <= 0 {
            return EINVAL;
        }
        let found = if self.tid as u64 == tid && !self.gone {
            Some(self.me())
        } else {
            self.others.iter().find(|t| !t.gone && t.tid as u64 == tid).map(|t| self.number(t.of))
        };
        let Some(process) = found else { return syscall::ESRCH };
        if tgid.is_some_and(|g| g as u32 != process) {
            return syscall::ESRCH;
        }
        if sig != 0 {
            let info = super::group::sent_info(sig as u32, SI_TKILL, self.me(), self.table.uid());
            self.raise(tid as u32, sig as u32, info);
        }
        0
    }

    /// One thread is leaving on its own, which is not the end of its process while
    /// another thread of the same process is alive.
    fn end_thread(&mut self, status: i32) {
        for lock in self.task.orphan_locks(self.tid as u32, &[]) {
            if let Some(key) = self.task.futex_key(lock) {
                self.futex_wake(key, 1);
            }
        }
        if self.others.iter().any(|t| !t.gone && t.of == self.of) {
            let at = self.task.tid_address();
            if at != 0
                && self.task.write(at, &0u32.to_le_bytes())
                && let Some(key) = self.task.futex_key(at)
            {
                self.futex_wake(key, u64::MAX);
            }
            self.gone = true;
            return;
        }
        if self.of == 0 {
            self.exited = Some(status);
            return;
        }
        self.end_slot((status & 0xff) << 8, status);
    }

    fn futex_wake(&mut self, key: u64, count: u64) -> i64 {
        let mut woke = 0;
        for t in self.others.iter_mut() {
            if woke >= count {
                break;
            }
            if !t.gone && matches!(t.wait, Wait::Futex(a, ..) if a == key) && (key & crate::task::SHARED_KEY != 0 || t.task.shares_memory(&self.task)) {
                t.wait = Wait::None;
                super::fast::put_result(&mut t.task, 0);
                woke += 1;
            }
        }
        if woke < count {
            super::shm::futex_post(key);
        }
        woke as i64
    }

    fn futex(&mut self, at: u64, op: u64, value: u64, timeout: u64, other: u64, extra: u64) -> Option<i64> {
        let cmd = op & 0x7f;
        if !at.is_multiple_of(4) {
            return Some(EINVAL);
        }
        let word = |task: &Task, at: u64| task.read(at, 4).map(|r| u32::from_le_bytes([r[0], r[1], r[2], r[3]]));
        let Some(key) = self.task.futex_key(at) else { return Some(EFAULT) };
        match cmd {
            FUTEX_WAIT | FUTEX_WAIT_BITSET => {
                if cmd == FUTEX_WAIT_BITSET && extra as u32 == 0 {
                    return Some(EINVAL);
                }
                let Some(now) = word(&self.task, at) else { return Some(EFAULT) };
                if now != value as u32 {
                    return Some(syscall::EAGAIN);
                }
                let deadline = if timeout == 0 {
                    None
                } else {
                    let Some(spec) = self.task.read(timeout, TIMESPEC) else { return Some(EFAULT) };
                    let Some(us) = syscall::duration_us(&spec) else { return Some(EINVAL) };
                    Some(if cmd == FUTEX_WAIT_BITSET {
                        let clock = if op & FUTEX_CLOCK_REALTIME != 0 { 0 } else { 1 };
                        let now_us = syscall::clock(clock).and_then(|c| syscall::duration_us(&c)).unwrap_or(0);
                        timer::deadline_us(us.saturating_sub(now_us))
                    } else {
                        timer::deadline_us(us)
                    })
                };
                super::fast::put_result(&mut self.task, 0);
                self.wait = Wait::Futex(key, deadline, super::shm::futex_seen(key));
                None
            }
            FUTEX_WAKE | FUTEX_WAKE_BITSET => Some(self.futex_wake(key, value)),
            FUTEX_REQUEUE | FUTEX_CMP_REQUEUE => {
                if cmd == FUTEX_CMP_REQUEUE {
                    let Some(now) = word(&self.task, at) else { return Some(EFAULT) };
                    if now != extra as u32 {
                        return Some(syscall::EAGAIN);
                    }
                }
                let Some(target) = self.task.futex_key(other) else { return Some(EFAULT) };
                let woke = self.futex_wake(key, value);
                let mut moved = 0;
                for t in self.others.iter_mut() {
                    if moved >= timeout {
                        break;
                    }
                    if let Wait::Futex(a, d, _) = t.wait
                        && a == key
                        && !t.gone
                    {
                        t.wait = Wait::Futex(target, d, super::shm::futex_seen(target));
                        moved += 1;
                    }
                }
                super::shm::futex_post(key);
                Some(if cmd == FUTEX_CMP_REQUEUE { woke + moved as i64 } else { woke })
            }
            _ => Some(ENOSYS),
        }
    }

    fn ready(&mut self) -> bool {
        if self.exited.is_some() || self.gone || self.on_core.is_some() {
            return false;
        }
        if !self.signals.is_empty() && !self.take_signal() {
            return false;
        }
        let now = timer::now();
        match self.wait {
            Wait::None => {}
            Wait::Stir(ref mut stirs, t) => {
                if now < t && !stirs.stirred() {
                    return false;
                }
                self.wait = Wait::None;
            }
            Wait::Until(t) | Wait::Sleep(t) if now < t => return false,
            Wait::Until(_) | Wait::Sleep(_) => self.wait = Wait::None,
            Wait::Suspend => return false,
            Wait::Event(ptr, deadline) => {
                if let Some(e) = self.events.pop_front() {
                    let ok = self.task.write(ptr, &e.bytes());
                    super::fast::put_result(&mut self.task, if ok { 1 } else { EFAULT as u64 });
                } else if self.watched_ready() {
                    super::fast::put_result(&mut self.task, 2);
                } else if deadline.is_some_and(|d| now >= d) {
                    super::fast::put_result(&mut self.task, 0);
                } else {
                    return false;
                }
                self.wait = Wait::None;
            }
            Wait::Job(ptr, cap) => {
                if self.job.is_none() {
                    return false;
                }
                let n = self.hand_job(ptr, cap);
                super::fast::put_result(&mut self.task, n as u64);
                self.wait = Wait::None;
            }
            Wait::Futex(key, _, seen) if super::shm::futex_moved(key, seen) => {
                super::fast::put_result(&mut self.task, 0);
                self.wait = Wait::None;
            }
            Wait::Futex(_, Some(deadline), _) if now >= deadline => {
                super::fast::put_result(&mut self.task, ETIMEDOUT as u64);
                self.wait = Wait::None;
            }
            Wait::Futex(..) => return false,
            Wait::Child(want) => {
                if self.zombie(want).is_none() && self.children(want) {
                    return false;
                }
                self.wait = Wait::None;
            }
            Wait::Shown(seq, deadline) if !super::surface::taken(seq) && now < deadline => return false,
            Wait::Shown(..) => self.wait = Wait::None,
        }
        true
    }

    fn hand_job(&mut self, ptr: u64, cap: u64) -> i64 {
        let Some(job) = &self.job else { return 0 };
        let n = job.len() as u64;
        if n > cap {
            return n as i64;
        }
        if !self.task.write(ptr, job) {
            return EFAULT;
        }
        let word = |at: usize| job.get(at..at + 4).map_or(0, |b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
        self.spec = (word(0), word(4), word(8));
        self.job = None;
        n as i64
    }

    fn take_job(&mut self, ptr: u64, cap: u64) -> Option<i64> {
        if self.job.is_some() {
            return Some(self.hand_job(ptr, cap));
        }
        self.wait = Wait::Job(ptr, cap);
        None
    }

    fn give(&mut self, status: u64, ptr: u64, a: u64, b: u64, source: u64) -> i64 {
        let (kind, want_w, want_h) = core::mem::take(&mut self.spec);
        if kind == 0 {
            return EINVAL;
        }
        self.decoded = Some(match status {
            GIVE_SIZE if kind == DEC_PROBE && a > 0 && b > 0 && a <= u32::MAX as u64 && b <= u32::MAX as u64 => Decoded::Size,
            GIVE_PIXELS if kind != DEC_PROBE => {
                let (most_w, most_h) = if kind == DEC_NATURAL { (NATURAL_SIDE, NATURAL_SIDE) } else { (want_w.max(1), want_h.max(1)) };
                if a == 0 || b == 0 || a > most_w as u64 || b > most_h as u64 {
                    Decoded::Failed(String::from("The picture decoder returned the wrong size."))
                } else {
                    match self.task.read(ptr, a * b * 4) {
                        Some(raw) => Decoded::Pixels(a as u32, b as u32, raw.as_chunks::<4>().0.iter().map(|c| u32::from_le_bytes(*c)).collect(), ((source >> 32) as u32, source as u32)),
                        None => Decoded::Failed(String::from("The picture decoder gave a damaged answer.")),
                    }
                }
            }
            GIVE_ERROR => match self.task.read(ptr, a.min(ERROR_MAX)) {
                Some(raw) => Decoded::Failed(String::from_utf8_lossy(&raw).into_owned()),
                None => Decoded::Failed(String::from("The picture couldn't be read.")),
            },
            _ => Decoded::Failed(String::from("The picture decoder gave a damaged answer.")),
        });
        0
    }

    fn after(&mut self, trap: Trap, host: &mut dyn Windows) -> bool {
        if self.gone {
            // The process this slot belongs to ended while its task was on another core.
            // Nothing may run for it now, and `reap` keeps the slot until `collect` has
            // handed the task back, because that core still holds a pointer to it.
            return false;
        }
        if self.exited.is_some() {
            self.flush_log();
            return false;
        }
        match trap {
            Trap::Irq => timer::now() < self.slice_end,
            Trap::Svc => {
                let number = self.task.regs().x[8];
                let before = host.barrier();
                let began = timer::now();
                let result = if let Some(r) = self.seccomp_entry() { r } else { self.call(number, host) };
                super::speed::call(self.row(), self.me(), true, number, {
                    let x = self.task.regs().x;
                    [x[0], x[1], x[2]]
                }, timer::now() - began, false, false);
                if let Some(b) = host.barrier()
                    && before != Some(b)
                {
                    self.hold = Some((b, timer::deadline_us(HOLD_US)));
                }
                match result {
                    Some(value) => super::fast::put_result(&mut self.task, value as u64),
                    None => {
                        self.flush_log();
                        return false;
                    }
                }
                if self.exited.is_some() || self.gone || timer::now() >= self.slice_end {
                    self.flush_log();
                    return false;
                }
                true
            }
            Trap::Fault(kind) if { crate::swap::asking(self.me()); self.task.resolve(kind) } => self.task.deferred().is_none() && timer::now() < self.slice_end,
            Trap::Fault(kind) => {
                let (what, signal) = host::fault(&mut self.task, kind);
                // Named and numbered for the *process* that faulted, which for a fork of an app
                // is that fork and not the app: a line blaming the app for a child's crash sends
                // a reader looking at the wrong program, and the two share a name.
                let (crashed, name) = (self.me(), self.name.clone());
                let r = self.task.regs();
                println!("{name} ({crashed}) crashed: {what} at pc {:#x}", r.pc);
                self.end_slot(signal & 0x7f, 128 + signal);
                false
            }
        }
    }

    pub fn step(&mut self, slice_us: u64, host: &mut dyn Windows) {
        self.each(&mut |p| p.step_one(slice_us, host));
        self.reap();
    }

    fn step_one(&mut self, slice_us: u64, host: &mut dyn Windows) {
        if !self.ready() {
            return;
        }
        self.want = false;
        self.slice_end = timer::deadline_us(slice_us);
        loop {
            let before = timer::now();
            let trap = self.task.run_until(self.slice_end);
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
        crate::process::account(self.pid, ran - here, here, now - at, self.task.memory(), self.on_core.filter(|&c| !crate::smp::waits(c)));
        self.reported = (self.busy_ticks, self.local_ticks, now);
    }

    pub fn start_slice(&mut self, slice_us: u64) -> bool {
        let end = timer::deadline_us(slice_us);
        let mut any = false;
        self.each(&mut |p| {
            if !p.gone && !p.want && p.ready() {
                p.slice_end = end;
                p.want = true;
            }
            any |= p.want && !p.gone;
        });
        any
    }

    pub fn post(&mut self) -> bool {
        let mut all = true;
        self.each(&mut |p| {
            if p.gone {
                p.want = false;
            } else if p.want && p.on_core.is_none() {
                p.on_core = crate::smp::post(&mut p.task, p.slice_end, false);
                if p.on_core.is_some() {
                    p.want = false;
                } else {
                    all = false;
                }
            }
        });
        all
    }

    pub fn collect(&mut self, host: &mut dyn Windows) -> Option<bool> {
        let (mut finished, mut want) = (false, false);
        self.each(&mut |p| {
            if let Some(core) = p.on_core
                && let Some((trap, busy)) = crate::smp::poll(core)
            {
                let (wait, lag) = crate::smp::waited(core);
                super::speed::slice(p.row(), p.me(), true, busy, wait, lag);
                finished = true;
                p.on_core = None;
                p.busy_ticks += busy;
                // The process whose slot came back owns the state its trap is handled against -
                // which file table a faulting mapping is in, whose handlers a fatal signal
                // defaults, who is told the child died. Without the swap the child's trap would
                // be written off against whichever process was loaded on the app's main slot,
                // which with children running on other cores is not the child.
                p.settle();
                p.want = p.after(trap, host);
                p.report();
            }
            want |= p.want;
        });
        self.reap();
        finished.then_some(want)
    }

    pub fn release_log(&mut self, processed: u64) {
        if self.hold.is_some_and(|(b, d)| b <= processed || timer::now() >= d) {
            self.hold = None;
            self.flush_log();
        }
    }

    fn flush_log(&mut self) {
        if self.exited.is_none() && self.hold.is_some_and(|(_, d)| timer::now() < d) && self.out.len() <= HOLD_MAX {
            return;
        }
        self.hold = None;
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
        let [a0, a1, a2, a3, a4, a5, ..] = self.task.regs().x;
        crate::process::set_current(self.me());
        match number {
            WIN_OPEN => return Some(self.open(host, a0, a1, a2, a3, a4, a5)),
            WIN_PRESENT => return Some(self.present(host, a0, a1, (a2, a3), a4, a5)),
            WIN_SURFACE | WIN_SWAP if !self.windows.contains(&(a0 as u32)) => return Some(EINVAL),
            WIN_SURFACE => return Some(super::surface::open(&mut self.task, host, self.id, a0 as u32, (a1, a2, a3))),
            WIN_SWAP => {
                let next = super::surface::swap(&self.task, host, self.id, a0 as u32, a1, (a2, a3), a4);
                let Some(seq) = host.barrier().filter(|_| next >= 0) else { return Some(next) };
                super::fast::put_result(&mut self.task, next as u64);
                self.wait = Wait::Shown(seq, timer::deadline_us(SHOWN_US));
                return None;
            }
            WIN_EVENT => return self.next_event(a0, a1 as i64, a2, a3),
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
                if a3 == WIN_TITLE_APP {
                    return Some(if host.rename(self.id, a0 as u32, &title) { 0 } else { EINVAL });
                }
                return Some(if host.title(self.id, a0 as u32, &title) { 0 } else { EINVAL });
            }
            WIN_ACCEPT => {
                self.drops = a0 & 1 != 0;
                return Some(0);
            }
            DESK_OPEN => {
                if a1 > TITLE_MAX {
                    return Some(EINVAL);
                }
                let Some(raw) = self.task.read(a0, a1) else { return Some(EFAULT) };
                let url = String::from_utf8_lossy(&raw).into_owned();
                return Some(if host.open_url(self.id, &url) { 0 } else { EINVAL });
            }
            DESK_CTL => return Some(super::ctl::call(&mut self.task, &self.table, &self.user, &self.info, [a0, a1, a2, a3])),
            WIN_STYLE if a1 & WIN_SIZE != 0 => return Some(if self.windows.contains(&(a0 as u32)) && host.resize(self.id, a0 as u32, a2.min(SIDE_MAX) as u32, a3.min(SIDE_MAX) as u32) { 0 } else { EINVAL }),
            WIN_STYLE => return Some(if self.windows.contains(&(a0 as u32)) && host.style(self.id, a0 as u32, a1 as u32) { 0 } else { EINVAL }),
            TERM_SHELL => {
                let dir = if a3 == 0 || a3 > 4096 { None } else { self.task.read(a2, a3).map(|b| String::from_utf8_lossy(&b).into_owned()) };
                return Some(super::service::terminal(&mut self.table, self.user, &self.info, (a0, a1), dir));
            }
            WIN_DRAG => {
                if !self.windows.contains(&(a0 as u32)) || a2 > DRAG_MAX {
                    return Some(EINVAL);
                }
                let Some(raw) = self.task.read(a1, a2) else { return Some(EFAULT) };
                let text = String::from_utf8_lossy(&raw);
                let paths: Vec<String> = text.split('\n').filter(|p| p.starts_with('/') && self.table.may(p, false)).take(DRAG_PATHS).map(String::from).collect();
                if paths.is_empty() {
                    self.dragging = None;
                    return Some(EINVAL);
                }
                self.dragging = Some((a0 as u32, paths));
                return Some(0);
            }
            WIN_MENUS => {
                if a1 > MENUS_MAX {
                    return Some(EINVAL);
                }
                let Some(raw) = self.task.read(a0, a1) else { return Some(EFAULT) };
                self.menus = parse_menus(&String::from_utf8_lossy(&raw));
                host.menus_changed(self.id);
                return Some(0);
            }
            CLIP_SET => {
                if a1 > CLIP_MAX {
                    return Some(EINVAL);
                }
                let Some(raw) = self.task.read(a0, a1) else { return Some(EFAULT) };
                host.clip_set(String::from_utf8_lossy(&raw).into_owned());
                return Some(0);
            }
            DEC_TAKE if self.decoder => return self.take_job(a0, a1),
            DEC_GIVE if self.decoder => return Some(self.give(a0, a1, a2, a3, a4)),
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
            // `exit` ends the calling thread and leaves its siblings running; `exit_group`
            // ends the process, which for a child means every thread of it and a status for
            // the parent. The C library's `exit()` and `_exit()` both come here as
            // `exit_group`, so an app thread that only means to leave says so with `exit`.
            Call::Exit => {
                self.end_thread(a0 as u8 as i32);
                return Some(0);
            }
            Call::ExitGroup => {
                self.end_slot(((a0 & 0xff) << 8) as i32, (a0 & 0xff) as i32);
                return Some(0);
            }
            Call::Clone => return Some(self.clone_thread(a0, a1, a2, a3, a4)),
            Call::Seccomp => return Some(self.seccomp_call([a0, a1, a2])),
            Call::Prctl if super::seccomp::prctl_option(a0) => return Some(self.seccomp_prctl([a0, a1, a2, a3, a4])),
            Call::GetTid => return Some(self.tid as i64),
            Call::SetTidAddress => {
                self.task.set_tid_address(a0);
                return Some(self.tid as i64);
            }
            Call::SchedGetaffinity | Call::SchedSetaffinity => {
                let usable = super::cores::app_usable();
                if a0 as u32 == 0 || a0 as u32 == self.tid {
                    return Some(super::cores::own(&mut self.task, call, 0, a1, a2, usable));
                }
                let Some(k) = self.others.iter().position(|t| t.tid == a0 as u32 && !t.gone) else { return Some(syscall::ESRCH) };
                return Some(super::cores::other(&mut self.task, &mut self.others[k].task, call, a1, a2, usable));
            }
            Call::Kill => return Some(self.send(a0 as i32 as i64, a1)),
            Call::Tkill => return Some(self.tkill(None, a0, a1)),
            Call::Tgkill => return Some(self.tkill(Some(a0), a1, a2)),
            Call::RtSigreturn => {
                if !super::group::pop_frame(&mut self.task, &mut self.state) {
                    self.end_slot(SIGSEGV as i32, 128 + SIGSEGV as i32);
                }
                return None;
            }
            Call::RtSigsuspend => return self.sigsuspend(a0, a1),
            Call::RtSigpending => {
                let mine = self.signals.iter().filter(|(t, ..)| *t == self.tid).fold(0u64, |m, (_, sig, _)| m | bit(*sig));
                return Some(if self.task.write(a0, &mine.to_le_bytes()[..a1.min(8) as usize]) { 0 } else { EFAULT });
            }
            Call::Waitid => return self.waitid(a0, a1, a2, a3, a4),
            Call::Nanosleep => return self.sleep(a0, 0),
            Call::ClockNanosleep => {
                let Some(now) = syscall::clock(a0) else { return Some(EINVAL) };
                let since = if a1 & 1 != 0 { syscall::duration_us(&now).unwrap_or(0) } else { 0 };
                return self.sleep(a2, since);
            }
            Call::Ppoll => return self.ppoll(a0, a1, a2),
            Call::Futex => return self.futex(a0, a1, a2, a3, a4, a5),
            Call::Wait4 => return self.wait4(a0, a1, a2),
            Call::Execve => return self.execve(a0, a1, a2),
            Call::Pipe2 => return self.pipe2(a0, a1),
            Call::GetPid => return Some(self.me() as i64),
            Call::GetPpid if self.of != 0 => return Some(self.parent as i64),
            Call::BrambleRun => return Some(ENOSYS),
            Call::Read | Call::Readv if self.table.is_terminal(a0) => return Some(0),
            _ => {}
        }
        super::admin::set_caller(self.me(), self.tid);
        let gate = crate::netfs::enter(((self.pid as u64) << 32) | self.tid as u64, crate::netfs::signature(number, &[a0, a1, a2, a3, a4, a5], self.task.regs().pc));
        // What a call is told about who makes it. A child's call has to be told the child's
        // number, or a lock, a pidfd or a child started from inside the child is the app's.
        let me = self.me();
        let Proc { task, state, table, cwd, oldpwd, env, history, info, user, out, retry, .. } = self;
        table.retry_until = retry.take();
        let mut tick = idle_tick;
        let mut ctx = Ctx {
            pid: me,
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
        // From before the call looks, so that nothing which happens while it does is missed.
        let from = files::Stirs::start();
        let result = host::run_call(&mut ctx, task, &mut buffer, state, table, call);
        let result = if crate::netfs::leave(gate, matches!(result, Ok(v) if v != files::BLOCK)) { Ok(files::BLOCK) } else { result };
        *retry = table.retry_until.take().filter(|_| matches!(result, Ok(v) if v == files::BLOCK));
        let stirs = table.stirs.take();
        if let Some(action) = ctx.action.take() {
            super::request_action(&action);
        }
        if let Out::Buffer(b) = buffer {
            *out = b;
        }
        match result {
            Ok(v) if v == files::BLOCK => {
                self.task.regs().pc -= super::group::SYS_INSN;
                let until = self.retry.unwrap_or(u64::MAX);
                if let Some((t, _)) = self.task.deferred() {
                    self.wait = Wait::Until(t);
                    return None;
                }
                let stirs = match (stirs, call) {
                    (Some(s), _) => Some(s),
                    (None, Call::Pselect6) => super::edge::select_stirs(&self.table, &self.task, [a0, a1, a2, a3], Some(from)),
                    (None, _) => super::edge::blocked_from(&self.table, Some(call), a0, me, from),
                };
                self.rest(stirs, until);
                None
            }
            Ok(v) => Some(v),
            Err(status) => {
                self.end_slot((status & 0xff) << 8, status);
                Some(0)
            }
        }
    }

    /// Waits for what `stirs` names. A window app used to try every call that waits again each two
    /// milliseconds, on core 0, for as long as it waited; that is left for the few things without
    /// a key. The long retry is the net under a change nobody reported, as for programs in a terminal.
    fn rest(&mut self, stirs: Option<files::Stirs>, until: u64) {
        self.wait = match stirs {
            Some(s) => {
                let t = timer::deadline_us(super::group::KEYED_RETRY_US).min(until).min(s.until);
                Wait::Stir(s, t)
            }
            None => Wait::Until(timer::deadline_us(RETRY_US).min(until)),
        };
    }

    fn sleep(&mut self, req: u64, since: u64) -> Option<i64> {
        let Some(spec) = self.task.read(req, TIMESPEC) else { return Some(EFAULT) };
        let Some(us) = syscall::duration_us(&spec) else { return Some(EINVAL) };
        super::fast::put_result(&mut self.task, 0);
        self.wait = Wait::Sleep(timer::deadline_us(us.saturating_sub(since)));
        None
    }

    fn ppoll(&mut self, fds: u64, count: u64, timeout: u64) -> Option<i64> {
        if count > 64 {
            return Some(EINVAL);
        }
        let from = files::Stirs::start();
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
                    files::Desc::Pty(p) => Some(p.poll()),
                    files::Desc::Event(e) => Some((e.poll().0, e.poll().1, false)),
                    #[cfg(not(feature = "wyse"))]
                    files::Desc::Sound(s) => Some(s.poll()),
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
        self.task.regs().pc -= super::group::SYS_INSN;
        let stirs = super::edge::ppoll_stirs(&self.table, &self.task, fds, count, Some(from));
        self.rest(stirs, until);
        None
    }

    fn watched_ready(&mut self) -> bool {
        self.watch_seen = files::events();
        self.watch.iter().any(|&fd| {
            self.table.desc(fd as u64).is_none_or(|d| match &*d.borrow() {
                files::Desc::Pty(p) => p.poll().0,
                files::Desc::Pipe(p) => p.poll().0,
                files::Desc::Socket(s) => s.poll().0,
                files::Desc::Event(e) => e.poll().0,
                _ => true,
            })
        })
    }

    fn next_event(&mut self, ptr: u64, timeout_ms: i64, fds: u64, count: u64) -> Option<i64> {
        if let Some(e) = self.events.pop_front() {
            return Some(if self.task.write(ptr, &e.bytes()) { 1 } else { EFAULT });
        }
        if count > 16 {
            return Some(EINVAL);
        }
        self.watch.clear();
        if count > 0 {
            let Some(raw) = self.task.read(fds, count * 4) else { return Some(EFAULT) };
            self.watch = raw.chunks(4).map(|c| i32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect();
            if self.watched_ready() {
                return Some(2);
            }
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

    /// Open a window. The sixth argument names a *process*, and counts only when the Wayland
    /// bridge says it: the pid it saw on the socket it accepted. The window server then names the
    /// window after the program that pid runs in. Zero, or a pid that is not inside one of the
    /// desktop's own programs, leaves the window named as it was.
    fn open(&mut self, host: &mut dyn Windows, title: u64, len: u64, w: u64, h: u64, flags: u64, owner: u64) -> i64 {
        if self.table.permissions & PERM_WINDOW == 0 {
            return EACCES;
        }
        if self.windows.len() >= WINDOWS_MAX || len > TITLE_MAX || w == 0 || h == 0 || w > SIDE_MAX || h > SIDE_MAX {
            return EINVAL;
        }
        let Some(raw) = self.task.read(title, len) else { return EFAULT };
        let title = String::from_utf8_lossy(&raw).into_owned();
        let owner = if self.path == BRIDGE { owner as u32 } else { 0 };
        let Some(o) = host.open(self.id, &self.display, &title, w as u32, h as u32, flags as u32, owner) else { return EINVAL };
        self.windows.push(o.window);
        self.push(Event { kind: EV_RESIZE, window: o.window, a: o.w, b: o.h, c: o.scale, ..Event::default() });
        o.window as i64
    }

    fn present(&mut self, host: &mut dyn Windows, window: u64, ptr: u64, (w, h): (u64, u64), stride: u64, rect: u64) -> i64 {
        if !self.windows.contains(&(window as u32)) || w == 0 || h == 0 || w > SIDE_MAX || h > SIDE_MAX || stride < w || stride > SIDE_MAX || !ptr.is_multiple_of(4) {
            return EINVAL;
        }
        let damage = if rect == 0 {
            (0, 0, w, h)
        } else {
            let Some(b) = self.task.read(rect, 16) else { return EFAULT };
            let v = |i: usize| u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]) as u64;
            let (x, y) = (v(0).min(w), v(4).min(h));
            (x, y, v(8).min(w - x), v(12).min(h - y))
        };
        if damage.2 == 0 || damage.3 == 0 {
            return 0;
        }
        let damage = (damage.0 as u32, damage.1 as u32, damage.2 as u32, damage.3 as u32);
        let task = &self.task;
        let mut fault = false;
        let found = {
            let mut rows = |x: u32, y: u32, dst: &mut [u32]| {
                let Some(va) = (y as u64 * stride + x as u64).checked_mul(4).and_then(|off| ptr.checked_add(off)) else {
                    fault = true;
                    return false;
                };
                let mut i = 0;
                let ok = task.read_with(va, dst.len() as u64 * 4, |chunk| {
                    for c in chunk.as_chunks::<4>().0 {
                        dst[i] = u32::from_le_bytes(*c);
                        i += 1;
                    }
                });
                fault |= !ok;
                ok
            };
            host.present(self.id, window as u32, (w as u32, h as u32), damage, &mut rows)
        };
        if fault {
            EFAULT
        } else if found {
            0
        } else {
            EINVAL
        }
    }
}
