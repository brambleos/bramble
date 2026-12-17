use bramble_draw::ui::{Group, button, button_rect, row};
use bramble_draw::{Face, Rect, font, theme};
use bramble_gui::sys::{close, read, syscall, write};
use bramble_gui::window::Key;

use super::{Hit, Settings, ctl, fit_rows, text_field, value, wipe};

const TERM_SHELL: u64 = 1036;
#[cfg(target_arch = "aarch64")]
const SYS_FCNTL: u64 = 25;
#[cfg(target_arch = "x86_64")]
const SYS_FCNTL: u64 = 72;
const F_SETFL: u64 = 4;
const O_NONBLOCK: u64 = 0o4000;
const DONE: &str = "softwareupdate-finished";
const LOG_MAX: usize = 12;
const SECRET_MAX: usize = 128;

#[derive(Clone, Copy, PartialEq)]
pub enum Act {
    Check,
    Install,
    Restart,
    Field,
    Send,
    Stop,
}

#[derive(Clone, Copy, PartialEq)]
enum Task {
    Check,
    Install,
    Restart,
}

struct Job {
    fd: i32,
    task: Task,
    raw: Vec<u8>,
}

#[derive(Default)]
pub struct Pane {
    pub status: String,
    job: Option<Job>,
    log: Vec<String>,
    found: Option<String>,
    packages: Option<String>,
    secret: String,
    asking: bool,
    note: Option<(bool, String)>,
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

fn slot_text(slot: &str) -> &'static str {
    match slot {
        "factory" => "The factory set",
        "a" => "Set A",
        "b" => "Set B",
        _ => "Unknown",
    }
}

impl Pane {
    pub fn busy(&self) -> bool {
        self.job.is_some()
    }

    pub fn refresh(&mut self) {
        self.status = ctl("update");
        println!("settings: software update shows Bramble {} on {}", value(&self.status, "running"), value(&self.status, "board"));
    }

    fn start(&mut self, task: Task, root: bool) {
        if self.job.is_some() {
            return;
        }
        let cmd = match task {
            Task::Check => "softwareupdate -l",
            Task::Install => "softwareupdate -i -a",
            Task::Restart => "softwareupdate --restart",
        };
        let line = if root || task == Task::Check { cmd.to_string() } else { format!("sudo {cmd}") };
        let fd = syscall(TERM_SHELL, 120, 40, "".as_ptr() as u64, 0);
        if fd < 0 {
            self.note = Some((false, format!("Software Update could not start a shell (error {}).", -fd)));
            return;
        }
        let fd = fd as i32;
        syscall(SYS_FCNTL, fd as u64, F_SETFL, O_NONBLOCK, 0);
        write(fd, format!("{line}; echo {DONE} $?\r").as_bytes());
        self.log.clear();
        self.note = None;
        self.asking = false;
        if task == Task::Check {
            self.found = None;
            self.packages = None;
        }
        println!("settings: software update runs {line}");
        self.job = Some(Job { fd, task, raw: Vec::new() });
    }

    fn take(&mut self, line: &str) -> Option<i32> {
        if line.contains(&format!("echo {DONE}")) {
            return None;
        }
        if let Some(code) = line.split(DONE).nth(1) {
            return Some(code.trim().parse().unwrap_or(1));
        }
        let t = line.trim();
        if t.is_empty() || t.contains("password for") || t.ends_with('$') || t.ends_with('#') {
            return None;
        }
        if let Some(rest) = t.strip_prefix("* Bramble ") {
            self.found = Some(format!("Bramble {rest}"));
        } else if t.starts_with("* ") && t.contains("package upgrade") {
            self.packages = Some(t[2..].to_string());
        }
        if !t.starts_with("Fetching ") && !t.starts_with("Install with") {
            self.log.push(t.to_string());
            if self.log.len() > LOG_MAX {
                self.log.remove(0);
            }
        }
        None
    }

    pub fn tick(&mut self) -> bool {
        let Some(job) = self.job.as_mut() else { return false };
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
        if !got {
            return false;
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
        }
        for l in lines {
            if let Some(code) = self.take(&l) {
                self.finish(code);
                break;
            }
        }
        true
    }

    fn finish(&mut self, code: i32) {
        let Some(job) = self.job.take() else { return };
        write(job.fd, b"exit\r");
        close(job.fd);
        self.asking = false;
        wipe(std::mem::take(&mut self.secret));
        self.refresh();
        println!("settings: software update finished with status {code}");
        let last = self.log.iter().rev().find(|l| l.starts_with("softwareupdate:") || l.starts_with("sudo:")).or(self.log.last()).cloned();
        self.note = Some(match (job.task, code) {
            (Task::Check, 0) if self.found.is_none() && self.packages.is_none() => (true, String::from("Bramble and its packages are up to date.")),
            (Task::Check, 0) => (true, String::from("An update is available.")),
            (Task::Install, 0) if value(&self.status, "phase") == "ready" => (true, format!("Bramble {} is ready. Restart to try it; if it does not start, the computer goes back to this system by itself.", value(&self.status, "version"))),
            (Task::Install, 0) => (true, String::from("Packages are up to date.")),
            (_, 0) => (true, String::from("Done.")),
            _ => (false, last.map(|l| l.trim_start_matches("softwareupdate: ").to_string()).unwrap_or_else(|| String::from("Software Update did not finish."))),
        });
    }

