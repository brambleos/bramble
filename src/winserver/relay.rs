use alloc::collections::VecDeque;
use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use super::check;
use crate::accounts::Account;
use crate::shell::Info;
use crate::shell::proc::{self as procs, Event, Opened, Proc, Windows};
use crate::shell::surface::{BUFFERS, Shared};
use crate::syscall::{EFAULT, EINVAL, ENOMEM, ERANGE, ESRCH};
use crate::task::{Object, Task};
use crate::{println, timer};

pub const M_PROC: u32 = 1;
pub const M_EXIT: u32 = 2;
pub const M_OPEN: u32 = 3;
pub const M_CLOSE: u32 = 4;
pub const M_TITLE: u32 = 5;
pub const M_APP: u32 = 6;
pub const M_STYLE: u32 = 7;
pub const M_SIZE: u32 = 8;
pub const M_SURFACE: u32 = 9;
pub const M_SWAP: u32 = 10;
pub const M_MENUS: u32 = 11;
pub const M_DRAG: u32 = 12;
pub const M_ACCEPT: u32 = 13;
pub const M_URL: u32 = 14;
pub const M_FAILED: u32 = 15;
pub const M_RESET: u32 = 16;

const SLICE_US: u64 = 4_000;
/// How long a program has to close a window it was asked to close before it counts as hung.
const CLOSE_GRACE_US: u64 = 5_000_000;
const QUEUE_MAX: usize = 4 << 20;
const PATH_MAX: u64 = 4096;
const CLIP_MAX: u64 = 1 << 20;
const PROT_READ: u64 = 1;
const MAP_SHARED: u64 = 1;
const PAGE: u64 = 4096;
const URLS: [&str; 3] = ["app:", "open:", "settings:"];
const SIGKILL: u32 = 9;
const SIGTERM: u32 = 15;

struct Surf {
    id: u32,
    shared: Shared,
}

#[derive(Clone, Copy)]
struct Front {
    surface: u32,
    index: u32,
    w: u32,
    h: u32,
}

struct Win {
    id: u32,
    proc: u32,
    /// The program this window is *of*, when the process that opened it only carried it: a Wayland
    /// client's window belongs to the package the desktop started that client in. Events still go
    /// to `proc`, which is the process that can answer them.
    owner: Option<u32>,
    app: String,
    title: String,
    flags: u32,
    style: u32,
    want: (u32, u32),
    frame: (i32, i32),
    hint: Option<[i32; 5]>,
    surfaces: Vec<Surf>,
    newest: Option<u32>,
    front: Option<Front>,
    present: Option<u32>,
    parked: Option<u32>,
    closing: Option<u64>,
}

struct Program {
    id: u32,
    pid: u32,
    uid: u32,
    name: String,
    display: String,
    path: String,
}

#[derive(Default)]
struct Seen {
    proc: u32,
    drag: Option<(u32, Vec<String>)>,
    drops: bool,
}

pub struct Host {
    pub procs: Vec<Proc>,
    wins: Vec<Win>,
    seen: Vec<Seen>,
    queue: VecDeque<Vec<u8>>,
    queued: usize,
    pushed: u64,
    delivered: u64,
    processed: u64,
    pub listening: bool,
    pub dirty: bool,
    pub user: Option<Account>,
    pub info: Option<Info>,
    scale: f32,
    area: (i32, i32, i32, i32),
    clip: String,
    next_proc: u32,
    next_window: u32,
    next_surface: u32,
    menus: Vec<u32>,
    programs: Vec<Program>,
    told: Vec<u32>,
}

impl Default for Host {
    fn default() -> Self {
        Host {
            procs: Vec::new(),
            wins: Vec::new(),
            seen: Vec::new(),
            queue: VecDeque::new(),
            queued: 0,
            pushed: 0,
            delivered: 0,
            processed: 0,
            listening: false,
            dirty: false,
            user: None,
            info: None,
            scale: 1.0,
            area: (0, 24, 1280, 640),
            clip: String::new(),
            next_proc: 1,
            next_window: 1,
            next_surface: 1,
            menus: Vec::new(),
            programs: Vec::new(),
            told: Vec::new(),
        }
    }
}

struct Msg(Vec<u8>);

impl Msg {
    fn new(kind: u32) -> Self {
        let mut v = Vec::with_capacity(64);
        v.extend_from_slice(&kind.to_le_bytes());
        v.extend_from_slice(&0u32.to_le_bytes());
        Msg(v)
    }

    fn u(mut self, v: u32) -> Self {
        self.0.extend_from_slice(&v.to_le_bytes());
        self
    }

    fn i(self, v: i32) -> Self {
        self.u(v as u32)
    }

