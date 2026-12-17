pub mod plan;

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};

use crate::fs::{FileSystem, Ino};
use crate::sha512::Sha512;
use crate::vfs::{self, Error};
use crate::{initrd, println, timer};
#[cfg(feature = "wyse")]
use plan::Record;
use plan::{Phase, Running, Slot, Staged, Start, State};

const COMMIT_AFTER_US: u64 = 20_000_000;
const RETRY_US: u64 = 5_000_000;
const RETRIES: u8 = 5;
const STATE_MAX: usize = 16 << 10;
const READ_CHUNK: usize = 64 << 10;
const IDLE: u8 = 0;
const PENDING: u8 = 1;
const DONE: u8 = 2;

static TRIAL: AtomicU8 = AtomicU8::new(IDLE);
static DUE: AtomicU64 = AtomicU64::new(0);
static TRIES: AtomicU8 = AtomicU8::new(0);
static BUSY: AtomicBool = AtomicBool::new(false);
/// When [`poll`] next asks whether this start is the trial of an update:
/// `u64::MAX` once the question is settled, which is all a pass looks at. It can
/// stay open past [`boot`] on the Wyse, where the USB stick may attach later and
/// "no state file" proves nothing until it has.
#[cfg(feature = "wyse")]
static LOOK_AT: AtomicU64 = AtomicU64::new(0);
/// Between two looks while it is open.
#[cfg(feature = "wyse")]
const LOOK_US: u64 = 1_000_000;
/// How long one step waits for another core to let go of the file system.
const HELD_US: u64 = 2_000_000;
const HELD: &str = "the file system is busy; try again";

/// Lets everything else on this core run between two steps of a long job; true
/// when the user has interrupted the command. A whole release is 27 MB, and
/// reading and hashing that in one go would stop the desktop for a second.
pub type Rest<'a> = &'a mut dyn FnMut() -> bool;

/// One step of such a job, asked again while another core has the file system.
fn step<R>(rest: Rest, mut f: impl FnMut() -> Result<R, String>) -> Result<R, String> {
    let end = timer::deadline_us(HELD_US);
    loop {
        match f() {
            Err(e) if e == HELD && timer::now() < end => {
                if rest() {
                    return Err(String::from("interrupted"));
                }
            }
            r => return r,
        }
    }
}

pub fn board() -> Option<&'static str> {
    if cfg!(feature = "virt") {
        None
    } else if cfg!(feature = "wyse") {
        Some(plan::WYSE)
    } else if cfg!(feature = "pi5") {
        Some("pi5")
    } else if cfg!(feature = "pi4") {
        Some("pi4")
    } else if cfg!(feature = "pi3") {
        Some("pi3")
    } else {
        None
    }
}

pub fn running() -> Running {
    plan::running(initrd::file(plan::MARKER), env!("CARGO_PKG_VERSION"))
}

pub struct Lock;

impl Drop for Lock {
    fn drop(&mut self) {
        BUSY.store(false, Ordering::Release);
    }
}

pub fn lock() -> Result<Lock, String> {
    if BUSY.swap(true, Ordering::AcqRel) {
        return Err(String::from("another software update is already running"));
    }
    Ok(Lock)
}

fn text(e: Error) -> String {
    e.text().to_string()
}

/// Open the boot volume, or the slot folder inside it when `dir` is given.
/// A missing folder is created on a write, which is how the first update
/// into a slot makes its folder.
fn card<R>(write: bool, dir: Option<&str>, f: impl FnOnce(&mut dyn FileSystem, Ino) -> Result<R, String>) -> Result<R, String> {
    match vfs::with(|v| {
        v.boot_files(|fs, root, read_only| {
            if write && read_only {
                return Err(String::from(if cfg!(feature = "wyse") { "the disk is read-only" } else { "the card is read-only" }));
            }
            let dir = match dir {
                None => root,
                Some(name) => match fs.lookup(root, name) {
                    Ok(ino) => ino,
                    Err(Error::NotFound) if write => fs.create(root, name, true).map_err(|e| format!("cannot make {name}/: {}", text(e)))?,
                    Err(Error::NotFound) => return Err(String::from("the slot folder is missing")),
                    Err(e) => return Err(format!("{name}/: {}", text(e))),
                },
            };
            f(fs, dir)
        })
    }) {
        Some(Some(r)) => r,
        Some(None) if vfs::boot_block().is_some() => Err(String::from(HELD)),
        Some(None) => Err(String::from(if cfg!(feature = "wyse") {
            "there is no Bramble disk with a FAT boot partition"
        } else {
            "there is no Bramble card with a FAT boot partition"
        })),
        None => Err(String::from(HELD)),
    }
}

