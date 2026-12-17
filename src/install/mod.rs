//! Installing Bramble onto a machine's own disk, from the stick it started on.
//!
//! The Wyse 5070 boots Bramble from a USB stick and has an eMMC and an M.2 SATA
//! slot to install into. This module is the engine behind the `install` command
//! and the installer app: it says which disks an install may target, and writes
//! a fresh system onto one of them. The Pi is not built with it at all (`mod
//! install` is `#[cfg(feature = "wyse")]` in `main.rs`): that machine starts
//! from the card it keeps its files on, and has no second disk to move to.
//!
//! # Shape
//!
//! Two halves. [`layout`] is pure and generates the bytes of the new volume;
//! this file is the state machine that decides what to write next, issues the
//! I/O, and reports progress. It is stepped from the run loop by [`poll`], never
//! blocks, and bounds its own work: [`WINDOW`] requests in flight, one source
//! read of at most [`READ_STEP`] bytes per pass, at most [`HASH_STEP`] bytes of
//! checksum per pass, and one request submitted per pass.
//!
//! # Waiting
//!
//! Nothing here waits for a completion. Every write to the target goes out on
//! [`block::Handle::write_async`] and every read-back on
//! [`block::Handle::read_async`]: both queue with the device driver and finish on
//! an interrupt that only bumps a counter, and the state machine notices on a
//! later pass. A disk that takes a second to take a megabyte costs core 0
//! nothing during that second. A target therefore has to be a disk whose driver
//! queues ([`block::Handle::queues`]) - AHCI and the eMMC do - and anything that
//! does not is refused rather than run with a waiting path.
//!
//! The source side is the stick, and USB mass storage has no queue: a read from
//! it is synchronous here as it is everywhere else in this kernel that touches
//! the stick after boot (the initrd is read from it synchronously, the update
//! check sums it synchronously). The engine keeps that bounded instead of
//! pretending: at most one read per pass, of at most [`READ_STEP`] bytes, which
//! is the FAT driver's own maximum, so one pass of the run loop can sit behind
//! one 128 KiB device command and nothing longer.
//!
//! The `flush` at the end is one synchronous non-data command per install. The
//! block layer has no queued flush, and reporting an install durable without it
//! would be a claim the disk had not agreed to.
//!
//! # Safety
//!
//! Every rule the interface offers is enforced here, not in the caller: the
//! volume this machine started from is refused, as is any removable disk, any
//! disk with a volume mounted on it, any read-only disk, any disk whose driver
//! cannot queue, and any disk too small for the payload. A run needs an
//! administrator and a confirmation token naming the disk's id, model, block
//! size and capacity, so a disk swapped between planning and running is refused.
//! The stages and the order that makes an interrupted install harmless are in
//! [`Phase`]; what each point of interruption leaves behind is in
//! `docs/installer.md`.

use alloc::collections::VecDeque;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};

use crate::block::{self, Buffer, Finished};
use crate::fs::part;
use crate::sync::SpinLock;
use crate::{clock, println, random, sha512, timer, vfs};

pub mod layout;

use layout::{Content, Job, Volume, What, CHUNK_SECTORS, FIRST_FILE};

/// One copied chunk, and one request on the target: a megabyte.
pub const CHUNK: u64 = CHUNK_SECTORS * layout::SECTOR as u64;
/// Bytes of checksum one pass may do. Eight passes per chunk is the point.
pub const HASH_STEP: usize = 128 * 1024;
/// Bytes of stick read in one pass. USB storage has no queue, so the run loop
/// waits for this read: about 0.6 ms from a USB 3 stick, 2 ms from a USB 2 one.
pub const READ_STEP: usize = 64 * 1024;
/// Requests in flight at once, on the target.
pub const WINDOW: usize = 4;
/// A request with no completion for this long fails the install.
const STALL_US: u64 = 120_000_000;

/// How long a flush may be refused before the run gives up on the disk. The
/// stall check above covers a request the disk took and stopped answering;
/// this covers one it never took at all, which is the same hung disk seen from
/// the other side. Generous, because a disk with its cache full has every
/// right to decline for a while - and a stage cannot be left asking for ever.
const FLUSH_GIVE_UP_US: u64 = 180_000_000;
/// Checkpoints and bytes before an estimate of time left is shown at all.
const STABLE_SAMPLES: usize = 8;
const STABLE_BYTES: u64 = 8 << 20;

/// The stages of an install, in the order that makes an interrupted one
/// harmless. Throughout: the disk is never left in a state that could start,
/// until every byte it would start from has been written and read back.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Phase {
    Idle,
    /// Zeros over both partition tables and the first 32 MiB of the partition
    /// area, where any FAT boot sector, FAT or root directory of whatever was
    /// there before must be. Nothing of the new system is on the disk yet.
    Erase,
    /// The protective record, then the primary header and entry array, then the
    /// backup pair. A disk left here has a table and an empty partition.
    Table,
    /// Boot sector, FSInfo and their backups, both FAT copies, and the four
    /// directory regions - none of which names a file.
    Volume,
    /// The payload, megabyte by megabyte: the archives and the kernel first, the
    /// loader's clusters last.
    Copy,
    /// The last two writes: the root directory naming the payload, then the
    /// entry that names the loader. This is the commit point.
    Commit,
    /// One device flush, then done.
    Flush,
    Done,
    Failed,
}

impl Phase {
    pub fn word(self) -> &'static str {
        match self {
            Phase::Idle => "ready",
            Phase::Erase => "erasing the old system",
            Phase::Table => "writing the partition table",
            Phase::Volume => "building the file system",
            Phase::Copy => "copying the system",
            Phase::Commit => "putting the loader in place",
            Phase::Flush => "flushing the disk",
            Phase::Done => "done",
            Phase::Failed => "failed",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DiskKind {
    Emmc,
    Sata,
    Usb,
    Other,
}

impl DiskKind {
    pub fn word(self) -> &'static str {
        match self {
            DiskKind::Emmc => "eMMC",
            DiskKind::Sata => "SATA",
            DiskKind::Usb => "USB",
            DiskKind::Other => "disk",
        }
    }

    /// From the name the driver published the device under: `mmc0` is the eMMC
    /// behind the SD host driver, `sata0` a port on the AHCI one, `sd*` and
    /// `disk*` USB mass storage.
    fn of(name: &str) -> Self {
        if name.starts_with("mmc") {
            DiskKind::Emmc
        } else if name.starts_with("sata") {
            DiskKind::Sata
        } else if name.starts_with("sd") || name.starts_with("disk") || name.starts_with("usb") {
            DiskKind::Usb
        } else {
            DiskKind::Other
        }
    }
}

/// Why a disk cannot be installed to. Every one is checked again at the moment
/// of writing, from the disk as it is then, and not from what the caller saw.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Refusal {
    BootVolume,
    Removable,
    /// The system itself keeps files on it, at this path.
    Mounted(String),
    Swap,
    ReadOnly,
    NoQueue,
    BlockSize(usize),
    TooSmall(u64),
    /// The payload is bigger than any volume this machine could write.
    NoRoom,
    Gone,
    NoSource(String),
    /// The volume the system files are on was held by another reader. Asking
    /// again is the whole remedy, so this is never a latched answer.
    Busy,
}