    fn text(mut self, s: &str) -> Self {
        self.0.extend_from_slice(&(s.len() as u32).to_le_bytes());
        self.0.extend_from_slice(s.as_bytes());
        self
    }

    fn done(mut self) -> Vec<u8> {
        let n = (self.0.len() - 8) as u32;
        self.0[4..8].copy_from_slice(&n.to_le_bytes());
        self.0
    }
}

pub fn serialize_menus(menus: &[procs::Menu]) -> String {
    let mut out = String::new();
    for m in menus {
        out.push_str(&m.title);
        out.push('\n');
        for it in &m.items {
            if it.label.is_empty() {
                out.push_str("\t-\n");
                continue;
            }
            let flags = format!("{}{}", if it.enabled { "" } else { "d" }, if it.check { "c" } else { "" });
            out.push_str(&format!("\t{}\t{}\t{}\t{}\n", it.label, it.keys, it.id, flags));
        }
    }
    out
}

fn read_text(task: &Task, at: u64, len: u64, most: u64) -> Result<String, i64> {
    if len > most {
        return Err(EINVAL);
    }
    let raw = task.read(at, len).ok_or(EFAULT)?;
    Ok(String::from_utf8_lossy(&raw).into_owned())
}

impl Win {
    fn surface(&self, id: u32) -> Option<&Shared> {
        self.surfaces.iter().find(|s| s.id == id).map(|s| &s.shared)
    }

    fn prune(&mut self) {
        let keep = [self.newest, self.front.map(|f| f.surface), self.parked];
        self.surfaces.retain(|s| keep.contains(&Some(s.id)));
    }
}

impl Host {
    /// The program a window was claimed for, if the claim holds. `Proc::open` lets only the
    /// Wayland bridge claim: any other program could pose as System Settings. The pid is the one the kernel
    /// wrote into the Wayland connection's credentials, so the bridge's client cannot choose it;
    /// the walk up its parents stops at a program the desktop started, of the same user.
    fn claim(&self, caller: u32, pid: u32) -> Option<(u32, String)> {
        if pid == 0 {
            return None;
        }
        let found = program_of(&self.programs, pid);
        if found.is_none() {
            let known: Vec<String> = self.programs.iter().map(|g| format!("{}:{}", g.pid, g.name)).collect();
            println!("wayland: pid {pid} named by window process {caller} is not inside a program the desktop started (walked {}, started {})", pid_chain(pid), known.join(" "));
        }
        found.map(|g| (g.id, g.display.clone()))
    }

    pub fn hosting(&self) -> bool {
        self.listening || self.user.is_some()
    }

    fn push(&mut self, m: Msg) {
        if !self.listening {
            return;
        }
        let rec = m.done();
        if self.queued + rec.len() > QUEUE_MAX {
            println!("windowserver: the window server fell behind; sending it everything again");
            self.queue.clear();
            self.queued = 0;
            self.delivered = self.pushed;
            crate::shell::surface::set_taken(self.delivered);
            self.replay();
            return;
        }
        self.queued += rec.len();
        self.pushed += 1;
        self.queue.push_back(rec);
        self.dirty = true;
    }

    pub fn connect(&mut self) {
        self.queue.clear();
        self.queued = 0;
        self.delivered = self.pushed;
        self.listening = true;
        crate::shell::surface::set_taken(self.delivered);
        self.replay();
    }

    pub fn disconnect(&mut self) {
        self.listening = false;
        crate::shell::surface::set_taken(u64::MAX);
        self.queue.clear();
        self.queued = 0;
        for p in &mut self.procs {
            p.release_log(u64::MAX);
        }
    }

    fn replay(&mut self) {
        self.push(Msg::new(M_RESET));
        let mut procs: Vec<Msg> = self.procs.iter().filter(|p| p.exited.is_none()).map(proc_msg).collect();
        procs.extend(self.programs.iter().map(program_msg));
        for m in procs {
            self.push(m);
        }
        let mut out = Vec::new();
        for w in &self.wins {
            out.push(open_msg(w));
            if w.style != 0 {
                out.push(Msg::new(M_STYLE).u(w.id).u(w.style));
            }
            if let Some(f) = w.front
                && let Some(s) = w.surface(f.surface)
            {
                out.push(surface_msg(w.id, f.surface, s));
                out.push(Msg::new(M_SWAP).u(w.id).u(f.surface).u(f.index).u(f.w).u(f.h).u(0).u(0).u(f.w).u(f.h));
            }
            if let Some(n) = w.newest
                && let Some(s) = w.surface(n)
            {
                out.push(surface_msg(w.id, n, s));
            }
        }
        for m in out {
            self.push(m);
        }
        let more: Vec<Msg> = self
            .procs
            .iter()
            .filter(|p| p.exited.is_none())
            .flat_map(|p| {
                let mut v = vec![Msg::new(M_MENUS).u(p.id).text(&serialize_menus(&p.menus)), Msg::new(M_ACCEPT).u(p.id).u(u32::from(p.drops))];
                if let Some((w, paths)) = &p.dragging {
                    v.push(Msg::new(M_DRAG).u(p.id).u(*w).text(&paths.join("\n")));
                }
                v
            })
            .collect();
        for m in more {
            self.push(m);
        }
    }

