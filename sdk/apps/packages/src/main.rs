use std::fs;
use std::time::{Duration, Instant};

use bramble_draw::metrics::M;
use bramble_draw::ui::{self, button_rect, button_state, ellipsize, human, wrap};
use bramble_draw::{Face, Rect, Surface, font, rgb, theme};
use bramble_gui::sys::{close, now_seconds, read, syscall, write};
use bramble_gui::window::{self, CMD, Event, FULL, Key, Menu, MenuItem, Window};

const DESK_CTL: u64 = 1039;
const TERM_SHELL: u64 = 1036;
#[cfg(target_arch = "aarch64")]
const SYS_FCNTL: u64 = 25;
#[cfg(target_arch = "x86_64")]
const SYS_FCNTL: u64 = 72;
const F_SETFL: u64 = 4;
const O_NONBLOCK: u64 = 0o4000;
const DONE: &str = "pkgapp-finished";
const FONT_DIR: &str = "/System/Library/Fonts/";
const FONTS: [&str; 4] = ["UI-Regular.ttf", "UI-Bold.ttf", "Mono-Regular.ttf", "Mono-Bold.ttf"];
const SIDEBAR: f32 = 196.0;
const PANEL: f32 = 176.0;
const ROW: f32 = 26.0;
const QUERY_MAX: usize = 40;
const SECRET_MAX: usize = 128;
const LOG_MAX: usize = 40;
const WHITE: u32 = rgb(255, 255, 255);
const GREEN: u32 = rgb(40, 167, 69);
const RED: u32 = rgb(215, 0, 21);
const MENU_REFRESH: u32 = 1;
const MENU_UPDATE_ALL: u32 = 2;
const MENU_DISCOVER: u32 = 3;
const MENU_INSTALLED: u32 = 4;
const MENU_UPDATES: u32 = 5;
const GROUP_ORDER: [&str; 10] = ["Apps", "Editors", "Archives", "Network", "Developer tools", "Databases", "Tools", "Libraries", "Other", ""];
const COLUMNS: [(&str, i32, bool); 5] = [("Name", 20, false), ("Description", 40, false), ("Version", 12, true), ("Size", 13, true), ("Status", 15, true)];
const IDLE_POLL: Duration = Duration::from_secs(5);

fn ctl(req: &str) -> String {
    let mut cap = 16384usize;
    loop {
        let mut buf = vec![0u8; cap];
        let n = syscall(DESK_CTL, req.as_ptr() as u64, req.len() as u64, buf.as_mut_ptr() as u64, cap as u64);
        if n < 0 {
            return format!("error\tthe system refused the request ({n})");
        }
        if n as usize <= cap {
            buf.truncate(n as usize);
            return String::from_utf8_lossy(&buf).into_owned();
        }
        cap = n as usize;
    }
}

fn value<'a>(text: &'a str, key: &str) -> &'a str {
    text.lines().find_map(|l| l.strip_prefix(key).and_then(|r| r.strip_prefix('\t'))).unwrap_or("")
}

fn load_fonts() -> bool {
    let mut sources: Vec<&'static [u8]> = Vec::new();
    for name in FONTS {
        match fs::read(format!("{FONT_DIR}{name}")) {
            Ok(b) => sources.push(Box::leak(b.into_boxed_slice())),
            Err(_) => return false,
        }
    }
    font::install(&sources);
    true
}

fn read_desktop() -> bool {
    let Ok(text) = fs::read_to_string("/proc/bramble/desktop") else { return false };
    let mut changed = false;
    for line in text.lines() {
        match line.split_once('=') {
            Some(("dark", v)) => changed |= theme::set_dark(v == "1"),
            Some(("style", v)) => changed |= theme::set_style(theme::Style::of((v.trim() == "1") as u8)),
            Some(("accent", v)) => {
                let c = u32::from_str_radix(v, 16).unwrap_or(0x0000_7AFF) | 0xFF00_0000;
                changed |= theme::accent() != c;
                theme::set_accent(c);
            }
            _ => {}
        }
    }
    if changed {
        println!("packages: theme {} accent {:06x}", if theme::dark() { "dark" } else { "light" }, theme::accent() & 0xFF_FFFF);
    }
    changed
}

fn plain(line: &[u8]) -> String {
    let text = String::from_utf8_lossy(line);
    let mut out = String::new();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            if chars.peek() == Some(&'[') {
                chars.next();
                for d in chars.by_ref() {
                    if ('@'..='~').contains(&d) {
                        break;
                    }
                }
            } else {
                chars.next();
            }
        } else if c == '\u{8}' {
            out.pop();
        } else if !c.is_control() {
            out.push(c);
        }
    }
    out.trim_end().to_string()
}

fn wipe(s: String) {
    let mut v = s.into_bytes();
    for b in v.iter_mut() {
        unsafe { core::ptr::write_volatile(b, 0) };
    }
}

fn capital(e: &str) -> String {
    let mut c = e.chars();
    c.next().map(|f| f.to_uppercase().to_string()).unwrap_or_default() + c.as_str()
}

fn shown(arg: &str) -> Option<String> {
    let name = arg.strip_prefix("--show=")?;
    let fine = !name.is_empty() && name.len() <= 64 && name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"+-._".contains(&b));
    fine.then(|| name.to_string())
}

fn list(field: &str) -> Vec<String> {
    field.split(',').map(str::trim).filter(|w| !w.is_empty()).map(String::from).collect()
}

#[derive(Clone, Default)]
struct Pkg {
    name: String,
    version: String,
    size: u64,
    installed: String,
    upgrade: bool,
    kind: String,
    category: String,
    licence: String,
    needs: Vec<String>,
    commands: Vec<String>,
    builtin: bool,
    summary: String,
}

#[derive(Default)]
struct State {
    repo: String,
    serial: Option<u64>,
    card: bool,
    root: bool,
    sudo: bool,
    pkgs: Vec<Pkg>,
}

fn parse_state(text: &str) -> State {
    let mut st = State {
        repo: value(text, "repo").to_string(),
        serial: value(text, "serial").parse().ok(),
        card: value(text, "card") == "1",
        root: value(text, "root") == "1",
        sudo: value(text, "sudo") == "1",
        pkgs: Vec::new(),
    };
    for line in text.lines() {
        let Some(rest) = line.strip_prefix("pkg\t") else { continue };
        let f: Vec<&str> = rest.splitn(12, '\t').collect();
        if f.len() < 12 {
            continue;
        }
        st.pkgs.push(Pkg {
            name: f[0].to_string(),
            version: f[1].to_string(),
            size: f[2].parse().unwrap_or(0),
            installed: f[3].to_string(),
            upgrade: f[4] == "1",
            kind: f[5].to_string(),
            category: f[6].to_string(),
            licence: f[7].to_string(),
            needs: list(f[8]),
            commands: list(f[9]),
            builtin: f[10] == "1",
            summary: f[11].to_string(),
        });
    }
    st.pkgs.sort_by(|a, b| a.name.cmp(&b.name));
    st
}

