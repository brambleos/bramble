//! What the app asks the kernel, and the answers as it reads them.
//!
//! `files` says what is on the machine, `install` what an erase would do. The kernel decides: what
//! the window offers is checked again when it is asked for.

use bramble_gui::sys::syscall;

const DESK_CTL: u64 = 1039;
const REPLY_MAX: usize = 1 << 16;

fn ask(request: &str) -> String {
    let mut buf = vec![0u8; REPLY_MAX];
    let n = syscall(DESK_CTL, request.as_ptr() as u64, request.len() as u64, buf.as_mut_ptr() as u64, buf.len() as u64);
    if n < 0 {
        return format!("error\tthe system did not answer (code {})", -n);
    }
    buf.truncate(n as usize);
    String::from_utf8_lossy(&buf).into_owned()
}

/// The rest of the first line that starts with `key` and a tab.
fn field(text: &str, key: &str) -> String {
    text.lines().find_map(|l| l.strip_prefix(key)?.strip_prefix('\t')).unwrap_or("").to_string()
}

/// `ok`, or the kernel's reason, as a sentence.
fn outcome(text: &str) -> Result<String, String> {
    let line = text.lines().next().unwrap_or("");
    match line.split_once('\t') {
        Some(("ok", m)) => Ok(m.to_string()),
        Some(("error" | "err", m)) => Err(m.to_string()),
        _ => Err(String::from(if line.is_empty() { "the system did not answer" } else { line })),
    }
}

#[derive(Clone, Default, PartialEq)]
pub struct Disk {
    pub id: u32,
    pub name: String,
    pub model: String,
    pub removable: bool,
    pub system: bool,
    pub block_size: u64,
    pub blocks: u64,
    pub read_only: bool,
}

impl Disk {
    pub fn bytes(&self) -> u64 {
        self.block_size * self.blocks
    }

    pub fn title(&self) -> &str {
        if self.model.is_empty() { &self.name } else { &self.model }
    }

    pub fn external(&self) -> bool {
        self.removable && !self.system
    }
}

#[derive(Clone, Default, PartialEq)]
pub struct Volume {
    pub path: String,
    pub name: String,
    pub kind: String,
    /// The name of the disk it is on.
    pub device: String,
    pub total: u64,
    pub free: u64,
    pub read_only: bool,
    pub system: bool,
    /// A check that is running, or what is wrong. Empty when all is well.
    pub health: String,
    /// What the last check found.
    pub checked: String,
}

impl Volume {
    pub fn checking(&self) -> bool {
        self.health.starts_with("checking")
    }
}

/// Every disk and every mounted volume.
pub fn list() -> (Vec<Disk>, Vec<Volume>) {
    let disks = ask("files disks")
        .lines()
        .filter_map(|l| {
            let c: Vec<&str> = l.split('\t').collect();
            (c.len() >= 8).then(|| Disk {
                id: c[0].parse().unwrap_or(0),
                name: c[1].to_string(),
                model: c[2].trim().to_string(),
                removable: c[3] == "1",
                system: c[4] == "1",
                block_size: c[5].parse().unwrap_or(0),
                blocks: c[6].parse().unwrap_or(0),
                read_only: c[7] == "1",
            })
        })
        .collect();
    let volumes = ask("files volumes")
        .lines()
        .filter_map(|l| {
            let c: Vec<&str> = l.split('\t').collect();
            (c.len() >= 11).then(|| Volume {
                path: c[0].to_string(),
                name: c[1].to_string(),
                kind: c[2].to_string(),
                device: c[4].to_string(),
                total: c[5].parse().unwrap_or(0),
                free: c[6].parse().unwrap_or(0),
                read_only: c[7] == "1",
                system: c[8] == "1",
                health: c[9].to_string(),
                checked: c[10].to_string(),
            })
        })
        .collect();
    (disks, volumes)
}

/// Check a volume. `Ok("checking")` when the check goes on in the background, else its result.
pub fn first_aid(path: &str) -> Result<String, String> {
    outcome(&ask(&format!("files firstaid {path}")))
}

/// Unmount every volume of the disk the volume at `path` is on.
pub fn eject(path: &str) -> Result<String, String> {
    outcome(&ask(&format!("files eject {path}"))).map_err(|e| match e.as_str() {
        "Busy" => String::from("it is in use"),
        "NotFound" => String::from("it is no longer there"),
        "Io" => String::from("what it still had to save could not be written"),
        "Permission" => String::from("this account may not do that"),
        _ => e,
    })
}

/// Mount the volumes of a disk.
pub fn attach(disk: u32) -> Result<String, String> {
    outcome(&ask(&format!("files attach {disk}")))
}

/// What an erase of one disk would do, and the confirmation it has to be started with.
#[derive(Clone, Default)]
pub struct Plan {
    pub was: String,
    pub token: String,
    /// Why this disk cannot be erased.
    pub refused: String,
}

pub fn plan(disk: u32, label: &str) -> Plan {
    let t = ask(&format!("install eraseplan {disk} fat32 {label}"));
    Plan { was: field(&t, "was"), token: field(&t, "token"), refused: field(&t, "error") }
}

/// Start an erase, for an account that may.
pub fn erase(disk: u32, token: &str, label: &str) -> Result<String, String> {
    outcome(&ask(&format!("install erase {disk} {token} fat32 {label}")))
}

pub fn cancel() {
    ask("install cancel");
}

/// How far a job has got.
#[derive(Clone, Default, PartialEq)]
pub struct Status {
    /// "erase" or "install" while one is running.
    pub job: String,
    pub target: String,
    pub phase: String,
    pub done: u64,
    pub total: u64,
    pub can_cancel: bool,
    /// The end of the last one, once it has ended.
    pub end: Option<Result<String, String>>,
}

/// `None` on a machine that has no erase.
pub fn status() -> Option<Status> {
    let t = ask("install status");
    if field(&t, "phase").is_empty() {
        return None;
    }
    let num = |k| field(&t, k).parse().unwrap_or(0);
    let (ok, bad) = (field(&t, "done_msg"), field(&t, "ended"));
    Some(Status {
        job: field(&t, "job"),
        target: field(&t, "target"),
        phase: field(&t, "phase"),
        done: num("done"),
        total: num("total"),
        can_cancel: field(&t, "cancel") == "1",
        end: if !bad.is_empty() { Some(Err(bad)) } else { (!ok.is_empty()).then_some(Ok(ok)) },
    })
}

/// Whether the account running the app is an administrator.
pub fn admin() -> bool {
    field(&ask("whoami"), "admin") == "1"
}
