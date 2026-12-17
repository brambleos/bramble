use alloc::boxed::Box;

use super::{Error, STORE, STORE_MAX, STORE_SPARE, SYSTEM_DIR, human};
use crate::fs::bfs::{self, Bfs};
use crate::fs::{FileSystem, Ino};
use crate::{block, println};

const MIB: u64 = 1 << 20;
const GROW_MIN: u64 = 64 << 20;
const STEP: u64 = 64 << 20;
const BSU: u64 = bfs::BS as u64;

fn wanted(file: u64, free: u64) -> u64 {
    ((file + free).saturating_sub(STORE_SPARE) / 2).min(STORE_MAX) & !(MIB - 1)
}

fn open(fat: &mut dyn FileSystem, ino: Ino, dev: &block::Handle) -> Result<Bfs, Error> {
    fat.extents(ino).and_then(|ext| bfs::Dev::new(dev.clone(), &ext)).and_then(|d| Bfs::open(d, false))
}

pub(super) fn grow(fat: &mut dyn FileSystem, ino: Ino, dev: &block::Handle, device: &str, mut store: Bfs) -> Result<Box<dyn FileSystem>, Error> {
    let now = store.blocks() * BSU;
    let (Ok(file), Ok((_, free))) = (fat.meta(ino).map(|m| m.size), fat.usage()) else { return Ok(Box::new(store)) };
    let want = wanted(file, free);
    if want < GROW_MIN || want * 4 < now * 5 || store.commit().is_err() {
        return Ok(Box::new(store));
    }
    arm(dev);
    let r = extend(fat, ino, dev, device, store, file, want);
    disarm();
    r
}

fn extend(fat: &mut dyn FileSystem, ino: Ino, dev: &block::Handle, device: &str, store: Bfs, file: u64, want: u64) -> Result<Box<dyn FileSystem>, Error> {
    let now = store.blocks() * BSU;
    let mut size = file;
    while size < want {
        let next = (size + STEP).min(want);
        match fat.extend(ino, next) {
            Ok(()) => size = next,
            Err(Error::Unsupported) => break,
            Err(e) => {
                if cfg!(feature = "wyse") {
                    println!("mount: {device}: {SYSTEM_DIR}/{STORE} could not take more of the disk ({})", e.text());
                } else {
                    println!("mount: {device}: {SYSTEM_DIR}/{STORE} could not take more of the card ({})", e.text());
                }
                break;
            }
        }
    }
    if let Err(e) = fat.sync() {
        println!("mount: {device}: {}", e.text());
        return Ok(Box::new(store));
    }
    let blocks = size.min(want) / BSU;
    if blocks <= store.blocks() {
        return Ok(Box::new(store));
    }
    let mut bigger = match open(fat, ino, dev) {
        Ok(b) => b,
        Err(e) => {
            println!("mount: {device}: {SYSTEM_DIR}/{STORE} could not grow ({}); it stays at {}", e.text(), human(now));
            return Ok(Box::new(store));
        }
    };
    drop(store);
    match bigger.grow(blocks) {
        Ok(total) => {
            if total * BSU > now {
                println!("mount: {device}: {SYSTEM_DIR}/{STORE} grew from {} to {}", human(now), human(total * BSU));
            }
            Ok(Box::new(bigger))
        }
        Err(e) => {
            println!("mount: {device}: {SYSTEM_DIR}/{STORE} could not grow ({}); it stays at {}", e.text(), human(now));
            drop(bigger);
            open(fat, ino, dev).map(|b| Box::new(b) as Box<dyn FileSystem>)
        }
    }
}

#[cfg(all(feature = "qemu-exit", not(feature = "virt")))]
fn arm(dev: &block::Handle) {
    let mut line = [0u8; 256];
    let n = crate::mailbox::command_line(&mut line).unwrap_or(0);
    let at = line[..n]
        .split(|&c| c == b' ' || c == b'\n' || c == 0)
        .find_map(|w| w.strip_prefix(b"storegrow.cut=").and_then(|v| core::str::from_utf8(v).ok()).and_then(|v| v.parse::<u64>().ok()))
        .unwrap_or(0);
    *block::TRIP.lock() = (dev.info.id, 0, at);
}

#[cfg(not(all(feature = "qemu-exit", not(feature = "virt"))))]
fn arm(_dev: &block::Handle) {}

#[cfg(feature = "qemu-exit")]
fn disarm() {
    let mut t = block::TRIP.lock();
    if t.0 != 0 {
        println!("storegrow: the grow took {} writes", t.1);
    }
    *t = (0, 0, 0);
}

#[cfg(not(feature = "qemu-exit"))]
fn disarm() {}