    pub fn take(&mut self, task: &mut Task, at: u64, len: u64) -> i64 {
        self.processed = self.delivered;
        for p in &mut self.procs {
            p.release_log(self.processed);
        }
        let mut out: Vec<u8> = Vec::new();
        while let Some(rec) = self.queue.front() {
            if (out.len() + rec.len()) as u64 > len {
                break;
            }
            let rec = self.queue.pop_front().unwrap_or_default();
            self.queued -= rec.len();
            self.delivered += 1;
            out.extend_from_slice(&rec);
        }
        crate::shell::surface::set_taken(self.delivered);
        if out.is_empty() && !self.queue.is_empty() {
            return ERANGE;
        }
        if !out.is_empty() && !task.write(at, &out) {
            return EFAULT;
        }
        out.len() as i64
    }

    pub fn geometry(&mut self, scale: f32, area: (i32, i32, i32, i32)) -> i64 {
        if !(0.5..=4.0).contains(&scale) || area.2 < 200 || area.3 < 100 {
            return EINVAL;
        }
        self.scale = scale;
        self.area = area;
        0
    }

    pub fn event(&mut self, task: &Task, proc: u32, at: u64) -> i64 {
        let Some(b) = task.read(at, 32) else { return EFAULT };
        let u = |i: usize| u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]);
        let e = Event { kind: u(0), window: u(4), x: u(8) as i32, y: u(12) as i32, a: u(16), b: u(20), c: u(24), d: u(28) as i32 };
        if !(procs::EV_RESIZE..=procs::EV_SHOWN).contains(&e.kind) {
            return EINVAL;
        }
        if e.window != 0 && !self.wins.iter().any(|w| w.id == e.window && w.proc == proc) {
            return EINVAL;
        }
        let Some(p) = self.procs.iter_mut().find(|p| p.id == proc && p.exited.is_none()) else { return ESRCH };
        p.push(e);
        0
    }

    pub fn launch(&mut self, task: &Task, at: u64, len: u64, args_at: u64, args_len: u64) -> i64 {
        let Some(user) = self.user else { return EINVAL };
        let path = match read_text(task, at, len, PATH_MAX) {
            Ok(p) => p,
            Err(e) => return e,
        };
        let args: Vec<String> = match read_text(task, args_at, args_len, PATH_MAX * 4) {
            Ok(a) if a.is_empty() => Vec::new(),
            Ok(a) => a.split('\n').map(String::from).collect(),
            Err(e) => return e,
        };
        self.start(&path, &args, user, 0)
    }

    fn start(&mut self, path: &str, args: &[String], user: Account, given: u32) -> i64 {
        let Some(info) = self.info else { return EINVAL };
        if given == 0 && crate::kiosk::wayland(path) {
            return self.start_program(info, path, args, user);
        }
        let id = self.next_proc;
        self.next_proc += 1;
        let began = crate::timer::now();
        let spawned = if given != 0 { Proc::spawn_as(id, given, path, args, user, info) } else { Proc::spawn(id, path, args, user, info) };
        let took = crate::timer::ticks_to_us(crate::timer::now().saturating_sub(began)) / 1000;
        if took >= 100 {
            // Loading runs on the main core: a slow disk here holds up the whole desktop.
            println!("desktop: loading {path} took {took} ms on the main core");
        }
        match spawned {
            Ok(p) => {
                if given != 0 {
                    println!("desktop: started {} as process {id} (pid {given}) for launchd", p.name);
                } else {
                    println!("desktop: started {} as process {id}", p.name);
                }
                let m = proc_msg(&p);
                self.seen.push(Seen { proc: id, ..Seen::default() });
                self.procs.push(p);
                self.push(m);
                id as i64
            }
            Err(e) => {
                println!("desktop: {e}");
                if given != 0 {
                    crate::process::end(given);
                }
                self.push(Msg::new(M_FAILED).text(path).text(&e));
                EINVAL
            }
        }
    }

    fn start_program(&mut self, info: Info, path: &str, args: &[String], user: Account) -> i64 {
        match crate::shell::program(info, user, path, args) {
            Ok(pid) => {
                let id = self.next_proc;
                self.next_proc += 1;
                let name = String::from(path.rsplit('/').next().unwrap_or(path));
                let display = crate::kiosk::app_title(path).unwrap_or_else(|| name.clone());
                let p = Program { id, pid, uid: user.uid, name, display, path: String::from(path) };
                println!("desktop: started {} as process {id} (pid {pid}), a program outside the window layer", p.name);
                self.push(program_msg(&p));
                self.programs.push(p);
                id as i64
            }
            Err(e) => {
                println!("desktop: {e}");
                self.push(Msg::new(M_FAILED).text(path).text(&e));
                EINVAL
            }
        }
    }

    fn reap_programs(&mut self) {
        let mut i = 0;
        while i < self.programs.len() {
            let Some(status) = crate::shell::program_ended(self.programs[i].pid) else {
                if self.user.is_none() {
                    crate::process::post(self.programs[i].pid, SIGKILL, 0, 0);
                }
                i += 1;
                continue;
            };
            let p = self.programs.remove(i);
            println!("desktop: {} (process {}) ended with status {status}", p.name, p.id);
            self.push(Msg::new(M_EXIT).u(p.id).i(status));
        }
    }

    /// Window-layer procs are spawned by the shell, which reaps them; the relay never waits
    /// on them itself, so a death that did not go through the relay's own `quit` (a `kill -9`
    /// from the shell, a crash) was invisible here and a killed app stayed in the switcher's
    /// row. Ask the shell for each live proc, the way `reap_programs` does for the
    /// non-window programs, and mark the ones that ended. The proc is kept (its `exited` is
    /// set) so the exit still flows through the windowserver as `M_EXIT`.
    /// Tell the windowserver a window-layer proc has exited: drop its windows, seen entries and
    /// menus, and send the `M_CLOSE`/`M_EXIT` messages. Called as soon as `exited` is set (even
    /// while the proc is still `away()` on a core, so a killed app leaves the switcher row at
    /// once); the proc itself is only freed later, once it returns its slice.
    fn announce_exit(&mut self, p: &Proc) {
        let status = p.exited.expect("announce_exit only called for exited procs");
        println!("desktop: {} (process {}) ended with status {status}", p.name, p.id);
        let ids: Vec<u32> = self.wins.iter().filter(|w| w.proc == p.id).map(|w| w.id).collect();
        for id in ids {
            self.wins.retain(|w| w.id != id);
            self.push(Msg::new(M_CLOSE).u(id));
        }
        self.seen.retain(|s| s.proc != p.id);
        self.menus.retain(|&m| m != p.id);
        self.push(Msg::new(M_EXIT).u(p.id).i(status));
    }

    pub fn open_file(&mut self, task: &Task, proc: u32, at: u64, len: u64) -> i64 {
        let path = match read_text(task, at, len, PATH_MAX) {
            Ok(p) => p,
            Err(e) => return e,
        };
        let Some(p) = self.procs.iter_mut().find(|p| p.id == proc && p.exited.is_none()) else { return ESRCH };
        p.open_file(&path);
        0
    }

    pub fn drop_in(&mut self, task: &Task, proc: u32, window: u32, at: (i32, i32), paths: (u64, u64)) -> i64 {
        let text = match read_text(task, paths.0, paths.1, PATH_MAX * 64) {
            Ok(t) => t,
            Err(e) => return e,
        };
        if !self.wins.iter().any(|w| w.id == window && w.proc == proc) {
            return EINVAL;
        }
        let list: Vec<String> = text.split('\n').filter(|p| p.starts_with('/')).map(String::from).collect();
        let Some(p) = self.procs.iter_mut().find(|p| p.id == proc && p.exited.is_none()) else { return ESRCH };
        p.drop_in(window, at.0, at.1, &list);
        0
    }

    pub fn drag_done(&mut self, proc: u32) -> i64 {
        let Some(p) = self.procs.iter_mut().find(|p| p.id == proc) else { return ESRCH };
        p.dragging = None;
        if let Some(s) = self.seen.iter_mut().find(|s| s.proc == proc) {
            s.drag = None;
        }
        0
    }

    pub fn quit(&mut self, proc: u32, force: bool) -> i64 {
        if let Some(p) = self.programs.iter().find(|p| p.id == proc) {
            crate::process::post(p.pid, if force { SIGKILL } else { SIGTERM }, 0, 0);
            return 0;
        }
        let Some(p) = self.procs.iter_mut().find(|p| p.id == proc && p.exited.is_none()) else { return ESRCH };
        if force {
            p.kill(137);
            return 0;
        }
        let ids: Vec<u32> = self.wins.iter().filter(|w| w.proc == proc).map(|w| w.id).collect();
        if ids.is_empty() {
            p.kill(0);
            return 0;
        }
        for id in ids {
            self.close_window(id);
        }
        0
    }

    pub fn close_window(&mut self, id: u32) -> i64 {
        let Some(w) = self.wins.iter_mut().find(|w| w.id == id) else { return EINVAL };
        if w.closing.is_none() {
            w.closing = Some(timer::deadline_us(CLOSE_GRACE_US));
            let pid = w.proc;
            if let Some(p) = self.procs.iter_mut().find(|p| p.id == pid) {
                p.push(Event { kind: procs::EV_CLOSE, window: id, ..Event::default() });
            }
        }
        0
    }

    pub fn hint(&mut self, id: u32, xy: u64, wh: u64, state: u64) -> i64 {
        let Some(w) = self.wins.iter_mut().find(|w| w.id == id) else { return EINVAL };
        w.hint = Some([(xy >> 32) as i32, xy as i32, (wh >> 32) as i32, wh as i32, state as i32]);
        0
    }

    pub fn map(&mut self, task: &mut Task, window: u32, surface: u32) -> i64 {
        let Some(w) = self.wins.iter().find(|w| w.id == window) else { return EINVAL };
        let Some(s) = w.surface(surface) else { return EINVAL };
        let len = s.object.size().next_multiple_of(PAGE);
        match task.map_object(0, len, PROT_READ, MAP_SHARED, (s.object.clone(), 0, false)) {
            Ok(at) => at as i64,
            Err(_) => ENOMEM,
        }
    }

    pub fn clip_set_from(&mut self, task: &Task, at: u64, len: u64) -> i64 {
        match read_text(task, at, len, CLIP_MAX) {
            Ok(t) => {
                self.clip = t;
                0
            }
            Err(e) => e,
        }
    }

    pub fn clip_get_into(&mut self, task: &mut Task, at: u64, len: u64) -> i64 {
        let n = self.clip.len().min(len as usize);
        if n > 0 && !task.write(at, &self.clip.as_bytes()[..n]) {
            return EFAULT;
        }
        self.clip.len() as i64
    }

    pub fn kill_all(&mut self) {
        for p in &mut self.procs {
            p.kill(137);
        }
        for p in &self.programs {
            crate::process::post(p.pid, SIGKILL, 0, 0);
        }
    }

    pub fn away(&self) -> bool {
        self.procs.iter().any(|p| p.away())
    }

    pub fn next_wake(&self) -> Option<u64> {
        let procs = self.procs.iter().filter_map(|p| p.wake_at()).min();
        let closing = self.wins.iter().filter_map(|w| w.closing).min();
        [procs, closing].into_iter().flatten().min()
    }

    pub fn step(&mut self, now: u64) {
        for l in procs::take_requests() {
            match self.user.filter(|u| u.uid == l.user.uid) {
                Some(u) => {
                    self.start(&l.path, &l.args, u, l.pid);
                }
                None => {
                    println!("desktop: {} is not logged in here, so {} stays closed", l.user.name, l.path);
                    if l.pid != 0 {
                        crate::process::end(l.pid);
                    }
                }
            }
        }
        for s in crate::shell::procfs::take_signals() {
            let Some(p) = self.procs.iter_mut().find(|p| p.pid == s.pid && p.exited.is_none()) else { continue };
            println!("desktop: {} {} {}", s.from, if s.force { "force quitting" } else { "quitting" }, p.name);
            let id = p.id;
            self.quit(id, s.force);
        }
        self.reap_programs();
        if self.procs.is_empty() {
            return;
        }
        if self.user.is_none() {
            self.kill_all();
        }
        let mut late = Vec::new();
        for w in self.wins.iter_mut().filter(|w| w.closing.is_some_and(|d| now >= d)) {
            w.closing = None;
            late.push((w.proc, w.id));
        }
        for (pid, window) in late {
            // A program that took the request is alive and may be asking whether to save: ending it
            // would lose the work it asks about. One that never read it is stuck.
            if self.procs.iter().any(|p| p.id == pid && !p.ignores_close(window)) {
                continue;
            }
            // The bridge carries every Wayland program's windows: ending it for one that is slow, or that
            // is asking "close all tabs?", would end them all. It watches its own clients (`Bridge::tick`).
            if let Some(p) = self.procs.iter_mut().find(|p| p.id == pid && p.exited.is_none() && !p.hosts()) {
                println!("desktop: {} did not close its window; stopping it", p.name);
                p.kill(137);
            }
        }
        let mut list = core::mem::take(&mut self.procs);
        if crate::smp::runners() == 0 {
            for p in list.iter_mut() {
                if p.wake_at().is_some_and(|t| t <= now) {
                    p.step(SLICE_US, self);
                }
            }
        } else {
            self.run_on_cores(&mut list, now);
        }
        // Announce exits whose proc is still `away()` on a core, so a killed app leaves the
        // switcher row at once instead of waiting for its core to return the slice.
        for p in list.iter() {
            if p.exited.is_some() && !self.told.contains(&p.id) {
                self.told.push(p.id);
                self.announce_exit(p);
            }
        }
        let mut i = 0;
        while i < list.len() {
            let Some(_) = list[i].exited.filter(|_| !list[i].away()) else {
                i += 1;
                continue;
            };
            let p = list.remove(i);
            if self.told.contains(&p.id) {
                self.told.retain(|&t| t != p.id);
            } else {
                self.told.push(p.id);
                self.announce_exit(&p);
            }
        }
        list.append(&mut self.procs);
        self.procs = list;
        let processed = if self.listening { self.processed } else { u64::MAX };
        for p in &mut self.procs {
            p.release_log(processed);
        }
        self.report();
    }

    fn report(&mut self) {
        let mut out = Vec::new();
        for id in core::mem::take(&mut self.menus) {
            if let Some(p) = self.procs.iter().find(|p| p.id == id) {
                out.push(Msg::new(M_MENUS).u(id).text(&serialize_menus(&p.menus)));
            }
        }
        for p in &self.procs {
            let Some(s) = self.seen.iter_mut().find(|s| s.proc == p.id) else { continue };
            if s.drops != p.drops {
                s.drops = p.drops;
                out.push(Msg::new(M_ACCEPT).u(p.id).u(u32::from(p.drops)));
            }
            if s.drag != p.dragging {
                s.drag = p.dragging.clone();
                let (w, text) = p.dragging.as_ref().map_or((0, String::new()), |(w, paths)| (*w, paths.join("\n")));
                out.push(Msg::new(M_DRAG).u(p.id).u(w).text(&text));
            }
        }
        for m in out {
            self.push(m);
        }
    }

    fn run_on_cores(&mut self, list: &mut [Proc], now: u64) {
        let until = timer::deadline_us(SLICE_US);
        let mut waiting: Vec<usize> = Vec::new();
        for (i, p) in list.iter_mut().enumerate() {
            if p.wake_at().is_some_and(|t| t <= now) && p.start_slice(SLICE_US) {
                waiting.push(i);
            }
        }
        loop {
            let mut running = false;
            for (i, p) in list.iter_mut().enumerate() {
                if !p.away() {
                    continue;
                }
                match p.collect(self) {
                    Some(true) => waiting.push(i),
                    Some(false) => {}
                    None => running = true,
                }
            }
            waiting.retain(|&i| !list[i].post());
            running |= !waiting.is_empty();
            let mine = list.iter().fold(0, |mask, p| mask | p.cores());
            if !running || timer::now() >= until || crate::smp::finished_outside(mine) {
                return;
            }
            crate::smp::rest(until);
        }
    }

    fn win(&mut self, proc: u32, window: u32) -> Option<&mut Win> {
        self.wins.iter_mut().find(|w| w.id == window && w.proc == proc)
    }

    fn present_surface(&mut self, proc: u32, window: u32, w: u32, h: u32) -> Option<(u32, Shared, bool)> {
        let next = self.next_surface;
        let win = self.win(proc, window)?;
        if let Some(id) = win.present
            && let Some(s) = win.surface(id)
            && (s.w, s.h) == (w, h)
        {
            let shared = Shared { object: s.object.clone(), w, h, stride: w, bytes: s.bytes };
            return Some((id, shared, false));
        }
        let bytes = (w as u64 * h as u64 * 4).next_multiple_of(PAGE);
        let object = Object::new(bytes);
        object.pin(true);
        let shared = Shared { object: object.clone(), w, h, stride: w, bytes };
        win.surfaces.push(Surf { id: next, shared: Shared { object, w, h, stride: w, bytes } });
        win.present = Some(next);
        self.next_surface += 1;
        Some((next, shared, true))
    }
}

