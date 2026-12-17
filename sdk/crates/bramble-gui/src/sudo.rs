//! Asking for an administrator's password, for an app whose own account may not do what it offers.
//!
//! The rule about who may do a thing lives in the kernel and the app does not re-enact it. The way
//! to satisfy it without signing out is the one Packages uses: run the command as the administrator
//! through `sudo`, in a terminal session the kernel owns, and give the password to the prompt when
//! `sudo` asks for it. The password goes into that session and nowhere else, its bytes are wiped
//! once it has been given, and if `sudo` says no the command never ran.

use crate::sys::{close, read, syscall, write};
use crate::window::{CMD, Key};
use std::{
    format,
    string::{String, ToString},
    vec::Vec,
};

const TERM_SHELL: u64 = 1036;
#[cfg(target_arch = "aarch64")]
const SYS_FCNTL: u64 = 25;
#[cfg(target_arch = "x86_64")]
const SYS_FCNTL: u64 = 72;
const F_SETFL: u64 = 4;
const O_NONBLOCK: u64 = 0o4000;
/// What the session prints after the command, with the command's exit code: the end of the run.
const MARK: &str = "bramble-sudo-finished";
const SECRET_MAX: usize = 128;

/// A password being typed. It never moves in memory while it is typed, so wiping it leaves no copy.
pub struct Field {
    text: String,
}

impl Default for Field {
    fn default() -> Self {
        Self::new()
    }
}

impl Field {
    pub fn new() -> Field {
        Field { text: String::with_capacity(SECRET_MAX) }
    }