/// Split a card or disk file name into its folder and the name inside it.
/// A name without a slash is at the root of the volume.
fn parts(name: &str) -> (Option<&str>, &str) {
    match name.split_once('/') {
        Some((dir, base)) => (Some(dir), base),
        None => (None, name),
    }
}

fn guard(name: &str) -> Result<&'static str, String> {
    let board = board().ok_or(if cfg!(feature = "wyse") {
        "this computer does not start from a disk"
    } else {
        "this computer does not start from a card"
    })?;
    if !plan::owned(name, board) {
        return Err(format!("{name} is not a file softwareupdate looks after"));
    }
    Ok(board)
}

fn read_in(fs: &mut dyn FileSystem, root: Ino, name: &str, max: usize) -> Result<Option<Vec<u8>>, String> {
    let ino = match fs.lookup(root, name) {
        Ok(i) => i,
        Err(Error::NotFound) => return Ok(None),
        Err(e) => return Err(format!("{name}: {}", text(e))),
    };
    let meta = fs.meta(ino).map_err(text)?;
    if meta.dir {
        return Err(format!("{name} is a folder"));
    }
    if meta.size > max as u64 {
        return Err(format!("{name} is larger than expected"));
    }
    let mut buf = vec![0u8; meta.size as usize];
    let mut done = 0;
    while done < buf.len() {
        let got = fs.read(ino, done as u64, &mut buf[done..]).map_err(text)?;
        if got == 0 {
            break;
        }
        done += got;
    }
    buf.truncate(done);
    Ok(Some(buf))
}

pub fn read(name: &str, max: usize) -> Result<Option<Vec<u8>>, String> {
    guard(name)?;
    let (dir, base) = parts(name);
    card(false, dir, |fs, dir| read_in(fs, dir, base, max))
}

/// The wyse slot record on the volume, if it parses; a missing file is no
/// record, and a damaged one is the same, because the loader would not trust
/// it either and would start the files at the root of the volume. `Err` is a
/// disk that did not answer, which is not the same at all: taking it for "no
/// record" would aim the next download at the set the machine runs from.
#[cfg(feature = "wyse")]
pub fn record() -> Result<Option<Record>, String> {
    let data = read(plan::RECORD, plan::RECORD_MAX)?;
    Ok(data.and_then(|d| Record::parse(core::str::from_utf8(&d).ok()?)))
}

pub fn config() -> Result<String, String> {
    let data = read(plan::CONFIG, plan::CONFIG_MAX)?.ok_or(if cfg!(feature = "wyse") {
        "there is no config.txt on the disk"
    } else {
        "there is no config.txt on the card"
    })?;
    String::from_utf8(data).map_err(|_| String::from("config.txt is not text"))
}

pub fn state() -> Option<State> {
    saved_state().ok().flatten()
}

/// The state file, or `Err` when the disk could not be asked: the difference
/// between "no update is waiting" and "nobody knows yet".
pub fn saved_state() -> Result<Option<State>, String> {
    let data = read(plan::STATE, STATE_MAX)?;
    Ok(data.and_then(|d| plan::parse_state(core::str::from_utf8(&d).ok()?)))
}

fn ensure(fs: &mut dyn FileSystem, root: Ino, name: &str) -> Result<Ino, String> {
    match fs.lookup(root, name) {
        Ok(i) => {
            if fs.meta(i).map_err(text)?.dir {
                return Err(format!("{name} is a folder"));
            }
            Ok(i)
        }
        Err(Error::NotFound) => fs.create(root, name, false).map_err(|e| format!("cannot make {name}: {}", text(e))),
        Err(e) => Err(format!("{name}: {}", text(e))),
    }
}

fn settle(fs: &mut dyn FileSystem, root: Ino, name: &str, part: &str) -> Result<(), String> {
    ensure(fs, root, name)?;
    fs.sync().map_err(text)?;
    fs.replace(root, name, part).map_err(|e| format!("cannot put {name} in place: {}", text(e)))?;
    fs.sync().map_err(text)
}