fn proc_msg(p: &Proc) -> Msg {
    Msg::new(M_PROC).u(p.id).u(p.pid).u(p.user.uid).text(&p.name).text(&p.display).text(&p.path)
}

fn program_msg(p: &Program) -> Msg {
    Msg::new(M_PROC).u(p.id).u(p.pid).u(p.uid).text(&p.name).text(&p.display).text(&p.path)
}

/// Which program a claimed pid runs in: the desktop started it, or it is a child of something the
/// desktop started. A browser forks helpers, so the walk goes up, and each step is checked against
/// the uid the kernel holds for that process, so one person's process cannot borrow another's name.
fn program_of<'a>(programs: &'a [Program], pid: u32) -> Option<&'a Program> {
    let mut at = pid;
    for _ in 0..6 {
        let Some(task) = crate::process::list().into_iter().find(|p| p.pid == at) else { return None };
        if let Some(g) = programs.iter().find(|g| g.pid == at && g.uid == task.uid) {
            return Some(g);
        }
        if task.ppid == 0 || task.ppid == at {
            return None;
        }
        at = task.ppid;
    }
    None
}

/// The pid a claimed process was started by, for the line above: what the window server saw, and
/// what it walked, in one line.
fn pid_chain(pid: u32) -> String {
    let mut out = alloc::vec![alloc::format!("{pid}")];
    let mut at = pid;
    for _ in 0..6 {
        match crate::process::list().into_iter().find(|p| p.pid == at).map(|p| p.ppid) {
            Some(0) | None => break,
            Some(up) => {
                out.push(alloc::format!("{up}"));
                at = up;
            }
        }
    }
    out.join("->")
}

