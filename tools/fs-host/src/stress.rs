use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use crate::block::{Handle, Mem, Overlay};
use crate::fs::{self, FileSystem, Ino, part};
use crate::img;
use crate::suites::{Report, mount_image};
use crate::util::{Item, Rng, Tree, fs_tree, resolve, scratch, split, write_tree};

#[derive(Clone, Debug)]
enum Op {
    Put(String, usize),
    Append(String, usize),
    Over(String, u64, usize),
    Trunc(String, u64),
    Mkdir(String),
    Rename(String, String),
    Remove(String),
    Mtime(String, u64),
}

fn script() -> Vec<Op> {
    use Op::*;
    let s = |x: &str| x.to_string();
    vec![
        Put(s("one.txt"), 3000),
        Put(s("docs/two.bin"), 70_000),
        Mkdir(s("newdir")),
        Put(s("newdir/A long file name.txt"), 5000),
        Append(s("one.txt"), 40_000),
        Over(s("docs/two.bin"), 1000, 20_000),
        Put(s("big.dat"), 300_000),
        Trunc(s("docs/two.bin"), 10_000),
        Rename(s("one.txt"), s("newdir/one moved.txt")),
        Rename(s("newdir"), s("photos/newdir")),
        Mkdir(s("photos/newdir/sub")),
        Put(s("photos/newdir/sub/x.bin"), 9000),
        Trunc(s("big.dat"), 500_000),
        Remove(s("docs/two.bin")),
        Append(s("big.dat"), 33_000),
        Mtime(s("big.dat"), 1_650_000_000),
        Remove(s("photos/newdir/sub/x.bin")),
        Remove(s("photos/newdir/sub")),
        Rename(s("photos/IMG_0001.JPG"), s("photos/holiday/renamed photo.jpg")),
        Put(s("last.txt"), 100),
    ]
}

fn apply(f: &mut dyn FileSystem, op: &Op, rng: &mut Rng, model: &mut Tree) -> Result<(), crate::fs::Error> {
    let size = |m: &Tree, p: &str| match m.get(p) {
        Some(Item::File(v)) => v.len() as u64,
        _ => 0,
    };
    match op {
        Op::Put(p, n) => {
            let (d, name) = split(p);
            let dir = resolve(f, d)?;
            let ino = f.create(dir, name, false)?;
            f.sync()?;
            let data = rng.bytes(*n);
            let mut off = 0;
            while off < data.len() {
                let k = (data.len() - off).min(32 << 10);
                f.write(ino, off as u64, &data[off..off + k])?;
                f.sync()?;
                off += k;
            }
            model.insert(p.clone(), Item::File(data));
        }
        Op::Append(p, n) => {
            let ino = resolve(f, p)?;
            let off = size(model, p);
            let data = rng.bytes(*n);
            f.write(ino, off, &data)?;
            f.sync()?;
            if let Some(Item::File(v)) = model.get_mut(p) {
                v.extend_from_slice(&data);
            }
        }
        Op::Over(p, off, n) => {
            let ino = resolve(f, p)?;
            let data = rng.bytes(*n);
            f.write(ino, *off, &data)?;
            f.sync()?;
            if let Some(Item::File(v)) = model.get_mut(p) {
                let end = *off as usize + n;
                if v.len() < end {
                    v.resize(end, 0);
                }
                v[*off as usize..end].copy_from_slice(&data);
            }
        }
        Op::Trunc(p, s) => {
            let ino = resolve(f, p)?;
            f.truncate(ino, *s)?;
            f.sync()?;
            if let Some(Item::File(v)) = model.get_mut(p) {
                v.resize(*s as usize, 0);
            }
        }
        Op::Mkdir(p) => {
            let (d, name) = split(p);
            let dir = resolve(f, d)?;
            f.create(dir, name, true)?;
            f.sync()?;
            model.insert(p.clone(), Item::Dir);
        }
        Op::Rename(a, b) => {
            let (da, na) = split(a);
            let (db, nb) = split(b);
            let x = resolve(f, da)?;
            let y = resolve(f, db)?;
            f.rename(x, na, y, nb)?;
            f.sync()?;
            let keys: Vec<String> = model.keys().filter(|k| *k == a || k.starts_with(&format!("{a}/"))).cloned().collect();
            for k in keys {
                let v = model.remove(&k).unwrap();
                model.insert(format!("{b}{}", &k[a.len()..]), v);
            }
        }
        Op::Remove(p) => {
            let (d, name) = split(p);
            let dir = resolve(f, d)?;
            f.remove(dir, name)?;
            f.sync()?;
            model.remove(p);
        }
        Op::Mtime(p, t) => {
            let ino = resolve(f, p)?;
            f.set_mtime(ino, *t)?;
            f.sync()?;
        }
    }
    Ok(())
}