impl Refusal {
    pub fn text(&self) -> String {
        match self {
            Refusal::BootVolume => String::from("this is the volume the computer started from"),
            Refusal::Removable => String::from("it is removable"),
            Refusal::Mounted(path) => format!("the system is using it, on {path}"),
            Refusal::Swap => String::from("the system is using it for swap; swapctl turns that off"),
            Refusal::ReadOnly => String::from("it is write-protected"),
            Refusal::NoQueue => String::from("its driver cannot queue a request, so an install would have to wait for it"),
            Refusal::BlockSize(n) => format!("it uses {n}-byte blocks, and an installed volume is written for 512"),
            Refusal::TooSmall(need) => format!("too small: an install needs at least {}", block::size_text(*need as u128)),
            Refusal::Gone => String::from("it was taken away"),
            Refusal::NoRoom => String::from("the system on the startup disk is too big to install anywhere"),
            Refusal::NoSource(what) => format!("the stick has no {what} to copy"),
            Refusal::Busy => String::from("the startup disk is busy; ask again"),
        }
    }
}

/// A disk an install could go on.
#[derive(Clone)]
pub struct Target {
    pub id: u32,
    pub name: String,
    pub model: String,
    pub kind: DiskKind,
    pub bytes: u64,
    pub block_size: usize,
    pub partitions: Vec<part::Partition>,
    /// Where its volumes are mounted now; an install ejects them first.
    pub mounted: Vec<String>,
    pub refusal: Option<Refusal>,
    pub token: String,
    /// Sectors an install needs, on a disk of this size.
    pub needed: u64,
}

impl Target {
    pub fn usable(&self) -> bool {
        self.refusal.is_none()
    }
}

/// One file of the payload.
struct File {
    path: &'static str,
    size: u64,
    /// The item in the volume plan that holds it.
    item: usize,
    /// CRC-64 of each chunk, as it came off the stick.
    crcs: Vec<u64>,
    /// Chunks the disk has taken.
    issued: usize,
}

/// A chunk of payload to move: contiguous on both sides.
#[derive(Clone, Copy, Default)]
struct Copy {
    file: usize,
    /// Byte offset in the file, and the chunk number within it.
    off: u64,
    chunk: usize,
    /// Target LBA, and length in sectors.
    dst: u64,
    sectors: u64,
}

/// Something to read back and compare with the checksum taken when it went in.
#[derive(Clone)]
struct Verify {
    lba: u64,
    sectors: u64,
    want: u64,
    what: String,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    Free,
    /// Reading the stick, synchronously, one step of it per pass.
    Filling,
    /// Waiting for a queued write to land.
    Writing,
    /// Waiting for a read-back.
    Reading,
    /// Hashing a read-back, a step per pass.
    Comparing,
    /// An erase or metadata write in flight.
    WritingMeta,
}

struct Slot {
    state: State,
    id: u64,
    buf: Option<Buffer>,
    copy: Copy,
    /// The length in bytes of what this slot moves, which for a small request
    /// is less than the allocation it sits in.
    total: usize,
    crc: layout::Crc,
    /// The checksum the bytes in this slot must come back with, carried in the
    /// slot rather than looked up in the queue: requests finish in the order
    /// the disk likes, not the order they were written.
    want: u64,
    /// Bytes filled or hashed so far.
    at: usize,
    began: u64,
    what: String,
}

impl Default for Slot {
    fn default() -> Slot {
        Slot::empty()
    }
}

impl Slot {
    fn empty() -> Slot {
        Slot {
            state: State::Free,
            id: 0,
            buf: None,
            copy: Copy::default(),
            total: 0,
            crc: layout::Crc::new(),
            want: 0,
            at: 0,
            began: 0,
            what: String::new(),
        }
    }
}

/// What the interface draws.
#[derive(Clone)]
pub struct Progress {
    pub phase: Phase,
    /// The current step in words, with the file name while copying.
    pub step: String,
    /// Requests written and not yet acknowledged, and jobs not yet written. A
    /// run with both at zero is waiting on something other than the disk.
    pub flight: usize,
    pub queued: usize,
    pub done: u64,
    pub total: u64,
    pub eta_us: u64,
    pub stable: bool,
    pub error: Option<String>,
    pub target: String,
    pub can_cancel: bool,
}

/// The install in progress. Only core 0 reaches it: [`poll`] runs in the run
/// loop, and the commands arrive from a session on that same core. The atomic in
/// front of it exists so that a pass with no install costs one load.
pub struct Engine {
    dev: block::Handle,
    target: Target,
    vol: Volume,
    files: Vec<File>,
    phase: Phase,
    /// True while the stage's bytes are being read back rather than written.
    checking: bool,
    /// Jobs of this stage not yet issued.
    queue: VecDeque<Job>,
    /// Payload chunks not yet issued.
    copies: VecDeque<Copy>,
    /// Checksums of what this stage wrote, waiting for its read-back.
    staged: Vec<Verify>,
    /// The read-backs of this stage not yet issued.
    verify: VecDeque<Verify>,
    total: u64,
    written: u64,
    slots: Vec<Slot>,
    pool: Vec<Buffer>,
    rate: u64,
    samples: usize,
    error: Option<String>,
    cancel: bool,
    /// Set when the disk has taken the first request of the erase stage.
    erased: bool,
    flushed: bool,
    /// The request id of the flush the disk holds, or 0 while none is out.
    /// The device's "not now" answer leaves it 0 and the next pass asks again;
    /// see [`Engine::reap`], which takes the answer.
    flush: u64,
    /// When the run first asked for a flush, to the tick that the disk would
    /// not take one. Zero until the first ask.
    flush_began: u64,
    /// The stage last announced on the console, so `poll` prints a change of
    /// stage once and a watcher can follow the run line by line.
    printed: Option<&'static str>,
    /// The tick the run started at, the tick the last request completed, and
    /// the passes of the run loop it has taken, for the lines that close a run
    /// and that say what a stalled one is waiting on.
    began: u64,
    t_done: u64,
    passes: u64,
}

static ACTIVE: AtomicBool = AtomicBool::new(false);
static ENGINE: SpinLock<Option<Engine>> = SpinLock::new(None);
/// Drawn once at boot, so a token cannot be worked out from anything readable
/// off the stick or the disk.
static NONCE: SpinLock<[u8; 32]> = SpinLock::new([0; 32]);
/// What the stick holds, as last seen. See [`content`] and [`probe`].
static PAYLOAD: SpinLock<Option<Result<Vec<Content<'static>>, Refusal>>> = SpinLock::new(None);
/// The one thing the last install came down to, for a pane that opens after it.
static LAST: SpinLock<Option<Result<String, String>>> = SpinLock::new(None);