fn open_msg(w: &Win) -> Msg {
    let h = w.hint.unwrap_or([0, 0, 0, 0, -1]);
    // The fourteenth word is the program the window is *of*, which is not the process that opened
    // it when a proxy carried the window: the desktop hangs its Dock tile and its menu bar name off
    // that record, and leaves events with `proc`, which is the process that can answer them. Zero
    // says there was no claim.
    Msg::new(M_OPEN).u(w.id).u(w.proc).u(w.flags).u(w.want.0).u(w.want.1).i(w.frame.0).i(w.frame.1).u(u32::from(w.hint.is_some())).i(h[0]).i(h[1]).i(h[2]).i(h[3]).i(h[4]).u(w.owner.unwrap_or(0)).text(&w.app).text(&w.title)
}

fn surface_msg(window: u32, id: u32, s: &Shared) -> Msg {
    Msg::new(M_SURFACE).u(window).u(id).u(s.w).u(s.h).u(s.stride).u(s.bytes as u32).u((s.object.size() / s.bytes.max(1)) as u32)
}

impl Windows for Host {
    fn barrier(&self) -> Option<u64> {
        self.listening.then_some(self.pushed)
    }

    fn open(&mut self, proc: u32, app: &str, title: &str, w: u32, h: u32, flags: u32, owner: u32) -> Option<Opened> {
        self.user?;
        let claimed = self.claim(proc, owner);
        let id = self.next_window;
        self.next_window += 1;
        let (fw, fh) = check::opened(self.scale, self.area, w, h);
        let top = check::title_h(self.scale);
        let win = Win {
            id,
            proc,
            owner: claimed.as_ref().map(|(id, _)| *id),
            app: claimed.map(|(_, name)| name).unwrap_or_else(|| String::from(app)),
            title: String::from(title),
            flags,
            style: 0,
            want: (w, h),
            frame: (fw, fh),
            hint: None,
            surfaces: Vec::new(),
            newest: None,
            front: None,
            present: None,
            parked: None,
            closing: None,
        };
        let m = open_msg(&win);
        self.wins.push(win);
        self.push(m);
        Some(Opened { window: id, w: fw as u32, h: (fh - top).max(1) as u32, scale: (self.scale * 100.0) as u32 })
    }

