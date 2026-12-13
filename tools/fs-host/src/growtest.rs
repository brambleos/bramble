use std::path::Path;

use super::{Model, compare, step};
use crate::block::Mem;
use crate::fs::bfs::{self, Bfs, Dev, ROOT_INO};
use crate::fs::{FileSystem, Ino, S_IFREG, fat};
use crate::suites::Report;
use crate::util::Rng;

const MIB: u64 = 1 << 20;
const SPARE: u64 = 48 << 20;
const MAX: u64 = 4092 << 20;
const MIN: u64 = 64 << 20;
const STEP: u64 = 16 << 20;

fn writes(mem: &Mem) -> u64 {
    mem.0.lock().unwrap().writes
}

fn restore(mem: &Mem, data: &[u8], budget: Option<u64>, torn: u64) {
    let mut s = mem.0.lock().unwrap();
    s.data.copy_from_slice(data);
    s.budget = budget;
    s.torn = torn;
    s.cut = false;
}

fn power_on(mem: &Mem) {
    let mut s = mem.0.lock().unwrap();
    s.budget = None;
    s.cut = false;
}

fn open(mem: &Mem, blocks: u64) -> Result<Bfs, String> {
    let dev = Dev::new(mem.handle(), &[(0, blocks * 8)]).map_err(|e| e.text().to_string())?;
    Bfs::open(dev, false).map_err(|e| format!("mount: {}", e.text()))
}

fn versions(mem: &Mem) -> Vec<u32> {
    let s = mem.0.lock().unwrap();
    (0..2).filter(|i| &s.data[i * 4096..i * 4096 + 8] == b"BRAMBLFS").map(|i| u32::from_le_bytes(s.data[i * 4096 + 8..i * 4096 + 12].try_into().unwrap())).collect()
}

fn fill(fs: &mut Bfs, m: &mut Model, name: &str, len: usize, rng: &mut Rng) -> Result<(), String> {
    let e = |x: crate::fs::Error| x.text().to_string();
    let ino = fs.create(ROOT_INO, name, false).map_err(e)?;
    let data = rng.bytes(len);
    let mut at = 0;
    while at < len {
        at += fs.write(ino, at as u64, &data[at..]).map_err(e)?;
    }
    fs.commit().map_err(e)?;
    m.dirs.get_mut(&ROOT_INO).unwrap().insert(name.to_string(), ino);
    m.files.insert(ino, data);
    m.modes.insert(ino, S_IFREG | 0o644);
    Ok(())
}

fn after_cut(mem: &Mem, m: &Model, from: u64, to: u64, rng: &mut Rng) -> Result<bool, String> {
    let mut fs = open(mem, to)?;
    let size = fs.blocks();
    if size != from && size != to {
        return Err(format!("mounted at {size} blocks, neither {from} nor {to}"));
    }
    fs.check()?;
    compare(&mut fs, m, rng)?;
    let grown = fs.grow(to).map_err(|e| format!("the next grow: {}", e.text()))?;
    if grown != to {
        return Err(format!("the next grow reached {grown} blocks, not {to}"));
    }
    fs.check()?;
    compare(&mut fs, m, rng)?;
    let mut scratch = m.clone();
    for _ in 0..12 {
        step(&mut fs, &mut scratch, rng, false)?;
    }
    fs.commit().map_err(|e| e.text().to_string())?;
    drop(fs);
    let mut fs = open(mem, to)?;
    fs.check()?;
    compare(&mut fs, &scratch, rng)?;
    Ok(size == to)
}

