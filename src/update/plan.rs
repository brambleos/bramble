use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use crate::ed25519;

pub const FORMAT: &str = "bramble-system 1";
pub const STATE_FORMAT: &str = "bramble-update 1";
pub const MARKER_FORMAT: &str = "bramble-release 1";
pub const MARKER: &str = "bramble-release";
pub const CONFIG: &str = "config.txt";
pub const TRYBOOT: &str = "tryboot.txt";
pub const STATE: &str = "bramble-update.txt";
#[cfg_attr(not(feature = "wyse"), allow(dead_code))]
pub const WYSE: &str = "wyse";
#[cfg_attr(not(feature = "wyse"), allow(dead_code))]
pub const RECORD: &str = "bramble-boot.txt";
#[cfg_attr(not(feature = "wyse"), allow(dead_code))]
pub const RECORD_MAX: usize = 4096;
#[cfg_attr(not(feature = "wyse"), allow(dead_code))]
pub const WYSE_KERNEL: &str = "bramble-wyse.img";
#[cfg_attr(not(feature = "wyse"), allow(dead_code))]
pub const WYSE_CPIO: &str = "bramble-firmware.cpio";
#[cfg_attr(not(feature = "wyse"), allow(dead_code))]
pub const SLOT_DIRS: [&str; 2] = ["bramble-a", "bramble-b"];
pub const PART: &str = ".part";
pub const BOARDS: [&str; 3] = ["pi3", "pi4", "pi5"];
pub const INDEX_MAX: usize = 64 << 10;
pub const CONFIG_MAX: usize = 64 << 10;
pub const KERNEL_MAX: u64 = 64 << 20;
pub const INITRAMFS_MAX: u64 = 256 << 20;
const FACTORY_CPIO: &str = "bramble-firmware.cpio";
const INITRD_ADDR: &str = "0x20000000";
const NOTES_MAX: usize = 200;
const FORBIDDEN: [&str; 5] = ["os_prefix", "ramfsfile", "ramfsaddr", "auto_initramfs", "include"];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Role {
    Kernel,
    Initramfs,
    /// The wyse firmware cpio; the record writes it as `cpio`.
    Cpio,
}

impl Role {
    pub fn word(self) -> &'static str {
        match self {
            Role::Kernel => "kernel",
            Role::Initramfs => "initramfs",
            Role::Cpio => "cpio",
        }
    }

    pub fn max(self) -> u64 {
        match self {
            Role::Kernel => KERNEL_MAX,
            Role::Initramfs | Role::Cpio => INITRAMFS_MAX,
        }
    }
}

#[derive(Clone, PartialEq, Debug)]
pub struct File {
    pub role: Role,
    pub size: u64,
    pub digest: [u8; 64],
    pub path: String,
}

#[derive(Clone, PartialEq, Debug)]
pub struct Release {
    pub board: String,
    pub serial: u64,
    pub version: String,
    pub files: Vec<File>,
    pub notes: String,
}

impl Release {
    pub fn total(&self) -> u64 {
        self.files.iter().map(|f| f.size).sum()
    }
}

pub fn hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

pub fn version_parts(v: &str) -> Option<Vec<u32>> {
    let parts: Option<Vec<u32>> = v.split('.').map(|p| if p.is_empty() || p.len() > 9 || !p.bytes().all(|b| b.is_ascii_digit()) { None } else { p.parse().ok() }).collect();
    parts.filter(|p| !p.is_empty() && p.len() <= 4)
}

pub fn newer(a: &str, b: &str) -> bool {
    match (version_parts(a), version_parts(b)) {
        (Some(mut x), Some(mut y)) => {
            let n = x.len().max(y.len());
            x.resize(n, 0);
            y.resize(n, 0);
            x > y
        }
        (Some(_), None) => true,
        _ => false,
    }
}

fn good_file_name(n: &str) -> bool {
    !n.is_empty() && n.len() <= 64 && !n.starts_with('.') && n.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-' || b == b'_')
}