    fn present(&mut self, proc: u32, window: u32, size: (u32, u32), damage: (u32, u32, u32, u32), rows: &mut dyn FnMut(u32, u32, &mut [u32]) -> bool) -> bool {
        let start = timer::now();
        let (w, h) = size;
        if let Some(win) = self.win(proc, window)
            && let Some(f) = win.front
            && Some(f.surface) != win.present
        {
            win.parked = Some(f.surface);
        }
        let Some((id, shared, fresh)) = self.present_surface(proc, window, w, h) else { return false };
        let resized = fresh || self.win(proc, window).is_some_and(|win| win.front.is_none_or(|f| f.surface != id));
        let (x, y, dw, dh) = if resized { (0, 0, w, h) } else { damage };
        let mut line = vec![0u32; dw as usize];
        for row in y..y + dh {
            if !rows(x, row, &mut line) {
                break;
            }
            let bytes = unsafe { core::slice::from_raw_parts(line.as_ptr() as *const u8, line.len() * 4) };
            shared.object.write(shared.offset(0, x, row), bytes);
        }
        if fresh {
            self.push(surface_msg(window, id, &shared));
        }
        if let Some(win) = self.win(proc, window) {
            win.front = Some(Front { surface: id, index: 0, w, h });
            win.prune();
        }
        self.push(Msg::new(M_SWAP).u(window).u(id).u(0).u(w).u(h).u(x).u(y).u(dw).u(dh));
        crate::shell::speed::presented(dw as u64 * dh as u64 * 4);
        crate::winserver::stats::present(start, timer::now(), false);
        true
    }