pub fn write(name: &str, data: &[u8]) -> Result<(), String> {
    guard(name)?;
    let (dir, base) = parts(name);
    let part = format!("{base}{}", plan::PART);
    card(true, dir, |fs, dir| {
        let ino = ensure(fs, dir, &part)?;
        fs.truncate(ino, 0).map_err(text)?;
        let mut done = 0;
        while done < data.len() {
            let n = fs.write(ino, done as u64, &data[done..]).map_err(|e| format!("cannot write {name}: {}", text(e)))?;
            if n == 0 {
                return Err(String::from(if cfg!(feature = "wyse") { "the disk is full" } else { "the card is full" }));
            }
            done += n;
        }
        fs.sync().map_err(text)?;
        settle(fs, dir, base, &part)
    })
}

pub fn remove(name: &str) -> Result<(), String> {
    guard(name)?;
    let (dir, base) = parts(name);
    card(true, dir, |fs, dir| match fs.remove(dir, base) {
        Ok(()) | Err(Error::NotFound) => fs.sync().map_err(text),
        Err(e) => Err(format!("cannot remove {name}: {}", text(e))),
    })
}

pub fn save_state(s: &State) -> Result<(), String> {
    write(plan::STATE, s.text().as_bytes())
}

pub fn free() -> Result<u64, String> {
    card(false, None, |fs, _| fs.usage().map(|u| u.1).map_err(text))
}

/// Read a file back off the disk and hash it, [`READ_CHUNK`] at a time with a
/// rest after each.
fn hash_file(dir: Option<&str>, name: &str, rest: Rest) -> Result<(u64, [u8; 64]), String> {
    let (ino, size) = step(rest, || {
        card(false, dir, |fs, dir| {
            let ino = fs.lookup(dir, name).map_err(|e| format!("{name}: {}", text(e)))?;
            Ok((ino, fs.meta(ino).map_err(text)?.size))
        })
    })?;
    let mut h = Sha512::new();
    let mut buf = vec![0u8; READ_CHUNK];
    let mut at = 0u64;
    while at < size {
        let want = ((size - at) as usize).min(READ_CHUNK);
        let got = step(rest, || card(false, None, |fs, _| fs.read(ino, at, &mut buf[..want]).map_err(|e| format!("cannot read {name} back: {}", text(e)))))?;
        if got == 0 {
            break;
        }
        h.update(&buf[..got]);
        at += got as u64;
        if rest() {
            return Err(String::from("interrupted"));
        }
    }
    Ok((at, h.finish()))
}

pub fn check_on_card(name: &str, size: u64, digest: &[u8; 64], rest: Rest) -> Result<(), String> {
    guard(name)?;
    let (dir, base) = parts(name);
    let (got, d) = hash_file(dir, base, rest)?;
    if got != size || &d != digest {
        return Err(if cfg!(feature = "wyse") {
            format!("{name} on the disk does not match what was checked when it was downloaded")
        } else {
            format!("{name} on the card does not match what was checked when it was downloaded")
        });
    }
    Ok(())
}

pub struct Download {
    pub name: String,
    part: String,
    ino: Ino,
    hash: Sha512,
    pub size: u64,
}

impl Download {
    pub fn begin(name: &str) -> Result<Download, String> {
        guard(name)?;
        let (dir, base) = parts(name);
        let part = format!("{base}{}", plan::PART);
        let ino = card(true, dir, |fs, dir| {
            let ino = ensure(fs, dir, &part)?;
            fs.truncate(ino, 0).map_err(text)?;
            Ok(ino)
        })?;
        Ok(Download { name: name.to_string(), part, ino, hash: Sha512::new(), size: 0 })
    }

    pub fn push(&mut self, data: &[u8], rest: Rest) -> Result<(), String> {
        let (ino, at) = (self.ino, self.size);
        step(rest, || {
            card(true, None, |fs, _| {
                let mut done = 0;
                while done < data.len() {
                    let n = fs.write(ino, at + done as u64, &data[done..]).map_err(|e| format!("cannot write the download: {}", text(e)))?;
                    if n == 0 {
                        return Err(String::from(if cfg!(feature = "wyse") { "the disk is full" } else { "the card is full" }));
                    }
                    done += n;
                }
                Ok(())
            })
        })?;
        self.hash.update(data);
        self.size += data.len() as u64;
        Ok(())
    }