    fn stop(&mut self) {
        if let Some(job) = self.job.take() {
            write(job.fd, b"\x03");
            write(job.fd, b"exit\r");
            close(job.fd);
        }
        self.asking = false;
        wipe(std::mem::take(&mut self.secret));
        self.note = Some((false, String::from("Stopped.")));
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

    pub fn key(&mut self, k: Key) -> bool {
        if !self.asking {
            return false;
        }
        match k {
            Key::Enter => self.send(),
            Key::Esc => self.stop(),
            Key::Back => {
                self.secret.pop();
            }
            Key::Char(c) if !c.is_control() && self.secret.len() < SECRET_MAX => self.secret.push(c),
            _ => return false,
        }
        true
    }

    pub fn act(&mut self, a: Act, root: bool) {
        match a {
            Act::Check => self.start(Task::Check, root),
            Act::Install => self.start(Task::Install, root),
            Act::Restart => self.start(Task::Restart, root),
            Act::Send => self.send(),
            Act::Stop => self.stop(),
            Act::Field => {}
        }
    }
}

impl Settings {
    pub(super) fn draw_general(&mut self, g: &mut Group) {
        let m = g.m;
        let su = &self.su;
        let st = &su.status;
        let board = value(st, "board");
        let phase = value(st, "phase");
        let version = value(st, "version");
        g.heading("Software Update");
        let running = value(st, "running");
        let mut rows = vec![row("Bramble", if running.is_empty() { value(&self.about, "version") } else { running })];
        if board.is_empty() || board == "none" {
            // The update status names no board. On the Wyse the about status still
            // does; on the card machines an empty board means a QEMU or test run
            // without a card.
            let model = value(&self.about, "board");
            if model.is_empty() || !cfg!(target_arch = "x86_64") {
                rows.push(row("Starts from", "QEMU, not a card"));
            } else {
                rows.push(row("Board", model));
            }
        } else {
            let model = value(&self.about, "board");
            rows.push(row("Board", if model.is_empty() { board } else { model }));
            let card = value(st, "card");
            rows.push(row("Starts from", if card.is_empty() { slot_text(value(st, "slot")) } else { "Not known" }));
        }
        if !phase.is_empty() {
            let what = match phase {
                "ready" => "downloaded, ready to try",
                "trying" => "being tried",
                "committed" => "installed",
                _ => "did not start",
            };
            rows.push(row("Last update", format!("Bramble {version}, {what}")));
        }
        fit_rows(g, &rows);
        let card = value(st, "card");
        if !card.is_empty() {
            let mut c = card.chars();
            g.note(&format!("{}{}.", c.next().map(|f| f.to_uppercase().to_string()).unwrap_or_default(), c.as_str()));
        }
        if let Some(f) = &su.found {
            g.note(&format!("Available: {f}"));
        }
        if let Some(p) = &su.packages {
            g.note(&format!("Available: {p}"));
        }
        let row_h = m.p(30.0);
        let busy = su.busy();
        let mut right = g.x + g.w;
        let mut buttons: Vec<(&str, Act, bool)> = Vec::new();
        if busy {
            buttons.push(("Stop", Act::Stop, false));
        } else {
            if phase == "ready" {
                buttons.push(("Restart Now", Act::Restart, true));
            }
            if su.found.is_some() || su.packages.is_some() {
                buttons.push(("Update Now", Act::Install, phase != "ready"));
            }
            buttons.push(("Check for Updates", Act::Check, su.found.is_none() && su.packages.is_none() && phase != "ready"));
        }
        for (text, act, primary) in buttons {
            let b = button_rect(m, right, g.y, row_h, text);
            button(g.s, m, b, text, primary);
            self.hits.push((b, Hit::Update(act)));
            right = b.x - m.p(8.0);
        }
        g.y += row_h + m.p(10.0);
        let su = &self.su;
        if su.asking {
            g.heading("Enter your password to let Software Update make changes");
            let rects = g.card(1);
            let r = rects[0];
            g.label(r, "Password", true);
            let field = Rect::new(r.x + m.p(150.0), r.y + m.p(5.0), r.w - m.p(162.0), r.h - m.p(10.0));
            text_field(g, field, &su.secret, true, true);
            self.hits.push((field, Hit::Update(Act::Field)));
            let ok = button_rect(m, g.x + g.w, g.y, row_h, "Continue");
            button(g.s, m, ok, "Continue", true);
            self.hits.push((ok, Hit::Update(Act::Send)));
            g.y += row_h + m.p(10.0);
        }
        let su = &self.su;
        if let Some((good, text)) = su.note.clone() {
            Settings::note(g, good, &text);
        }
        if !self.su.log.is_empty() {
            let clip = g.s.bounds();
            let line_h = m.p(16.0);
            let rects = g.card_rows(&[line_h * self.su.log.len() as i32 + m.p(12.0)]);
            let mut y = rects[0].y + m.p(6.0) + line_h - m.p(4.0);
            for l in &self.su.log {
                font::draw(g.s, (rects[0].x + m.p(12.0)) as f32, y, Face::Mono, m.small, l, theme::get().dim, clip);
                y += line_h;
            }
        }
        if value(&self.su.status, "note").len() > 1 {
            g.note(value(&self.su.status, "note"));
        }
        let files = if cfg!(target_arch = "x86_64") { "Your files on the disk are never touched." } else { "Your files on the card are never touched." };
        g.note(&format!("Updates are signed by the Bramble repository and checked twice before anything that starts the computer is changed. A new system is tried once; it is kept only after it starts properly, and otherwise the next start goes back to this one. {files}"));
    }
}