fn writes(mem: &Mem) -> u64 {
    mem.0.lock().unwrap().writes
}

fn seed_tree(rng: &mut Rng) -> Tree {
    let mut t = Tree::new();
    t.insert("docs".into(), Item::Dir);
    t.insert("docs/keep.txt".into(), Item::File(rng.bytes(12_345)));
    t.insert("photos".into(), Item::Dir);
    t.insert("photos/holiday".into(), Item::Dir);
    t.insert("photos/IMG_0001.JPG".into(), Item::File(rng.bytes(150_000)));
    t.insert("photos/holiday/beach.jpg".into(), Item::File(rng.bytes(80_000)));
    t.insert("Zażółć.txt".into(), Item::File("zażółć".as_bytes().to_vec()));
    t
}

fn partial(g: Option<&Item>, b: Option<&Item>, a: Option<&Item>) -> bool {
    let Some(Item::File(x)) = g else { return false };
    let y: &[u8] = match b {
        Some(Item::File(y)) => y,
        _ => &[],
    };
    let z: &[u8] = match a {
        Some(Item::File(z)) => z,
        _ => &[],
    };
    if x.len() > y.len().max(z.len()) {
        return false;
    }
    x.iter().enumerate().all(|(i, &c)| y.get(i) == Some(&c) || z.get(i) == Some(&c) || c == 0)
}

fn judge(got: &Tree, before: &Tree, after: &Tree) -> Result<(), String> {
    let mut keys: Vec<&String> = before.keys().chain(after.keys()).collect();
    keys.sort();
    keys.dedup();
    for k in keys {
        let (b, a, g) = (before.get(k), after.get(k), got.get(k));
        if b == a {
            if g != b {
                return Err(format!("untouched {k:?} changed: {:?}", g.map(|x| matches!(x, Item::Dir))));
            }
            continue;
        }
        let fine = g == b || g == a || partial(g, b, a);
        if !fine {
            return Err(format!("touched {k:?} in an impossible state"));
        }
    }
    for k in got.keys() {
        if !before.contains_key(k) && !after.contains_key(k) {
            return Err(format!("unexpected {k:?}"));
        }
    }
    Ok(())
}

