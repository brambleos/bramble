//! The view the window keeps of the engine, and the words it sends to get one.
//!
//! One desktop control verb, `install`, carries everything: the same words the console command
//! takes, the same lines back. The app asks, the engine answers, and the engine decides - a disk
//! the window offers is offered because the engine said so, and a start the window sends is
//! checked again at the moment it arrives.
#![allow(unused)]
use bramble_gui::sys::syscall;

const DESK_CTL: u64 = 1039;
const REPLY_MAX: usize = 1 << 16;

/// Ask the engine something. `Err` is the desktop control plane's own code; the engine's refusals
/// come back as text in an `error` line, which callers read with [`field`].
pub fn ctl(args: &str) -> Result<String, i64> {
    let mut buf = vec![0u8; REPLY_MAX];
    let n = syscall(DESK_CTL, args.as_ptr() as u64, args.len() as u64, buf.as_mut_ptr() as u64, buf.len() as u64);
    if n < 0 {
        return Err(n);
    }
    let n = (n as usize).min(buf.len());
    buf.truncate(n);
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

/// The first line whose tag is `key`, without the tag.
pub fn field(text: &str, key: &str) -> String {
    text.lines().find_map(|l| l.strip_prefix(key).and_then(|r| r.strip_prefix('\t'))).unwrap_or("").to_string()
}

pub fn num(text: &str, key: &str) -> u64 {
    field(text, key).parse().unwrap_or(0)
}

/// A code from the control plane in plain words. The engine's own sentences arrive as text, so this
/// is only for the case where the call did not reach it at all.
pub fn reason(code: i64) -> String {
    match code {
        -14 => String::from("The desktop did not answer. Bramble is still starting up; try again in a moment."),
        _ => format!("The desktop would not answer the installer (code {}).", -code),
    }
}

/// What the engine says is on a disk now, turned into the words the confirmation sheet uses. The
/// engine's own text is kept for the detail line; this only works out the headline.
#[derive(PartialEq, Clone, Copy)]
pub enum On {
    Empty,
    Bramble,
    Windows,
    Linux,
    Other,
}

pub fn on_text(was: &str) -> On {
    let l = was.to_lowercase();
    if l.contains("bramble") {
        On::Bramble
    } else if l.contains("microsoft") {
        On::Windows
    } else if l.contains("linux") || l.contains("ext4") || l.contains("swap") {
        On::Linux
    } else if l.contains("nothing on it") || l == "-" || l.is_empty() {
        On::Empty
    } else {
        On::Other
    }
}

/// One row of `install list`. The columns are fixed width, the same text the console prints, and
/// the whole row is kept as it came so the failure pane can repeat the engine's words exactly.
#[derive(Clone, Default)]
pub struct Row {
    pub id: u32,
    pub name: String,
    pub kind: String,
    pub size: String,
    pub bytes: u64,
    pub model: String,
    pub now: String,
    pub can: String,
    pub line: String,
}

impl Row {
    pub fn open(&self) -> bool {
        self.can == "go here"
    }

    /// "Disk 0" from the engine's own name, so the number in the window is the number in `install
    /// list` and in any report about the machine.
    pub fn slot(&self) -> String {
        match self.name.strip_prefix("disk") {
            Some(n) => format!("Disk {n}"),
            None => self.name.clone(),
        }
    }

    /// Where the disk is, in the words a user expects on this machine. Only the kinds
    /// the engine names are given a place of their own; anything else is called by the
    /// name the kernel gave it, which is the same name the list shows under the icon.
    pub fn where_(&self) -> String {
        match self.kind.as_str() {
            "eMMC" => String::from("the socket on the board"),
            "SATA" => String::from("a SATA bay"),
            "USB" => String::from("a USB disk"),
            _ if !self.name.is_empty() => self.name.clone(),
            _ => String::from("that disk"),
        }
    }

    /// The disk's name for a person: the place it is, not the name the kernel gave it.
    /// A user does not know what `sda` is and what `emmc` means, and they do not need
    /// to: the kind says where the disk is, and that is the name the pane carries.
    pub fn person_name(&self) -> String {
        match self.kind.as_str() {
            "SATA" => String::from("Internal disk"),
            "eMMC" => String::from("Internal flash storage"),
            "USB" => String::from("USB stick"),
            _ if !self.name.is_empty() => self.slot(),
            _ => String::from("the disk"),
        }
    }
}

/// The engine's model field is a fixed-width field, and it arrives padded: the padding
/// is question marks where the drive did not report a character, and tildes where the
/// engine's own clip filled out the width. None of that belongs in a pane, and neither
/// do characters that are not printable.
fn tidy_model(s: &str) -> String {
    let mut out: String = s.chars().filter(|c| c.is_ascii_graphic() || *c == ' ').collect();
    out = out.split_whitespace().collect::<Vec<_>>().join(" ");
    while out.ends_with('?') || out.ends_with('~') || out.ends_with(' ') {
        out.pop();
    }
    out.trim().to_string()
}

/// `install list`, including the `boot` footnote that names the disk this machine started from. The
/// footnote is shown as a caption and is never a choice.
#[derive(Default)]
pub struct List {
    pub rows: Vec<Row>,
    pub boot: String,
    pub err: String,
}

pub fn parse_list(text: &str) -> List {
    let mut l = List::default();
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        // A line that is not the header, not a row and not the engine's error is prose the engine
        // added below the table; the pane with no rows to show has to say something, and this is it.
        if !line.starts_with("ID ") && line.len() > 20 && !line.chars().next().is_some_and(|c| c.is_ascii_digit()) && !line.contains("  ") {
            l.err = line.trim().to_string();
            continue;
        }
        if line.starts_with("ID ") || line.starts_with("disk\t") {
            continue;
        }
        if let Some(rest) = line.strip_prefix("boot ") {
            l.boot = rest.trim().to_string();
            continue;
        }
        if let Some(e) = line.strip_prefix("error\t") {
            l.err = e.to_string();
            continue;
        }
        // The table is fixed width and each field is clipped to its column by the engine, so the
        // columns are cut at the offsets it formats to. Splitting on runs of spaces would break on a
        // model name with two spaces in it, and shortening the row would break on a full one.
        let Some(row) = cut_row(line) else { continue };
        l.rows.push(row);
    }
    l
}