pub fn parse_index(text: &str, board: &str) -> Result<Release, String> {
    let mut lines = text.lines();
    if lines.next() != Some(FORMAT) {
        return Err(String::from("the system index is not in a format this Bramble understands"));
    }
    let (mut got_board, mut serial, mut version, mut notes) = (None, None, None, None);
    let mut files: Vec<File> = Vec::new();
    for line in lines {
        if line.is_empty() {
            continue;
        }
        let (key, rest) = line.split_once(' ').unwrap_or((line, ""));
        let twice = |what: &str| format!("the system index names its {what} twice");
        match key {
            "board" => {
                if got_board.replace(rest.to_string()).is_some() {
                    return Err(twice("board"));
                }
            }
            "serial" => {
                let n = rest.parse::<u64>().ok().filter(|&n| n > 0).ok_or("the system index has a bad serial number")?;
                if serial.replace(n).is_some() {
                    return Err(twice("serial number"));
                }
            }
            "version" => {
                if version_parts(rest).is_none() {
                    return Err(format!("the system index has a bad version: {rest}"));
                }
                if version.replace(rest.to_string()).is_some() {
                    return Err(twice("version"));
                }
            }
            "notes" => {
                if rest.chars().count() > NOTES_MAX || rest.chars().any(|c| c.is_control()) {
                    return Err(String::from("the system index notes are too long"));
                }
                if notes.replace(rest.to_string()).is_some() {
                    return Err(twice("notes"));
                }
            }
            "file" => {
                let f: Vec<&str> = rest.split(' ').collect();
                let [role, size, digest, path] = f.as_slice() else {
                    return Err(format!("the system index has a broken file line: {line}"));
                };
                let role = match *role {
                    "kernel" => Role::Kernel,
                    "initramfs" => Role::Initramfs,
                    "cpio" => Role::Cpio,
                    _ => return Err(format!("the system index lists a file this Bramble does not know: {role}")),
                };
                let size = size.parse::<u64>().ok().filter(|&n| n > 0 && n <= role.max()).ok_or_else(|| format!("the {} has a bad size", role.word()))?;
                let digest = ed25519::from_hex::<64>(digest).ok_or_else(|| format!("the {} has a bad checksum", role.word()))?;
                if files.iter().any(|x| x.role == role) {
                    return Err(format!("the system index lists the {} twice", role.word()));
                }
                files.push(File { role, size, digest, path: path.to_string() });
            }
            _ => return Err(format!("the system index has a line it does not understand: {line}")),
        }
    }
    let got_board = got_board.ok_or("the system index names no board")?;
    if got_board != board {
        return Err(format!("the system index is for {got_board}, not {board}"));
    }
    let serial = serial.ok_or("the system index has no serial number")?;
    let version = version.ok_or("the system index has no version")?;
    // The wyse archive that boots beside the kernel is a cpio, not an
    // initramfs; the pi boards keep the older name.
    let need = if board == WYSE { [Role::Kernel, Role::Cpio] } else { [Role::Kernel, Role::Initramfs] };
    for role in need {
        if !files.iter().any(|f| f.role == role) {
            return Err(format!("the system index has no {}", role.word()));
        }
    }
    for f in &files {
        let name = f.path.strip_prefix("system/").and_then(|p| p.strip_prefix(got_board.as_str())).and_then(|p| p.strip_prefix('/')).and_then(|p| p.strip_prefix(version.as_str())).and_then(|p| p.strip_prefix('/'));
        if !name.is_some_and(good_file_name) {
            return Err(format!("the download path {} is not allowed", f.path));
        }
    }
    files.sort_by_key(|f| matches!(f.role, Role::Initramfs | Role::Cpio));
    Ok(Release { board: got_board, serial, version, files, notes: notes.unwrap_or_default() })
}

pub fn verify_index(index: &[u8], sig: &[u8], key: &[u8; 32], board: &str) -> Result<Release, String> {
    if index.len() > INDEX_MAX {
        return Err(String::from("the system index is too large"));
    }
    let sig = core::str::from_utf8(sig).ok().and_then(ed25519::from_hex::<64>).ok_or("the system index signature is unreadable")?;
    if !ed25519::verify(key, index, &sig) {
        return Err(String::from("the system index signature does not match the repository key; nothing was changed"));
    }
    let text = core::str::from_utf8(index).map_err(|_| String::from("the system index is not text"))?;
    parse_index(text, board)
}