    fn surface(&mut self, proc: u32, window: u32, shared: Shared) -> bool {
        let id = self.next_surface;
        let Some(win) = self.win(proc, window) else { return false };
        let m = surface_msg(window, id, &shared);
        win.surfaces.push(Surf { id, shared });
        win.newest = Some(id);
        win.prune();
        self.next_surface += 1;
        self.push(m);
        true
    }

    fn swap(&mut self, proc: u32, window: u32, index: u32, (w, h): (u32, u32), damage: (u32, u32, u32, u32)) -> Option<u32> {
        let start = timer::now();
        if index >= BUFFERS || w == 0 || h == 0 {
            return None;
        }
        let win = self.win(proc, window)?;
        let next = (index + 1) % BUFFERS;
        let mut back = None;
        let resized = if let Some(n) = win.newest {
            let s = win.surface(n)?;
            if w > s.w || h > s.h {
                return None;
            }
            win.front = Some(Front { surface: n, index, w, h });
            win.newest = None;
            win.parked = None;
            win.prune();
            true
        } else if let Some(p) = win.parked.filter(|_| win.front.is_some_and(|f| Some(f.surface) == win.present)) {
            let s = win.surface(p)?;
            if w > s.w || h > s.h {
                return None;
            }
            back = Some(surface_msg(window, p, s));
            win.front = Some(Front { surface: p, index, w, h });
            win.parked = None;
            true
        } else {
            let f = win.front?;
            let s = win.surface(f.surface)?;
            if w > s.w || h > s.h || Some(f.surface) == win.present {
                return None;
            }
            win.front = Some(Front { surface: f.surface, index, w, h });
            (f.w, f.h) != (w, h)
        };
        let surface = win.front.map_or(0, |f| f.surface);
        let (x, y, dw, dh) = if resized { (0, 0, w, h) } else { damage };
        if let Some(m) = back {
            self.push(m);
        }
        self.push(Msg::new(M_SWAP).u(window).u(surface).u(index).u(w).u(h).u(x).u(y).u(dw).u(dh));
        crate::shell::speed::swapped(dw as u64 * dh as u64);
        crate::winserver::stats::present(start, timer::now(), true);
        Some(next)
    }

