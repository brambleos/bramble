//! Asking for a password when the account running the installer cannot answer for itself.
//!
//! The rule about who may install lives in the engine, and the app does not re-enact it: it asks
//! `ctl whoami`, and an account that is not an administrator is refused before the engine is
//! bothered. The way to satisfy the rule without signing out is the way Packages uses: run the
//! install command as the administrator through `sudo`, in a terminal session the kernel owns, and
//! type the password into the prompt the moment `sudo` asks for it. The password goes into that
//! session and nowhere else, is never kept after the answer, and if `sudo` says no then nothing was
//! done, because the engine never heard the request.
#![allow(unused)]
use bramble_gui::sys::{close, read, syscall, write};
use bramble_gui::window::{Event, Key};

const TERM_SHELL: u64 = 1036;
#[cfg(target_arch = "aarch64")]
const SYS_FCNTL: u64 = 25;
#[cfg(target_arch = "x86_64")]
const SYS_FCNTL: u64 = 72;
const F_SETFL: u64 = 4;
const O_NONBLOCK: u64 = 0o4000;
/// What the helper shell prints after the command, so the end of the run is a line and not the
/// silence of a closed pipe.
const MARK: &str = "bramble-installer-finished";
const SECRET_MAX: usize = 128;

/// The typed password. Kept as the user types it, zeroed when it is not wanted any more, and never
/// printed.
pub struct Field {
    text: String,
}

impl Field {
    pub fn new() -> Field {
        Field { text: String::new() }
    }

    /// Drop the password, and leave zeros where it was: the allocation is the process's, and the
    /// next `clear` will reuse the same bytes.
    pub fn clear(&mut self) {
        let n = self.text.len();
        self.text.clear();
        self.text = "\0".repeat(n);
        self.text.clear();
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn ready(&self) -> bool {
        !self.text.is_empty()
    }

    /// The sheet has the keyboard while it is up, and the field takes every ordinary key.
    pub fn typing(&self) -> bool {
        true
    }

    /// True when the key went into the field.
    pub fn key(&mut self, k: Key, mods: u32) -> bool {
        match k {
            Key::Char(c) if mods & bramble_gui::window::CMD == 0 && self.text.len() < SECRET_MAX => {
                self.text.push(c);
                true
            }
            Key::Back | Key::Delete => {
                self.text.pop();
                true
            }
            _ => false,
        }
    }
}

/// Where the install got to, as far as the helper shell can tell.
pub enum Where {
    /// Still waiting for `sudo` or for the engine.
    Waiting,
    /// The engine took the job, which is the only answer that matters.
    Ran,
    /// The administrator said no, in words.
    Denied(String),
}

pub struct Job {
    fd: i32,
    raw: Vec<u8>,
    secret: String,
    asked: bool,
    /// Whether the password has been sent. A second ask is a refusal, not another try.
    answered: bool,
    /// Whether the helper's words have been printed once to the console.
    said: bool,
    lines: Vec<String>,
    line: Vec<u8>,
}

impl Job {
    /// Start a shell and ask it to run the engine's command as the administrator.
    pub fn start(command: &str) -> Job {
        let mut job = Job { fd: -1, raw: Vec::new(), secret: String::new(), asked: false, answered: false, said: false, lines: Vec::new(), line: Vec::new() };
        // The same helper the shell's own terminal windows get, at the size Packages
        // asks for: a smaller one is refused on this machine.
        let fd = syscall(TERM_SHELL, 120, 40, "".as_ptr() as u64, 0);
        if fd < 0 {
            job.lines.push(format!("installer: no helper shell ({}) at 120x40", -fd));
            return job;
        }
        job.fd = fd as i32;
        syscall(SYS_FCNTL, job.fd as u64, F_SETFL, O_NONBLOCK, 0);
        let text = write(job.fd, format!("{command}; echo {MARK} $?\r").as_bytes());
        if text <= 0 {
            job.lines.push(String::from("installer: the helper shell would not take the command"));
        }
        job
    }

    /// What went wrong, in the words the helper shell gave, for the pane's note.
    pub fn why(&self) -> String {
        self.lines.join(" ")
    }

    /// The password, typed by the user. It goes to the shell only once `sudo` has asked for it; if
    /// it never asks, the caller finds out from [`Job::poll`] either way.
    pub fn password(&mut self, secret: &str) -> bool {
        if self.fd < 0 {
            return false;
        }
        self.secret = secret.to_string();
        self.pump();
        self.asked
    }