    pub fn finish(self, want: &plan::File, rest: Rest) -> Result<Staged, String> {
        let streamed = self.hash.finish();
        let (name, part, size) = (self.name, self.part, self.size);
        let (dir, base) = parts(&name);
        let r = plan::check_file(want, size, &streamed).and_then(|_| {
            step(rest, || card(true, None, |fs, _| fs.sync().map_err(text)))?;
            let (got, digest) = hash_file(dir, &part, rest)?;
            plan::check_file(want, got, &digest).map_err(|e| {
                if cfg!(feature = "wyse") {
                    format!("after writing it to the disk, {e}")
                } else {
                    format!("after writing it to the card, {e}")
                }
            })?;
            step(rest, || card(true, dir, |fs, dir| settle(fs, dir, base, &part)))
        });
        match r {
            Ok(()) => Ok(Staged { name, size, digest: streamed }),
            Err(e) => {
                let _ = card(true, dir, |fs, dir| fs.remove(dir, &part).and_then(|_| fs.sync()).map_err(text));
                Err(e)
            }
        }
    }

    pub fn abandon(self) {
        let part = self.part;
        let dir = parts(&self.name).0;
        let _ = card(true, dir, |fs, dir| fs.remove(dir, &part).and_then(|_| fs.sync()).map_err(text));
    }
}

pub fn staged_ok(s: &State, board: &str, rest: Rest) -> Result<(), String> {
    #[cfg(feature = "wyse")]
    {
        if s.board != board {
            return Err(format!("the waiting update is for {}, not {board}", s.board));
        }
        if s.files.len() != 2 {
            return Err(String::from("the update has no record of its two files; run softwareupdate -i again"));
        }
        for f in &s.files {
            check_on_card(&f.name, f.size, &f.digest, rest)?;
        }
        // A record armed for another slot would mean another update is
        // waiting for the next start, and arming this one would take it over.
        if let Some(r) = record()?
            && r.armed()
            && r.trial != s.slot
        {
            return Err(String::from("another update is waiting for the next start; install it or let it be tried"));
        }
        return Ok(());
    }
    #[cfg(not(feature = "wyse"))]
    {
        for role in [plan::Role::Kernel, plan::Role::Initramfs] {
            let name = s.slot.name(role, board);
            let f = s.files.iter().find(|f| f.name == name).ok_or_else(|| format!("the update has no record of {name}; run softwareupdate -i again"))?;
            check_on_card(&f.name, f.size, &f.digest, rest)?;
        }
        let tryboot = read(plan::TRYBOOT, plan::CONFIG_MAX)?.ok_or("tryboot.txt is missing; run softwareupdate -i again")?;
        let tryboot = String::from_utf8(tryboot).map_err(|_| String::from("tryboot.txt is not text"))?;
        if plan::committed(&tryboot, board)? != s.slot {
            return Err(String::from("tryboot.txt does not start the downloaded update; run softwareupdate -i again"));
        }
        Ok(())
    }
}

#[cfg(feature = "wyse")]
pub fn tryboot() -> Result<&'static str, String> {
    // The wyse loader needs no flag: the slot record is the one-shot, and it
    // was written before the restart was asked for.
    Ok("armed")
}

#[cfg(all(feature = "qemu", not(feature = "wyse")))]
pub fn tryboot() -> Result<&'static str, String> {
    println!("update: tryboot flag set (simulated: QEMU has no Raspberry Pi firmware)");
    Ok("simulated")
}

#[cfg(all(not(feature = "qemu"), not(feature = "virt"), not(feature = "wyse")))]
pub fn tryboot() -> Result<&'static str, String> {
    if crate::mailbox::set_reboot_flags(1).is_none() {
        return Err(String::from("the firmware did not accept the tryboot flag, so the restart would not try the update; nothing was changed"));
    }
    match crate::mailbox::reboot_flags() {
        Some(v) if v & 1 == 0 => Err(String::from("the firmware did not keep the tryboot flag; nothing was changed")),
        Some(_) => {
            println!("update: tryboot flag set");
            Ok("set")
        }
        None => {
            println!("update: tryboot flag sent (the firmware cannot read it back)");
            Ok("sent")
        }
    }
}

#[cfg(all(not(feature = "qemu"), feature = "virt", not(feature = "wyse")))]
pub fn tryboot() -> Result<&'static str, String> {
    Err(String::from("this computer has no Raspberry Pi firmware"))
}

#[cfg(feature = "wyse")]
fn wyse_slot_word(v: u32) -> &'static str {
    match v {
        0 => "the files at the root of the disk",
        1 => "a",
        2 => "b",
        _ => "an unknown folder",
    }
}