    fn menus_changed(&mut self, proc: u32) {
        if !self.menus.contains(&proc) {
            self.menus.push(proc);
        }
    }

    fn style(&mut self, proc: u32, window: u32, flags: u32) -> bool {
        let Some(win) = self.win(proc, window) else { return false };
        if flags & 0x300 == 0 {
            win.style = flags;
        }
        self.push(Msg::new(M_STYLE).u(window).u(flags));
        true
    }

    fn open_url(&mut self, proc: u32, url: &str) -> bool {
        if !self.listening || !URLS.iter().any(|p| url.starts_with(p)) {
            return false;
        }
        self.push(Msg::new(M_URL).u(proc).text(url));
        true
    }

    fn title(&mut self, proc: u32, window: u32, title: &str) -> bool {
        let Some(win) = self.win(proc, window) else { return false };
        win.title = String::from(title);
        self.push(Msg::new(M_TITLE).u(window).text(title));
        true
    }

    fn close(&mut self, proc: u32, window: u32) -> bool {
        if self.win(proc, window).is_none() {
            return false;
        }
        self.wins.retain(|w| w.id != window);
        self.push(Msg::new(M_CLOSE).u(window));
        true
    }

    fn resize(&mut self, proc: u32, window: u32, w: u32, h: u32) -> bool {
        if self.win(proc, window).is_none() {
            return false;
        }
        self.push(Msg::new(M_SIZE).u(window).u(w).u(h));
        true
    }

    fn rename(&mut self, proc: u32, window: u32, app: &str) -> bool {
        let Some(win) = self.win(proc, window) else { return false };
        // A Wayland client naming itself does not outvote the package the window server started
        // that client from: the menu bar and the Dock say what the manifest says.
        if win.owner.is_some() {
            return true;
        }
        win.app = String::from(app);
        self.push(Msg::new(M_APP).u(window).text(app));
        true
    }

    fn clip_set(&mut self, text: String) {
        self.clip = text;
    }

    fn clip_get(&mut self) -> String {
        self.clip.clone()
    }
}