fn cuts(rep: &mut Report, seed: u64, sizes: &[u64]) {
    let what = format!("storegrow cuts {sizes:?}");
    let last = *sizes.last().unwrap();
    let mem = Mem::new(vec![0u8; (last * 4096) as usize], 512);
    let dev = Dev::new(mem.handle(), &[(0, sizes[0] * 8)]).unwrap();
    bfs::format(&dev, "grow").unwrap();
    let mut m = Model::new();
    let mut rng = Rng(seed);
    let run = |m: &mut Model, rng: &mut Rng| -> Result<String, String> {
        let mut fs = open(&mem, sizes[0])?;
        for _ in 0..400 {
            step(&mut fs, m, rng, true)?;
        }
        fs.commit().map_err(|e| e.text().to_string())?;
        drop(fs);
        let mut notes = Vec::new();
        let mut cur = sizes[0];
        for &to in &sizes[1..] {
            let base = mem.data();
            let w0 = writes(&mem);
            let mut fs = open(&mem, to)?;
            if fs.grow(to).map_err(|e| e.text().to_string())? != to {
                return Err(format!("the grow to {to} did not reach it"));
            }
            drop(fs);
            let w = writes(&mem) - w0;
            let after = mem.data();
            let mut new = 0;
            for k in 0..w {
                for torn in [0, 4, 8] {
                    restore(&mem, &base, Some(k), torn);
                    if let Ok(mut fs) = open(&mem, to) {
                        let _ = fs.grow(to);
                    }
                    power_on(&mem);
                    if after_cut(&mem, m, cur, to, rng).map_err(|e| format!("cut at write {k} of {w} ({torn} sectors torn) growing {cur} to {to}: {e}"))? {
                        new += 1;
                    }
                }
            }
            restore(&mem, &after, None, 0);
            let ops = rng.next();
            let mut next = m.clone();
            let mut snaps = vec![m.clone()];
            let w1 = writes(&mem);
            let mut fs = open(&mem, to)?;
            let mut r = Rng(ops);
            for _ in 0..20 {
                step(&mut fs, &mut next, &mut r, false)?;
                snaps.push(next.clone());
            }
            fs.commit().map_err(|e| e.text().to_string())?;
            drop(fs);
            let wn = writes(&mem) - w1;
            for k in 0..wn {
                restore(&mem, &after, Some(k), rng.next());
                if let Ok(mut fs) = open(&mem, to) {
                    let mut scratch = m.clone();
                    let mut r = Rng(ops);
                    for _ in 0..20 {
                        if step(&mut fs, &mut scratch, &mut r, false).is_err() {
                            break;
                        }
                    }
                    let _ = fs.commit();
                }
                power_on(&mem);
                let why = |e: String| format!("cut at write {k} of {wn} in the first commit after growing to {to}: {e}");
                let mut fs = open(&mem, to).map_err(why)?;
                if fs.blocks() != to {
                    return Err(why(format!("came back at {} blocks", fs.blocks())));
                }
                fs.check().map_err(why)?;
                if !snaps.iter().rev().any(|snap| compare(&mut fs, snap, rng).is_ok()) {
                    return Err(why(String::from("matches no state the operations went through")));
                }
            }
            restore(&mem, &after, None, 0);
            let mut fs = open(&mem, to)?;
            let free = fs.free_blocks();
            if free < to - cur {
                return Err(format!("only {free} blocks free after growing {cur} to {to}"));
            }
            fill(&mut fs, m, &format!("past {cur}"), ((to - cur) * 4096 * 3 / 5) as usize, rng)?;
            drop(fs);
            let mut fs = open(&mem, to)?;
            fs.check()?;
            compare(&mut fs, m, rng)?;
            notes.push(format!("{cur}->{to}: {w} writes, {} cuts, {new} kept the new size, {wn} cuts in the next commit, versions {:?}", w * 3, versions(&mem)));
            cur = to;
        }
        Ok(notes.join("; "))
    };
    match run(&mut m, &mut rng) {
        Ok(how) => rep.ok(&format!("{what}: every cut mounts at the old or new size with every file, checks clean and grows next time ({how})")),
        Err(why) => rep.bad(&what, &why),
    }
}