pub fn power_suite(work: &Path, rep: &mut Report, budget: usize, only: Option<&str>) -> BTreeMap<String, usize> {
    let mut fsck_msgs: BTreeMap<String, usize> = BTreeMap::new();
    let dir = scratch(work, "power");
    let out = scratch(work, "pout");
    let mp = work.join("mnt");
    let mut rng = Rng(0xC0FF_EE00_1234_5678);
    for (name, bits, mb) in [("exfat", 64, 40), ("exfat-512", 65, 24), ("fat32", 32, 40), ("fat16", 16, 16), ("fat12", 12, 4)] {
        if only.is_some_and(|o| o != name) {
            continue;
        }
        let exfat = bits >= 64;
        let path = dir.join(format!("{name}.img"));
        let src = scratch(work, "src");
        let tree = seed_tree(&mut rng);
        write_tree(&src, &tree);
        let spc = if bits == 32 { Some(1) } else { None };
        let made = if exfat { img::newfs_exfat(&path, mb, if bits == 64 { 4096 } else { 512 }, 1, "POWER") } else { img::newfs_fat(&path, bits, mb, 512, spc, "POWER") };
        if let Err(e) = made.and_then(|_| img::populate(&path, &mp, &src)) {
            rep.bad(&format!("power {name} image"), &e);
            continue;
        }
        let base = std::fs::read(&path).unwrap();
        let ops = script();
        let (mem, mut f) = mount_image(base.clone(), 512, true).unwrap();
        let mut models = vec![fs_tree(&mut *f).unwrap()];
        let mut bounds = vec![writes(&mem)];
        let mut r = Rng(7);
        for op in &ops {
            let mut m = models.last().unwrap().clone();
            if let Err(e) = apply(&mut *f, op, &mut r, &mut m) {
                rep.bad(&format!("power {name} reference run"), &format!("{op:?}: {e:?}"));
                break;
            }
            models.push(m);
            bounds.push(writes(&mem));
        }
        drop(f);
        let total = *bounds.last().unwrap();
        let step = (total as usize / budget).max(1);
        let mut cuts = 0;
        let mut bad = 0;
        let mut checked = 0;
        let mut rbad = 0;
        let mut st = crate::recover::Stats::default();
        for k in (0..total).step_by(step) {
            let mem = Mem::new(base.clone(), 512);
            {
                let mut s = mem.0.lock().unwrap();
                s.budget = Some(k);
                s.torn = rng.next();
            }
            let (_, mut f) = match mount_image_on(&mem, true) {
                Ok(x) => x,
                Err(e) => {
                    rep.bad(&format!("power {name} cut {k}"), &e);
                    bad += 1;
                    continue;
                }
            };
            let mut r = Rng(7);
            let mut m = models[0].clone();
            let mut at = ops.len();
            for (i, op) in ops.iter().enumerate() {
                if apply(&mut *f, op, &mut r, &mut m).is_err() {
                    at = i;
                    break;
                }
            }
            drop(f);
            {
                let mut s = mem.0.lock().unwrap();
                s.budget = None;
                s.cut = false;
            }
            cuts += 1;
            let before = &models[at.min(ops.len())];
            let after = &models[(at + 1).min(ops.len())];
            let res = mount_image(mem.data(), 512, true).and_then(|(m2, mut f)| {
                let got = fs_tree(&mut *f).map_err(|e| format!("walk after cut: {e:?}"))?;
                judge(&got, before, after)?;
                let root = f.root();
                let ino = f.create(root, "after power cut.txt", false).map_err(|e| format!("create after cut: {e:?}"))?;
                f.write(ino, 0, b"recovered").map_err(|e| format!("write after cut: {e:?}"))?;
                f.sync().map_err(|e| format!("sync after cut: {e:?}"))?;
                drop(f);
                let (_, mut f) = mount_image(m2.data(), 512, false)?;
                let ino = resolve(&mut *f, "after power cut.txt").map_err(|e| format!("{e:?}"))?;
                let mut b = [0u8; 9];
                f.read(ino, 0, &mut b).map_err(|e| format!("{e:?}"))?;
                if &b != b"recovered" {
                    return Err("post-cut write lost".into());
                }
                Ok(())
            });
            let keep = |tag: &str| std::fs::write(out.join(format!("{name}-{tag}-{k}.img")), mem.data()).unwrap();
            if let Err(e) = res {
                keep("cut");
                bad += 1;
                rep.bad(&format!("power {name} cut at write {k} (op {at} {:?})", ops.get(at)), &e);
            }
            if bits != 12 {
                let p = dir.join("rec.img");
                let fsck = !exfat || cuts % 3 == 0;
                if let Err(e) = crate::recover::after_cut(mem.data(), 512, exfat, &|g| judge(g, before, after), &p, &mut st, fsck) {
                    keep("recover");
                    rbad += 1;
                    rep.bad(&format!("recover {name} cut at write {k} (op {at} {:?})", ops.get(at)), &e);
                }
                if cuts % 4 == 0
                    && let Err(e) = crate::recover::interleaved(mem.data(), 512, exfat, k, &p, &mut st)
                {
                    keep("interleaved");
                    rbad += 1;
                    rep.bad(&format!("recover {name} with writes, cut at write {k}"), &e);
                }
            }
            if checked < if exfat { 30 } else { 60 } || k % (step as u64 * if exfat { 15 } else { 7 }) == 0 {
                checked += 1;
                let p = dir.join("cut.img");
                std::fs::write(&p, mem.data()).unwrap();
                if let Err(out) = img::fsck(&p, exfat) {
                    for l in out.split(" | ") {
                        let l = l.trim();
                        if l.is_empty() || l.contains("files,") || l.starts_with(':') || l.starts_with("Fix") {
                            continue;
                        }
                        let key: String = l.chars().map(|c| if c.is_ascii_digit() { '#' } else { c }).collect();
                        *fsck_msgs.entry(key).or_default() += 1;
                    }
                } else {
                    *fsck_msgs.entry("clean".into()).or_default() += 1;
                }
            }
        }
        rep.check(&format!("power {name}: {cuts} cut points over {total} device writes ({} ops), {bad} bad", ops.len()), if bad == 0 { Ok(()) } else { Err(format!("{bad} bad cut points")) });
        if bits != 12 {
            let probs: Vec<String> = st.problems.iter().map(|(k, v)| format!("{v} x {k}")).collect();
            rep.check(
                &format!(
                    "recover {name}: {} dirty images checked in 200 us slices ({} steps, longest {} us): {} repaired and fsck clean ({} fsck runs, {} KiB reclaimed), {} kept safe [{}], {} with writes during the check ({} renames restarted it)",
                    st.fixed + st.problems.values().sum::<usize>(),
                    st.steps,
                    st.max_us,
                    st.fixed,
                    st.fscks,
                    st.reclaimed >> 10,
                    st.problems.values().sum::<usize>(),
                    probs.join(", "),
                    st.interleaved,
                    st.restarts
                ),
                if rbad == 0 { Ok(()) } else { Err(format!("{rbad} bad")) },
            );
        }
    }
    fsck_msgs
}