pub fn boot() {
    let Some(board) = board() else { return };
    let run = running();
    #[cfg(feature = "wyse")]
    {
        let slot = initrd::BOOT_SLOT.load(Ordering::Relaxed);
        let trial = initrd::BOOT_TRIAL.load(Ordering::Relaxed);
        if slot != u32::MAX {
            if trial == plan::SLOT_NONE {
                println!("update: the loader started from {} (the good set, {})", wyse_slot_word(slot), run.version);
            } else {
                println!("update: the loader started from {} (the trial it checked, {})", wyse_slot_word(slot), run.version);
            }
        }
    }
    #[cfg(not(feature = "wyse"))]
    {
        let flag = initrd::TRYBOOT.load(Ordering::Relaxed);
        if flag != u64::MAX {
            println!("update: the firmware says tryboot={flag}");
        }
    }
    #[cfg(feature = "wyse")]
    {
        let _ = board;
        look(timer::now());
    }
    #[cfg(not(feature = "wyse"))]
    if let Err(e) = classify(&run, board) {
        println!("update: {e}");
    }
}

/// Is this start the trial of an update, the fall-back after one, or neither?
/// On the Pi this runs once, from [`boot`], when the card is up; on the Wyse the
/// disk may still be on its way, so [`look`] asks again. An error that is
/// [`HELD`] means "not answered yet", and nothing has been decided.
fn classify(run: &Running, board: &str) -> Result<(), String> {
    let Some(s) = saved_state()? else {
        if run.marked {
            println!("update: Bramble {} ({board})", run.version);
        }
        return Ok(());
    };
    #[cfg(not(feature = "wyse"))]
    let start = plan::on_boot(Some(&s), run, board);
    #[cfg(feature = "wyse")]
    let start = plan::on_boot_slot(Some(&s), run, board, tried());
    match start {
        Start::Trial => {
            if s.phase != Phase::Trying {
                save_state(&State { phase: Phase::Trying, ..s.clone() })?;
            }
            println!("update: trying Bramble {} from slot {}; it is kept once this start is healthy", s.version, s.slot.word());
            DUE.store(0, Ordering::Relaxed);
            TRIAL.store(PENDING, Ordering::Release);
            Ok(())
        }
        Start::FellBack => {
            let failed = plan::fell_back(&s, run);
            let saved = save_state(&failed);
            #[cfg(not(feature = "wyse"))]
            let cleared = remove(plan::TRYBOOT);
            // Disarmed, so the next start takes the good set whatever the loader
            // last tried. It would do that by the used mark too.
            #[cfg(feature = "wyse")]
            let cleared = record().and_then(|r| match r.filter(Record::armed) {
                Some(r) => write(plan::RECORD, r.disarm().text().as_bytes()),
                None => Ok(()),
            });
            saved.map_err(|e| format!("cannot record the fallback: {e}"))?;
            println!("update: {}", failed.note);
            cleared
        }
        Start::Normal => {
            println!("update: Bramble {} ({board}, {} {})", run.version, s.phase.word(), s.version);
            #[cfg(not(feature = "wyse"))]
            if matches!(s.phase, Phase::Committed | Phase::Failed) {
                return remove(plan::TRYBOOT);
            }
            Ok(())
        }
    }
}

/// The slot the loader is trying on this start, if it is trying one.
#[cfg(feature = "wyse")]
fn tried() -> Slot {
    match initrd::BOOT_TRIAL.load(Ordering::Relaxed) {
        1 => Slot::A,
        2 => Slot::B,
        _ => Slot::None,
    }
}

/// [`classify`], as soon as the disk can answer.
#[cfg(feature = "wyse")]
fn look(now: u64) {
    let r = if vfs::boot_block().is_some() { classify(&running(), plan::WYSE) } else { Err(String::from(HELD)) };
    let next = match r {
        Err(e) if e.ends_with(HELD) => now + timer::us_to_ticks(LOOK_US),
        Err(e) => {
            println!("update: {e}");
            u64::MAX
        }
        Ok(()) => u64::MAX,
    };
    LOOK_AT.store(next, Ordering::Relaxed);
}

/// Can this disk try an update at all? A stick written before there were slots
/// has a loader that would never look at them, and an update on it would be
/// downloaded, armed and silently not started.
pub fn can_try() -> Result<(), String> {
    #[cfg(feature = "wyse")]
    if initrd::BOOT_SLOT.load(Ordering::Relaxed) == u32::MAX {
        return Err(String::from("this disk was made before system updates existed. Write the Bramble stick again, or install Bramble again, and updates work from then on"));
    }
    Ok(())
}

fn healthy() -> bool {
    vfs::with(|v| v.can_save()).unwrap_or(false)
}