fn kind_group(kind: &str) -> &'static str {
    match kind {
        "app" => "Apps",
        "tool" => "Tools",
        "library" => "Libraries",
        _ => "Other",
    }
}

fn group_rank(g: &str) -> usize {
    GROUP_ORDER.iter().position(|o| *o == g).unwrap_or(GROUP_ORDER.len() - 2)
}

#[derive(Clone, PartialEq, Eq, Debug)]
enum View {
    All,
    Group(String),
    Installed,
    Updates,
}

impl View {
    fn title(&self) -> String {
        match self {
            View::All => String::from("Discover"),
            View::Group(g) => g.clone(),
            View::Installed => String::from("Installed"),
            View::Updates => String::from("Updates"),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Task {
    Refresh,
    Install,
    Update,
    Remove,
    UpdateAll,
}

impl Task {
    fn verb(self) -> &'static str {
        match self {
            Task::Refresh => "Checking for packages",
            Task::Install => "Installing",
            Task::Update | Task::UpdateAll => "Updating",
            Task::Remove => "Removing",
        }
    }
}

struct Job {
    fd: i32,
    task: Task,
    name: String,
    raw: Vec<u8>,
    log: Vec<String>,
    quiet: bool,
}

#[derive(Clone, PartialEq, Debug)]
enum Hit {
    Search,
    View(View),
    Row(String),
    Install,
    Update,
    Remove,
    UpdateAll,
    Refresh,
    Stop,
    Password,
    Continue,
}

enum Line {
    Header(String),
    Item(usize),
}

struct App {
    st: State,
    raw: String,
    view: View,
    query: String,
    searching: bool,
    sel: Option<String>,
    reveal: bool,
    scroll: i32,
    clear: Option<Rect>,
    job: Option<Job>,
    note: Option<(bool, String)>,
    secret: String,
    asking: bool,
    progress: Option<(String, u64, u64)>,
    checked: Option<Instant>,
    offline: bool,
    hits: Vec<(Rect, Hit)>,
    logged: String,
    shown: String,
    polled: Instant,
    full: bool,
    active: bool,
    updates_told: Option<usize>,
    wanted: Option<String>,
}

impl App {
    fn new() -> Self {
        let raw = ctl("packages");
        let st = parse_state(&raw);
        App {
            st,
            raw,
            view: View::All,
            query: String::new(),
            searching: false,
            sel: None,
            reveal: false,
            scroll: 0,
            clear: None,
            job: None,
            note: None,
            secret: String::new(),
            asking: false,
            progress: None,
            checked: None,
            offline: false,
            hits: Vec::new(),
            logged: String::new(),
            shown: String::new(),
            polled: Instant::now(),
            full: false,
            active: true,
            updates_told: None,
            wanted: None,
        }
    }

    fn can_change(&self) -> bool {
        self.st.root || self.st.sudo
    }

    fn reload(&mut self) -> bool {
        self.polled = Instant::now();
        let raw = ctl("packages");
        if raw == self.raw {
            return false;
        }
        let before: Vec<(String, String)> = self.st.pkgs.iter().map(|p| (p.name.clone(), p.installed.clone())).collect();
        self.st = parse_state(&raw);
        self.raw = raw;
        for p in &self.st.pkgs {
            let was = before.iter().find(|(n, _)| *n == p.name).map(|(_, v)| v.as_str()).unwrap_or("");
            if was != p.installed {
                if p.installed.is_empty() {
                    println!("packages: removed {}", p.name);
                } else {
                    println!("packages: installed {} {}", p.name, p.installed);
                }
            }
        }
        for (n, v) in &before {
            if !v.is_empty() && !self.st.pkgs.iter().any(|p| p.name == *n) {
                println!("packages: removed {n}");
            }
        }
        if self.sel.as_ref().is_some_and(|s| !self.st.pkgs.iter().any(|p| p.name == *s)) {
            self.sel = None;
        }
        true
    }

    fn updates(&self) -> usize {
        self.st.pkgs.iter().filter(|p| p.upgrade).count()
    }

    fn by_category(&self) -> bool {
        self.st.pkgs.iter().any(|p| !p.category.is_empty())
    }

    fn group_of(&self, p: &Pkg) -> String {
        if self.by_category() {
            if p.category.is_empty() { String::from("Other") } else { p.category.clone() }
        } else {
            String::from(kind_group(&p.kind))
        }
    }

    fn groups(&self) -> Vec<String> {
        let mut gs: Vec<String> = Vec::new();
        for p in self.st.pkgs.iter().filter(|p| !p.version.is_empty()) {
            let g = self.group_of(p);
            if !gs.contains(&g) {
                gs.push(g);
            }
        }
        gs.sort_by(|a, b| group_rank(a).cmp(&group_rank(b)).then(a.cmp(b)));
        gs
    }

    fn matches(&self, p: &Pkg) -> bool {
        let q = self.query.trim().to_lowercase();
        if !q.is_empty() && !p.name.to_lowercase().contains(&q) && !p.summary.to_lowercase().contains(&q) {
            return false;
        }
        match &self.view {
            View::All => !p.version.is_empty(),
            View::Group(g) => !p.version.is_empty() && self.group_of(p) == *g,
            View::Installed => !p.installed.is_empty(),
            View::Updates => p.upgrade,
        }
    }

    fn lines(&self) -> Vec<Line> {
        let shown: Vec<usize> = (0..self.st.pkgs.len()).filter(|&i| self.matches(&self.st.pkgs[i])).collect();
        if self.view != View::All {
            return shown.into_iter().map(Line::Item).collect();
        }
        let mut out = Vec::new();
        for g in self.groups() {
            let items: Vec<usize> = shown.iter().copied().filter(|&i| self.group_of(&self.st.pkgs[i]) == g).collect();
            if items.is_empty() {
                continue;
            }
            out.push(Line::Header(g));
            out.extend(items.into_iter().map(Line::Item));
        }
        out
    }

    fn visible(&self) -> Vec<usize> {
        self.lines().into_iter().filter_map(|l| if let Line::Item(i) = l { Some(i) } else { None }).collect()
    }

    fn selected(&self) -> Option<&Pkg> {
        let s = self.sel.as_ref()?;
        self.st.pkgs.iter().find(|p| p.name == *s)
    }

    fn show(&mut self, v: View) {
        if self.view != v {
            self.view = v;
            self.scroll = 0;
            println!("packages: view {}", self.view.title());
        }
    }

    fn reveal_wanted(&mut self) {
        let Some(name) = self.wanted.clone() else { return };
        if self.st.pkgs.iter().any(|p| p.name == name && !p.version.is_empty()) {
            self.query.clear();
            self.searching = false;
            self.show(View::All);
            self.sel = Some(name.clone());
            self.reveal = true;
            self.wanted = None;
            println!("packages: showing {name}");
        } else if self.job.as_ref().is_none_or(|j| j.task != Task::Refresh) {
            self.note = Some((false, format!("The repository has no package called {name}.")));
            self.wanted = None;
            println!("packages: no package called {name}");
        }
    }

    fn start(&mut self, task: Task, name: &str, quiet: bool) {
        if self.job.is_some() {
            return;
        }
        if !self.can_change() {
            self.note = Some((false, String::from("Only an administrator can install, update or remove packages. You can still browse them.")));
            return;
        }
        let cmd = match task {
            Task::Refresh => String::from("pkg update"),
            Task::Install | Task::Update => format!("pkg install {name}"),
            Task::Remove => format!("pkg remove {name}"),
            Task::UpdateAll => String::from("pkg upgrade"),
        };
        let line = if self.st.root { cmd } else { format!("sudo {cmd}") };
        let fd = syscall(TERM_SHELL, 120, 40, "".as_ptr() as u64, 0);
        if fd < 0 {
            self.note = Some((false, format!("Packages could not start its helper shell (error {}).", -fd)));
            return;
        }
        let fd = fd as i32;
        syscall(SYS_FCNTL, fd as u64, F_SETFL, O_NONBLOCK, 0);
        write(fd, format!("{line}; echo {DONE} $?\r").as_bytes());
        self.note = None;
        self.asking = false;
        self.progress = None;
        println!("packages: running {line}");
        self.job = Some(Job { fd, task, name: name.to_string(), raw: Vec::new(), log: Vec::new(), quiet });
    }

    fn tick(&mut self) -> bool {
        let Some(job) = self.job.as_mut() else {
            if self.polled.elapsed() >= IDLE_POLL {
                return self.reload();
            }
            return false;
        };
        let mut buf = [0u8; 4096];
        let mut got = false;
        loop {
            let n = read(job.fd, &mut buf);
            if n <= 0 {
                break;
            }
            job.raw.extend_from_slice(&buf[..n as usize]);
            got = true;
        }
        let progress = ctl("pkgprogress");
        let fresh = progress.strip_prefix("fetch\t").and_then(|r| {
            let f: Vec<&str> = r.trim_end().split('\t').collect();
            Some((f.first()?.to_string(), f.get(1)?.parse().ok()?, f.get(2)?.parse().ok()?))
        });
        let moved = fresh != self.progress;
        if moved && let Some((n, a, b)) = &fresh {
            println!("packages: progress {n} {a} {b}");
        }
        if fresh.is_some() || self.progress.as_ref().is_some_and(|(_, a, b)| a < b) {
            self.progress = fresh;
        }
        let mut lines = Vec::new();
        while let Some(at) = self.job.as_ref().and_then(|j| j.raw.iter().position(|&b| b == b'\n')) {
            let job = self.job.as_mut().unwrap();
            let line: Vec<u8> = job.raw.drain(..=at).collect();
            lines.push(plain(&line));
        }
        let tail = self.job.as_ref().map(|j| plain(&j.raw)).unwrap_or_default();
        if tail.contains("password for") && !self.asking {
            self.asking = true;
            self.secret.clear();
            if let Some(job) = self.job.as_mut() {
                job.raw.clear();
            }
            println!("packages: asking for a password");
            got = true;
        }
        for l in lines {
            if let Some(code) = self.take(&l) {
                self.finish(code);
                return true;
            }
        }
        got || moved
    }

    fn take(&mut self, line: &str) -> Option<i32> {
        if line.contains(&format!("echo {DONE}")) {
            return None;
        }
        if let Some(code) = line.split(DONE).nth(1) {
            return Some(code.trim().parse().unwrap_or(1));
        }
        let t = line.trim();
        if t.is_empty() || t.contains("password for") || t.ends_with('$') || t.ends_with('#') || t.ends_with('%') {
            return None;
        }
        if let Some(job) = self.job.as_mut() {
            job.log.push(t.to_string());
            if job.log.len() > LOG_MAX {
                job.log.remove(0);
            }
        }
        None
    }

    fn explain(log: &[String]) -> String {
        let why = log.iter().rev().find(|l| l.starts_with("pkg: ") || l.starts_with("sudo: ") || l.contains("not in the sudoers file") || l.contains("Sorry, try again")).cloned();
        let Some(why) = why else { return String::from("The package tool stopped without saying why.") };
        let w = why.trim_start_matches("pkg: ").trim_start_matches("sudo: ");
        let l = w.to_lowercase();
        if l.contains("not in the sudoers file") {
            return String::from("Your account can't install or remove packages. Ask an administrator to do it.");
        }
        if l.contains("incorrect password") || l.contains("sorry, try again") || l.contains("password attempts") {
            return String::from("That password was not right, so nothing was changed.");
        }
        if l.contains("could not resolve host") || l.contains("failed to connect") || l.contains("timed out") || l.contains("network is unreachable") {
            return String::from("Packages couldn't reach the package repository. Check the network connection and try again.");
        }
        if l.contains("signature does not match") {
            return String::from("The package list is not signed by the repository's key, so it was not used. Nothing was changed.");
        }
        if l.contains("does not match the signed checksum") {
            return String::from("The download was damaged on the way, so it was not installed. Try again.");
        }
        if let Some((lib, rest)) = w.split_once(" is needed by ") {
            let users = rest.split(';').next().unwrap_or(rest).trim();
            return format!("Remove {users} first: {} {lib}.", if users.contains(',') { "they need" } else { "it needs" });
        }
        if l.contains("only root can") {
            return String::from("Only an administrator can install, update or remove packages.");
        }
        if l == "interrupted" {
            return String::from("Stopped. Nothing more was changed.");
        }
        format!("{}.", capital(w.trim_end_matches('.')))
    }

    fn finish(&mut self, code: i32) {
        let Some(job) = self.job.take() else { return };
        write(job.fd, b"exit\r");
        close(job.fd);
        self.asking = false;
        self.progress = None;
        wipe(std::mem::take(&mut self.secret));
        println!("packages: finished {:?} {} with status {code}", job.task, job.name);
        self.raw.clear();
        self.reload();
        let version = self.st.pkgs.iter().find(|p| p.name == job.name).map(|p| p.installed.clone()).unwrap_or_default();
        self.note = match (job.task, code) {
            (Task::Refresh, 0) => {
                self.checked = Some(Instant::now());
                self.offline = false;
                None
            }
            (Task::Refresh, _) => {
                self.offline = true;
                println!("packages: offline, showing the saved list of {} packages", self.st.pkgs.iter().filter(|p| !p.version.is_empty()).count());
                if job.quiet { None } else { Some((false, App::explain(&job.log))) }
            }
            (Task::Install, 0) => {
                let cmds = self.st.pkgs.iter().find(|p| p.name == job.name).map(|p| p.commands.clone()).unwrap_or_default();
                let tail = match cmds.as_slice() {
                    [] => String::new(),
                    [one] => format!(" Type {one} in Terminal to use it."),
                    more => format!(" Its commands are {}.", more.join(", ")),
                };
                Some((true, format!("Installed {} {version}.{tail}", job.name)))
            }
            (Task::Update, 0) => Some((true, format!("Updated {} to {version}.", job.name))),
            (Task::Remove, 0) => Some((true, format!("Removed {}.", job.name))),
            (Task::UpdateAll, 0) => Some((true, String::from("Everything is up to date."))),
            _ => Some((false, App::explain(&job.log))),
        };
        if let Some((good, text)) = &self.note {
            println!("packages: {} {text}", if *good { "done:" } else { "problem:" });
        }
        if job.task == Task::Refresh {
            self.reveal_wanted();
        }
    }

    fn stop(&mut self) {
        if let Some(job) = self.job.take() {
            write(job.fd, b"\x03");
            write(job.fd, b"exit\r");
            close(job.fd);
        }
        self.asking = false;
        self.progress = None;
        wipe(std::mem::take(&mut self.secret));
        self.note = Some((false, String::from("Stopped. Nothing more was changed.")));
        self.raw.clear();
        self.reload();
    }

    fn send(&mut self) {
        if let Some(job) = &self.job {
            let mut line = std::mem::take(&mut self.secret);
            line.push('\r');
            write(job.fd, line.as_bytes());
            wipe(line);
        }
        wipe(std::mem::take(&mut self.secret));
        self.asking = false;
    }

    fn act(&mut self, h: &Hit) -> bool {
        let name = self.sel.clone().unwrap_or_default();
        match h {
            Hit::Install => self.start(Task::Install, &name, false),
            Hit::Update => self.start(Task::Update, &name, false),
            Hit::Remove => self.start(Task::Remove, &name, false),
            Hit::UpdateAll => self.start(Task::UpdateAll, "", false),
            Hit::Refresh => self.start(Task::Refresh, "", false),
            Hit::Stop => self.stop(),
            Hit::Continue => self.send(),
            _ => return false,
        }
        true
    }

    fn click(&mut self, x: i32, y: i32) -> bool {
        let hit = self.hits.iter().rev().find(|(r, _)| r.contains(x, y)).map(|(_, h)| h.clone());
        let was = self.searching;
        self.searching = hit == Some(Hit::Search);
        match hit {
            Some(Hit::Search) => {
                if self.clear.is_some_and(|c| c.grow(4).contains(x, y)) {
                    self.query.clear();
                    self.scroll = 0;
                    self.log_list();
                }
                true
            }
            Some(Hit::View(v)) => {
                self.show(v);
                self.log_list();
                true
            }
            Some(Hit::Row(n)) => {
                if self.sel.as_deref() != Some(n.as_str()) {
                    println!("packages: selected {n}");
                }
                self.sel = Some(n);
                true
            }
            Some(Hit::Password) => true,
            Some(h) => self.act(&h),
            None => was,
        }
    }

    fn move_sel(&mut self, by: i32) -> bool {
        let rows = self.visible();
        if rows.is_empty() {
            return false;
        }
        let at = self.sel.as_ref().and_then(|s| rows.iter().position(|&i| self.st.pkgs[i].name == *s));
        let next = match at {
            Some(i) => (i as i32 + by).clamp(0, rows.len() as i32 - 1) as usize,
            None => 0,
        };
        let name = self.st.pkgs[rows[next]].name.clone();
        if self.sel.as_deref() != Some(name.as_str()) {
            println!("packages: selected {name}");
        }
        self.sel = Some(name);
        self.reveal = true;
        true
    }

    fn log_list(&mut self) {
        let names: Vec<String> = self.visible().into_iter().map(|i| self.st.pkgs[i].name.clone()).collect();
        let shown = format!("{} '{}': {} shown: {}", self.view.title(), self.query, names.len(), names.iter().take(24).cloned().collect::<Vec<_>>().join(" "));
        if shown != self.shown {
            println!("packages: list {shown}");
            self.shown = shown;
        }
    }

    fn key(&mut self, k: Key) -> bool {
        if self.asking {
            match k {
                Key::Enter => self.send(),
                Key::Esc => self.stop(),
                Key::Back => {
                    self.secret.pop();
                }
                Key::Char(c) if !c.is_control() && self.secret.len() < SECRET_MAX => self.secret.push(c),
                _ => return false,
            }
            return true;
        }
        match k {
            Key::Up => return self.move_sel(-1),
            Key::Down => return self.move_sel(1),
            _ => {}
        }
        if !self.searching {
            match k {
                Key::Char(c) if c.is_alphanumeric() => {
                    self.searching = true;
                    self.query.clear();
                }
                Key::Esc if !self.query.is_empty() => {}
                _ => return false,
            }
        }
        match k {
            Key::Char(c) if !c.is_control() && self.query.chars().count() < QUERY_MAX => self.query.push(c),
            Key::Back => {
                self.query.pop();
            }
            Key::Esc => {
                self.query.clear();
                self.searching = false;
            }
            Key::Enter | Key::Tab => self.searching = false,
            _ => return false,
        }
        self.scroll = 0;
        self.log_list();
        true
    }
}

fn search_rect(m: &M) -> Rect {
    Rect::new(m.p(10.0), m.toolbar_h - m.p(6.0), m.p(SIDEBAR) - m.p(20.0), m.p(28.0))
}

fn base(face: Face, size: f32, r: Rect) -> i32 {
    let (asc, desc) = font::metrics(face, size);
    r.y + (r.h + asc - desc) / 2
}

fn status_text(p: &Pkg, job: Option<&Job>) -> (String, bool) {
    if let Some(j) = job.filter(|j| j.name == p.name || (j.task == Task::UpdateAll && p.upgrade)) {
        return (format!("{}…", j.task.verb()), true);
    }
    if p.upgrade {
        return (format!("Update to {}", p.version), true);
    }
    if !p.installed.is_empty() {
        return (String::from("Installed"), false);
    }
    if p.builtin {
        return (String::from("Built in"), false);
    }
    (String::new(), false)
}

impl App {
    fn columns(&self, x: i32, w: i32) -> Vec<(i32, i32)> {
        let total: i32 = COLUMNS.iter().map(|c| c.1).sum();
        let mut at = x;
        COLUMNS
            .iter()
            .map(|c| {
                let cw = w * c.1 / total;
                let r = (at, cw);
                at += cw;
                r
            })
            .collect()
    }

    fn draw(&mut self, s: &mut Surface, m: &M) {
        let t = theme::get();
        let b = s.bounds();
        let side = m.p(SIDEBAR);
        let tb = m.toolbar_h;
        let lift = if self.full { m.title_h } else { 0 };
        let clip = b;
        self.hits.clear();
        s.fill(b, t.content);
        let panel_h = m.p(PANEL).min(b.h / 2);
        let head_h = m.p(24.0);
        let row_h = m.p(ROW);
        let main = Rect::new(side, tb + head_h, b.w - side, (b.h - panel_h - tb - head_h).max(0));
        let cols = self.columns(side, b.w - side);
        let pad = m.p(10.0);
        let lines = self.lines();
        let max = (lines.len() as i32 * row_h - main.h).max(0);
        self.scroll = self.scroll.clamp(0, max);
        if std::mem::take(&mut self.reveal)
            && let Some(sel) = &self.sel
            && let Some(n) = lines.iter().position(|l| matches!(l, Line::Item(i) if self.st.pkgs[*i].name == *sel))
        {
            let top = n as i32 * row_h;
            if top < self.scroll {
                self.scroll = top;
            } else if top + row_h > self.scroll + main.h {
                self.scroll = top + row_h - main.h;
            }
        }
        let mut first_row: Option<i32> = None;
        let mut stripe = 0;
        for (n, line) in lines.iter().enumerate() {
            let y = main.y + n as i32 * row_h - self.scroll;
            if y + row_h <= main.y {
                if matches!(line, Line::Item(_)) {
                    stripe += 1;
                }
                continue;
            }
            if y >= main.bottom() {
                break;
            }
            let r = Rect::new(side, y, b.w - side, row_h);
            let area = r.intersect(&main);
            match line {
                Line::Header(g) => {
                    stripe = 0;
                    s.fill(area, t.window);
                    font::draw(s, (side + pad) as f32, base(Face::Bold, m.small, r), Face::Bold, m.small, g, t.dim, area);
                    s.fill(Rect::new(side, r.bottom() - 1, b.w - side, 1).intersect(&main), t.line);
                }
                Line::Item(i) => {
                    let p = &self.st.pkgs[*i];
                    if first_row.is_none() && y >= main.y {
                        first_row = Some(n as i32);
                    }
                    let picked = self.sel.as_deref() == Some(p.name.as_str());
                    if stripe % 2 == 1 {
                        s.fill(area, t.stripe);
                    }
                    if picked {
                        let hi = Rect::new(r.x + m.p(4.0), r.y, r.w - m.p(8.0), r.h).intersect(&main);
                        s.rounded(hi, m.f(5.0), if self.active { theme::accent() } else { t.selection_off });
                    }
                    stripe += 1;
                    let ink = if picked && self.active { WHITE } else { t.text };
                    let dim = if picked && self.active { WHITE } else { t.dim };
                    let (status, loud) = status_text(p, self.job.as_ref());
                    let size = if p.size > 0 { human(p.size) } else { String::new() };
                    let version = if p.version.is_empty() { p.installed.clone() } else { p.version.clone() };
                    let cells = [(p.name.as_str(), Face::Bold, ink), (p.summary.as_str(), Face::Regular, dim), (version.as_str(), Face::Regular, ink), (size.as_str(), Face::Regular, ink), (status.as_str(), Face::Regular, if loud && !picked { theme::accent() } else { dim })];
                    for (c, &(x, cw)) in cells.iter().zip(&cols) {
                        let text = ellipsize(c.1, m.font, c.0, (cw - 2 * pad).max(0));
                        let tw = font::measure(c.1, m.font, &text);
                        let right = COLUMNS[cols.iter().position(|q| q.0 == x).unwrap_or(0)].2;
                        let tx = if right { x + cw - pad - tw } else { x + pad };
                        font::draw(s, tx as f32, base(c.1, m.font, r), c.1, m.font, &text, c.2, area);
                    }
                    if area.h > 0 {
                        self.hits.push((area, Hit::Row(p.name.clone())));
                    }
                }
            }
        }
        if lines.is_empty() {
            let msg = if self.st.serial.is_none() {
                if self.can_change() { "No package list yet. Click Refresh to fetch it from the repository." } else { "No package list yet. An administrator can fetch it with Refresh." }
            } else if !self.query.is_empty() {
                "No packages match your search."
            } else if self.view == View::Updates {
                "Everything is up to date."
            } else if self.view == View::Installed {
                "No packages are installed yet."
            } else {
                "The repository lists no packages."
            };
            ui::draw_centered(s, main.x + main.w / 2, main.y + m.p(48.0), Face::Regular, m.font, msg, t.dim, clip);
        }
        let head = Rect::new(side, tb, b.w - side, head_h);
        s.fill(head, t.window);
        s.fill(Rect::new(side, head.bottom() - 1, b.w - side, 1), t.divider);
        for (i, &(x, cw)) in cols.iter().enumerate() {
            let (name, _, right) = COLUMNS[i];
            let tw = font::measure(Face::Regular, m.small, name);
            let tx = if right { x + cw - pad - tw } else { x + pad };
            font::draw(s, tx as f32, base(Face::Regular, m.small, head), Face::Regular, m.small, name, t.dim, head);
            if i > 0 {
                s.fill(Rect::new(x, head.y + m.p(5.0), 1, head.h - m.p(10.0)), t.divider);
            }
        }
        if max > 0 {
            let track = main.h - m.p(8.0);
            let len = (track * main.h / (lines.len() as i32 * row_h).max(1)).max(m.p(24.0));
            let pos = main.y + m.p(4.0) + (track - len) * self.scroll / max;
            s.rounded(Rect::new(b.w - m.p(8.0), pos, m.p(5.0), len), m.f(2.5), if t.dark { bramble_draw::rgba(255, 255, 255, 80) } else { bramble_draw::rgba(0, 0, 0, 80) });
        }
        self.draw_panel(s, m, Rect::new(side, b.h - panel_h, b.w - side, panel_h));
        self.draw_toolbar(s, m, Rect::new(side, 0, b.w - side, tb));
        self.draw_sidebar(s, m, Rect::new(0, 0, side, b.h));
        let mut spots = format!("packages: content {}x{}\n", b.w, b.h - lift);
        for (r, h) in &self.hits {
            let (x, y) = (r.x + r.w / 2, r.y + r.h / 2 - lift);
            match h {
                Hit::Search => spots += &format!("packages: search at {x} {y}\n"),
                Hit::View(v) => spots += &format!("packages: sidebar {} at {x} {y}\n", v.title()),
                Hit::Install | Hit::Update | Hit::Remove | Hit::UpdateAll | Hit::Refresh | Hit::Stop | Hit::Continue => spots += &format!("packages: button {h:?} at {x} {y}\n"),
                Hit::Password => spots += &format!("packages: password at {x} {y}\n"),
                Hit::Row(_) => {}
            }
        }
        if let Some(n) = first_row {
            spots += &format!("packages: rows from {} at {} {} step {}\n", n, side + m.p(40.0), main.y + (n * row_h - self.scroll) + row_h / 2 - lift, row_h);
        }
        if spots != self.logged {
            for l in spots.lines().filter(|l| !self.logged.contains(*l)) {
                println!("{l}");
            }
            self.logged = spots;
        }
        let ups = self.updates();
        if self.updates_told != Some(ups) {
            self.updates_told = Some(ups);
            println!("packages: updates {ups}");
        }
    }

    fn draw_sidebar(&mut self, s: &mut Surface, m: &M, area: Rect) {
        let t = theme::get();
        let clip = s.bounds();
        s.fill(area, if self.active { t.sidebar } else { t.sidebar_off });
        s.fill(Rect::new(area.right() - 1, 0, 1, area.h), t.divider);
        let sr = search_rect(m);
        self.clear = ui::search_field(s, m, sr, &self.query, self.searching);
        self.hits.push((sr, Hit::Search));
        let mut y = sr.bottom() + m.p(14.0);
        let h = m.p(28.0);
        let mut rows: Vec<(View, String, usize, Option<usize>)> = vec![(View::All, String::from("Discover"), 0, None)];
        for g in self.groups() {
            rows.push((View::Group(g.clone()), g, 1, None));
        }
        let installed = self.st.pkgs.iter().filter(|p| !p.installed.is_empty()).count();
        rows.push((View::Installed, String::from("Installed"), 0, Some(installed)));
        rows.push((View::Updates, String::from("Updates"), 0, Some(self.updates())));
        for (v, label, indent, count) in rows {
            if v == View::Installed {
                y += m.p(10.0);
            }
            let r = Rect::new(m.p(10.0), y, area.w - m.p(20.0), h - m.p(2.0));
            let picked = v == self.view;
            if picked {
                ui::sidebar_pill(s, m, r, self.active);
            }
            let lit = picked && ui::picked_accent(self.active);
            let ink = if lit { WHITE } else { t.text };
            let face = if indent == 0 { Face::Bold } else { Face::Regular };
            let x = r.x + m.p(10.0) + indent as i32 * m.p(14.0);
            font::draw(s, x as f32, base(face, m.font, r), face, m.font, &label, ink, clip);
            if let Some(n) = count {
                let text = n.to_string();
                let tw = font::measure(Face::Bold, m.small, &text);
                if v == View::Updates && n > 0 {
                    let pill = Rect::new(r.right() - m.p(8.0) - tw - m.p(12.0), r.y + (r.h - m.p(18.0)) / 2, tw + m.p(12.0), m.p(18.0));
                    s.rounded(pill, m.f(9.0), if lit { WHITE } else { theme::accent() });
                    font::draw(s, (pill.x + m.p(6.0)) as f32, base(Face::Bold, m.small, pill), Face::Bold, m.small, &text, if lit { theme::accent() } else { WHITE }, clip);
                } else {
                    font::draw(s, (r.right() - m.p(10.0) - tw) as f32, base(Face::Bold, m.small, r), Face::Bold, m.small, &text, if lit { WHITE } else { t.dim }, clip);
                }
            }
            self.hits.push((r, Hit::View(v)));
            y += h;
        }
    }

    fn draw_toolbar(&mut self, s: &mut Surface, m: &M, area: Rect) {
        let t = theme::get();
        let clip = s.bounds();
        s.fill(area, t.window);
        let title = self.view.title();
        font::draw(s, (area.x + m.p(18.0)) as f32, base(Face::Bold, m.f(15.0), area), Face::Bold, m.f(15.0), &title, if self.active { t.text } else { t.dim }, clip);
        let tw = font::measure(Face::Bold, m.f(15.0), &title);
        let busy = self.job.as_ref().is_some_and(|j| j.task == Task::Refresh);
        // With no list there is nothing to show, online or offline: the
        // toolbar must not claim a saved list that does not exist.
        let status = if busy {
            String::from("Checking the repository…")
        } else if self.st.serial.is_none() {
            String::from("No package list yet")
        } else if self.offline {
            String::from("Offline: showing the saved list")
        } else if self.checked.is_some() {
            String::from("Up to date with the repository")
        } else {
            String::from("Showing the saved list")
        };
        font::draw(s, (area.x + m.p(30.0) + tw) as f32, base(Face::Regular, m.small, area), Face::Regular, m.small, &status, t.dim, clip);
        let mut right = area.right() - m.p(16.0);
        let enabled = self.job.is_none() && self.can_change();
        let mut buttons: Vec<(&str, Hit, bool)> = vec![("Refresh", Hit::Refresh, false)];
        if self.view == View::Updates && self.updates() > 0 {
            buttons.push(("Update All", Hit::UpdateAll, true));
        }
        for (text, hit, primary) in buttons {
            let r = button_rect(m, right, 0, area.h, text);
            if primary {
                button_state(s, m, r, text, true, false, enabled);
            } else {
                ui::tool_button_state(s, m, r, text, false, enabled);
            }
            if enabled {
                self.hits.push((r, hit));
            }
            right = r.x - m.p(8.0);
        }
    }

    fn draw_panel(&mut self, s: &mut Surface, m: &M, area: Rect) {
        let t = theme::get();
        let clip = area.intersect(&s.bounds());
        s.fill(area, t.window);
        s.fill(Rect::new(area.x, area.y, area.w, 1), t.divider);
        let x = area.x + m.p(18.0);
        let mut y = area.y + m.p(14.0);
        let right = area.right() - m.p(16.0);
        let line_h = m.p(18.0);
        let sel = self.selected().cloned();
        let busy = self.job.is_some();
        match &sel {
            None => {
                let n = self.st.pkgs.iter().filter(|p| !p.version.is_empty()).count();
                let installed = self.st.pkgs.iter().filter(|p| !p.installed.is_empty()).count();
                let head = if self.st.serial.is_some() { format!("{n} packages in the repository, {installed} installed") } else { String::from("No package list yet") };
                font::draw(s, x as f32, y + m.p(14.0), Face::Bold, m.f(15.0), &head, t.text, clip);
                y += m.p(26.0);
                let mut lines = vec![format!("Repository: {}", self.st.repo)];
                lines.push(String::from("Select a package to see what it is, what it needs and its licence."));
                if !self.st.card {
                    lines.push(String::from("There is no writable SD card, so installed packages last until restart."));
                }
                for l in lines {
                    font::draw(s, x as f32, y + m.p(12.0), Face::Regular, m.small, &l, t.dim, clip);
                    y += line_h;
                }
            }
            Some(p) => {
                let title_w = font::draw(s, x as f32, y + m.p(14.0), Face::Bold, m.f(15.0), &p.name, t.text, clip);
                let shown = if p.version.is_empty() { p.installed.clone() } else { p.version.clone() };
                font::draw(s, title_w + m.f(8.0), y + m.p(14.0), Face::Regular, m.font, &shown, t.dim, clip);
                y += m.p(24.0);
                let summary = if p.summary.is_empty() { String::from("Not in the repository's list any more.") } else { p.summary.clone() };
                font::draw(s, x as f32, y + m.p(12.0), Face::Regular, m.font, &ellipsize(Face::Regular, m.font, &summary, right - x), t.text, clip);
                y += m.p(24.0);
                let installed = match (&p.installed, p.builtin) {
                    (v, _) if !v.is_empty() && p.upgrade => format!("Version {v}; {} is available", p.version),
                    (v, _) if !v.is_empty() => format!("Version {v}"),
                    (_, true) => String::from("Built into Bramble"),
                    _ => String::from("No"),
                };
                let needs = if p.needs.is_empty() { String::from("Nothing else") } else { p.needs.join(", ") };
                let commands = if !p.commands.is_empty() {
                    p.commands.join(", ")
                } else if p.kind == "app" {
                    String::from("Opens from Launchpad")
                } else if p.kind == "library" {
                    String::from("None; a library for building programs")
                } else {
                    String::from("Not stated")
                };
                let left = [("Installed", installed), ("Size", if p.size > 0 { human(p.size) } else { String::from("Not known") }), ("Licence", if p.licence.is_empty() { String::from("Not stated") } else { p.licence.clone() })];
                let rightc = [("Needs", needs), ("Commands", commands), ("Kind", capital(if p.kind.is_empty() { "not stated" } else { p.kind.as_str() }))];
                let col_w = (area.w - m.p(36.0)) / 2;
                let label_w = m.p(78.0);
                for (i, (l, r)) in left.iter().zip(rightc.iter()).enumerate() {
                    let yy = y + i as i32 * line_h + m.p(12.0);
                    for (k, (label, val)) in [l, r].iter().enumerate() {
                        let cx = x + k as i32 * col_w;
                        font::draw(s, cx as f32, yy, Face::Regular, m.small, label, t.dim, clip);
                        let v = ellipsize(Face::Regular, m.small, val, col_w - label_w - m.p(12.0));
                        font::draw(s, (cx + label_w) as f32, yy, Face::Regular, m.small, &v, t.text, clip);
                    }
                }
                y += 3 * line_h + m.p(6.0);
                let mut bx = right;
                let row = Rect::new(area.x, area.y + m.p(10.0), area.w, m.p(30.0));
                let mut buttons: Vec<(&str, Hit, bool)> = Vec::new();
                if busy {
                    buttons.push(("Stop", Hit::Stop, false));
                } else if !p.installed.is_empty() {
                    buttons.push(("Remove", Hit::Remove, false));
                    if p.upgrade {
                        buttons.insert(0, ("Update", Hit::Update, true));
                    }
                } else if !p.builtin && !p.version.is_empty() {
                    buttons.push(("Install", Hit::Install, true));
                }
                let enabled = busy || self.can_change();
                for (text, hit, primary) in buttons {
                    let r = button_rect(m, bx, row.y, row.h, text);
                    button_state(s, m, r, text, primary, false, enabled);
                    if enabled {
                        self.hits.push((r, hit));
                    }
                    bx = r.x - m.p(8.0);
                }
                if p.builtin && p.installed.is_empty() && !busy {
                    let note = "Part of the system";
                    let nw = font::measure(Face::Regular, m.small, note);
                    font::draw(s, (right - nw) as f32, base(Face::Regular, m.small, row), Face::Regular, m.small, note, t.dim, clip);
                }
            }
        }
        if let Some(job) = &self.job {
            let r = Rect::new(x, y + m.p(4.0), area.w - m.p(36.0), m.p(6.0));
            s.rounded(r, m.f(3.0), t.track);
            let (text, frac) = match &self.progress {
                Some((n, got, total)) if *total > 0 => (format!("Downloading {n}: {} of {}", human(*got), human(*total)), (*got as f32 / *total as f32).clamp(0.0, 1.0)),
                _ => (format!("{}{}…", job.task.verb(), if job.name.is_empty() { String::new() } else { format!(" {}", job.name) }), -1.0),
            };
            if frac >= 0.0 {
                let w = ((r.w as f32 * frac) as i32).max(m.p(6.0));
                s.rounded(Rect::new(r.x, r.y, w, r.h), m.f(3.0), theme::accent());
            } else {
                let span = r.w / 4;
                let phase = (now_seconds() % 4) as i32;
                s.rounded(Rect::new(r.x + phase * (r.w - span) / 3, r.y, span, r.h), m.f(3.0), theme::accent());
            }
            font::draw(s, x as f32, r.bottom() + m.p(16.0), Face::Regular, m.small, &text, t.dim, clip);
            y = r.bottom() + m.p(22.0);
        }
        if self.asking {
            let label = "Enter your password to let Packages make changes:";
            font::draw(s, x as f32, y + m.p(12.0), Face::Regular, m.small, label, t.text, clip);
            let lw = font::measure(Face::Regular, m.small, label);
            let field = Rect::new(x + lw + m.p(10.0), y, m.p(170.0), m.p(22.0));
            ui::text_field(s, m, field, &self.secret, "Password", true, true);
            self.hits.push((field, Hit::Password));
            let ok = button_rect(m, field.right() + m.p(8.0) + font::measure(Face::Regular, m.font, "Continue") + m.p(24.0), field.y, field.h, "Continue");
            button_state(s, m, ok, "Continue", true, false, true);
            self.hits.push((ok, Hit::Continue));
            y += m.p(30.0);
        }
        if let Some((good, text)) = &self.note {
            for l in wrap(text, Face::Regular, m.small, area.w - m.p(36.0)).into_iter().take(2) {
                font::draw(s, x as f32, y + m.p(12.0), Face::Regular, m.small, &l, if *good { GREEN } else { RED }, clip);
                y += m.p(16.0);
            }
        } else if !self.can_change() {
            font::draw(s, x as f32, y + m.p(12.0), Face::Regular, m.small, "Only an administrator can install, update or remove packages. You can still browse them.", t.dim, clip);
        }
    }
}

fn menus(app: &App) -> Vec<Menu> {
    let idle = app.job.is_none() && app.can_change();
    vec![
        Menu::new("File", vec![MenuItem::new("Refresh", MENU_REFRESH).keys("⌘R").enabled(idle), MenuItem::new("Update All", MENU_UPDATE_ALL).enabled(idle && app.updates() > 0)]),
        Menu::new("Edit", vec![MenuItem::key("Find", 'f')]),
        Menu::new(
            "View",
            vec![
                MenuItem::new("Discover", MENU_DISCOVER).checked(matches!(app.view, View::All | View::Group(_))),
                MenuItem::new("Installed", MENU_INSTALLED).checked(app.view == View::Installed),
                MenuItem::new("Updates", MENU_UPDATES).checked(app.view == View::Updates),
            ],
        ),
    ]
}

fn draw(win: &mut Window, app: &mut App) {
    if win.screen.w <= 1 || win.screen.h <= 1 {
        return;
    }
    let m = M::scaled(win.scale);
    let mut s = Surface { w: win.screen.w, h: win.screen.h, px: std::mem::take(&mut win.screen.px) };
    app.draw(&mut s, &m);
    win.screen.px = s.px;
    win.present();
}

fn main() {
    if !load_fonts() {
        eprintln!("packages: cannot load the system fonts");
        std::process::exit(1);
    }
    let mut win = match Window::open("Packages", 860, 560) {
        Ok(w) => w,
        Err(e) => {
            eprintln!("packages: cannot open a window ({e})");
            std::process::exit(1);
        }
    };
    win.set_style(FULL);
    read_desktop();
    let mut app = App::new();
    app.full = win.full();
    let args: Vec<String> = std::env::args().skip(1).collect();
    app.wanted = match args.as_slice() {
        [flag, name] if flag == "--show" => shown(&format!("--show={name}")),
        [one] => shown(one),
        _ => None,
    };
    println!(
        "packages: opened with {} packages (serial {}), {} installed, {} updates",
        app.st.pkgs.iter().filter(|p| !p.version.is_empty()).count(),
        app.st.serial.map(|s| s.to_string()).unwrap_or_else(|| String::from("none")),
        app.st.pkgs.iter().filter(|p| !p.installed.is_empty()).count(),
        app.updates()
    );
    if app.st.root {
        app.start(Task::Refresh, "", true);
    }
    app.reveal_wanted();
    app.log_list();
    let mut menus_now = String::new();
    draw(&mut win, &mut app);
    let mut dirty = false;
    while win.open {
        let shape = format!("{:?}{}{}", app.view, app.job.is_some(), app.updates());
        if shape != menus_now {
            win.set_menus(&menus(&app));
            menus_now = shape;
        }
        let wait = if app.job.is_some() { 120 } else { 1000 };
        let Some(e) = win.next(wait) else {
            let mut changed = app.tick();
            changed |= read_desktop();
            if changed || app.job.is_some() {
                app.log_list();
                draw(&mut win, &mut app);
            }
            continue;
        };
        let m = M::scaled(win.scale);
        let redraw = match e.shortcut() {
            Event::Close => break,
            Event::Open => {
                while let Some(arg) = window::opened() {
                    if let Some(name) = shown(&arg) {
                        app.wanted = Some(name);
                    }
                }
                if app.wanted.is_some() && app.job.is_none() && app.st.root {
                    app.start(Task::Refresh, "", true);
                }
                app.reveal_wanted();
                app.log_list();
                true
            }
            Event::Resize { .. } => true,
            Event::Focus(f) => {
                app.active = f;
                read_desktop();
                app.reload();
                true
            }
            Event::Down { x, y, clicks, .. } if y < search_rect(&m).y && x < m.p(SIDEBAR) || (x >= m.p(SIDEBAR) && y < m.toolbar_h && !app.hits.iter().any(|(r, _)| r.contains(x, y))) => {
                if clicks >= 2 {
                    win.zoom();
                } else {
                    win.begin_move();
                }
                false
            }
            Event::Down { x, y, .. } => {
                let r = app.click(x, y);
                app.log_list();
                r
            }
            Event::Wheel { dy, .. } => {
                let before = app.scroll;
                app.scroll = (app.scroll - dy * m.p(ROW) * 3).max(0);
                app.scroll != before
            }
            Event::Menu(MENU_REFRESH) => app.act(&Hit::Refresh),
            Event::Menu(MENU_UPDATE_ALL) => app.act(&Hit::UpdateAll),
            Event::Menu(MENU_DISCOVER) => {
                app.show(View::All);
                app.log_list();
                true
            }
            Event::Menu(MENU_INSTALLED) => {
                app.show(View::Installed);
                app.log_list();
                true
            }
            Event::Menu(MENU_UPDATES) => {
                app.show(View::Updates);
                app.log_list();
                true
            }
            Event::Key { key: Key::Char('w' | 'q'), mods } if mods & CMD != 0 => break,
            Event::Key { key: Key::Char('f'), mods } if mods & CMD != 0 => {
                app.searching = true;
                app.asking = app.asking && app.job.is_some();
                println!("packages: search focused");
                true
            }
            Event::Key { key: Key::Char('r'), mods } if mods & CMD != 0 => app.act(&Hit::Refresh),
            Event::Key { key, mods } if mods & CMD == 0 => app.key(key),
            _ => false,
        };
        dirty |= redraw || app.job.is_some();
        if dirty && !win.more() {
            draw(&mut win, &mut app);
            dirty = false;
        }
    }
    if let Some(job) = app.job.take() {
        write(job.fd, b"exit\r");
        close(job.fd);
    }
    win.close();
}