fn mount_image_on(mem: &Mem, rw: bool) -> Result<((), Box<dyn FileSystem>), String> {
    let h = mem.handle();
    let p = part::scan(&h).first().cloned().ok_or("no partition")?;
    Ok(((), fs::mount_any(h, p.start, p.blocks, !rw).map_err(|e| format!("mount: {e:?}"))?))
}

struct Base {
    name: &'static str,
    data: Arc<Vec<u8>>,
    hot: usize,
    used: Vec<usize>,
}

fn used_blocks(d: &[u8]) -> Vec<usize> {
    d[..d.len().min(2 << 20)].chunks(512).enumerate().filter(|(_, b)| b.iter().any(|&x| x != 0)).map(|(i, _)| i).collect()
}

pub static MOUNTS: AtomicU64 = AtomicU64::new(0);
pub static ENTRIES: AtomicU64 = AtomicU64::new(0);
pub static WRITES: AtomicU64 = AtomicU64::new(0);
pub static PARTS: AtomicU64 = AtomicU64::new(0);
pub static CHECKS: AtomicU64 = AtomicU64::new(0);
pub static HEALED: AtomicU64 = AtomicU64::new(0);

fn exercise(h: Handle, rng: &mut Rng, write: bool) {
    let parts = part::scan(&h);
    PARTS.fetch_add(parts.len() as u64, Ordering::Relaxed);
    for p in parts.iter().take(4) {
        let Ok(mut f) = fs::mount_any(h.clone(), p.start, p.blocks, !write) else { continue };
        MOUNTS.fetch_add(1, Ordering::Relaxed);
        let _ = f.label();
        let _ = f.usage();
        let mut seen: Vec<(Ino, bool)> = Vec::new();
        let mut queue = vec![(f.root(), 0)];
        let mut budget = 8 << 20;
        while let Some((d, depth)) = queue.pop() {
            if seen.len() > 3000 || depth > 30 {
                break;
            }
            let Ok(list) = f.list(d) else { continue };
            for (name, ino) in list {
                let _ = f.lookup(d, &name);
                let Ok(m) = f.meta(ino) else { continue };
                ENTRIES.fetch_add(1, Ordering::Relaxed);
                seen.push((ino, m.dir));
                if m.dir {
                    queue.push((ino, depth + 1));
                } else if budget > 0 {
                    let mut buf = vec![0u8; (m.size as usize).min(1 << 20)];
                    if let Ok(n) = f.read(ino, 0, &mut buf) {
                        budget -= n as i64;
                    }
                    let _ = f.read(ino, m.size.saturating_sub(10), &mut [0u8; 64]);
                }
            }
        }
        if write {
            let checking = f.health().is_some_and(|h| h.starts_with("checking"));
            if checking {
                CHECKS.fetch_add(1, Ordering::Relaxed);
            }
            let dirs: Vec<Ino> = std::iter::once(f.root()).chain(seen.iter().filter(|s| s.1).map(|s| s.0)).collect();
            let files: Vec<Ino> = seen.iter().filter(|s| !s.1).map(|s| s.0).collect();
            for _ in 0..12 {
                f.background(300);
                let d = *rng.pick(&dirs);
                let name = format!("fz {}", rng.below(50));
                let _ = match rng.below(8) {
                    0 => f.create(d, &name, rng.below(2) == 0).map(|_| ()),
                    1 if !files.is_empty() => {
                        let n = rng.below(70_000) as usize;
                        let data = rng.bytes(n);
                        f.write(*rng.pick(&files), rng.below(200_000), &data).map(|_| ())
                    }
                    2 if !files.is_empty() => f.truncate(*rng.pick(&files), rng.below(100_000)),
                    3 => {
                        let names = f.list(d).unwrap_or_default();
                        if names.is_empty() { Ok(()) } else { f.remove(d, &rng.pick(&names).0.clone()) }
                    }
                    4 => {
                        let names = f.list(d).unwrap_or_default();
                        if names.is_empty() { Ok(()) } else { f.rename(d, &rng.pick(&names).0.clone(), *rng.pick(&dirs), &name) }
                    }
                    5 if !files.is_empty() => f.set_mtime(*rng.pick(&files), rng.next() % 5_000_000_000),
                    _ => f.usage().map(|_| ()),
                };
                if f.sync().is_ok() {
                    WRITES.fetch_add(1, Ordering::Relaxed);
                }
            }
            for _ in 0..2000 {
                if !f.background(1000) {
                    break;
                }
            }
            if checking && f.health().is_none() {
                HEALED.fetch_add(1, Ordering::Relaxed);
            }
            let _ = f.health();
            let _ = f.sync();
            if let Ok(list) = f.list(f.root()) {
                for (_, ino) in list.iter().take(50) {
                    let _ = f.meta(*ino);
                }
            }
        }
    }
}