/// The columns of one `install list` row, at the offsets the engine prints them at: ID 4 wide, NAME
/// 7, KIND 5, SIZE 9 right-aligned after two spaces, MODEL 20, ON IT NOW 26, and what an install can
/// do with the disk taking the rest of the line.
pub fn cut_row(line: &str) -> Option<Row> {
    let at: [(usize, usize); 6] = [(0, 4), (5, 12), (13, 18), (19, 28), (30, 50), (51, 77)];
    if line.len() <= at[5].1 {
        return None;
    }
    let cut = |i: usize| line[at[i].0..at[i].1].trim().to_string();
    let id = cut(0).parse::<u32>().ok()?;
    let size = cut(3);
    Some(Row {
        id,
        name: cut(1),
        kind: cut(2),
        size: size.clone(),
        bytes: bytes_of(&size),
        model: tidy_model(&cut(4)),
        now: cut(5),
        can: line[at[5].1 + 1..].trim().to_string(),
        line: line.to_string(),
        ..Default::default()
    })
}

/// `122.0 GB` and friends, as a count, for the one place a size is compared rather than shown.
pub fn bytes_of(text: &str) -> u64 {
    let t = text.trim().to_lowercase();
    let (number, mult) = match t.chars().rev().find(|c| c.is_ascii_digit() || *c == '.') {
        Some(_) => match t.chars().position(|c| !(c.is_ascii_digit() || c == '.')) {
            Some(at) => (t[..at].trim(), t[at..].trim().to_string()),
            None => (t.as_str(), String::new()),
        },
        None => return 0,
    };
    let value: f64 = number.parse().unwrap_or(0.0);
    let scale: f64 = match mult.as_str() {
        "b" => 1.0,
        "kb" | "k" => 1e3,
        "mb" | "m" => 1e6,
        "gb" | "g" => 1e9,
        "tb" | "t" => 1e12,
        _ => 1.0,
    };
    (value * scale) as u64
}

/// The confirmation for one disk, from `install plan ID`. The token in it is the confirmation the
/// engine wants back, unchanged; the rest is what the erase sheet is made of.
#[derive(Default, Clone)]
pub struct Plan {
    pub id: u32,
    pub name: String,
    pub model: String,
    pub kind: String,
    pub size: u64,
    pub erase: String,
    pub was: String,
    pub writes: String,
    pub token: String,
    pub error: String,
    /// The volumes the engine said it will eject before it erases, one per line. A disk whose old
    /// volumes are mounted is no longer refused; it is ejected.
    pub eject: String,
}

