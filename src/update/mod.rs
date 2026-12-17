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

pub fn board() -> Option<&'static str> {
    if cfg!(feature = "virt") {
        None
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

fn card<R>(write: bool, f: impl FnOnce(&mut dyn FileSystem, Ino) -> Result<R, String>) -> Result<R, String> {
    match vfs::with(|v| {
        v.boot_files(|fs, root, read_only| {
            if write && read_only {
                Err(String::from(if cfg!(feature = "wyse") { "the disk is read-only" } else { "the card is read-only" }))
            } else {
                f(fs, root)
            }
        })
    }) {
        Some(Some(r)) => r,
        Some(None) => Err(String::from(if cfg!(feature = "wyse") {
            "there is no Bramble disk with a FAT boot partition"
        } else {
            "there is no Bramble card with a FAT boot partition"
        })),
        None => Err(String::from("the file system is busy; try again")),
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
    card(false, |fs, root| read_in(fs, root, name, max))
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
    let data = read(plan::STATE, STATE_MAX).ok().flatten()?;
    plan::parse_state(core::str::from_utf8(&data).ok()?)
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
    let part = format!("{name}{}", plan::PART);
    card(true, |fs, root| {
        let ino = ensure(fs, root, &part)?;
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
        settle(fs, root, name, &part)
    })
}

pub fn remove(name: &str) -> Result<(), String> {
    guard(name)?;
    card(true, |fs, root| match fs.remove(root, name) {
        Ok(()) | Err(Error::NotFound) => fs.sync().map_err(text),
        Err(e) => Err(format!("cannot remove {name}: {}", text(e))),
    })
}

pub fn save_state(s: &State) -> Result<(), String> {
    write(plan::STATE, s.text().as_bytes())
}

pub fn free() -> Result<u64, String> {
    card(false, |fs, _| fs.usage().map(|u| u.1).map_err(text))
}

fn hash_file(fs: &mut dyn FileSystem, root: Ino, name: &str) -> Result<(u64, [u8; 64]), String> {
    let ino = fs.lookup(root, name).map_err(|e| format!("{name}: {}", text(e)))?;
    let size = fs.meta(ino).map_err(text)?.size;
    let mut h = Sha512::new();
    let mut buf = vec![0u8; READ_CHUNK];
    let mut at = 0u64;
    while at < size {
        let want = ((size - at) as usize).min(READ_CHUNK);
        let got = fs.read(ino, at, &mut buf[..want]).map_err(|e| format!("cannot read {name} back: {}", text(e)))?;
        if got == 0 {
            break;
        }
        h.update(&buf[..got]);
        at += got as u64;
    }
    Ok((at, h.finish()))
}

pub fn check_on_card(name: &str, size: u64, digest: &[u8; 64]) -> Result<(), String> {
    guard(name)?;
    let (got, d) = card(false, |fs, root| hash_file(fs, root, name))?;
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
        let part = format!("{name}{}", plan::PART);
        let ino = card(true, |fs, root| {
            let ino = ensure(fs, root, &part)?;
            fs.truncate(ino, 0).map_err(text)?;
            Ok(ino)
        })?;
        Ok(Download { name: name.to_string(), part, ino, hash: Sha512::new(), size: 0 })
    }

    pub fn push(&mut self, data: &[u8]) -> Result<(), String> {
        let (ino, at) = (self.ino, self.size);
        card(true, |fs, _| {
            let mut done = 0;
            while done < data.len() {
                let n = fs.write(ino, at + done as u64, &data[done..]).map_err(|e| format!("cannot write the download: {}", text(e)))?;
                if n == 0 {
                    return Err(String::from(if cfg!(feature = "wyse") { "the disk is full" } else { "the card is full" }));
                }
                done += n;
            }
            Ok(())
        })?;
        self.hash.update(data);
        self.size += data.len() as u64;
        Ok(())
    }

    pub fn finish(self, want: &plan::File) -> Result<Staged, String> {
        let streamed = self.hash.finish();
        let (name, part, size) = (self.name, self.part, self.size);
        let r = plan::check_file(want, size, &streamed).and_then(|_| {
            card(true, |fs, root| {
                fs.sync().map_err(text)?;
                let (got, digest) = hash_file(fs, root, &part)?;
                plan::check_file(want, got, &digest).map_err(|e| {
                    if cfg!(feature = "wyse") {
                        format!("after writing it to the disk, {e}")
                    } else {
                        format!("after writing it to the card, {e}")
                    }
                })?;
                settle(fs, root, &name, &part)
            })
        });
        match r {
            Ok(()) => Ok(Staged { name, size, digest: streamed }),
            Err(e) => {
                let _ = card(true, |fs, root| fs.remove(root, &part).and_then(|_| fs.sync()).map_err(text));
                Err(e)
            }
        }
    }

    pub fn abandon(self) {
        let part = self.part;
        let _ = card(true, |fs, root| fs.remove(root, &part).and_then(|_| fs.sync()).map_err(text));
    }
}

pub fn staged_ok(s: &State, board: &str) -> Result<(), String> {
    for role in [plan::Role::Kernel, plan::Role::Initramfs] {
        let name = s.slot.name(role, board);
        let f = s.files.iter().find(|f| f.name == name).ok_or_else(|| format!("the update has no record of {name}; run softwareupdate -i again"))?;
        check_on_card(&f.name, f.size, &f.digest)?;
    }
    let tryboot = read(plan::TRYBOOT, plan::CONFIG_MAX)?.ok_or("tryboot.txt is missing; run softwareupdate -i again")?;
    let tryboot = String::from_utf8(tryboot).map_err(|_| String::from("tryboot.txt is not text"))?;
    if plan::committed(&tryboot, board)? != s.slot {
        return Err(String::from("tryboot.txt does not start the downloaded update; run softwareupdate -i again"));
    }
    Ok(())
}

#[cfg(feature = "qemu")]
pub fn tryboot() -> Result<&'static str, String> {
    println!("update: tryboot flag set (simulated: QEMU has no Raspberry Pi firmware)");
    Ok("simulated")
}