/// Set up the engine, once, from the boot path: the salt the confirmation
/// tokens are drawn with, and the sizes of the four payload files as the stick
/// has them. Both are taken here rather than on demand because the volume the
/// machine started from is shared with every other reader on the machine, and a
/// listing that happens to find it busy would say the stick holds no system.
/// Called before the window server is up, so at most one bounded wait here.
pub fn boot() {
    let mut n = [0u8; 32];
    random::fill(&mut n);
    *NONCE.lock() = n;
    // One bounded look: the volume is held by nobody else yet, and a listing
    // that found the stick busy would say the system files are not there.
    for _ in 0..50 {
        if probe().is_ok() {
            return;
        }
        timer::delay_us(200);
    }
    let _ = probe();
}

/// One look at the four payload files. `Err` covers both a missing file and a
/// volume that would not answer, and the second is worth asking again: see
/// [`content`].
fn probe() -> Result<Vec<Content<'static>>, Refusal> {
    let mut out = Vec::new();
    for path in COPIED {
        match vfs::boot_size(path) {
            Ok(Some(size)) if size > 0 => out.push(Content { path, size }),
            Ok(Some(_)) => return Err(Refusal::NoSource(format!("{path}, which is empty"))),
            Ok(None) => return Err(Refusal::NoSource(path.to_string())),
            Err(()) => return Err(Refusal::Busy),
        }
    }
    let found = Ok(out);
    *PAYLOAD.lock() = Some(found.clone());
    found
}

/// True while an install is running. One relaxed load per pass.
pub fn active() -> bool {
    ACTIVE.load(Ordering::Relaxed)
}

/// The payload, in the order the copy does it: the two archives, the kernel, and
/// the loader last of all.
pub const COPIED: [&str; 4] = ["bramble-firmware.cpio", "bramble-packages.cpio", "bramble-wyse.img", "EFI/BOOT/BOOTX64.EFI"];

/// The token for one disk: a digest of the facts a swapped disk would change,
/// salted with the per-boot secret.
pub fn token(id: u32, model: &str, block_size: usize, blocks: u64) -> String {
    let mut h = sha512::Sha512::new();
    h.update(b"bramble-install-1");
    h.update(&*NONCE.lock());
    h.update(&id.to_le_bytes());
    h.update(model.as_bytes());
    h.update(&(block_size as u64).to_le_bytes());
    h.update(&blocks.to_le_bytes());
    let d = h.finish();
    let mut out = String::with_capacity(16);
    for b in &d[..8] {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

/// The payload as the stick had it at boot, or the reason there is no install
/// to do. The sizes are the boot's, not read again per listing: see [`boot`].
/// The bytes themselves are read from the stick as the copy goes, so a stick
/// swapped since the boot shows up as a read failure, not as a silent mismatch.
fn content() -> Result<Vec<Content<'static>>, Refusal> {
    if let Some(Ok(v)) = PAYLOAD.lock().as_ref() {
        return Ok(v.clone());
    }
    probe()
}

fn part_kind_text(p: part::PartKind) -> &'static str {
    match p {
        part::PartKind::Fat => "fat",
        part::PartKind::Exfat => "exfat",
        part::PartKind::Ntfs => "ntfs",
        part::PartKind::Ext => "ext",
        part::PartKind::Linux => "linux",
        part::PartKind::Efi => "efi",
        part::PartKind::Other => "data",
    }
}