fn same_region(rep: &mut Report) {
    let what = "storegrow inside one bitmap region keeps the version 1 layout";
    let mem = Mem::new(vec![0u8; 9000 * 4096], 512);
    let dev = Dev::new(mem.handle(), &[(0, 3000 * 8)]).unwrap();
    bfs::format(&dev, "small").unwrap();
    let mut m = Model::new();
    let mut rng = Rng(5);
    let mut run = || -> Result<(), String> {
        let mut fs = open(&mem, 9000)?;
        for _ in 0..200 {
            step(&mut fs, &mut m, &mut rng, false)?;
        }
        fs.commit().map_err(|e| e.text().to_string())?;
        if fs.grow(9000).map_err(|e| e.text().to_string())? != 9000 {
            return Err("did not grow".into());
        }
        fill(&mut fs, &mut m, "big", 20 << 20, &mut rng)?;
        drop(fs);
        let mut fs = open(&mem, 9000)?;
        fs.check()?;
        compare(&mut fs, &m, &mut rng)?;
        if versions(&mem).iter().any(|&v| v != 1) {
            return Err(format!("superblock versions {:?}", versions(&mem)));
        }
        if fs.grow(9000).map_err(|e| e.text().to_string())? != 9000 || fs.grow(100).map_err(|e| e.text().to_string())? != 9000 {
            return Err("a grow to the same or a smaller size changed it".into());
        }
        let mut ro = Bfs::open(Dev::new(mem.handle(), &[(0, 9000 * 8)]).unwrap(), true).map_err(|e| e.text().to_string())?;
        if ro.grow(20000).is_ok() {
            return Err("a read-only store grew".into());
        }
        Ok(())
    };
    rep.check(what, run());
}

struct Card {
    mem: Mem,
    blocks: u64,
}

impl Card {
    fn fat(&self) -> Result<Box<dyn FileSystem>, String> {
        fat::mount(self.mem.handle(), 0, self.blocks, false).map_err(|e| format!("fat mount: {}", e.text()))
    }

    fn store(&self, f: &mut dyn FileSystem) -> Result<(Ino, Bfs), String> {
        let e = |x: crate::fs::Error| x.text().to_string();
        let dir = f.lookup(f.root(), "bramble").map_err(e)?;
        let ino = f.lookup(dir, "system.bfs").map_err(e)?;
        let ext = f.extents(ino).map_err(e)?;
        let dev = Dev::new(self.mem.handle(), &ext).map_err(e)?;
        Ok((ino, Bfs::open(dev, false).map_err(|x| format!("store mount: {}", x.text()))?))
    }

    fn grow(&self, f: &mut dyn FileSystem) -> Result<(u64, u64), String> {
        let e = |x: crate::fs::Error| x.text().to_string();
        let (ino, mut store) = self.store(f)?;
        let now = store.blocks();
        let file = f.meta(ino).map_err(e)?.size;
        let free = f.usage().map_err(e)?.1;
        let want = ((file + free).saturating_sub(SPARE) / 2).min(MAX) & !(MIB - 1);
        if want < MIN || want * 4 < now * 4096 * 5 {
            return Ok((now, now));
        }
        store.commit().map_err(e)?;
        let mut size = file;
        while size < want {
            let next = (size + STEP).min(want);
            f.extend(ino, next).map_err(e)?;
            size = next;
        }
        f.sync().map_err(e)?;
        drop(store);
        let (_, mut store) = self.store(f)?;
        let got = store.grow(size.min(want) / 4096).map_err(e)?;
        Ok((now, got))
    }
}