#[cfg(all(not(feature = "qemu"), not(feature = "virt")))]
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

#[cfg(all(not(feature = "qemu"), feature = "virt"))]
pub fn tryboot() -> Result<&'static str, String> {
    Err(String::from("this computer has no Raspberry Pi firmware"))
}

pub fn boot() {
    let Some(board) = board() else { return };
    let run = running();
    let flag = initrd::TRYBOOT.load(Ordering::Relaxed);
    if flag != u64::MAX {
        println!("update: the firmware says tryboot={flag}");
    }
    let Some(s) = state() else {
        if run.marked {
            println!("update: Bramble {} ({board})", run.version);
        }
        return;
    };
    match plan::on_boot(Some(&s), &run, board) {
        Start::Trial => {
            println!("update: trying Bramble {} from slot {}; it is kept once this start is healthy", s.version, s.slot.word());
            DUE.store(0, Ordering::Relaxed);
            TRIAL.store(PENDING, Ordering::Release);
        }
        Start::FellBack => {
            let failed = plan::fell_back(&s, &run);
            println!("update: {}", failed.note);
            if let Err(e) = save_state(&failed) {
                println!("update: cannot record the fallback: {e}");
            }
            if let Err(e) = remove(plan::TRYBOOT) {
                println!("update: {e}");
            }
        }
        Start::Normal => {
            println!("update: Bramble {} ({board}, {} {})", run.version, s.phase.word(), s.version);
            if matches!(s.phase, Phase::Committed | Phase::Failed)
                && let Err(e) = remove(plan::TRYBOOT)
            {
                println!("update: {e}");
            }
        }
    }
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
    let config = config()?;
    if let Some(text) = plan::commit_config(&config, board, s.slot)? {
        write(plan::CONFIG, text.as_bytes())?;
    }
    let done = State { phase: Phase::Committed, seen: s.seen.max(s.serial), note: format!("kept after a healthy start (was {})", s.from), ..s.clone() };
    save_state(&done)?;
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
    }
}