pub fn fuzz_suite(work: &Path, rep: &mut Report, iters: u64) {
    let dir = scratch(work, "fuzz");
    let mp = work.join("mnt");
    let mut rng = Rng(0xF022_F022_1234_9876);
    let mut bases = Vec::new();
    for (name, bits, mb, spc) in [("fat12", 12, 2, None), ("fat16", 16, 4, Some(1)), ("fat32", 32, 36, Some(1))] {
        let path = dir.join(format!("{name}.img"));
        let src = scratch(work, "src");
        let mut tree = seed_tree(&mut rng);
        tree.insert("many".into(), Item::Dir);
        for i in 0..40 {
            tree.insert(format!("many/entry with long name {i}"), Item::File(rng.bytes(i * 37)));
        }
        write_tree(&src, &tree);
        match img::newfs_fat(&path, bits, mb, 512, spc, "FUZZ").and_then(|_| img::populate(&path, &mp, &src)) {
            Ok(()) => {
                let d = std::fs::read(&path).unwrap();
                bases.push(Base { name, used: used_blocks(&d), data: Arc::new(d), hot: 2 << 20 })
            }
            Err(e) => rep.bad(&format!("fuzz image {name}"), &e),
        }
    }
    for (name, fsname, layout, mb) in [("exfat", "ExFAT", "NONE", 8), ("mbr-fat32", "MS-DOS FAT32", "MBRSPUD", 40), ("gpt-exfat", "ExFAT", "GPTSPUD", 8)] {
        let path = dir.join(format!("{name}.img"));
        let src = scratch(work, "src");
        let mut tree = seed_tree(&mut rng);
        tree.remove("photos/IMG_0001.JPG");
        write_tree(&src, &tree);
        match img::hdi(&path, fsname, layout, mb, "FUZZ").and_then(|_| img::populate(&path, &mp, &src)) {
            Ok(()) => {
                let d = std::fs::read(&path).unwrap();
                bases.push(Base { name, used: used_blocks(&d), data: Arc::new(d), hot: 2 << 20 })
            }
            Err(e) => rep.bad(&format!("fuzz image {name}"), &e),
        }
    }
    let dirty: Vec<Base> = bases
        .iter()
        .filter_map(|b| {
            let (name, exfat) = match b.name {
                "exfat" => ("exfat-dirty", true),
                "fat32" => ("fat32-dirty", false),
                "fat16" => ("fat16-dirty", false),
                _ => return None,
            };
            let mut d = (*b.data).clone();
            crate::dirty::dirty_flag(&mut d, exfat, true);
            Some(Base { name, used: b.used.clone(), data: Arc::new(d), hot: b.hot })
        })
        .collect();
    bases.extend(dirty);
    let progress = Arc::new(AtomicU64::new(0));
    let current = Arc::new(AtomicU64::new(0));
    let (p2, c2) = (progress.clone(), current.clone());
    let bases = Arc::new(bases);
    let b2 = bases.clone();
    std::panic::set_hook(Box::new(|info| {
        eprintln!("panic: {info}");
    }));
    let worker = std::thread::spawn(move || {
        let mut panics = Vec::new();
        let t0 = Instant::now();
        for it in 0..iters {
            let seed = 0x5EED_0000_0000 + it;
            c2.store(seed, Ordering::Relaxed);
            let b = &b2[(it % b2.len() as u64) as usize];
            let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
            let mut ov = Overlay { base: b.data.clone(), bs: 512, over: Default::default() };
            let n = 1 + rng.below(16);
            for _ in 0..n {
                let len = b.data.len();
                let off = match rng.below(10) {
                    0..=4 if !b.used.is_empty() => b.used[rng.below(b.used.len() as u64) as usize] * 512 + rng.below(512) as usize,
                    5..=6 => rng.below(4096.min(len) as u64) as usize,
                    7..=8 => rng.below(b.hot.min(len) as u64) as usize,
                    _ => rng.below(len as u64) as usize,
                };
                match rng.below(6) {
                    0 => ov.poke(off, rng.next() as u8),
                    1 => ov.poke(off, ov.peek(off) ^ (1 << rng.below(8))),
                    2 => ov.poke(off, 0),
                    3 => ov.poke(off, 0xFF),
                    4 => {
                        let v = rng.next().to_le_bytes();
                        for (i, x) in v.iter().take(4).enumerate() {
                            if off + i < len {
                                ov.poke(off + i, *x);
                            }
                        }
                    }
                    _ => {
                        let from = (rng.below(b.hot.min(len) as u64) as usize) & !31;
                        let to = off & !31;
                        for i in 0..32 {
                            if from + i < len && to + i < len {
                                let x = ov.peek(from + i);
                                ov.poke(to + i, x);
                            }
                        }
                    }
                }
            }
            let write = rng.below(4) != 0;
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| exercise(Handle::new(Box::new(ov)), &mut rng, write)));
            if r.is_err() {
                panics.push(format!("{} seed {seed:#x}", b.name));
            }
            p2.fetch_add(1, Ordering::Relaxed);
        }
        (panics, t0.elapsed())
    });
    let mut last = 0;
    let mut still = Instant::now();
    loop {
        std::thread::sleep(Duration::from_millis(200));
        if worker.is_finished() {
            break;
        }
        let p = progress.load(Ordering::Relaxed);
        if p != last {
            last = p;
            still = Instant::now();
        } else if still.elapsed() > Duration::from_secs(30) {
            let seed = current.load(Ordering::Relaxed);
            println!("  FAIL fuzz: hang at seed {seed:#x}");
            std::process::exit(3);
        }
    }
    let (panics, took) = worker.join().unwrap();
    let _ = std::panic::take_hook();
    let what = format!(
        "fuzz: {iters} iterations over {} base images ({:.1} s), {} partitions found, {} mounts, {} entries walked, {} write ops synced, {} dirty mounts checked in the background with writes between slices ({} ended healthy), no hang",
        bases.len(),
        took.as_secs_f64(),
        PARTS.load(Ordering::Relaxed),
        MOUNTS.load(Ordering::Relaxed),
        ENTRIES.load(Ordering::Relaxed),
        WRITES.load(Ordering::Relaxed),
        CHECKS.load(Ordering::Relaxed),
        HEALED.load(Ordering::Relaxed)
    );
    rep.check(&what, if panics.is_empty() { Ok(()) } else { Err(format!("{} panics: {}", panics.len(), panics.iter().take(5).cloned().collect::<Vec<_>>().join(", "))) });
}