pub fn check_file(f: &File, size: u64, digest: &[u8; 64]) -> Result<(), String> {
    if size != f.size {
        return Err(format!("the {} is {size} bytes, not the {} the signed index says; nothing was changed", f.role.word(), f.size));
    }
    if digest != &f.digest {
        return Err(format!("the {} does not match the signed checksum; nothing was changed", f.role.word()));
    }
    Ok(())
}

/// The value the UEFI loader stores in the handoff's trial word when the
/// start is not a trial; matches the loader's own constant.
#[cfg_attr(not(feature = "wyse"), allow(dead_code))]
pub const SLOT_NONE: u32 = 3;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Slot {
    Factory,
    A,
    B,
    /// No slot: an empty trial or used field in the wyse record.
    None,
}

impl Slot {
    pub fn kernel(self, board: &str) -> String {
        match self {
            Slot::Factory => format!("bramble-{board}.img"),
            Slot::A => format!("bramble-{board}-a.img"),
            Slot::B => format!("bramble-{board}-b.img"),
            Slot::None => String::new(),
        }
    }

    pub fn initramfs(self, board: &str) -> String {
        match self {
            Slot::Factory => String::from(FACTORY_CPIO),
            Slot::A => format!("bramble-{board}-a.cpio"),
            Slot::B => format!("bramble-{board}-b.cpio"),
            Slot::None => String::new(),
        }
    }

    pub fn name(self, role: Role, board: &str) -> String {
        match role {
            Role::Kernel => self.kernel(board),
            Role::Initramfs => self.initramfs(board),
            Role::Cpio => String::new(),
        }
    }

    /// The folder the slot's files live in on the wyse boot volume; the
    /// factory set is the files at the root of the volume, which have no
    /// folder.
    #[cfg_attr(not(feature = "wyse"), allow(dead_code))]
    pub fn dir(self) -> Option<&'static str> {
        match self {
            Slot::A => Some(SLOT_DIRS[0]),
            Slot::B => Some(SLOT_DIRS[1]),
            _ => None,
        }
    }

    /// The wyse file name of a role in this slot's folder.
    #[cfg_attr(not(feature = "wyse"), allow(dead_code))]
    pub fn wyse_name(self, role: Role) -> String {
        match self {
            Slot::A | Slot::B => format!(
                "{}/{}",
                self.dir().unwrap(),
                if matches!(role, Role::Cpio | Role::Initramfs) { WYSE_CPIO } else { WYSE_KERNEL }
            ),
            _ => String::new(),
        }
    }

    pub fn word(self) -> &'static str {
        match self {
            Slot::Factory => "factory",
            Slot::A => "a",
            Slot::B => "b",
            Slot::None => "none",
        }
    }

    pub fn parse(s: &str) -> Option<Slot> {
        match s {
            "factory" => Some(Slot::Factory),
            "a" => Some(Slot::A),
            "b" => Some(Slot::B),
            "none" => Some(Slot::None),
            _ => None,
        }
    }

    pub fn other(self) -> Slot {
        match self {
            Slot::Factory | Slot::B | Slot::None => Slot::A,
            Slot::A => Slot::B,
        }
    }
}