    pub fn clear(&mut self) {
        wipe(&mut self.text);
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn ready(&self) -> bool {
        !self.text.is_empty()
    }

    /// True when the key went into the field.
    pub fn key(&mut self, k: Key, mods: u32) -> bool {
        match k {
            Key::Char(c) if mods & CMD == 0 && !c.is_control() && self.text.len() + c.len_utf8() <= SECRET_MAX => {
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

impl Drop for Field {
    fn drop(&mut self) {
        self.clear();
    }
}

fn wipe(s: &mut String) {
    for b in unsafe { s.as_bytes_mut() } {
        unsafe { core::ptr::write_volatile(b, 0) };
    }
    s.clear();
}

/// How far the command has got.
pub enum Where {
    Waiting,
    /// It ran and came back without an error.
    Ran,
    /// It did not run, or it refused; the reason is for the user.
    Denied(String),
}

/// One command run through `sudo`.
pub struct Job {
    fd: i32,
    /// What is being asked for, as a noun in a sentence: "install", "erase".
    act: &'static str,
    secret: String,
    answered: bool,
    lines: Vec<String>,
    line: Vec<u8>,
}

impl Job {
    /// Run `command`, which starts with `sudo`, and answer its prompt with `password`.
    pub fn start(act: &'static str, command: &str, password: &str) -> Job {
        let mut secret = String::with_capacity(password.len());
        secret.push_str(password);
        // The size Packages asks for; a smaller session is refused.
        let fd = syscall(TERM_SHELL, 120, 40, "".as_ptr() as u64, 0) as i32;
        let mut job = Job { fd, act, secret, answered: false, lines: Vec::new(), line: Vec::new() };
        if fd >= 0 {
            syscall(SYS_FCNTL, fd as u64, F_SETFL, O_NONBLOCK, 0);
            if write(fd, format!("{command}; echo {MARK} $?\r").as_bytes()) <= 0 {
                job.hang_up();
            }
        }
        job
    }

    fn hang_up(&mut self) {
        if self.fd >= 0 {
            close(self.fd);
            self.fd = -1;
        }
        wipe(&mut self.secret);
    }

    /// Give the password to a prompt that has just appeared. A second prompt means that the first
    /// answer was wrong, and `false` is the answer to it.
    fn answer(&mut self) -> bool {
        if self.answered {
            return false;
        }
        self.answered = true;
        write(self.fd, self.secret.as_bytes());
        write(self.fd, b"\r");
        wipe(&mut self.secret);
        true
    }

    /// Read what the session has said. Never waits.
    pub fn poll(&mut self) -> Where {
        if self.fd < 0 {
            return Where::Denied(String::from("This app could not ask for an administrator. Nothing was changed."));
        }
        let mut buf = [0u8; 2048];
        loop {
            let n = read(self.fd, &mut buf);
            if n <= 0 {
                break;
            }
            for &b in &buf[..n as usize] {
                match b {
                    b'\n' | b'\r' => {
                        if !self.line.is_empty() {
                            let l = plain(&self.line);
                            self.lines.push(l);
                            self.line.clear();
                        }
                    }
                    0x08 | 0x7f => {}
                    b => self.line.push(b),
                }
            }
            // The prompt has no line end after it.
            if plain(&self.line).contains("password for") {
                self.line.clear();
                if !self.answer() {
                    return self.deny("sorry, try again");
                }
            }
        }
        if let Some(l) = self.lines.iter().find(|l| refused(l)).cloned() {
            return self.deny(&l);
        }
        // The session echoes the command first, with the mark and a `$?` in it; only a mark with a
        // number after it is the end.
        let code = self.lines.iter().find_map(|l| l.split(MARK).nth(1)?.trim().parse::<i32>().ok());
        match code {
            None => Where::Waiting,
            Some(0) => {
                self.hang_up();
                Where::Ran
            }
            Some(_) => {
                let why = self.lines.iter().rev().find(|l| l.starts_with("sudo:") || l.starts_with("install:")).cloned().unwrap_or_default();
                self.deny(&why)
            }
        }
    }

    fn deny(&mut self, why: &str) -> Where {
        self.hang_up();
        let act = self.act;
        let l = why.to_lowercase();
        Where::Denied(if l.contains("not in the sudoers file") {
            format!("This account may not ask for an administrator's rights, so the {act} did not start. Nothing was changed.")
        } else if refused(&l) {
            format!("That password was not right, so the {act} did not start. Nothing was changed.")
        } else {
            let tail = why.trim_start_matches("sudo: ").trim_start_matches("install: ").trim().trim_end_matches('.');
            let mut c = tail.chars();
            match c.next() {
                Some(first) => format!("{}{}. Nothing was changed.", first.to_uppercase(), c.as_str()),
                None => format!("The {act} did not start. Nothing was changed."),
            }
        })
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        self.hang_up();
    }
}

fn refused(line: &str) -> bool {
    let l = line.to_lowercase();
    l.contains("sorry, try again") || l.contains("incorrect password")
}

/// A line without the control sequences a terminal session puts in its output.
fn plain(raw: &[u8]) -> String {
    let text = String::from_utf8_lossy(raw);
    let mut out = String::new();
    let mut it = text.chars();
    while let Some(c) = it.next() {
        if c == '\u{1b}' {
            // ESC [ ... letter
            if it.next() == Some('[') {
                for e in it.by_ref() {
                    if e.is_ascii_alphabetic() {
                        break;
                    }
                }
            }
        } else if !c.is_control() {
            out.push(c);
        }
    }
    out.trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_loses_its_colours() {
        assert_eq!(plain(b"\x1b[1;32mroot\x1b[0m done"), "root done");
        assert_eq!(plain("caf\u{e9}".as_bytes()), "caf\u{e9}");
    }

    #[test]
    fn a_field_takes_text_and_gives_it_up() {
        let mut f = Field::new();
        assert!(f.key(Key::Char('a'), 0));
        assert!(!f.key(Key::Char('q'), CMD));
        assert!(f.key(Key::Char('b'), 0) && f.key(Key::Back, 0));
        assert_eq!(f.text(), "a");
        let at = f.text.as_ptr();
        f.clear();
        assert!(!f.ready());
        assert_eq!(unsafe { *at }, 0);
    }
}