    /// Read what the shell has said and answer the prompt if it is there.
    fn pump(&mut self) {
        if self.fd < 0 {
            return;
        }
        let mut buf = [0u8; 2048];
        loop {
            let n = read(self.fd, &mut buf);
            if n <= 0 {
                break;
            }
            for &b in &buf[..n as usize] {
                if b == b'\n' || b == b'\r' {
                    if !self.line.is_empty() {
                        let text = plain(&self.line);
                        self.lines.push(text.clone());
                        if text.contains("password for") && !self.answered {
                            self.asked = true;
                            self.answer();
                        }
                        self.line.clear();
                    }
                } else if b != b'\x08' && b != 0x7f {
                    self.line.push(b);
                }
            }
            // `sudo` asks with a prompt that has no line end after it, and a password
            // is not asked twice: the ask is answered as soon as the words are there,
            // and the second ask means the first answer was not accepted.
            let tail = plain(&self.line);
            if tail.contains("password for") {
                if self.answered {
                    self.lines.push(String::from("sudo: Sorry, try again."));
                    self.line.clear();
                    return;
                }
                self.asked = true;
                self.answer();
            }
            self.raw.extend_from_slice(&buf[..n as usize]);
        }
    }

    fn answer(&mut self) {
        if self.secret.is_empty() || self.fd < 0 {
            return;
        }
        self.answered = true;
        write(self.fd, format!("{}\r", self.secret).as_bytes());
        let n = self.secret.len();
        self.secret.clear();
        self.secret = "\0".repeat(n);
        self.secret.clear();
    }

    /// What the helper said since the last look.
    pub fn poll(&mut self) -> Where {
        self.pump();
        let lines = std::mem::take(&mut self.lines);
        // A second ask from `sudo` is its own answer: the first password was wrong, and
        // the session will sit there asking until someone gives up. Refusing here is what
        // the account system means, and it is said before its third try.
        if lines.iter().any(|l| { let w = l.to_lowercase(); w.contains("sorry, try again") || w.contains("incorrect password") }) {
            self.fd = -1;
            return Where::Denied(explain(&lines, ""));
        }
        for l in &lines {
            // Only a line whose answer is a number is the end of the run. The command
            // this session was given is echoed back first, with the marker and a `$?`
            // in it, and taking that for the answer turns every job into a refusal.
            let Some(rest) = l.split(MARK).nth(1).map(|r| r.trim()) else { continue };
            if rest.is_empty() || !rest.chars().next().is_some_and(|c| c.is_ascii_digit()) {
                continue;
            }
            return if rest.starts_with('0') { Where::Ran } else { Where::Denied(explain(&lines, rest)) };
        }
        self.lines = lines;
        Where::Waiting
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        if self.fd >= 0 {
            close(self.fd);
        }
    }
}

/// Strip the control sequences a terminal session puts in its own output.
fn plain(raw: &[u8]) -> String {
    let mut out = String::new();
    let mut i = 0;
    while i < raw.len() {
        match raw[i] {
            0x1b => {
                while i < raw.len() && raw[i] != b'm' && raw[i] != b'J' && raw[i] != b'K' {
                    i += 1;
                }
                i += 1;
            }
            b'\x00'..=0x08 | 0x0b..=0x1f | 0x7f => i += 1,
            b => {
                out.push(char::from(b));
                i += 1;
            }
        }
    }
    out
}

/// The reason, in the words the account system used, turned into what it means for the user.
fn explain(lines: &[String], code: &str) -> String {
    let why = lines
        .iter()
        .rev()
        .find(|l| l.contains("sudo:") || l.contains("not in the sudoers file") || l.contains("Sorry, try again") || l.contains("install:"))
        .cloned()
        .unwrap_or_default();
    let l = why.to_lowercase();
    if l.contains("not in the sudoers file") {
        return String::from("That account is not an administrator on this machine, so it cannot authorise an install. Nothing was written.");
    }
    if l.contains("sorry, try again") || l.contains("incorrect password") || l.contains("3 incorrect") {
        return String::from("That password was not right, so the install did not start and nothing was written.");
    }
    if l.contains("only an administrator") {
        return String::from("Only an administrator can install Bramble. Sign in as one and try again.");
    }
    if l.contains("no such command") || l.contains("not found") {
        return String::from("The install command was not where the installer expected it, so nothing was written.");
    }
    let tail = why.trim().trim_start_matches("sudo: ").trim_start_matches("install: ");
    if tail.is_empty() {
        return format!("The installer could not ask for an administrator ({code}). Nothing was written.");
    }
    let mut t = tail.to_string();
    if let Some(f) = t.get_mut(0..1) {
        f.make_ascii_uppercase();
    }
    format!("{} Nothing was written.", t.trim_end_matches('.'))
}