fn parts_text(parts: &[part::Partition]) -> String {
    if parts.is_empty() {
        return String::from("nothing on it");
    }
    parts
        .iter()
        .map(|p| {
            let name = p.name.clone().unwrap_or_default();
            format!("{} {}{}", p.index, part_kind_text(p.kind), if name.is_empty() { String::new() } else { format!(" \"{name}\"") })
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// Every disk in the machine, with what an install would make of it. This reads
/// a partition table per candidate, so it belongs to a command or to a pane the
/// user asked for, never to a frame of a redraw.
pub fn targets() -> Vec<Target> {
    let boot = vfs::boot_block();
    let mounts = vfs::disk_mounts();
    let found = content();
    let need = found.as_ref().map(|c| layout::needed(c)).unwrap_or(u64::MAX);

    let missing = found.err();
    let mut out = Vec::new();
    for info in block::list() {
        let mut refusal = None;
        if info.block_size != layout::SECTOR {
            refusal = Some(Refusal::BlockSize(info.block_size));
        } else if info.read_only {
            refusal = Some(Refusal::ReadOnly);
        } else if info.removable {
            refusal = Some(Refusal::Removable);
        } else if boot == Some(info.id) {
            refusal = Some(Refusal::BootVolume);
        } else if need == u64::MAX && missing.is_none() {
            // The payload is here and read, and no volume this machine can
            // write would hold it.
            refusal = Some(Refusal::NoRoom);
        }
        // By partition range as well: a stick mounted read-only has no system
        // volume to name, and is still the one this machine started from.
        if refusal.is_none() && carries_boot_partition(&info) {
            refusal = Some(Refusal::BootVolume);
        }
        if refusal.is_none() && crate::swap::uses_block(info.id) {
            refusal = Some(Refusal::Swap);
        }
        // Bramble mounts whatever an internal disk already holds, so a volume
        // that can be ejected is no refusal: `Engine::new` ejects it once the
        // confirmation has been given. One the system lives on is.
        let here: Vec<&vfs::DiskMount> = mounts.iter().filter(|m| m.block == info.id).collect();
        if refusal.is_none() {
            refusal = here.iter().find(|m| m.held).map(|m| Refusal::Mounted(m.path.clone()));
        }
        if refusal.is_none() {
            refusal = missing.clone();
        }
        let partitions = if refusal.is_none() || info.removable { block::open(info.id).map(|d| part::scan(&d)).unwrap_or_default() } else { Vec::new() };
        let mut target = Target {
            id: info.id,
            name: info.name.clone(),
            model: info.model.clone(),
            kind: DiskKind::of(&info.name),
            bytes: info.bytes(),
            block_size: info.block_size,
            partitions,
            mounted: here.iter().map(|m| m.path.clone()).collect(),
            refusal,
            token: String::new(),
            needed: need.saturating_mul(layout::SECTOR as u64),
        };
        if target.refusal.is_none() {
            if !block::open(info.id).is_some_and(|d| d.queues()) {
                target.refusal = Some(Refusal::NoQueue);
            } else if info.blocks < need {
                target.refusal = Some(Refusal::TooSmall(need.saturating_mul(layout::SECTOR as u64)));
            } else {
                target.token = token(info.id, &info.model, info.block_size, info.blocks);
            }
        }
        out.push(target);
    }
    out
}

/// Whether `info`'s table holds the partition this machine was started from.
fn carries_boot_partition(info: &block::Info) -> bool {
    match block::open(info.id) {
        Some(dev) => crate::saved::match_partition(&part::scan(&dev)).is_some(),
        None => true,
    }
}

fn clip(s: &str, n: usize) -> String {
    if s.len() <= n {
        format!("{s:<n$}")
    } else {
        let mut cut = n - 1;
        while cut > 0 && !s.is_char_boundary(cut) {
            cut -= 1;
        }
        format!("{}~", &s[..cut])
    }
}

/// The table `install -l` prints.
pub fn list_text() -> String {
    let mut out = String::new();
    out.push_str(&format!("{:<4} {:<7} {:<5} {:>9}  {:<20} {:<26} {}\n", "ID", "NAME", "KIND", "SIZE", "MODEL", "ON IT NOW", "AN INSTALL CAN"));
    for t in targets() {
        out.push_str(&format!(
            "{:<4} {:<7} {:<5} {:>9}  {:<20} {:<26} {}\n",
            t.id,
            t.name,
            t.kind.word(),
            block::size_text(t.bytes as u128),
            clip(&t.model, 20),
            clip(&parts_text(&t.partitions), 26),
            t.refusal.as_ref().map(Refusal::text).unwrap_or_else(|| String::from("go here"))
        ));
    }
    out
}

/// The same facts as tab-separated fields, for the app.
pub fn targets_text() -> String {
    let mut out = String::new();
    for t in targets() {
        out.push_str(&format!(
            "disk\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\n",
            t.id,
            t.name,
            t.kind.word(),
            t.bytes,
            t.model,
            u8::from(t.usable()),
            t.refusal.as_ref().map(Refusal::text).unwrap_or_default(),
            t.token,
            parts_text(&t.partitions),
            t.needed
        ));
    }
    out
}

/// The confirmation for one disk, as tab-separated fields, including its token.
pub fn plan_text(id: u32) -> String {
    match targets().into_iter().find(|t| t.id == id) {
        None => format!("error\tno disk {id} is attached\n"),
        Some(t) => {
            let mut out = format!("disk\t{}\nname\t{}\nmodel\t{}\nkind\t{}\nsize\t{}\n", t.id, t.name, t.model, t.kind.word(), t.bytes);
            match &t.refusal {
                Some(r) => out.push_str(&format!("error\t{}\n", r.text())),
                None => {
                    out.push_str("erase\tEverything on this disk will be deleted and cannot be recovered.\n");
                    out.push_str(&format!("was\t{}\n", parts_text(&t.partitions)));
                    for path in &t.mounted {
                        out.push_str(&format!("eject\t{path}\n"));
                    }
                    out.push_str(&format!("writes\t{}\n", block::size_text(t.bytes as u128)));
                    out.push_str(&format!("token\t{}\n", t.token));
                }
            }
            out
        }
    }
}

/// Begin an install. Every rule is re-checked here, against the disk as it is
/// now and not against what the caller was told a moment ago.
pub fn start(id: u32, want: &str, admin: bool) -> Result<String, String> {
    if !admin {
        return Err(String::from("only an administrator can install Bramble"));
    }
    if ACTIVE.swap(true, Ordering::AcqRel) {
        return Err(String::from("an install is already running"));
    }
    match Engine::new(id, want) {
        Ok(engine) => {
            let text = format!(
                "installing onto {} ({}): {} of system onto a {} disk",
                engine.target.name,
                engine.target.kind.word(),
                block::size_text(engine.total as u128),
                block::size_text(engine.target.bytes as u128)
            );
            println!("install: {text}");
            *LAST.lock() = None;
            *ENGINE.lock() = Some(engine);
            Ok(text)
        }
        Err(e) => {
            ACTIVE.store(false, Ordering::Release);
            Err(e)
        }
    }
}

/// Ask for a cancel. Refused once the erase has begun: the half-written states
/// the write order below leaves behind are ones no user should be asked to read
/// about, and the erase is what the confirmation was for.
pub fn cancel() -> Result<String, String> {
    if !ACTIVE.load(Ordering::Relaxed) {
        return Err(String::from("no install is running"));
    }
    let mut lock = ENGINE.lock();
    let Some(e) = lock.as_mut() else { return Err(String::from("no install is running")) };
    if e.erased {
        return Err(String::from("the disk is being erased, so the install can no longer be stopped"));
    }
    e.cancel = true;
    Ok(String::from("the install is stopping; nothing has been changed on the disk"))
}

/// The progress to draw.
pub fn progress() -> Progress {
    match ENGINE.lock().as_ref() {
        Some(e) if ACTIVE.load(Ordering::Relaxed) => e.progress(),
        _ => Progress {
            phase: Phase::Idle,
            step: String::new(),
            flight: 0,
            queued: 0,
            done: 0,
            total: 0,
            eta_us: 0,
            stable: false,
            error: None,
            target: String::new(),
            can_cancel: false,
        },
    }
}

/// The end of the last install: `None` while one is running or none has been.
pub fn last() -> Option<Result<String, String>> {
    LAST.lock().clone()
}

/// `install status`, and `ctl install status`.
pub fn status_text() -> String {
    let p = progress();
    let mut out = format!(
        "phase\t{}\nstep\t{}\nflight\t{}\nqueued\t{}\ndone\t{}\ntotal\t{}\neta\t{}\nstable\t{}\ncancel\t{}\ntarget\t{}\n",
        p.phase.word(),
        p.step,
        p.flight,
        p.queued,
        p.done,
        p.total,
        p.eta_us / 1_000_000,
        u8::from(p.stable),
        u8::from(p.can_cancel),
        p.target
    );
    if let Some(e) = &p.error {
        out.push_str(&format!("err\t{e}\n"));
    }
    // The engine's own counters, for a log or a test that wants to know whether
    // a run is waiting on the disk or is not being run at all.
    if let Some(e) = ENGINE.lock().as_ref() {
        let now = timer::now();
        out.push_str(&format!("pass\t{}\nsince\t{}\n", e.passes, timer::ticks_to_us(now.saturating_sub(e.t_done))));
    }
    if ACTIVE.load(Ordering::Relaxed) {
        return out;
    }
    match last() {
        Some(Ok(m)) => {
            out.push_str(&format!("done_msg\t{m}\n"));
            out
        }
        Some(Err(m)) => {
            out.push_str(&format!("ended\t{m}\n"));
            out
        }
        None => out,
    }
}

impl Engine {
    fn new(id: u32, want: &str) -> Result<Engine, String> {
        let target = targets().into_iter().find(|t| t.id == id).ok_or(format!("no disk {id} is attached"))?;
        if let Some(r) = &target.refusal {
            return Err(r.text());
        }
        if target.token != want {
            return Err(String::from("the disk is not the one this confirmation was issued for"));
        }
        let dev = block::open(id).ok_or_else(|| Refusal::Gone.text())?;
        if !dev.queues() {
            return Err(Refusal::NoQueue.text());
        }
        let found = content().map_err(|r| r.text())?;
        let (ftime, fdate) = layout::dos_time(clock::now());
        let (disk_guid, part_guid) = layout::random_guids();
        let vol = layout::build(dev.info.blocks, &found, disk_guid, part_guid, ftime, fdate)
            .ok_or_else(|| Refusal::TooSmall(layout::SECTOR as u64 * layout::needed(&found)).text())?;
        let mut files: Vec<File> = Vec::new();
        for (n, path) in COPIED.iter().enumerate() {
            let base = path.rsplit('/').next().unwrap_or(path);
            let item = (FIRST_FILE..vol.items.len())
                .find(|i| vol.items[*i].name == base)
                .ok_or_else(|| format!("{path} does not fit the volume plan"))?;
            files.push(File {
                path,
                size: found[n].size,
                item,
                crcs: vec![0; 1 + found[n].size as usize / CHUNK as usize],
                issued: 0,
            });
        }
        let jobs = |v: &[Job]| v.iter().map(|j| j.sectors).sum::<u64>() * layout::SECTOR as u64;
        let total = jobs(&vol.erase_jobs(layout::META_SECTORS))
            + jobs(&vol.table_jobs())
            + jobs(&vol.volume_jobs())
            + jobs(&vol.commit_jobs())
            + files.iter().map(|f| vol.items[f.item].bytes).sum::<u64>();
        let queue = VecDeque::from(vol.erase_jobs(layout::META_SECTORS));
        // Last, when nothing else can refuse: a volume still mounted here would
        // go on writing its own caches over the new system.
        vfs::release_disk(id).map_err(|e| format!("{} could not be ejected: {e}", target.name))?;
        Ok(Engine {
            dev,
            target,
            vol,
            files,
            phase: Phase::Erase,
            checking: false,
            queue,
            copies: VecDeque::new(),
            staged: Vec::new(),
            verify: VecDeque::new(),
            total,
            written: 0,
            slots: (0..WINDOW).map(|_| Slot::empty()).collect(),
            pool: Vec::new(),
            rate: 0,
            samples: 0,
            error: None,
            cancel: false,
            erased: false,
            flush: 0,
            flush_began: 0,
            flushed: false,
            printed: None,
            began: timer::now(),
            t_done: timer::now(),
            passes: 0,
        })
    }

    fn fail(&mut self, why: String) {
        if self.error.is_none() {
            println!("install: {why}");
            self.error = Some(why);
        }
        self.phase = Phase::Failed;
    }

    /// A DMA-able buffer of at least `need` bytes, from the pool if it has one.
    fn buffer(&mut self, need: usize) -> Option<Buffer> {
        let n = need.max(layout::SECTOR).next_multiple_of(4096);
        if let Some(i) = self.pool.iter().position(|b| b.len() == n) {
            return Some(self.pool.remove(i));
        }
        Buffer::new(n)
    }

    fn give(&mut self, buf: Buffer) {
        if self.pool.len() < WINDOW + 2 {
            self.pool.push(buf);
        }
    }

    fn release(&mut self, i: usize) {
        let buf = self.slots[i].buf.take();
        self.slots[i] = Slot::empty();
        if let Some(buf) = buf {
            self.give(buf);
        }
    }

    /// True for the stages whose bytes are read back before the install moves
    /// on. The erase stage is not one of them, nor the final flush.
    fn verifies(&self) -> bool {
        !matches!(self.phase, Phase::Erase | Phase::Flush)
    }

    fn free_slot(&self) -> Option<usize> {
        self.slots.iter().position(|s| s.state == State::Free)
    }

    fn busy(&self) -> usize {
        self.slots.iter().filter(|s| s.state != State::Free).count()
    }

    /// One pass of the install. False when the install is over.
    fn step(&mut self, now: u64) -> bool {
        self.passes += 1;
        if self.cancel && !self.erased {
            for i in 0..self.slots.len() {
                if self.slots[i].id != 0 {
                    block::abandon(self.slots[i].id);
                }
                self.slots[i].buf = None;
                self.slots[i] = Slot::empty();
            }
            self.fail(String::from("cancelled"));
            return false;
        }
        self.reap(now);
        if self.error.is_some() {
            return false;
        }
        self.compare();
        if self.error.is_some() {
            return false;
        }
        self.fill();
        if self.error.is_some() {
            return false;
        }
        self.submit(now);
        if self.error.is_some() {
            return false;
        }
        // The stage is out of work of its own. Whether it is finished or only
        // waiting to be read back is `finish_stage`'s to decide: a stage that
        // has written everything and has nothing in the disk's hands still has
        // its read-back to issue, and a gate that waited for the read-back to
        // be queued as well would never let the stage end at all.
        if self.busy() == 0 && self.queue.is_empty() && self.copies.is_empty() {
            self.finish_stage();
        }
        match self.phase {
            Phase::Done | Phase::Failed => false,
            _ => true,
        }
    }

    /// Take whatever the run loop's [`block::poll`] has completed.
    fn reap(&mut self, now: u64) {
        // The flush first, and nothing else is looked at while it is out: the
        // stage has no other business, and the pass costs one comparison and
        // one look at the request table. A device with no flush to ask for is
        // completed in `step`, so anything still numbered here is one the disk
        // took and has not yet answered.
        if self.flush != 0 {
            let Some(r) = self.dev.flush_done(self.flush) else { return };
            self.flush = 0;
            match r {
                Ok(()) => self.phase = Phase::Done,
                Err(e) => self.fail(format!("the disk refused a flush: {}", e.text())),
            }
            return;
        }
        for i in 0..self.slots.len() {
            let state = self.slots[i].state;
            if !matches!(state, State::Writing | State::Reading | State::WritingMeta) {
                continue;
            }
            if now.saturating_sub(self.slots[i].began) > timer::us_to_ticks(STALL_US) {
                let (name, what) = (self.target.name.clone(), self.slots[i].what.clone());
                let id = self.slots[i].id;
                self.slots[i] = Slot::empty();
                block::abandon(id);
                self.fail(format!("{name} stopped answering {what}"));
                return;
            }
            let Some(done) = block::finished(self.slots[i].id) else { continue };
            match (state, done) {
                (State::Writing, Finished::Wrote(buf)) | (State::WritingMeta, Finished::Wrote(buf)) => {
                    let n = self.slots[i].total as u64;
                    let began = self.slots[i].began;
                    let copy = self.slots[i].copy;
                    let meta = state == State::WritingMeta;
                    self.slots[i] = Slot::empty();
                    self.give(buf);
                    self.written += n;
                    self.t_done = now;
                    self.pace(now, began, n);
                    if meta {
                        self.erased = true;
                    } else {
                        self.files[copy.file].issued += 1;
                    }
                }
                (State::Reading, Finished::Read(buf)) => {
                    let slot = &mut self.slots[i];
                    slot.buf = Some(buf);
                    slot.crc = layout::Crc::new();
                    slot.at = 0;
                    slot.state = State::Comparing;
                }
                (_, Finished::Failed) => {
                    let what = self.slots[i].what.clone();
                    self.slots[i] = Slot::empty();
                    self.fail(format!("the disk refused {what}"));
                    return;
                }
                (_, _) => {}
            }
        }
    }

    fn pace(&mut self, now: u64, began: u64, bytes: u64) {
        if bytes == 0 {
            return;
        }
        let us = timer::ticks_to_us(now.saturating_sub(began)).max(1);
        let per = bytes * 1_000_000 / us;
        self.rate = if self.rate == 0 { per } else { (self.rate * 7 + per) / 8 };
        self.samples += 1;
    }

    /// Hash read-back bytes, a step per slot, and compare what is complete.
    fn compare(&mut self) {
        let mut budget = HASH_STEP;
        for i in 0..self.slots.len() {
            if self.slots[i].state != State::Comparing {
                continue;
            }
            while budget > 0 && self.slots[i].at < self.slots[i].total {
                let n = (self.slots[i].total - self.slots[i].at).min(budget);
                let slot = &mut self.slots[i];
                match slot.buf.as_ref() {
                    Some(buf) => slot.crc.update(&buf.bytes()[slot.at..slot.at + n]),
                    None => break,
                }
                slot.at += n;
                budget -= n;
            }
            if self.slots[i].at < self.slots[i].total {
                continue;
            }
            let got = self.slots[i].crc.value();
            let (want, what) = (self.slots[i].want, self.slots[i].what.clone());
            self.release(i);
            if got != want {
                self.fail(format!("{} came back wrong", what));
                return;
            }
        }
    }

    /// Move one step of the stick into one chunk. The only synchronous read of a
    /// pass, and the only chunk that can be half-read.
    fn fill(&mut self) {
        if self.phase != Phase::Copy {
            return;
        }
        if let Some(i) = self.slots.iter().position(|s| s.state == State::Filling) {
            self.fill_step(i);
            return;
        }
        if self.busy() >= WINDOW {
            return;
        }
        let Some(copy) = self.copies.front().copied() else { return };
        let Some(i) = self.free_slot() else { return };
        let total = copy.sectors as usize * layout::SECTOR;
        let Some(buf) = self.buffer(total) else {
            self.fail(String::from("out of memory for another request"));
            return;
        };
        self.copies.pop_front();
        self.slots[i] = Slot {
            state: State::Filling,
            id: 0,
            buf: Some(buf),
            copy,
            total,
            crc: layout::Crc::new(),
            want: 0,
            at: 0,
            began: timer::now(),
            what: format!("{} at {}", self.files[copy.file].path, copy.off),
        };
        self.fill_step(i);
    }

    /// Read one [`READ_STEP`] piece of the chunk in slot `i` and submit the
    /// chunk when it is whole. A read that finds the volume held by another
    /// reader is not an error: the same piece is asked for on the next pass,
    /// which is why the chunk keeps its place in the slot.
    fn fill_step(&mut self, i: usize) {
        let copy = self.slots[i].copy;
        let at = self.slots[i].at;
        let total = self.slots[i].total;
        let path = self.files[copy.file].path;
        // The chunk covers whole sectors, and a file's last chunk ends inside
        // one. Only the bytes the file has are read; the rest of the sector is
        // zeroed here, so what reaches the disk does not depend on what the
        // buffer held before, and the checksum covers the same bytes.
        let left = (self.files[copy.file].size - copy.off) as usize;
        let want = (total - at).min(READ_STEP);
        let ask = want.min(left.saturating_sub(at));
        let mut got = 0usize;
        let mut err = String::new();
        if let Some(buf) = self.slots[i].buf.as_mut() {
            if ask > 0 {
                match vfs::boot_read(path, copy.off + at as u64, &mut buf.bytes_mut()[at..at + ask]) {
                    Err(()) => return,
                    Ok(Err(e)) => err = e,
                    Ok(Ok(n)) => got = n,
                }
            }
            if want > got {
                // Whatever the file does not fill, including all of a piece
                // past its end, is written as zeros rather than as the bytes
                // this buffer carried last time.
                buf.bytes_mut()[at + got..at + want].fill(0);
            }
        }
        if got != ask {
            self.fail(if err.is_empty() {
                format!("{path} gave {got} bytes where {} were asked for", ask)
            } else {
                err
            });
            return;
        }
        {
            let slot = &mut self.slots[i];
            if let Some(buf) = slot.buf.as_ref() {
                slot.crc.update(&buf.bytes()[at..at + want]);
            }
            slot.at = at + want;
        }
        if self.slots[i].at < total {
            return; // the next pass reads the rest of it
        }
        let value = self.slots[i].crc.value();
        self.files[copy.file].crcs[copy.chunk] = value;
        self.staged.push(Verify {
            lba: copy.dst,
            sectors: copy.sectors,
            want: value,
            what: format!("{} at {}", path, copy.off),
        });
        let mut slot = core::mem::take(&mut self.slots[i]);
        let buf = slot.buf.take().expect("a filling slot holds its buffer");
        let what = core::mem::take(&mut slot.what);
        let began = slot.began;
        self.slots[i] = Slot::default();
        self.submit_write(i, buf, copy.dst, copy.sectors, copy, State::Writing, began, what);
    }

    fn submit_write(&mut self, i: usize, buf: Buffer, lba: u64, sectors: u64, copy: Copy, state: State, began: u64, what: String) {
        let runs = [(lba, sectors)];
        match self.dev.write_async(&runs, buf) {
            Ok(id) => {
                self.slots[i] = Slot {
                    state,
                    id,
                    buf: None,
                    copy,
                    total: sectors as usize * layout::SECTOR,
                    crc: layout::Crc::new(),
                    want: 0,
                    at: 0,
                    began,
                    what,
                };
                if state == State::WritingMeta {
                    self.erased = true;
                }
            }
            Err(buf) => {
                self.give(buf);
                self.fail(format!("{} would not take a request", self.target.name));
            }
        }
    }

    /// Issue one request this pass: a read-back while checking, otherwise the
    /// next job of the stage.
    fn submit(&mut self, now: u64) {
        if self.busy() >= WINDOW {
            return;
        }
        let Some(i) = self.free_slot() else { return };
        if self.checking {
            if let Some(v) = self.verify.front().cloned() {
                let total = v.sectors as usize * layout::SECTOR;
                let Some(buf) = self.buffer(total) else {
                    self.fail(String::from("out of memory for another request"));
                    return;
                };
                self.verify.pop_front();
                let runs = [(v.lba, v.sectors)];
                return match self.dev.read_async(&runs, buf) {
                    Ok(id) => {
                        self.slots[i] = Slot {
                            state: State::Reading,
                            id,
                            buf: None,
                            copy: Copy { dst: v.lba, sectors: v.sectors, ..Default::default() },
                            total,
                            crc: layout::Crc::new(),
                            want: v.want,
                            at: 0,
                            began: now,
                            what: v.what.clone(),
                        };
                    }
                    Err(buf) => {
                        self.give(buf);
                        self.fail(format!("{} would not take a read", self.target.name));
                    }
                };
            }
        }
        if self.phase == Phase::Copy {
            return; // the copy is driven by `fill`, which owns its own writes
        }
        let Some(job) = self.queue.front().copied() else { return };
        let total = job.sectors as usize * layout::SECTOR;
        let Some(mut buf) = self.buffer(total) else {
            self.fail(String::from("out of memory for another request"));
            return;
        };
        self.vol.bytes_of(job, &mut buf.bytes_mut()[..total]);
        let what = describe(job);
        // The erase and the flush are not read back: the first writes zeros
        // over space nothing of the new system is in yet, and the second is a
        // command, not data. A checksum kept for them would be a checkpoint
        // with no read to compare it against, and the stage would never end.
        if self.verifies() {
            let mut crc = layout::Crc::new();
            crc.update(&buf.bytes()[..total]);
            self.staged.push(Verify { lba: job.lba, sectors: job.sectors, want: crc.value(), what: what.clone() });
        }
        self.queue.pop_front();
        let copy = Copy { dst: job.lba, sectors: job.sectors, ..Default::default() };
        self.submit_write(i, buf, job.lba, job.sectors, copy, State::WritingMeta, now, what);
    }

    /// A stage is out of jobs: check what it wrote, then start the next one.
    fn finish_stage(&mut self) {
        if !self.verifies() {
            self.staged.clear();
        }
        if self.checking {
            if self.busy() != 0 || !self.verify.is_empty() || !self.staged.is_empty() {
                return; // the read-back of this stage is still going
            }
            self.checking = false;
            // The next stage asks for buffers of another size.
            self.pool.clear();
            self.phase = match self.phase {
                Phase::Erase => {
                    self.queue = VecDeque::from(self.vol.table_jobs());
                    Phase::Table
                }
                Phase::Table => {
                    self.queue = VecDeque::from(self.vol.volume_jobs());
                    Phase::Volume
                }
                Phase::Volume => {
                    self.build_copies();
                    Phase::Copy
                }
                Phase::Copy => {
                    self.queue = VecDeque::from(self.vol.commit_jobs());
                    Phase::Commit
                }
                Phase::Commit => Phase::Flush,
                other => other,
            };
            return;
        }
        if self.phase == Phase::Flush && !self.flushed {
            // Its own pass, so the stage is announced before the disk is asked
            // to write back what it holds, and this is where the whole install
            // would have stood and waited: `flush_async` submits the request
            // and comes back, and the answer is taken in `reap`, on a pass the
            // run loop was making anyway. The line "flushing the disk" is
            // therefore true in the only sense it can be - a request is in the
            // disk's hands - and a stage is never on the screen with no
            // request behind it.
            match self.dev.flush_async() {
                block::Flush::Queued(id) => {
                    self.flush = id;
                    self.flushed = true;
                }
                block::Flush::Busy => {
                    // The disk still has the tail of the copy in its hand,
                    // which at these sizes is the normal answer: asking again
                    // costs one call on the next pass. It is also the answer
                    // when a port has gone away, so the ask carries a deadline
                    // - a stage cannot be left asking for ever.
                    let now = timer::now();
                    if self.flush_began == 0 {
                        self.flush_began = now;
                    } else if now.saturating_sub(self.flush_began) > timer::us_to_ticks(FLUSH_GIVE_UP_US) {
                        self.fail(String::from("the disk never took a flush"));
                    }
                }
                // Nothing to push out: the device writes through, or takes no
                // writes. A withdrawn target answers the same way here, so it
                // is checked - the data is not on that disk.
                block::Flush::Unsupported => {
                    if self.dev.gone() {
                        self.fail(format!("the disk refused a flush: {}", block::Error::Gone.text()));
                    } else {
                        self.phase = Phase::Done;
                    }
                }
            }
            return;
        }
        if matches!(self.phase, Phase::Erase | Phase::Flush) || self.staged.is_empty() {
            self.checking = true; // a stage with nothing to prove passes at once
            return;
        }
        self.verify = VecDeque::from(core::mem::take(&mut self.staged));
        self.checking = true;
    }

    /// The payload chunks, in the order the copy does them.
    fn build_copies(&mut self) {
        for item in self.vol.copy_order() {
            let Some(file) = self.files.iter().position(|f| f.item == item) else { continue };
            let size = self.files[file].size;
            let mut chunk = 0usize;
            let mut off = 0u64;
            while off < size {
                let n = CHUNK.min(size - off);
                self.copies.push_back(Copy {
                    file,
                    off,
                    chunk,
                    dst: self.vol.data_lba_of(item, off),
                    sectors: n.div_ceil(layout::SECTOR as u64),
                });
                chunk += 1;
                off += n;
            }
        }
    }

    fn progress(&self) -> Progress {
        let step = match self.phase {
            Phase::Copy if !self.copies.is_empty() => format!("{} of {}", self.copies[0].file_name(&self.files), self.files[self.copies[0].file].path),
            other => String::from(other.phase_word()),
        };
        let left = self.total.saturating_sub(self.written);
        let steady = self.samples >= STABLE_SAMPLES && self.written >= STABLE_BYTES;
        let mut flight = 0;
        for i in 0..self.slots.len() {
            if self.slots[i].id != 0 {
                flight += 1;
            }
        }
        Progress {
            phase: self.phase,
            step,
            flight,
            queued: self.queue.len() + self.copies.len() + self.verify.len() + self.staged.len(),
            done: self.written,
            total: self.total,
            eta_us: if steady && self.rate > 0 { left * 1_000_000 / self.rate } else { 0 },
            stable: steady,
            error: self.error.clone(),
            target: self.target.name.clone(),
            can_cancel: !self.erased,
        }
    }
}

impl Copy {
    fn file_name(&self, files: &[File]) -> String {
        files[self.file].path.to_string()
    }
}

impl Phase {
    fn phase_word(self) -> &'static str {
        self.word()
    }
}

fn describe(job: Job) -> String {
    match job.what {
        What::Zero => String::from("the erase"),
        What::Mbr => String::from("the protective record"),
        What::PrimaryHeader => String::from("the partition header"),
        What::PrimaryArray | What::BackupArray => String::from("the partition entries"),
        What::BackupHeader => String::from("the backup partition header"),
        What::BootSector => String::from("the file system's boot sector"),
        What::FsInfo => String::from("the file system's free space record"),
        What::Fat(_) => String::from("the file allocation table"),
        What::Dir { item, files: _ } => format!("folder {}", item),
    }
}

/// Stepped from the run loop while an install may be running. The cost when none
/// is is one load.
pub fn poll(now: u64) {
    if !ACTIVE.load(Ordering::Relaxed) {
        return;
    }
    let mut engine = ENGINE.lock();
    // `start` raises the flag before it has an engine to put here, and lowers it
    // itself if there will be none.
    let Some(e) = engine.as_mut() else { return };
    // Announce the stage whenever the run has moved to a different one. The
    // copy stage reports through `progress`, which the desktop reads; the line
    // is for the log and for anything watching the console.
    let running = e.step(now);
    if e.printed != Some(e.phase.word()) {
        e.printed = Some(e.phase.word());
        println!("install: {}", e.phase.word());
    }
    if running {
        return;
    }
    let ok = e.phase == Phase::Done;
    let err = e.error.take();
    // After a failure the other requests may still be with the disk. Their
    // buffers are the block layer's to free once the disk lets go of them.
    for s in e.slots.iter().filter(|s| s.id != 0) {
        block::abandon(s.id);
    }
    // Same for a flush still in the disk's hands: its request is the block
    // layer's to free once the disk lets go, and until then the layer must
    // keep being stepped, which is what `abandon` leaves it doing.
    if e.flush != 0 {
        block::abandon(e.flush);
    }
    let name = e.target.name.clone();
    let (began, wrote, passes) = (e.began, e.written, e.passes);
    let from = vfs::boot_label();
    *engine = None;
    ACTIVE.store(false, Ordering::Release);
    drop(engine);
    println!(
        "install: took {} us, {} bytes written, {} passes",
        timer::ticks_to_us(now.saturating_sub(began)),
        wrote,
        passes
    );
    let end = match err {
        Some(e) if e == *"cancelled" => {
            println!("install: cancelled; {name} was left alone");
            Err(String::from("the install was cancelled"))
        }
        Some(e) => {
            println!("install: failed: {e}");
            Err(format!("{name}: {e}"))
        }
        None if ok => {
            println!("install: {name} now holds Bramble. Take out the stick and restart to use it.");
            Ok(String::from("the installation was successful"))
        }
        None => Err(String::from("the install stopped")),
    };
    *LAST.lock() = Some(match &end {
        Ok(m) => Ok(m.clone()),
        Err(m) => Err(format!("{m} (from {})", from.trim())),
    });
}

/// The words `install --help` and the manual page give. The command and the app
/// are both thin over the engine, so this is the one place the rules are stated.
pub const HELP: &str = "\
install - put a copy of Bramble from the startup disk onto this machine's own disk

  install            list the disks an install could go on
  install -l         the same list
  install DISK       what would be erased, and the confirmation to pass back
  install -r DISK -y CONFIRM
                     install onto DISK, where CONFIRM is the confirmation the
                     previous command printed. Nothing is written before it.

  install status     how far the install has got, in tab-separated fields
  install cancel     stop, while the disk has not been touched yet

Only an administrator can start an install. The disk the computer started from
is never a target, and neither is a removable disk, a write-protected one, one
the system keeps files or swap on, or one whose driver cannot queue a request.
Volumes on the chosen disk are ejected before it is erased. The work is done by
the kernel in the background, a small piece at a time, and an install that fails
or loses power leaves a disk that does not boot, never a half installed one that
seems to. The copy is checked against the startup disk before
the command says it worked.
";

/// One line of the `install` answer for `ctl`, with the verbs the app uses. The
/// control panel and the command go through here, so neither can be given a rule
/// the other does not enforce.
pub fn ctl(me: &crate::accounts::Account, rest: &str) -> String {
    let mut words = rest.split_whitespace();
    match words.next().unwrap_or("list") {
        "list" | "-l" => list_text(),
        "plan" => match words.next().and_then(|s| s.parse::<u32>().ok()) {
            Some(id) => plan_text(id),
            None => String::from("error\tusage: install plan DISK-ID\n"),
        },
        "run" => {
            let id = words.next().and_then(|s| s.parse::<u32>().ok());
            let want = words.next().unwrap_or("");
            match id {
                Some(id) => match start(id, want, me.is_admin()) {
                    Ok(text) => format!("ok\t{text}\n"),
                    Err(e) => format!("error\t{e}\n"),
                },
                None => String::from("error\tusage: install run DISK-ID CONFIRM\n"),
            }
        }
        "status" => status_text(),
        "cancel" => match cancel() {
            Ok(text) => format!("ok\t{text}\n"),
            Err(e) => format!("error\t{e}\n"),
        },
        other => format!("error\tinstall: unknown request {other}\n"),
    }
}

/// The command line, which is the same rules in a different shape.
pub fn command(args: &[String], admin: bool) -> (String, i32) {
    let mut list = false;
    let mut run = false;
    let mut yes = false;
    let mut disk: Option<u32> = None;
    let mut confirm: Option<String> = None;
    let mut verb: Option<String> = None;
    let mut bad = None;
    for a in args {
        let w = a.as_str();
        if let Some(f) = w.strip_prefix("--") {
            match f {
                "list" => list = true,
                "run" => run = true,
                "yes" => yes = true,
                "confirm" => confirm = Some(String::new()),
                "help" => return (HELP.to_string(), 0),
                _ => bad = Some(format!("install: unknown option --{f}")),
            }
            continue;
        }
        if w == "-h" || w == "--help" {
            return (HELP.to_string(), 0);
        }
        if w.starts_with('-') && w.len() > 1 {
            // `-yCONFIRM` and `-rDISK` carry their value glued on, so a script
            // can pass the plan's token without the word order mattering.
            if let Some(t) = w.strip_prefix("-y") {
                yes = true;
                if !t.is_empty() {
                    confirm = Some(t.to_string());
                }
                continue;
            }
            if let Some(d) = w.strip_prefix("-r") {
                run = true;
                if let Ok(id) = d.parse::<u32>() {
                    disk = Some(id);
                    continue;
                }
            }
            for c in w[1..].chars() {
                match c {
                    'l' => list = true,
                    'r' => run = true,
                    'y' => yes = true,
                    _ => bad = Some(format!("install: unknown option -{c}")),
                }
            }
            continue;
        }
        if let Ok(id) = w.parse::<u32>() {
            disk = Some(id);
        } else if w.len() >= 8 && w.chars().all(|c| c.is_ascii_hexdigit()) && (run || confirm.is_some()) {
            // The confirmation from `install DISK`. Only a word of its shape,
            // and only where a run was asked for, so a mistyped disk name is
            // still reported as one.
            confirm = Some(w.to_string());
        } else if matches!(w, "status" | "cancel" | "help") {
            verb = Some(w.to_string());
        } else if COPIED.iter().any(|p| p.rsplit('/').next() == Some(w)) {
            bad = Some(format!("install: {w} is part of the system being copied, not a disk; name a disk by its id, as install -l shows"));
        } else {
            bad = Some(format!("install: {w} is not a disk"));
        }
    }
    if let Some(e) = bad {
        return (format!("{e}\n"), 2);
    }
    match verb.as_deref() {
        Some("help") => return (HELP.to_string(), 0),
        Some("status") => return (status_text(), 0),
        Some("cancel") => {
            return match cancel() {
                Ok(t) => (format!("{t}\n"), 0),
                Err(e) => (format!("install: {e}\n"), 1),
            }
        }
        _ => {}
    }
    if run {
        let Some(id) = disk else {
            return (format!("usage: install -r DISK -y CONFIRM, where CONFIRM is the confirmation from install DISK\n{HELP}"), 2);
        };
        if !yes {
            return (String::from("install: an install erases the disk, so it needs -y as well as the confirmation\n"), 1);
        }
        let Some(claim) = confirm.clone().filter(|c| !c.is_empty()) else {
            let mut out = plan_text(id);
            out.push_str("install: nothing was written. Check the disk above, then run the same command with the confirmation it lists.\n");
            return (field_after(&out, "token").map(|t| format!("{out}or: install -r {id} -y {t}\n")).unwrap_or(out), 1);
        };
        return match start(id, &claim, admin) {
            Ok(t) => (format!("{t}\n"), 0),
            Err(e) => (format!("install: {e}\n"), 1),
        };
    }
    if let Some(id) = disk {
        if list {
            return (list_text(), 0);
        }
        return (plan_text(id), 0);
    }
    (list_text(), 0)
}

fn field_after(text: &str, field: &str) -> Option<String> {
    text.lines().find(|l| l.starts_with(&format!("{field}\t"))).map(|l| l.split_once('\t').expect("tab").1.to_string())
}