fn on_card(rep: &mut Report, work: &Path) {
    let what = "storegrow on a FAT32 card";
    let img = work.join("storegrow-card.img");
    if let Err(e) = crate::img::newfs_fat(&img, 32, 400, 512, Some(8), "GROW") {
        return rep.bad(what, &e);
    }
    let raw = std::fs::read(&img).unwrap();
    let card = Card { blocks: raw.len() as u64 / 512, mem: Mem::new(raw, 512) };
    let keep = Rng(11).bytes(700_000);
    let mut m = Model::new();
    let mut rng = Rng(0x5709_E640_0000_0001);
    let run = |m: &mut Model, rng: &mut Rng| -> Result<String, String> {
        let e = |x: crate::fs::Error| x.text().to_string();
        let mut f = card.fat()?;
        let root = f.root();
        let dir = f.create(root, "bramble", true).map_err(e)?;
        let k = f.create(dir, "keep.bin", false).map_err(e)?;
        f.write(k, 0, &keep).map_err(e)?;
        let ino = f.reserve(dir, "system.bfs", 40 << 20).map_err(e)?;
        f.sync().map_err(e)?;
        let ext = f.extents(ino).map_err(e)?;
        let dev = Dev::new(card.mem.handle(), &ext).map_err(e)?;
        bfs::format(&dev, "store").map_err(e)?;
        let (_, mut store) = card.store(&mut *f)?;
        for _ in 0..500 {
            step(&mut store, m, rng, true)?;
        }
        store.commit().map_err(e)?;
        drop(store);
        drop(f);
        let base = card.mem.data();
        let w0 = writes(&card.mem);
        let mut f = card.fat()?;
        let (from, to) = card.grow(&mut *f)?;
        drop(f);
        let w = writes(&card.mem) - w0;
        if to * 4 < from * 5 {
            return Err(format!("the dry run did not grow ({from} to {to} blocks)"));
        }
        let mut points: Vec<u64> = (0..w.min(24)).chain(w.saturating_sub(24)..w).collect();
        for _ in 0..40 {
            points.push(rng.below(w));
        }
        points.sort_unstable();
        points.dedup();
        let mut kept_new = 0;
        let mut lowest = u64::MAX;
        for &k in &points {
            restore(&card.mem, &base, Some(k), rng.next());
            if let Ok(mut f) = card.fat() {
                let _ = card.grow(&mut *f);
            }
            power_on(&card.mem);
            let why = |s: String| format!("cut at write {k} of {w}: {s}");
            let mut f = card.fat().map_err(why)?;
            let (_, mut store) = card.store(&mut *f).map_err(why)?;
            let size = store.blocks();
            if size != from && size != to {
                return Err(why(format!("store at {size} blocks, neither {from} nor {to}")));
            }
            store.check().map_err(why)?;
            compare(&mut store, m, rng).map_err(why)?;
            kept_new += (size == to) as u64;
            drop(store);
            let (_, next) = card.grow(&mut *f).map_err(why)?;
            if next * 4 < from * 5 {
                return Err(why(format!("the next boot did not grow it ({next} blocks)")));
            }
            lowest = lowest.min(next);
            let (_, mut store) = card.store(&mut *f).map_err(why)?;
            store.check().map_err(why)?;
            compare(&mut store, m, rng).map_err(why)?;
            drop(store);
            while f.background(1_000_000) {}
            f.sync().map_err(|x| why(x.text().to_string()))?;
            let dir = f.lookup(f.root(), "bramble").map_err(|x| why(x.text().to_string()))?;
            let kino = f.lookup(dir, "keep.bin").map_err(|x| why(x.text().to_string()))?;
            if crate::util::read_all(&mut *f, kino, keep.len() as u64).map_err(|x| why(x.text().to_string()))? != keep {
                return Err(why("keep.bin changed".into()));
            }
            drop(f);
            std::fs::write(&img, card.mem.data()).unwrap();
            crate::img::fsck(&img, false).map_err(|s| why(format!("fsck_msdos: {s}")))?;
        }
        Ok(format!("{from} to {to} blocks in {w} writes, {} cuts, {kept_new} already grown, the next boot grew every one to at least {lowest} blocks", points.len()))
    };
    match run(&mut m, &mut rng) {
        Ok(how) => rep.ok(&format!("{what}: {how}; FAT check and fsck_msdos clean, neighbouring file untouched")),
        Err(why) => rep.bad(what, &why),
    }
}

pub fn suite(rep: &mut Report, work: &Path) {
    same_region(rep);
    cuts(rep, 0x6120_0000_0000_0001, &[6000, 40000, 75000]);
    cuts(rep, 0x6120_0000_0000_0002, &[33000, 70000]);
    on_card(rep, work);
}