pub fn commit() -> Result<String, String> {
    let board = board().ok_or(if cfg!(feature = "wyse") {
        "this computer does not start from a disk"
    } else {
        "this computer does not start from a card"
    })?;
    let s = state().filter(|s| s.phase == Phase::Trying && s.board == board).ok_or("no update is being tried")?;
    #[cfg(not(feature = "wyse"))]
    {
        let config = config()?;
        if let Some(text) = plan::commit_config(&config, board, s.slot)? {
            write(plan::CONFIG, text.as_bytes())?;
        }
    }
    #[cfg(feature = "wyse")]
    // The trial proved healthy: it becomes the good set, and the record is
    // written like any other file here, through a .part file.
    {
        write(plan::RECORD, record()?.unwrap_or(Record::fresh()).promote(s.slot).text().as_bytes())?;
    }
    let done = State { phase: Phase::Committed, seen: s.seen.max(s.serial), note: format!("kept after a healthy start (was {})", s.from), ..s.clone() };
    save_state(&done)?;
    #[cfg(not(feature = "wyse"))]
    remove(plan::TRYBOOT)?;
    if cfg!(feature = "wyse") {
        Ok(format!(
            "Bramble {} is now the system on this disk (slot {}); {} stays as the fallback",
            s.version, s.slot.word(), s.from
        ))
    } else {
        Ok(format!(
            "Bramble {} is now the system on this card (slot {}); {} stays as the fallback",
            s.version, s.slot.word(), s.from
        ))
    }
}

pub fn poll(now: u64) {
    #[cfg(feature = "wyse")]
    if now >= LOOK_AT.load(Ordering::Relaxed) {
        look(now);
    }
    if TRIAL.load(Ordering::Acquire) != PENDING {
        return;
    }
    let due = DUE.load(Ordering::Relaxed);
    if due == 0 {
        DUE.store(now + timer::us_to_ticks(COMMIT_AFTER_US), Ordering::Relaxed);
        return;
    }
    if now < due || !healthy() {
        return;
    }
    if BUSY.swap(true, Ordering::AcqRel) {
        DUE.store(now + timer::us_to_ticks(RETRY_US), Ordering::Relaxed);
        return;
    }
    let r = commit();
    BUSY.store(false, Ordering::Release);
    match r {
        Ok(t) => {
            TRIAL.store(DONE, Ordering::Release);
            println!("update: {t}");
        }
        Err(e) => {
            let n = TRIES.fetch_add(1, Ordering::Relaxed) + 1;
            if n >= RETRIES {
                TRIAL.store(DONE, Ordering::Release);
                println!("update: could not keep the update ({e}); the next start goes back to the previous system");
            } else {
                DUE.store(now + timer::us_to_ticks(RETRY_US), Ordering::Relaxed);
                println!("update: could not keep the update yet ({e}); trying again");
            }
        }
    }
}

pub fn status_text() -> String {
    let run = running();
    let mut t = format!("running\t{}\n", run.version);
    let Some(board) = board() else {
        t.push_str("board\tnone\n");
        return t;
    };
    t.push_str(&format!("board\t{board}\n"));
    #[cfg(feature = "wyse")]
    // The same tokens the pi status uses, so the settings pane reads it:
    // a missing record means the files at the root of the volume, which is
    // the factory set.
    match record() {
        Ok(r) => t.push_str(&format!("slot\t{}\n", r.map_or(Slot::Factory, |r| r.good).word())),
        Err(e) => t.push_str(&format!("card\t{e}\n")),
    }
    #[cfg(not(feature = "wyse"))]
    match config().and_then(|c| plan::committed(&c, board)) {
        Ok(slot) => t.push_str(&format!("slot\t{}\n", slot.word())),
        Err(e) => t.push_str(&format!("card\t{e}\n")),
    }
    if let Some(s) = state().filter(|s| s.board == board) {
        t.push_str(&format!("phase\t{}\nversion\t{}\nserial\t{}\nnext\t{}\n", s.phase.word(), s.version, s.serial, s.slot.word()));
        if !s.note.is_empty() {
            t.push_str(&format!("note\t{}\n", s.note));
        }
    }
    if TRIAL.load(Ordering::Acquire) == PENDING {
        t.push_str("trial\tpending\n");
    }
    t
}

pub fn slot_word(slot: Slot) -> &'static str {
    match slot {
        Slot::Factory => "the factory set",
        Slot::A => "set A",
        Slot::B => "set B",
        Slot::None => "no set",
    }
}