pub fn bench(work: &Path, rep: &mut Report) {
    let dir = scratch(work, "bench");
    for (label, exfat, spc, mb) in [("32 KiB clusters", false, 64, 2304), ("4 KiB clusters", false, 8, 1024), ("exFAT 32 KiB clusters", true, 32768, 2304), ("exFAT 4 KiB clusters", true, 4096, 1024)] {
        let path = dir.join("b.img");
        let made = if exfat { img::newfs_exfat(&path, mb, spc, 1, "BENCH") } else { img::newfs_fat(&path, 32, mb, 512, Some(spc), "BENCH") };
        if let Err(e) = made {
            rep.bad("bench image", &e);
            return;
        }
        let base = std::fs::read(&path).unwrap();
        let (mem, mut f) = mount_image(base, 512, true).unwrap();
        let stats = |mem: &Mem| {
            let s = mem.0.lock().unwrap();
            (s.reads, s.writes, s.rbytes, s.wbytes, s.flushes, s.max_io)
        };
        let reset = |mem: &Mem| {
            let mut s = mem.0.lock().unwrap();
            s.reads = 0;
            s.writes = 0;
            s.rbytes = 0;
            s.wbytes = 0;
            s.flushes = 0;
            s.max_io = 0;
        };
        let root = f.root();
        let total = 256usize << 20;
        let mut rng = Rng(42);
        let chunk = rng.bytes(128 << 10);
        let line = |rep: &mut Report, what: &str, bytes: usize, t: Duration, mem: &Mem, ops: usize| {
            let (r, w, rb, wb, fl, mx) = stats(mem);
            let l = format!(
                "bench {label}: {what}: {:.0} MB/s, {} ops, device {} reads ({} KiB avg), {} writes ({} KiB avg), {} flushes, largest {} KiB",
                bytes as f64 / t.as_secs_f64() / 1e6,
                ops,
                r,
                if r > 0 { rb / r / 1024 } else { 0 },
                w,
                if w > 0 { wb / w / 1024 } else { 0 },
                fl,
                mx / 1024
            );
            println!("  {l}");
            rep.lines.push(l);
        };
        reset(&mem);
        let ino = f.create(root, "seq.bin", false).unwrap();
        let t0 = Instant::now();
        let mut off = 0;
        while off < total {
            f.write(ino, off as u64, &chunk).unwrap();
            f.sync().unwrap();
            off += chunk.len();
        }
        line(rep, "write 256 MiB in 128 KiB writes, sync after each", total, t0.elapsed(), &mem, total / chunk.len());
        drop(f);
        let (mem2, mut f) = mount_image(mem.data(), 512, true).unwrap();
        drop(mem);
        let mem = mem2;
        let ino = resolve(&mut *f, "seq.bin").unwrap();
        for sz in [128usize << 10, 4096] {
            reset(&mem);
            let mut buf = vec![0u8; sz];
            let t0 = Instant::now();
            let mut off = 0;
            let mut ok = true;
            while off < total {
                let n = f.read(ino, off as u64, &mut buf).unwrap();
                ok &= buf[..n] == chunk[off % chunk.len()..off % chunk.len() + n];
                off += n;
            }
            line(rep, &format!("read 256 MiB in {} KiB reads", sz / 1024), total, t0.elapsed(), &mem, total / sz);
            if !ok {
                rep.bad("bench read", "data mismatch");
            }
        }
        reset(&mem);
        let ino2 = f.create(root, "small-writes.bin", false).unwrap();
        let t0 = Instant::now();
        let n4 = 32usize << 20;
        let mut off = 0;
        while off < n4 {
            f.write(ino2, off as u64, &chunk[..4096]).unwrap();
            f.sync().unwrap();
            off += 4096;
        }
        line(rep, "append 32 MiB in 4 KiB writes, sync after each", n4, t0.elapsed(), &mem, n4 / 4096);
        reset(&mem);
        let d = f.create(root, "many", true).unwrap();
        let t0 = Instant::now();
        for i in 0..2000 {
            f.create(d, &format!("file number {i:05} with a long name.txt"), false).unwrap();
            f.sync().unwrap();
        }
        let el = t0.elapsed();
        let (_, w, _, _, _, _) = stats(&mem);
        let l = format!("bench {label}: create 2000 files in one directory with sync: {:.0} files/s, {:.1} device writes per create", 2000.0 / el.as_secs_f64(), w as f64 / 2000.0);
        println!("  {l}");
        rep.lines.push(l);
        let t0 = Instant::now();
        let names = f.list(d).unwrap();
        for (n, _) in &names {
            f.lookup(d, &n.to_uppercase()).unwrap();
        }
        let l = format!("bench {label}: list + 2000 case-insensitive lookups: {:.1} ms", t0.elapsed().as_secs_f64() * 1000.0);
        println!("  {l}");
        rep.lines.push(l);
        reset(&mem);
        let t0 = Instant::now();
        let mut buf = vec![0u8; 4096];
        for _ in 0..20_000 {
            let off = rng.below((total / 4096) as u64) * 4096;
            f.read(ino, off, &mut buf).unwrap();
        }
        line(rep, "20000 random 4 KiB reads", 20_000 * 4096, t0.elapsed(), &mem, 20_000);
        drop(f);
        drop(mem);
        let _ = std::fs::remove_file(&path);
    }
    let _ = BTreeMap::<u8, u8>::new();
}
