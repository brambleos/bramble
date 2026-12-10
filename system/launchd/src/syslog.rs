use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;

use launchd::{ROTATED, SYSTEM_LOG, clock};

const ROTATE_AT: u64 = 512 << 10;
const BUFFER_MAX: usize = 16 << 10;

pub struct SystemLog {
    file: Option<File>,
    size: u64,
    host: String,
    buffer: Vec<u8>,
    now: i64,
}

impl SystemLog {
    pub fn open() -> SystemLog {
        let host = fs::read_to_string("/etc/hostname").ok().map(|h| h.trim().to_string()).filter(|h| !h.is_empty()).unwrap_or_else(|| String::from("bramble"));
        let mut log = SystemLog { file: None, size: 0, host, buffer: Vec::new(), now: clock::now() };
        log.reopen();
        log
    }

    fn reopen(&mut self) {
        self.file = OpenOptions::new().append(true).create(true).mode(0o644).open(SYSTEM_LOG).ok();
        self.size = self.file.as_ref().and_then(|f| f.metadata().ok()).map_or(0, |m| m.len());
    }

    pub fn set_time(&mut self, now: i64) {
        self.now = now;
    }

    pub fn now(&self) -> i64 {
        self.now
    }

    pub fn line(&mut self, tag: &str, pid: i32, text: &str) {
        let tag: String = tag.chars().filter(|c| !c.is_control()).take(64).collect();
        let text: String = text.chars().map(|c| if c.is_control() && c != '\t' { ' ' } else { c }).collect();
        let who = if pid > 0 || tag == "kernel" { format!("{tag}[{pid}]") } else { tag };
        let line = format!("{} {} {who}: {text}\n", clock::stamp(self.now), self.host);
        self.buffer.extend_from_slice(line.as_bytes());
        if self.buffer.len() >= BUFFER_MAX {
            self.flush();
        }
    }

    pub fn flush(&mut self) {
        if self.buffer.is_empty() {
            return;
        }
        if self.file.is_none() {
            self.reopen();
        }
        let data = std::mem::take(&mut self.buffer);
        match self.file.as_mut().map(|f| f.write_all(&data)) {
            Some(Ok(())) => self.size += data.len() as u64,
            _ => {
                self.file = None;
                return;
            }
        }
        if self.size >= ROTATE_AT {
            self.rotate();
        }
    }

    fn rotate(&mut self) {
        self.file = None;
        let _ = fs::remove_file(format!("{SYSTEM_LOG}.{}", ROTATED - 1));
        for n in (0..ROTATED - 1).rev() {
            let _ = fs::rename(format!("{SYSTEM_LOG}.{n}"), format!("{SYSTEM_LOG}.{}", n + 1));
        }
        let _ = fs::rename(SYSTEM_LOG, format!("{SYSTEM_LOG}.0"));
        self.reopen();
        let host = self.host.clone();
        let note = format!("{} {host} launchd: turned over the log; the previous one is {SYSTEM_LOG}.0\n", clock::stamp(clock::now()));
        if let Some(f) = self.file.as_mut()
            && f.write_all(note.as_bytes()).is_ok()
        {
            self.size += note.len() as u64;
        }
    }
}

pub fn parse(message: &[u8], now: i64) -> (String, i32, String) {
    let text = String::from_utf8_lossy(message);
    let mut rest = text.trim_end_matches(['\n', '\r', '\0']);
    if let Some(r) = rest.strip_prefix('<')
        && let Some(end) = r.find('>')
        && r[..end].bytes().all(|b| b.is_ascii_digit())
    {
        rest = &r[end + 1..];
    }
    if rest.len() >= 16 && clock::parse_stamp(rest, now).is_some() && rest.as_bytes()[15] == b' ' {
        rest = &rest[16..];
    }
    let Some(colon) = rest.find(": ") else { return (String::from("syslog"), 0, rest.to_string()) };
    let head = &rest[..colon];
    let body = rest[colon + 2..].to_string();
    if head.contains(' ') && !head.ends_with(']') {
        return (String::from("syslog"), 0, rest.to_string());
    }
    if let Some(open) = head.rfind('[')
        && head.ends_with(']')
        && let Ok(pid) = head[open + 1..head.len() - 1].parse()
    {
        return (head[..open].to_string(), pid, body);
    }
    let tag = if head.is_empty() { String::from("syslog") } else { head.to_string() };
    (tag, 0, body)
}