pub fn parse_plan(id: u32, text: &str) -> Plan {
    Plan {
        id,
        name: field(text, "name"),
        model: field(text, "model"),
        kind: field(text, "kind"),
        size: num(text, "size"),
        erase: field(text, "erase"),
        was: field(text, "was"),
        writes: field(text, "writes"),
        token: field(text, "token"),
        error: field(text, "error"),
        eject: text.lines().filter_map(|l| l.strip_prefix("eject\t")).collect::<Vec<_>>().join(", "),
    }
}

/// `install status`. The bar is built from `done` and `total` and nothing else; the estimate is the
/// engine's, and is only shown once the engine calls it stable.
#[derive(Default, Clone)]
pub struct Status {
    pub running: bool,
    pub phase: String,
    pub step: String,
    pub flight: u64,
    pub queued: u64,
    pub done: u64,
    pub total: u64,
    pub eta: u64,
    pub stable: bool,
    pub can_cancel: bool,
    pub target: String,
    pub err: String,
    pub ended: String,
    pub done_msg: String,
    pub pass: u64,
    pub since: u64,
}

pub fn parse_status(text: &str) -> Status {
    let mut s = Status {
        running: field(text, "ended").is_empty() && field(text, "done_msg").is_empty() && field(text, "phase") != "ready" && !field(text, "phase").is_empty(),
        phase: field(text, "phase"),
        step: field(text, "step"),
        flight: num(text, "flight"),
        queued: num(text, "queued"),
        done: num(text, "done"),
        total: num(text, "total"),
        eta: num(text, "eta"),
        stable: field(text, "stable") == "1",
        can_cancel: field(text, "cancel") == "1",
        target: field(text, "target"),
        err: field(text, "err"),
        ended: field(text, "ended"),
        done_msg: field(text, "done_msg"),
        pass: num(text, "pass"),
        since: num(text, "since"),
    };
    if s.phase == "done" {
        s.running = false;
    }
    s
}

impl Status {
    /// 0..=1000 of the phase in hand. A phase with nothing measured yet shows an empty bar rather
    /// than a guess.
    pub fn millis(&self) -> u32 {
        if self.total == 0 {
            return 0;
        }
        ((self.done.min(self.total) as u128 * 1000 / self.total as u128) as u32).min(1000)
    }

    /// The share of the whole job the engine says is behind us, from the weights `install` prints in
    /// its own progress text. `done` and `total` are per phase, so a phase that weighs little moves
    /// the bar little, which is the truth about how much of the job is left.
    pub fn job_millis(&self, weights: &[(u64, &str)]) -> u32 {
        if weights.is_empty() {
            return self.millis();
        }
        let sum: u64 = weights.iter().map(|(w, _)| *w).sum::<u64>().max(1);
        let mut before = 0u64;
        let mut mine = 0u64;
        for (w, ph) in weights {
            if *ph == self.phase {
                mine = *w;
                break;
            }
            before += w;
        }
        let inside = u64::from(self.millis()) * mine / 1000;
        (((before + inside) as u128 * 1000 / sum as u128) as u32).clamp(0, 1000)
    }

    /// "About 3 minutes remaining", from the engine's own seconds, once the engine has seen enough
    /// of the disk to hold to a guess.
    pub fn remaining(&self) -> Option<String> {
        if !self.stable {
            return None;
        }
        if self.eta == 0 {
            return Some(String::from("Almost done"));
        }
        let mins = (self.eta + 30) / 60;
        Some(match mins {
            0..=30 => String::from("Less than a minute remaining"),
            1 => String::from("About a minute remaining"),
            n => format!("About {n} minutes remaining"),
        })
    }
}

/// Who the desktop thinks the caller is, and whether that account may install.
#[derive(Default, Clone)]
pub struct Account {
    pub name: String,
    pub uid: u64,
    pub admin: bool,
}

pub fn whoami() -> Account {
    match ctl("whoami") {
        Ok(t) => Account { name: field(&t, "name"), uid: num(&t, "uid"), admin: field(&t, "admin") == "1" },
        Err(_) => Account::default(),
    }
}

/// Sizes as a disk label says them: decimal, which is what `install list` prints too.
pub fn human(bytes: u64) -> String {
    const K: f64 = 1000.0;
    let v = bytes as f64;
    if v >= K * K * K * K {
        format!("{:.1} TB", v / (K * K * K * K))
    } else if v >= K * K * K {
        format!("{:.0} GB", v / (K * K * K))
    } else if v >= K * K {
        format!("{:.0} MB", v / (K * K))
    } else {
        format!("{bytes} bytes")
    }
}