pub fn owned(name: &str, board: &str) -> bool {
    let base = name.strip_suffix(PART).unwrap_or(name);
    if board == WYSE {
        return base == RECORD || base == STATE || base.starts_with("bramble-a/") || base.starts_with("bramble-b/");
    }
    base == CONFIG || base == TRYBOOT || base == STATE || [Slot::A, Slot::B].iter().any(|s| base == s.kernel(board) || base == s.initramfs(board))
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Section {
    Common,
    Board(usize),
    Other,
}

fn header(line: &str) -> Option<Section> {
    let t = line.trim();
    let inner = t.strip_prefix('[')?.split(']').next()?.trim();
    Some(if inner.eq_ignore_ascii_case("all") {
        Section::Common
    } else if let Some(i) = BOARDS.iter().position(|b| inner.eq_ignore_ascii_case(b)) {
        Section::Board(i)
    } else {
        Section::Other
    })
}

fn key_of(line: &str) -> Option<&str> {
    let t = line.trim();
    if t.is_empty() || t.starts_with('#') || t.starts_with('[') {
        return None;
    }
    let end = t.find(|c: char| c == '=' || c.is_whitespace()).unwrap_or(t.len());
    Some(&t[..end])
}

fn kernel_value(line: &str) -> Option<&str> {
    (key_of(line) == Some("kernel")).then(|| line.trim().split_once('=').map_or("", |(_, v)| v.trim()))
}

fn initramfs_value(line: &str) -> Option<(String, String)> {
    if key_of(line) != Some("initramfs") {
        return None;
    }
    let mut w = line.split_whitespace().skip(1);
    let name = w.next().unwrap_or("").to_string();
    let addr = w.next().unwrap_or("").to_string();
    Some((name, addr))
}

#[derive(Clone, PartialEq, Debug, Default)]
pub struct Boot {
    pub kernel: Option<String>,
    pub initramfs: Option<(String, String)>,
    pub kernels: usize,
    pub ramdisks: usize,
}

fn board_index(board: &str) -> Result<usize, String> {
    BOARDS.iter().position(|b| *b == board).ok_or_else(|| format!("{board} is not a board softwareupdate knows"))
}

pub fn effective(config: &str, board: &str) -> Result<Boot, String> {
    let want = board_index(board)?;
    let mut section = Section::Common;
    let mut out = Boot::default();
    for line in config.lines() {
        if let Some(s) = header(line) {
            section = s;
            continue;
        }
        let Some(key) = key_of(line) else { continue };
        if FORBIDDEN.contains(&key) {
            return Err(format!("config.txt uses {key}, which softwareupdate does not manage; it leaves this card alone"));
        }
        let applies = match section {
            Section::Common => true,
            Section::Board(i) => i == want,
            Section::Other => {
                if key == "kernel" || key == "initramfs" {
                    return Err(format!("config.txt sets {key} under a filter other than [all], [pi3], [pi4] or [pi5]; softwareupdate leaves this card alone"));
                }
                false
            }
        };
        if !applies {
            continue;
        }
        if let Some(k) = kernel_value(line) {
            out.kernel = Some(k.to_string());
            out.kernels += 1;
        } else if let Some(r) = initramfs_value(line) {
            out.initramfs = Some(r);
            out.ramdisks += 1;
        }
    }
    Ok(out)
}

pub fn committed(config: &str, board: &str) -> Result<Slot, String> {
    let boot = effective(config, board)?;
    let kernel = boot.kernel.ok_or_else(|| format!("config.txt names no kernel for {board}"))?;
    let slot = [Slot::Factory, Slot::A, Slot::B].into_iter().find(|s| s.kernel(board) == kernel).ok_or_else(|| format!("config.txt starts {kernel}, which softwareupdate did not install; it leaves this card alone"))?;
    let cpio = boot.initramfs.map(|r| r.0).unwrap_or_default();
    if cpio != slot.initramfs(board) {
        return Err(format!("config.txt starts {kernel} with {}, which do not belong together; softwareupdate leaves this card alone", if cpio.is_empty() { "no initramfs" } else { &cpio }));
    }
    Ok(slot)
}

struct Part {
    head: Option<String>,
    section: Section,
    body: Vec<String>,
}

fn is_ours(name: &str) -> bool {
    name.starts_with("bramble-") && name.ends_with(".cpio")
}

fn insert_line(body: &mut Vec<String>, line: String) {
    let at = body.iter().rposition(|l| !l.trim().is_empty()).map_or(0, |i| i + 1);
    body.insert(at, line);
}

pub fn retarget(config: &str, board: &str, slot: Slot) -> Result<String, String> {
    let want = board_index(board)?;
    let before: Vec<Boot> = BOARDS.iter().map(|b| effective(config, b)).collect::<Result<_, _>>()?;
    let mut parts = alloc::vec![Part { head: None, section: Section::Common, body: Vec::new() }];
    for line in config.lines() {
        if let Some(s) = header(line) {
            parts.push(Part { head: Some(line.to_string()), section: s, body: Vec::new() });
        } else if let Some(p) = parts.last_mut() {
            p.body.push(line.to_string());
        }
    }
    let mut shared: Option<(String, String)> = None;
    for p in parts.iter_mut().filter(|p| p.section == Section::Common) {
        p.body.retain(|l| match initramfs_value(l) {
            Some((name, addr)) if is_ours(&name) => {
                shared = Some((name, addr));
                false
            }
            _ => true,
        });
    }
    let (kernel, cpio) = (slot.kernel(board), slot.initramfs(board));
    let default_addr = shared.as_ref().map_or(String::from(INITRD_ADDR), |s| if s.1.is_empty() { String::from(INITRD_ADDR) } else { s.1.clone() });
    for p in parts.iter_mut().filter(|p| p.section == Section::Board(want)) {
        for l in p.body.iter_mut() {
            if kernel_value(l).is_some() {
                *l = format!("kernel={kernel}");
            } else if let Some((_, addr)) = initramfs_value(l) {
                *l = format!("initramfs {cpio} {}", if addr.is_empty() { default_addr.as_str() } else { &addr });
            }
        }
    }
    for (i, b) in BOARDS.iter().enumerate() {
        let has = |f: &dyn Fn(&str) -> bool| parts.iter().any(|p| p.section == Section::Board(i) && p.body.iter().any(|l| f(l)));
        let has_kernel = has(&|l| kernel_value(l).is_some());
        let has_ramdisk = has(&|l| initramfs_value(l).is_some());
        let mut add = Vec::new();
        if i == want {
            if !has_kernel {
                add.push(format!("kernel={kernel}"));
            }
            if !has_ramdisk {
                add.push(format!("initramfs {cpio} {default_addr}"));
            }
        } else if !has_ramdisk && let Some((name, addr)) = &shared {
            add.push(format!("initramfs {name} {addr}").trim_end().to_string());
        }
        if add.is_empty() {
            continue;
        }
        match parts.iter_mut().find(|p| p.section == Section::Board(i)) {
            Some(p) => {
                for l in add {
                    insert_line(&mut p.body, l);
                }
            }
            None => {
                if let Some(p) = parts.last_mut()
                    && p.body.last().is_some_and(|l| !l.trim().is_empty())
                {
                    p.body.push(String::new());
                }
                parts.push(Part { head: Some(format!("[{b}]")), section: Section::Board(i), body: add });
            }
        }
    }
    let mut text = String::new();
    for p in &parts {
        if let Some(h) = &p.head {
            text.push_str(h);
            text.push('\n');
        }
        for l in &p.body {
            text.push_str(l);
            text.push('\n');
        }
    }
    for (i, b) in BOARDS.iter().enumerate() {
        let after = effective(&text, b)?;
        if after.kernels > 1 || after.ramdisks > 1 {
            return Err(format!("config.txt would set the kernel or initramfs for {b} more than once; softwareupdate leaves this card alone"));
        }
        if i == want {
            if after.kernel.as_deref() != Some(kernel.as_str()) || after.initramfs.as_ref().map(|r| r.0.as_str()) != Some(cpio.as_str()) {
                return Err(format!("config.txt could not be pointed at {kernel}; softwareupdate leaves this card alone"));
            }
        } else if (after.kernel.as_ref(), after.initramfs.as_ref()) != (before[i].kernel.as_ref(), before[i].initramfs.as_ref()) {
            return Err(format!("changing config.txt for {board} would change what {b} starts; softwareupdate leaves this card alone"));
        }
    }
    Ok(text)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Phase {
    Ready,
    Trying,
    Committed,
    Failed,
}

impl Phase {
    pub fn word(self) -> &'static str {
        match self {
            Phase::Ready => "ready",
            Phase::Trying => "trying",
            Phase::Committed => "committed",
            Phase::Failed => "failed",
        }
    }

    fn parse(s: &str) -> Option<Phase> {
        [Phase::Ready, Phase::Trying, Phase::Committed, Phase::Failed].into_iter().find(|p| p.word() == s)
    }
}

#[derive(Clone, PartialEq, Debug)]
pub struct Staged {
    pub name: String,
    pub size: u64,
    pub digest: [u8; 64],
}

#[derive(Clone, PartialEq, Debug)]
pub struct State {
    pub board: String,
    pub phase: Phase,
    pub slot: Slot,
    pub version: String,
    pub serial: u64,
    pub from: String,
    pub seen: u64,
    pub files: Vec<Staged>,
    pub note: String,
}

fn one_line(s: &str) -> String {
    s.chars().map(|c| if c.is_control() { ' ' } else { c }).take(300).collect()
}

impl State {
    pub fn text(&self) -> String {
        let mut t = format!(
            "{STATE_FORMAT}\nboard {}\nphase {}\nslot {}\nversion {}\nserial {}\nfrom {}\nseen {}\n",
            self.board,
            self.phase.word(),
            self.slot.word(),
            self.version,
            self.serial,
            one_line(&self.from),
            self.seen
        );
        for f in &self.files {
            t.push_str(&format!("file {} {} {}\n", f.name, f.size, hex(&f.digest)));
        }
        if !self.note.is_empty() {
            t.push_str(&format!("note {}\n", one_line(&self.note)));
        }
        t
    }
}

pub fn parse_state(text: &str) -> Option<State> {
    let mut lines = text.lines();
    if lines.next() != Some(STATE_FORMAT) {
        return None;
    }
    let mut s = State { board: String::new(), phase: Phase::Failed, slot: Slot::Factory, version: String::new(), serial: 0, from: String::new(), seen: 0, files: Vec::new(), note: String::new() };
    let mut phase = None;
    let mut slot = None;
    for line in lines {
        let (k, v) = line.split_once(' ').unwrap_or((line, ""));
        match k {
            "board" => s.board = v.to_string(),
            "phase" => phase = Phase::parse(v),
            "slot" => slot = Slot::parse(v),
            "version" => s.version = v.to_string(),
            "serial" => s.serial = v.parse().ok()?,
            "from" => s.from = v.to_string(),
            "seen" => s.seen = v.parse().ok()?,
            "note" => s.note = v.to_string(),
            "file" => {
                let f: Vec<&str> = v.split(' ').collect();
                let [name, size, digest] = f.as_slice() else { return None };
                s.files.push(Staged { name: name.to_string(), size: size.parse().ok()?, digest: ed25519::from_hex::<64>(digest)? });
            }
            _ => {}
        }
    }
    s.phase = phase?;
    s.slot = slot?;
    ((BOARDS.contains(&s.board.as_str()) || s.board == WYSE) && version_parts(&s.version).is_some()).then_some(s)
}

#[derive(Clone, PartialEq, Debug)]
pub struct Running {
    pub version: String,
    pub board: Option<String>,
    pub marked: bool,
}

pub fn running(marker: Option<&[u8]>, built: &str) -> Running {
    let parsed = marker.and_then(|m| core::str::from_utf8(m).ok()).and_then(|t| {
        let mut lines = t.lines();
        if lines.next() != Some(MARKER_FORMAT) {
            return None;
        }
        let (mut board, mut version) = (None, None);
        for l in lines {
            match l.split_once(' ') {
                Some(("board", v)) => board = Some(v.to_string()),
                Some(("version", v)) if version_parts(v).is_some() => version = Some(v.to_string()),
                _ => {}
            }
        }
        Some(Running { version: version?, board, marked: true })
    });
    parsed.unwrap_or_else(|| Running { version: built.to_string(), board: None, marked: false })
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Start {
    Normal,
    Trial,
    FellBack,
}

/// The wyse slot record, the kernel side of the format uefi/src/bootfile.rs
/// parses. The loader reads it to pick the start, and it stamps the used
/// line in place before a trial starts; the engine is the only thing that
/// rewrites the file as a whole, and it always does so through a `.part`
/// file, so a power cut never leaves a half-written record: it leaves the
/// previous one, or none.
#[cfg_attr(not(feature = "wyse"), allow(dead_code))]
pub const RECORD_FORMAT: &str = "bramble-boot 1";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[cfg_attr(not(feature = "wyse"), allow(dead_code))]
pub struct RecFile {
    pub slot: Slot,
    pub role: Role,
    pub size: u64,
    pub sha: [u8; 64],
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[cfg_attr(not(feature = "wyse"), allow(dead_code))]
pub struct Record {
    pub good: Slot,
    pub trial: Slot,
    pub used: Slot,
    pub kernel: RecFile,
    pub cpio: RecFile,
}

#[cfg_attr(not(feature = "wyse"), allow(dead_code))]
impl Record {
    /// No record on the volume: the system at the root of the volume.
    pub fn fresh() -> Self {
        Record {
            good: Slot::Factory,
            trial: Slot::None,
            used: Slot::None,
            kernel: RecFile { slot: Slot::None, role: Role::Kernel, size: 0, sha: [0; 64] },
            cpio: RecFile { slot: Slot::None, role: Role::Cpio, size: 0, sha: [0; 64] },
        }
    }

    pub fn armed(&self) -> bool {
        self.trial != Slot::None
    }

    fn token(s: Slot) -> &'static str {
        match s {
            Slot::Factory => "root",
            Slot::None => "none",
            Slot::A => "a   ",
            Slot::B => "b   ",
        }
    }

    pub fn text(&self) -> String {
        let mut t = String::with_capacity(600);
        t.push_str(&format!("{RECORD_FORMAT}\ngood {}\ntrial {}\nused {}\n", Self::token(self.good), Self::token(self.trial), Self::token(self.used)));
        if self.armed() {
            t.push_str(&format!("file {} kernel {} {}\n", Self::token(self.kernel.slot), self.kernel.size, hex(&self.kernel.sha)));
            t.push_str(&format!("file {} cpio {} {}\n", Self::token(self.cpio.slot), self.cpio.size, hex(&self.cpio.sha)));
        }
        t
    }

    /// Accepts the file's own four-character tokens and the unpadded words;
    /// anything else, or a record the loader would not trust, is `None`.
    pub fn parse(text: &str) -> Option<Self> {
        let tok = |t: &str| -> Option<Slot> {
            match t {
                "root" | "factory" => Some(Slot::Factory),
                "none" => Some(Slot::None),
                "a" => Some(Slot::A),
                "b" => Some(Slot::B),
                _ => None,
            }
        };
        let mut r = Record::fresh();
        let mut seen = [false; 3];
        let (mut nk, mut nc) = (0u8, 0u8);
        let mut lines = text.lines();
        if lines.next() != Some(RECORD_FORMAT) {
            return None;
        }
        for line in lines {
            let mut w = line.split_whitespace();
            match (w.next(), w.next()) {
                (Some("good"), Some(v)) if !seen[0] => {
                    r.good = tok(v)?;
                    if r.good == Slot::None {
                        return None;
                    }
                    seen[0] = true;
                }
                (Some("trial"), Some(v)) if !seen[1] => {
                    r.trial = tok(v)?;
                    seen[1] = true;
                }
                (Some("used"), Some(v)) if !seen[2] => {
                    r.used = tok(v)?;
                    seen[2] = true;
                }
                (Some("file"), Some(slot)) => {
                    let (role, size, sha) = match (w.next(), w.next(), w.next()) {
                        (Some(a), Some(b), Some(c)) if w.next().is_none() => (a, b, c),
                        _ => return None,
                    };
                    let s = tok(slot)?;
                    if s != Slot::A && s != Slot::B {
                        return None;
                    }
                    let role = match role {
                        "kernel" => Role::Kernel,
                        "cpio" => Role::Cpio,
                        _ => return None,
                    };
                    let size = size.parse().ok()?;
                    if size == 0 || size > 64 << 20 {
                        return None;
                    }
                    let sha = ed25519::from_hex::<64>(sha)?;
                    match role {
                        Role::Kernel => {
                            if nk == 1 {
                                return None;
                            }
                            nk = 1;
                            r.kernel = RecFile { slot: s, role, size, sha };
                        }
                        Role::Cpio => {
                            if nc == 1 {
                                return None;
                            }
                            nc = 1;
                            r.cpio = RecFile { slot: s, role, size, sha };
                        }
                        _ => return None,
                    }
                }
                _ => return None,
            }
        }
        if !seen[0] || !seen[1] || !seen[2] {
            return None;
        }
        if r.trial == Slot::None {
            if nk + nc != 0 {
                return None;
            }
        } else if nk != 1 || nc != 1 || r.kernel.slot != r.trial || r.cpio.slot != r.trial {
            return None;
        }
        Some(r)
    }

    /// Arm the next start on `slot`: both file lines name it, and the used
    /// stamp is cleared so the loader will check and start it again, even if
    /// it tried that slot before.
    pub fn arm(mut self, slot: Slot, kernel: &Staged, cpio: &Staged) -> Self {
        self.kernel = RecFile { slot, role: Role::Kernel, size: kernel.size, sha: kernel.digest };
        self.cpio = RecFile { slot, role: Role::Cpio, size: cpio.size, sha: cpio.digest };
        self.trial = slot;
        self.used = Slot::None;
        self
    }

    /// The trial in `slot` proved healthy: it is the good set and nothing is
    /// armed.
    pub fn promote(mut self, slot: Slot) -> Self {
        self.good = slot;
        self.trial = Slot::None;
        self
    }

    /// Nothing is armed: the next start takes the good set, whatever the
    /// loader last tried.
    pub fn disarm(mut self) -> Self {
        self.trial = Slot::None;
        self
    }
}

/// Which slot a wyse release goes into: the one that is not the good set.
/// A factory disk (no record, or a record whose good is the root files) is
/// updated into slot a, as the pi engine does.
#[cfg_attr(not(feature = "wyse"), allow(dead_code))]
pub fn plan_install_record(
    record: Option<&Record>,
    before: Option<&State>,
    release: &Release,
    running: &Running,
    board: &str,
) -> Result<Slot, String> {
    if board != WYSE {
        return Err(format!("{board} is not a wyse disk"));
    }
    if release.board != WYSE {
        return Err(String::from("the system index is for another board"));
    }
    if let Some(s) = before {
        // Its files are the ones this start came from, and the record's good set
        // is still the other one, so a download now would go over them.
        if s.phase == Phase::Trying && s.board == board {
            return Err(format!("Bramble {} is being tried; restart before installing another update", s.version));
        }
        if release.serial < s.seen {
            return Err(format!("the repository sent an older system index (serial {}); ignoring it", release.serial));
        }
        if s.phase == Phase::Ready && s.version == release.version {
            return Err(format!("Bramble {} is already waiting; use softwareupdate --restart", release.version));
        }
    }
    if !newer(&release.version, &running.version) {
        return Err(format!("Bramble {} is up to date", running.version));
    }
    Ok(record.map(|r| r.good).unwrap_or(Slot::Factory).other())
}

pub fn on_boot(state: Option<&State>, running: &Running, board: &str) -> Start {
    let Some(s) = state.filter(|s| s.phase == Phase::Trying && s.board == board) else { return Start::Normal };
    if running.marked && running.version == s.version && running.board.as_deref().is_none_or(|b| b == board) { Start::Trial } else { Start::FellBack }
}

/// [`on_boot`] for a board whose loader says which slot it is trying: the
/// version alone cannot tell a trial from the same version copied over by hand.
/// An update still marked ready counts as well, because the slot record is armed
/// just before the state says so, and the power can go between the two writes.
#[cfg_attr(not(feature = "wyse"), allow(dead_code))]
pub fn on_boot_slot(state: Option<&State>, running: &Running, board: &str, tried: Slot) -> Start {
    let Some(s) = state.filter(|s| matches!(s.phase, Phase::Trying | Phase::Ready) && s.board == board) else { return Start::Normal };
    if tried != Slot::None && tried == s.slot && running.marked && running.version == s.version {
        Start::Trial
    } else if s.phase == Phase::Trying {
        Start::FellBack
    } else {
        Start::Normal
    }
}

pub fn fell_back(s: &State, running: &Running) -> State {
    State { phase: Phase::Failed, note: format!("Bramble {} did not start, so this {} went back to {}", s.version, if s.board == WYSE { "disk" } else { "card" }, running.version), ..s.clone() }
}

pub fn commit_config(config: &str, board: &str, slot: Slot) -> Result<Option<String>, String> {
    if committed(config, board).ok() == Some(slot) {
        return Ok(None);
    }
    retarget(config, board, slot).map(Some)
}

pub fn plan_install(config: &str, state: Option<&State>, release: &Release, running: &Running, board: &str) -> Result<Slot, String> {
    if release.board != board {
        return Err(format!("the release is for {}, not {board}", release.board));
    }
    if let Some(s) = state {
        if s.phase == Phase::Trying && s.board == board {
            return Err(format!("Bramble {} is being tried; restart before installing another update", s.version));
        }
        if s.board == board && release.serial < s.seen {
            return Err(format!("the repository sent an older system index (serial {} after {}); refusing it", release.serial, s.seen));
        }
    }
    if !newer(&release.version, &running.version) {
        return Err(format!("Bramble {} is up to date", running.version));
    }
    let now = committed(config, board)?;
    Ok(now.other())
}
